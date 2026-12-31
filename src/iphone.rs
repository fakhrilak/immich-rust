use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path as StdPath, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};
use std::time::{Duration, Instant};
use tracing::{info, warn};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::auth::AuthUser;
use crate::config::Config;
use crate::db::{Database, User};
use crate::media;
use crate::policy::{self, Perm};
use crate::AppState;

#[derive(Debug, Clone, Serialize)]
pub struct IphoneDevice {
    pub udid: String,
    pub name: Option<String>,
    pub ios_version: Option<String>,
    pub product_type: Option<String>,
    pub paired: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportJobSnapshot {
    pub job_id: String,
    pub udid: String,
    pub user_id: String,
    pub username: String,
    pub state: String, // "running" | "done" | "cancelled" | "failed"
    pub total_files: usize,
    pub copied: usize,
    pub skipped: usize,
    pub errors: usize,
    pub processed: usize,
    pub current_file: Option<String>,
    pub error: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

struct JobEntry {
    snapshot: ImportJobSnapshot,
    cancel: Arc<AtomicBool>,
}

fn jobs_store() -> &'static Mutex<HashMap<String, JobEntry>> {
    static STORE: OnceLock<Mutex<HashMap<String, JobEntry>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn recent_jobs_snapshot() -> Vec<ImportJobSnapshot> {
    jobs_store()
        .lock()
        .map(|g| g.values().map(|e| e.snapshot.clone()).collect())
        .unwrap_or_default()
}

fn update_job<F: FnOnce(&mut ImportJobSnapshot)>(job_id: &str, f: F) {
    if let Ok(mut guard) = jobs_store().lock() {
        if let Some(entry) = guard.get_mut(job_id) {
            f(&mut entry.snapshot);
        }
    }
}

fn tool_exists(bin: &str) -> bool {
    Command::new("which")
        .arg(bin)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run_cmd_output_with_timeout(
    bin: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<Output, String> {
    let mut child = Command::new(bin)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{} spawn failed: {}", bin, e))?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stdout_pipe {
            let _ = std::io::Read::read_to_end(r, &mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stderr_pipe {
            let _ = std::io::Read::read_to_end(r, &mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = stdout_handle.join().unwrap_or_default();
                let stderr = stderr_handle.join().unwrap_or_default();
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(format!("{} timed out after {}s", bin, timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} wait failed: {}", bin, e));
            }
        }
    }
}

fn run_cmd_stdout(bin: &str, args: &[&str]) -> Option<String> {
    let out = run_cmd_output_with_timeout(bin, args, Duration::from_secs(10)).ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        None
    }
}

fn is_udid_paired(udid: &str) -> bool {
    run_cmd_output_with_timeout("idevicepair", &["-u", udid, "validate"], Duration::from_secs(10))
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn unmount_path(path: &StdPath) {
    let p = path.to_string_lossy();
    let ok = run_cmd_output_with_timeout("fusermount", &["-u", &p], Duration::from_secs(5))
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        let _ = run_cmd_output_with_timeout("fusermount", &["-uz", &p], Duration::from_secs(5))
            .or_else(|_| run_cmd_output_with_timeout("umount", &["-l", &p], Duration::from_secs(5)));
    }
}

/// Cleans up orphaned `/tmp/immich-iphone-*` FUSE mounts left behind by prior crashes/restarts.
fn cleanup_stale_mounts() {
    let tmp = std::env::temp_dir();
    let Ok(rd) = fs::read_dir(&tmp) else {
        return;
    };
    let active_jids: HashSet<String> = jobs_store()
        .lock()
        .map(|g| {
            g.values()
                .filter(|e| e.snapshot.state == "running")
                .map(|e| e.snapshot.job_id.clone())
                .collect()
        })
        .unwrap_or_default();

    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(jid) = name.strip_prefix("immich-iphone-") {
            if active_jids.contains(jid) {
                continue;
            }
            let p = entry.path();
            if p.is_dir() {
                warn!("Cleaning up stale iPhone mount dir: {}", p.display());
                unmount_path(&p);
                let _ = fs::remove_dir(&p);
            }
        }
    }
}

pub fn list_connected_devices() -> Vec<IphoneDevice> {
    let Some(stdout) = run_cmd_stdout("idevice_id", &["-l"]) else {
        return Vec::new();
    };
    let mut devices = Vec::new();
    for line in stdout.lines() {
        let udid = line.trim();
        if udid.is_empty() {
            continue;
        }
        let paired = is_udid_paired(udid);
        let name = if paired {
            run_cmd_stdout("ideviceinfo", &["-u", udid, "-k", "DeviceName"])
        } else {
            None
        };
        let ios_version = if paired {
            run_cmd_stdout("ideviceinfo", &["-u", udid, "-k", "ProductVersion"])
        } else {
            None
        };
        let product_type = if paired {
            run_cmd_stdout("ideviceinfo", &["-u", udid, "-k", "ProductType"])
        } else {
            None
        };
        devices.push(IphoneDevice {
            udid: udid.to_string(),
            name,
            ios_version,
            product_type,
            paired,
        });
    }
    devices
}

/// Ensures an `ifuse` mount point is unmounted when dropped.
struct MountGuard {
    path: PathBuf,
}

impl Drop for MountGuard {
    fn drop(&mut self) {
        unmount_path(&self.path);
        let _ = fs::remove_dir(&self.path);
    }
}

/// Quick decode sanity check for copied video files to catch silent AFC/FUSE byte corruption
/// (e.g. `Invalid NAL unit size` or `Invalid data found when processing input`).
fn video_decode_ok(path: &StdPath) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "mkv" | "webm") {
        return true;
    }
    let path_str = path.to_string_lossy().to_string();
    let out = run_cmd_output_with_timeout(
        "ffmpeg",
        &["-v", "error", "-i", &path_str, "-t", "2", "-f", "null", "-"],
        Duration::from_secs(30),
    );
    match out {
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr);
            o.status.success()
                && !stderr.contains("Invalid NAL unit size")
                && !stderr.contains("Invalid data found")
                && !stderr.contains("Error splitting the input")
        }
        Err(_) => true, // ffmpeg unavailable or timed out; don't hang copy
    }
}

/// Copies a single file from iPhone into `dest` with integrity checks and up to 3 attempts.
/// Prefers `afcclient` for real USB devices (fast ~18 MB/s and deterministic SHA-256) with a
/// hard timeout so a stalled USB/AFC session cannot hang forever, and falls back to `fs::copy`
/// over the single-threaded `ifuse -s` mount.
fn copy_iphone_file_with_retry(
    src: &StdPath,
    dest: &StdPath,
    udid: &str,
    rel_path: &str,
    src_len: u64,
) -> Result<u64, String> {
    let use_afc = !udid.is_empty() && !udid.starts_with("MOCK-") && tool_exists("afcclient");
    let afc_remote = format!("/DCIM/{}", rel_path.trim_start_matches('/'));
    let afc_timeout = Duration::from_secs(((src_len / 500_000) + 90).clamp(90, 600));
    let dest_str = dest.to_string_lossy().to_string();
    let max_attempts = 3usize;
    let mut last_err = String::new();

    for attempt in 1..=max_attempts {
        let _ = fs::remove_file(dest);
        // Attempt 1 & 2 prefer afcclient; final attempt falls back to ifuse -s fs::copy.
        let copy_res: Result<u64, String> = if use_afc && attempt < max_attempts {
            match run_cmd_output_with_timeout(
                "afcclient",
                &["-u", udid, "get", &afc_remote, &dest_str],
                afc_timeout,
            ) {
                Ok(out) if out.status.success() => fs::metadata(dest)
                    .map(|m| m.len())
                    .map_err(|e| format!("stat dest after afcclient: {}", e)),
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    if stderr.is_empty() {
                        Err(format!("afcclient exit {:?}", out.status.code()))
                    } else {
                        Err(format!("afcclient exit {:?}: {}", out.status.code(), stderr))
                    }
                }
                Err(e) => Err(e),
            }
        } else {
            fs::copy(src, dest).map_err(|e| format!("ifuse copy: {}", e))
        };

        match copy_res {
            Ok(copied_len) => {
                if src_len > 0 && copied_len != src_len {
                    last_err = format!("size mismatch (copied={} expected={})", copied_len, src_len);
                } else if !media::media_looks_complete(dest) {
                    last_err = "media incomplete check failed".to_string();
                } else if !video_decode_ok(dest) {
                    last_err = "video decode check failed (corrupt NAL/frame)".to_string();
                } else {
                    return Ok(copied_len);
                }
            }
            Err(e) => {
                last_err = e;
            }
        }
        warn!(
            "iPhone copy attempt {}/{} failed for {}: {}",
            attempt, max_attempts, rel_path, last_err
        );
        let _ = fs::remove_file(dest);
        std::thread::sleep(std::time::Duration::from_millis(500));
    }

    Err(last_err)
}

/// Copies all supported media from `dcim_root` into `ftp/<user>/` and triggers
/// `media::process_ftp_inbox` so files are automatically sorted into `Photos/` and
/// `Videos/`, deduplicated, thumbnailed per-user (`<user_id>/<YYYY>/<YYYY-MM-DD>/`),
/// and synced to Zilog-FS S3A when `storage_mode = s3a`.
pub fn import_from_dir(
    db: &Database,
    config: &Config,
    user: &User,
    dcim_root: &StdPath,
    udid: &str,
    job_id: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in WalkDir::new(dcim_root).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let p = entry.path();
        if media::classify_media(p).is_some() {
            files.push(p.to_path_buf());
        }
    }

    update_job(job_id, |s| {
        s.total_files = files.len();
    });

    let ftp_root = config.ftp_user_dir(&user.username, &user.id);
    if let Err(e) = fs::create_dir_all(&ftp_root) {
        return Err(format!("Failed to create {}: {}", ftp_root.display(), e));
    }

    let mut processed = 0usize;
    let mut consecutive_io_errors = 0usize;
    for src in files {
        if cancel.load(Ordering::Relaxed) {
            update_job(job_id, |s| {
                s.state = "cancelled".to_string();
                s.finished_at = Some(Utc::now().to_rfc3339());
            });
            return Ok(());
        }

        let fname = match src.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => {
                update_job(job_id, |s| s.skipped += 1);
                continue;
            }
        };
        let rel_path = src
            .strip_prefix(dcim_root)
            .ok()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| fname.clone());
        let fsize = fs::metadata(&src).ok().map(|m| m.len() as i64).unwrap_or(0);

        // Fast skip: if this exact (udid, rel_path, file_size) was already imported,
        // skip even copying over USB!
        if !udid.is_empty() && fsize > 0 && db.is_iphone_file_imported(udid, &rel_path, fsize) {
            update_job(job_id, |s| s.skipped += 1);
            continue;
        }

        update_job(job_id, |s| s.current_file = Some(fname.clone()));

        // Stage into a hidden dotfile inside ftp_root so the periodic FTP inbox watcher
        // (`process_ftp_inbox`, which ignores dotfiles) never races or deletes files mid-copy,
        // while keeping the original extension for `classify_media` / `ffmpeg`.
        let dest = ftp_root.join(format!(".iphone-{}-{}", job_id, fname));

        let src_len = fs::metadata(&src).ok().map(|m| m.len()).unwrap_or(0);
        let src_mtime_iso = fs::metadata(&src)
            .ok()
            .and_then(|m| m.modified().ok())
            .map(|t| chrono::DateTime::<Utc>::from(t).to_rfc3339());

        match copy_iphone_file_with_retry(&src, &dest, udid, &rel_path, src_len) {
            Ok(_copied_len) => {
                consecutive_io_errors = 0;
                update_job(job_id, |s| s.copied += 1);
                // Immediately ingest the finished copy using the iPhone file's original mtime
                // as fallback when EXIF/QuickTime capture date is missing (so files don't land on Today).
                let ingest_res = media::ingest_and_organize_dated_opts(
                    db,
                    config,
                    &user.id,
                    &ftp_root,
                    &dest,
                    &fname,
                    None,
                    media::OrganizeOptions {
                        probe_video: true,
                        taken_at_override: src_mtime_iso,
                        ..Default::default()
                    },
                );
                let _ = fs::remove_file(&dest);
                match ingest_res {
                    Ok(media::PrehashedIngest::Created(asset)) => {
                        media::finalize_ingested_asset(db, config, &asset);
                        if config.is_s3a() {
                            if let Ok(Some(fresh)) = db.get_asset(&asset.id, &user.id) {
                                let _ = media::sync_asset_to_s3a(db, config, &user.username, &fresh);
                            }
                        }
                        if !udid.is_empty() && fsize > 0 {
                            db.mark_iphone_file_imported(udid, &rel_path, fsize, &user.id);
                        }
                        processed += 1;
                        update_job(job_id, |s| s.processed = processed);
                    }
                    Ok(media::PrehashedIngest::Duplicate(_)) => {
                        if !udid.is_empty() && fsize > 0 {
                            db.mark_iphone_file_imported(udid, &rel_path, fsize, &user.id);
                        }
                        update_job(job_id, |s| s.skipped += 1);
                    }
                    Err(e) => {
                        warn!("iPhone ingest failed for {}: {}", fname, e);
                        update_job(job_id, |s| s.errors += 1);
                    }
                }
            }
            Err(e) => {
                let _ = fs::remove_file(&dest);
                warn!("iPhone copy failed for {}: {}", fname, e);
                update_job(job_id, |s| s.errors += 1);
                let is_real_usb = !udid.is_empty() && !udid.starts_with("MOCK-");
                let is_transport_err = e.contains("os error 5")
                    || e.contains("Input/output error")
                    || e.contains("timed out")
                    || e.contains("Broken pipe")
                    || e.contains("afcclient exit");
                if is_transport_err {
                    consecutive_io_errors += 1;
                }
                let disconnected = is_real_usb && !is_udid_connected(udid);
                if is_real_usb && (disconnected || consecutive_io_errors >= 3) {
                    let msg = if disconnected {
                        "iPhone connection lost during sync".to_string()
                    } else {
                        format!(
                            "USB/AFC connection error ({} consecutive failures: {}) — will retry automatically",
                            consecutive_io_errors, e
                        )
                    };
                    warn!("iPhone {} sync aborted ({}); job {}", udid, msg, job_id);
                    update_job(job_id, |s| {
                        s.processed = processed;
                        s.current_file = None;
                        s.state = "failed".to_string();
                        s.error = Some(msg.clone());
                        s.finished_at = Some(Utc::now().to_rfc3339());
                    });
                    if disconnected {
                        let u = udid.to_string();
                        std::thread::spawn(move || {
                            play_disconnect_alarm(&u, 30);
                        });
                    }
                    return Err(msg);
                }
            }
        }
    }

    if !udid.is_empty() {
        let _ = db.touch_iphone_last_sync(udid);
    }

    let final_state = if cancel.load(Ordering::Relaxed) {
        "cancelled"
    } else {
        "done"
    };
    update_job(job_id, |s| {
        s.processed = processed;
        s.current_file = None;
        s.state = final_state.to_string();
        s.finished_at = Some(Utc::now().to_rfc3339());
    });
    if final_state == "done" && !udid.is_empty() && !udid.starts_with("MOCK-") {
        let u = udid.to_string();
        let stop = Arc::new(AtomicBool::new(false));
        std::thread::spawn(move || {
            play_chime_until_unplugged(&u, &stop);
        });
    }
    info!(
        "iPhone import job {} finished for {} (processed={})",
        job_id, user.username, processed
    );
    Ok(())
}

fn is_udid_connected(udid: &str) -> bool {
    run_cmd_stdout("idevice_id", &["-l"])
        .map(|out| out.lines().any(|l| l.trim() == udid))
        .unwrap_or(false)
}

/// Plays a distinct low double-beep disconnect alarm (`C5 -> G4`) for up to `timeout_secs`
/// (stops early if the iPhone is plugged back in).
fn play_disconnect_alarm(udid: &str, timeout_secs: u64) {
    let sr: u32 = 44100;
    let segments: [(f32, f32); 4] = [
        (523.25, 0.16), // C5 beep
        (0.0, 0.09),    // gap
        (392.00, 0.24), // G4 beep
        (0.0, 0.15),    // tail gap
    ];
    let mut pcm: Vec<u8> = Vec::new();
    for (freq, dur) in segments {
        let n = (sr as f32 * dur) as usize;
        for i in 0..n {
            let sample = if freq > 0.0 {
                let env = (i as f32 / 200.0).min(1.0) * (1.0 - (i as f32 / n as f32).powf(2.0)).max(0.0);
                (0.85 * env * 32767.0 * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin()) as i16
            } else {
                0i16
            };
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
    }
    let data_len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&sr.to_le_bytes());
    wav.extend_from_slice(&(sr * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&pcm);

    let wav_path = format!("/tmp/immich-sync-disconnect-{}.wav", &udid[..udid.len().min(8)]);
    if fs::write(&wav_path, &wav).is_err() {
        return;
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    while std::time::Instant::now() < deadline {
        if is_udid_connected(udid) {
            break;
        }
        let _ = Command::new("aplay")
            .args(["-q", "-D", "plughw:1,0", &wav_path])
            .status();
        for _ in 0..5 {
            if std::time::Instant::now() >= deadline || is_udid_connected(udid) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    let _ = fs::remove_file(&wav_path);
}

/// Repeatedly plays a pleasant 3-note chime (A5 -> D6 -> G6) via `aplay` on the server speaker
/// until the iPhone (`udid`) is physically unplugged.
fn play_chime_until_unplugged(udid: &str, stop: &AtomicBool) {
    let sr: u32 = 44100;
    let notes: [(f32, f32); 3] = [(880.0, 0.20), (1174.7, 0.25), (1568.0, 0.38)];
    let mut pcm: Vec<u8> = Vec::new();
    for (freq, dur) in notes {
        let n = (sr as f32 * dur) as usize;
        for i in 0..n {
            let env = (i as f32 / 300.0).min(1.0) * (1.0 - (i as f32 / n as f32).powf(1.4)).max(0.0);
            let sample = (0.75 * env * 32767.0 * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin()) as i16;
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
    }
    let data_len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sr.to_le_bytes());
    wav.extend_from_slice(&(sr * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&pcm);

    let wav_path = format!("/tmp/immich-sync-done-{}.wav", &udid[..udid.len().min(8)]);
    if fs::write(&wav_path, &wav).is_err() {
        return;
    }

    let is_plugged = || {
        run_cmd_stdout("idevice_id", &["-l"])
            .map(|out| out.lines().any(|l| l.trim() == udid))
            .unwrap_or(false)
    };

    while !stop.load(Ordering::Relaxed) && is_plugged() {
        let _ = Command::new("aplay")
            .args(["-q", "-D", "plughw:1,0", &wav_path])
            .status();
        // Wait ~2s between chimes, checking every 200ms so unplugging stops it promptly.
        for _ in 0..10 {
            if stop.load(Ordering::Relaxed) || !is_plugged() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    let _ = fs::remove_file(&wav_path);
}

fn get_running_job_for_udid(udid: &str) -> Option<ImportJobSnapshot> {
    jobs_store()
        .lock()
        .ok()?
        .values()
        .find(|e| e.snapshot.udid == udid && e.snapshot.state == "running")
        .map(|e| e.snapshot.clone())
}

fn has_running_job_for_udid(udid: &str) -> bool {
    get_running_job_for_udid(udid).is_some()
}

fn get_job_state(job_id: &str) -> Option<String> {
    jobs_store()
        .lock()
        .ok()?
        .get(job_id)
        .map(|e| e.snapshot.state.clone())
}

fn spawn_iphone_import_job(
    db: Database,
    cfg: Config,
    user: User,
    udid: String,
    source_dir_opt: Option<String>,
) -> ImportJobSnapshot {
    let job_id = format!("iphone-{}", &Uuid::new_v4().to_string()[..8]);
    let cancel = Arc::new(AtomicBool::new(false));
    let snapshot = ImportJobSnapshot {
        job_id: job_id.clone(),
        udid: udid.clone(),
        user_id: user.id.clone(),
        username: user.username.clone(),
        state: "running".to_string(),
        total_files: 0,
        copied: 0,
        skipped: 0,
        errors: 0,
        processed: 0,
        current_file: None,
        error: None,
        started_at: Utc::now().to_rfc3339(),
        finished_at: None,
    };

    if let Ok(mut guard) = jobs_store().lock() {
        guard.insert(
            job_id.clone(),
            JobEntry {
                snapshot: snapshot.clone(),
                cancel: cancel.clone(),
            },
        );
    }

    let jid = job_id.clone();
    tokio::task::spawn_blocking(move || {
        let allow_local = std::env::var("IMMICH_RS_ALLOW_LOCAL_IMPORT")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        let res = if allow_local && source_dir_opt.is_some() {
            let dir = PathBuf::from(source_dir_opt.unwrap());
            import_from_dir(&db, &cfg, &user, &dir, &udid, &jid, &cancel)
        } else {
            let mount_dir = std::env::temp_dir().join(format!("immich-iphone-{}", jid));
            if let Err(e) = fs::create_dir_all(&mount_dir) {
                update_job(&jid, |s| {
                    s.state = "failed".to_string();
                    s.error = Some(format!("mkdir mount dir: {}", e));
                    s.finished_at = Some(Utc::now().to_rfc3339());
                });
                return;
            }
            let mount_str = mount_dir.to_string_lossy().to_string();
            let mut mount_err = String::new();
            let mut mounted = false;
            for attempt in 1..=3usize {
                unmount_path(&mount_dir);
                let _ = fs::create_dir_all(&mount_dir);
                match run_cmd_output_with_timeout(
                    "ifuse",
                    &["-u", &udid, "-s", &mount_str],
                    Duration::from_secs(20),
                ) {
                    Ok(out) if out.status.success() => {
                        mounted = true;
                        break;
                    }
                    Ok(out) => {
                        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        mount_err = format!(
                            "ifuse mount failed (exit {:?}{}). Ensure iPhone is unlocked & trusted.",
                            out.status.code(),
                            if stderr.is_empty() {
                                String::new()
                            } else {
                                format!(": {}", stderr)
                            }
                        );
                    }
                    Err(e) => {
                        mount_err = format!("ifuse error: {}", e);
                    }
                }
                warn!(
                    "ifuse mount attempt {}/3 failed for {}: {}",
                    attempt, udid, mount_err
                );
                if attempt < 3 {
                    std::thread::sleep(Duration::from_secs(3));
                }
            }

            if mounted {
                let _guard = MountGuard {
                    path: mount_dir.clone(),
                };
                let dcim = mount_dir.join("DCIM");
                let target = if dcim.exists() { dcim } else { mount_dir.clone() };
                if let Err(e) = fs::read_dir(&target) {
                    Err(format!("Mounted iPhone DCIM unreadable: {}", e))
                } else {
                    import_from_dir(&db, &cfg, &user, &target, &udid, &jid, &cancel)
                }
            } else {
                let _ = fs::remove_dir(&mount_dir);
                Err(mount_err)
            }
        };

        if let Err(e) = res {
            update_job(&jid, |s| {
                s.state = "failed".to_string();
                s.error = Some(e);
                s.finished_at = Some(Utc::now().to_rfc3339());
            });
        }
    });

    snapshot
}

#[derive(Default)]
struct DeviceWatchState {
    last_job_id: Option<String>,
    completed: bool,
    retry_count: u32,
    next_retry_at: Option<Instant>,
    logged_waiting_unlock: bool,
}

/// Self-healing background watcher:
/// - Cleans up orphaned `/tmp/immich-iphone-*` mounts on startup.
/// - Automatically starts syncing remembered iPhones (`auto_sync = 1`).
/// - If plugged in while locked/unpaired, keeps watching and starts automatically as soon as unlocked.
/// - If a sync job fails (e.g. USB/AFC glitch, `ifuse` mount error, or `afcclient` timeout) while the
///   iPhone is still connected, automatically retries with exponential backoff (30s -> 60s -> 120s -> 240s -> 300s)
///   and resumes from already-imported files without re-copying.
pub async fn run_usb_auto_sync_watcher(state: AppState) {
    let _ = tokio::task::spawn_blocking(cleanup_stale_mounts).await;
    let mut watched: HashMap<String, DeviceWatchState> = HashMap::new();
    let mut ticker = tokio::time::interval(Duration::from_secs(8));
    const MAX_AUTO_RETRIES: u32 = 5;

    loop {
        ticker.tick().await;
        if !tool_exists("idevice_id") {
            continue;
        }
        let now_connected: HashSet<String> = tokio::task::spawn_blocking(|| {
            run_cmd_stdout("idevice_id", &["-l"])
                .map(|s| {
                    s.lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect()
                })
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default();

        // Reset session state for unplugged devices so replugging always starts fresh.
        watched.retain(|udid, _| now_connected.contains(udid));

        for udid in &now_connected {
            if has_running_job_for_udid(udid) {
                continue;
            }

            let entry = watched.entry(udid.clone()).or_default();

            // Reconcile outcome of the previous job for this connected session.
            if let Some(prev_jid) = entry.last_job_id.take() {
                match get_job_state(&prev_jid).as_deref() {
                    Some("done") | Some("cancelled") => {
                        entry.completed = true;
                        entry.retry_count = 0;
                        entry.next_retry_at = None;
                        continue;
                    }
                    Some("failed") => {
                        if entry.retry_count < MAX_AUTO_RETRIES {
                            let backoff_secs = (30u64 << entry.retry_count).min(300);
                            entry.retry_count += 1;
                            entry.next_retry_at =
                                Some(Instant::now() + Duration::from_secs(backoff_secs));
                            warn!(
                                "iPhone {} auto-sync job {} failed; scheduling self-healing retry {}/{} in {}s",
                                udid, prev_jid, entry.retry_count, MAX_AUTO_RETRIES, backoff_secs
                            );
                            let _ = tokio::task::spawn_blocking(cleanup_stale_mounts).await;
                        } else {
                            warn!(
                                "iPhone {} reached max self-healing retries ({}); waiting for replug",
                                udid, MAX_AUTO_RETRIES
                            );
                            entry.completed = true;
                        }
                        continue;
                    }
                    _ => {}
                }
            }

            if entry.completed {
                continue;
            }
            if let Some(at) = entry.next_retry_at {
                if Instant::now() < at {
                    continue;
                }
            }

            let Ok(Some((_, user_id, username, _, auto_sync, _))) =
                state.db.get_iphone_trusted(udid)
            else {
                continue;
            };
            if !auto_sync {
                continue;
            }

            let paired = {
                let u = udid.clone();
                tokio::task::spawn_blocking(move || is_udid_paired(&u))
                    .await
                    .unwrap_or(false)
            };
            if !paired {
                if !entry.logged_waiting_unlock {
                    info!(
                        "Remembered iPhone {} connected but locked/unpaired — waiting for unlock to auto-sync for {}",
                        udid, username
                    );
                    entry.logged_waiting_unlock = true;
                }
                continue;
            }
            entry.logged_waiting_unlock = false;

            let user_opt = state
                .db
                .list_users()
                .ok()
                .and_then(|us| us.into_iter().find(|u| u.id == user_id));
            if let Some(user) = user_opt {
                if entry.retry_count > 0 {
                    info!(
                        "Self-healing retry {}/{} for iPhone {} (user {})",
                        entry.retry_count, MAX_AUTO_RETRIES, udid, username
                    );
                } else {
                    info!(
                        "Remembered iPhone {} plugged in — starting auto-sync for user {}",
                        udid, username
                    );
                }
                let snap = spawn_iphone_import_job(
                    state.db.clone(),
                    state.config.clone(),
                    user,
                    udid.clone(),
                    None,
                );
                entry.last_job_id = Some(snap.job_id);
                entry.next_retry_at = None;
            }
        }
    }
}

// ============================================================================
// HTTP Handlers
// ============================================================================

pub async fn iphone_status(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let tools = json!({
        "usbmuxd": tool_exists("usbmuxd"),
        "idevice_id": tool_exists("idevice_id"),
        "idevicepair": tool_exists("idevicepair"),
        "ideviceinfo": tool_exists("ideviceinfo"),
        "ifuse": tool_exists("ifuse"),
    });
    let devices = tokio::task::spawn_blocking(list_connected_devices)
        .await
        .unwrap_or_default();
    let remembered_rows = state
        .db
        .list_iphone_trusted(Some(&user.id))
        .unwrap_or_default();
    let all_remembered = state.db.list_iphone_trusted(None).unwrap_or_default();

    let devices_json: Vec<serde_json::Value> = devices
        .iter()
        .map(|d| {
            let entry = all_remembered.iter().find(|r| r.0 == d.udid);
            json!({
                "udid": d.udid,
                "name": d.name,
                "ios_version": d.ios_version,
                "product_type": d.product_type,
                "paired": d.paired,
                "remembered_by_me": entry.map(|r| r.1 == user.id).unwrap_or(false),
                "remembered_username": entry.map(|r| r.2.clone()),
                "auto_sync": entry.map(|r| r.4).unwrap_or(false),
                "last_sync_at": entry.and_then(|r| r.5.clone()),
            })
        })
        .collect();

    let remembered_json: Vec<serde_json::Value> = remembered_rows
        .iter()
        .map(|(udid, uid, uname, dname, auto_sync, last_sync)| {
            json!({
                "udid": udid,
                "user_id": uid,
                "username": uname,
                "device_name": dname,
                "auto_sync": auto_sync,
                "last_sync_at": last_sync,
            })
        })
        .collect();

    let jobs: Vec<ImportJobSnapshot> = jobs_store()
        .lock()
        .map(|g| g.values().map(|e| e.snapshot.clone()).collect())
        .unwrap_or_default();
    Json(json!({
        "tools": tools,
        "devices": devices_json,
        "remembered": remembered_json,
        "jobs": jobs,
    }))
}

#[derive(Deserialize)]
pub struct RememberRequest {
    pub udid: String,
    pub device_name: Option<String>,
    #[serde(default = "default_true")]
    pub auto_sync: bool,
}

fn default_true() -> bool {
    true
}

pub async fn iphone_remember(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RememberRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let udid = req.udid.trim();
    if udid.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "udid required".into()));
    }
    if let Ok(Some((_, owner_id, owner_name, _, _, _))) = state.db.get_iphone_trusted(udid) {
        if owner_id != user.id && user.role != "admin" {
            return Err((
                StatusCode::CONFLICT,
                format!("iPhone is already remembered by user '{}'", owner_name),
            ));
        }
    }
    state
        .db
        .upsert_iphone_trusted(
            udid,
            &user.id,
            &user.username,
            req.device_name.as_deref(),
            req.auto_sync,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({
        "udid": udid,
        "user_id": user.id,
        "username": user.username,
        "auto_sync": req.auto_sync,
    })))
}

pub async fn iphone_forget(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Path(udid): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if let Ok(Some((_, owner_id, _, _, _, _))) = state.db.get_iphone_trusted(&udid) {
        if owner_id != user.id && user.role != "admin" {
            return Err((StatusCode::FORBIDDEN, "Not owner".into()));
        }
    }
    let deleted = state
        .db
        .delete_iphone_trusted(&udid)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "deleted": deleted })))
}

#[derive(Deserialize)]
pub struct PairRequest {
    pub udid: Option<String>,
}

pub async fn iphone_pair(
    AuthUser(_user): AuthUser,
    Json(req): Json<PairRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let out = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new("idevicepair");
        if let Some(ref udid) = req.udid {
            if !udid.trim().is_empty() {
                cmd.args(["-u", udid.trim()]);
            }
        }
        cmd.arg("pair").output()
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("idevicepair error: {}", e)))?;

    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Ok(Json(json!({
        "success": out.status.success(),
        "message": if !stdout.is_empty() { stdout } else { stderr },
    })))
}

#[derive(Deserialize)]
pub struct StartImportRequest {
    pub udid: String,
    /// Optional local DCIM directory override (only honored if IMMICH_RS_ALLOW_LOCAL_IMPORT=1).
    pub source_dir: Option<String>,
}

pub async fn iphone_start_import(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<StartImportRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // Enforce Zilog-FS Ranger write permission on user's ftp/uploads path
    let (_, ftp_prefix) = state.config.s3_ftp_prefix();
    let ftp_vpath = format!(
        "{}/{}/{}",
        state.config.s3_bucket,
        ftp_prefix.trim_matches('/'),
        user.username
    );
    if !policy::check_user_vpath(&state.config, &user, &ftp_vpath, Perm::Write) {
        return Err((
            StatusCode::FORBIDDEN,
            format!("Policy denied write access on {}", ftp_vpath),
        ));
    }

    let udid = req.udid.trim().to_string();
    if udid.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "udid required".into()));
    }

    // Prevent concurrent import jobs on the same UDID from racing on USB/AFC & staging files.
    if let Some(existing) = get_running_job_for_udid(&udid) {
        return Ok((StatusCode::ACCEPTED, Json(existing)));
    }

    let snapshot = spawn_iphone_import_job(
        state.db.clone(),
        state.config.clone(),
        user,
        udid,
        req.source_dir.clone(),
    );

    Ok((StatusCode::ACCEPTED, Json(snapshot)))
}

pub async fn iphone_job_status(
    AuthUser(user): AuthUser,
    Path(job_id): Path<String>,
) -> Result<impl IntoResponse, StatusCode> {
    let guard = jobs_store().lock().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let entry = guard.get(&job_id).ok_or(StatusCode::NOT_FOUND)?;
    if entry.snapshot.user_id != user.id && user.role != "admin" {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Json(entry.snapshot.clone()))
}

pub async fn iphone_job_cancel(
    AuthUser(user): AuthUser,
    Path(job_id): Path<String>,
) -> Result<impl IntoResponse, StatusCode> {
    let guard = jobs_store().lock().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let entry = guard.get(&job_id).ok_or(StatusCode::NOT_FOUND)?;
    if entry.snapshot.user_id != user.id && user.role != "admin" {
        return Err(StatusCode::FORBIDDEN);
    }
    entry.cancel.store(true, Ordering::Relaxed);
    Ok(Json(json!({ "job_id": job_id, "cancelling": true })))
}

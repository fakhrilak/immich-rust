const state = {
  user: null,
  token: localStorage.getItem("immich_rs_token") || "",
  needsSetup: false,
  storageConfigured: true,
  libraryDir: "",
  view: "timeline",
  activeAlbum: null,
  assets: [],
  albums: [],
  lightboxIdx: -1,
  searchTimer: null,
  statsInterval: null,
  touchStartX: 0,
};

const $ = (id) => document.getElementById(id);

function showToast(msg) {
  const t = $("toast");
  t.textContent = msg;
  t.classList.remove("hidden");
  clearTimeout(t._timer);
  t._timer = setTimeout(() => t.classList.add("hidden"), 3000);
}

function formatBytes(bytes) {
  if (!bytes) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  let v = bytes;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(i === 0 ? 0 : 1)} ${units[i]}`;
}

function formatDuration(ms) {
  if (!ms || ms <= 0) return "";
  const total = Math.round(ms / 1000);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const ss = String(s).padStart(2, "0");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

function formatDateHeading(iso) {
  const d = new Date(iso);
  if (isNaN(d.getTime())) return "Unknown Date";
  const today = new Date();
  const yest = new Date();
  yest.setDate(today.getDate() - 1);
  if (d.toDateString() === today.toDateString()) return "Today";
  if (d.toDateString() === yest.toDateString()) return "Yesterday";
  return d.toLocaleDateString(undefined, {
    weekday: "short",
    day: "numeric",
    month: "short",
    year: "numeric",
  });
}

async function api(url, opts = {}) {
  const authHeader = state.token ? { Authorization: `Bearer ${state.token}` } : {};
  const res = await fetch(url, {
    credentials: "same-origin",
    ...opts,
    headers: {
      ...authHeader,
      ...(opts.body && !(opts.body instanceof FormData)
        ? { "Content-Type": "application/json" }
        : {}),
      ...(opts.headers || {}),
    },
  });
  if (!res.ok) {
    const txt = await res.text();
    throw new Error(txt || `HTTP ${res.status}`);
  }
  return res.json();
}

async function init() {
  const health = await api("/api/health");
  state.needsSetup = health.needs_setup;
  state.storageConfigured = health.storage_configured !== false;
  state.libraryDir = health.library_dir || "";
  $("library-dir-label").textContent = state.libraryDir;

  if (state.needsSetup) {
    showAuth(true);
    return;
  }

  try {
    const me = await api("/api/auth/me");
    state.user = me.user;
    enterApp();
  } catch {
    showAuth(false);
  }
}

function showAuth(isSetup) {
  $("app-shell").classList.add("hidden");
  $("auth-view").classList.remove("hidden");
  $("auth-title").textContent = isSetup ? "Create Admin Account" : "Sign In";
  $("auth-subtitle").textContent = isSetup
    ? "First-time setup for your Raspberry Pi photo cloud"
    : "Self-hosted photo & video cloud";
  $("auth-submit").textContent = isSetup ? "Create Admin & Start" : "Sign In";
  $("auth-error").classList.add("hidden");
}

function enterApp() {
  $("auth-view").classList.add("hidden");
  $("app-shell").classList.remove("hidden");
  $("user-badge").textContent = `${state.user.username} (${state.user.role})`;
  $("mobile-user-btn").textContent = (state.user.username || "U")[0].toUpperCase();
  if (state.user.role === "admin") {
    $("admin-users-panel").classList.remove("hidden");
  }
  loadStats();
  if (!state.statsInterval) {
    state.statsInterval = setInterval(() => {
      if (state.user) loadStats();
    }, 10000);
  }
  loadAlbums();
  const pathView = window.location.pathname.replace(/^\/+/, "").split("/")[0];
  const validViews = ["timeline", "videos", "sync", "favorites", "albums", "blog", "library"];
  if (!state.storageConfigured) {
    switchView("library", true);
  } else if (validViews.includes(pathView) && pathView !== "timeline") {
    switchView(pathView, false);
  } else {
    loadAssets();
  }
}

$("auth-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const username = $("auth-username").value.trim();
  const password = $("auth-password").value;
  $("auth-error").classList.add("hidden");

  try {
    const endpoint = state.needsSetup ? "/api/auth/setup" : "/api/auth/login";
    const data = await api(endpoint, {
      method: "POST",
      body: JSON.stringify({ username, password }),
    });
    state.user = data.user;
    state.token = data.token || data.accessToken || "";
    if (state.token) localStorage.setItem("immich_rs_token", state.token);
    state.needsSetup = false;
    enterApp();
  } catch (err) {
    $("auth-error").textContent = err.message;
    $("auth-error").classList.remove("hidden");
  }
});

async function doLogout() {
  try {
    await api("/api/auth/logout", { method: "POST" });
  } catch {}
  state.user = null;
  state.token = "";
  localStorage.removeItem("immich_rs_token");
  showAuth(false);
}
$("logout-btn").addEventListener("click", doLogout);
$("mobile-logout-btn").addEventListener("click", doLogout);
$("mobile-user-btn").addEventListener("click", () => switchView("library"));

// Navigation
document.querySelectorAll(".nav-item").forEach((btn) => {
  btn.addEventListener("click", () => {
    state.activeAlbum = null;
    switchView(btn.dataset.view, true);
  });
});

window.addEventListener("popstate", () => {
  const pathView = window.location.pathname.replace(/^\/+/, "").split("/")[0];
  const validViews = ["timeline", "videos", "sync", "favorites", "albums", "blog", "library"];
  state.activeAlbum = null;
  switchView(validViews.includes(pathView) ? pathView : "timeline", false);
});

function switchView(view, pushUrl = true) {
  state.view = view;
  const inAlbumDetail = view === "timeline" && !!state.activeAlbum;
  if (view !== "timeline") state.activeAlbum = null;

  if (pushUrl) {
    const targetPath = inAlbumDetail
      ? "/albums"
      : view === "timeline"
      ? "/"
      : `/${view}`;
    if (window.location.pathname !== targetPath) {
      window.history.pushState({ view }, "", targetPath);
    }
  }

  const activeNavView = inAlbumDetail ? "albums" : view;
  document.querySelectorAll(".nav-item").forEach((b) => {
    b.classList.toggle("active", b.dataset.view === activeNavView);
  });

  $("view-timeline").classList.toggle(
    "hidden",
    !["timeline", "favorites", "videos"].includes(view)
  );
  $("view-sync").classList.toggle("hidden", view !== "sync");
  $("view-albums").classList.toggle("hidden", view !== "albums");
  $("view-blog").classList.toggle("hidden", view !== "blog");
  $("view-library").classList.toggle("hidden", view !== "library");

  if (["timeline", "favorites", "videos"].includes(view)) {
    loadAssets();
  } else if (view === "sync") {
    loadStats();
    $("sync-user-label").textContent = state.user?.username || "-";
    loadIphoneStatus();
  } else if (view === "albums") {
    loadAlbums();
  } else if (view === "blog") {
    loadBlogPosts();
  } else if (view === "library") {
    loadStats();
    if (state.user?.role === "admin") loadUsers();
    loadSystemRbacAndStorage();
  }
}

async function loadStats() {
  try {
    const s = await api("/api/stats");
    const countsText = `${s.total_images} photos · ${s.total_videos} videos`;
    $("stats-box").textContent = `${countsText} (${formatBytes(s.total_bytes)})`;
    $("m-storage").textContent = formatBytes(s.total_bytes);
    $("m-counts").textContent = countsText;
    const syncCloud = $("sync-cloud-total");
    if (syncCloud) syncCloud.textContent = String((s.total_images || 0) + (s.total_videos || 0));

    if (s.sys_mem_total_bytes > 0) {
      const pct = Math.min(100, Math.round((s.sys_mem_used_bytes / s.sys_mem_total_bytes) * 100));
      const color = pct >= 85 ? "#ef4444" : pct >= 65 ? "#f59e0b" : "#22c55e";
      const ramText = `${formatBytes(s.sys_mem_used_bytes)} / ${formatBytes(s.sys_mem_total_bytes)}`;

      $("mem-pct").textContent = `${pct}%`;
      $("mem-sys").textContent = ramText;
      $("mem-bar").style.width = `${pct}%`;
      $("mem-bar").style.background = color;

      $("m-ram").textContent = `${pct}%`;
      $("m-ram-sub").textContent = ramText;
      $("m-ram-bar").style.width = `${pct}%`;
      $("m-ram-bar").style.background = color;
    }
    if (s.cpu_usage_pct !== null && s.cpu_usage_pct !== undefined) {
      const cpuStr = `${Math.round(s.cpu_usage_pct)}%`;
      $("cpu-badge").textContent = cpuStr;
      $("m-cpu").textContent = cpuStr;
    }
    if (s.cpu_temp_c !== null && s.cpu_temp_c !== undefined) {
      const t = Number(s.cpu_temp_c).toFixed(1);
      $("temp-badge").textContent = `${t}°C`;
      $("m-temp").textContent = `${t}°C`;
      $("m-temp-sub").textContent = s.cpu_temp_c >= 75 ? "Running hot" : "Healthy";
    }
  } catch {}
}

function getSearchQuery() {
  return ($("search-input").value || $("mobile-search-input").value || "").trim();
}

async function loadAssets() {
  const params = new URLSearchParams();
  if (state.view === "favorites") params.set("favorite", "true");
  if (state.view === "videos") params.set("media_type", "video");
  if (state.activeAlbum) params.set("album_id", state.activeAlbum.id);
  const q = getSearchQuery();
  if (q) params.set("search", q);

  $("album-banner").classList.toggle("hidden", !state.activeAlbum);
  if (state.activeAlbum) {
    $("album-banner-title").textContent = state.activeAlbum.name;
  }

  try {
    const data = await api(`/api/web/assets?${params.toString()}`);
    state.assets = data.assets || [];
    renderTimeline();
  } catch (err) {
    showToast("Failed to load media: " + err.message);
  }
}

function renderTimeline() {
  const container = $("timeline-container");
  container.innerHTML = "";
  $("empty-state").classList.toggle("hidden", state.assets.length > 0);
  if (state.assets.length === 0) return;

  const isMobile = window.innerWidth <= 768;
  const groups = new Map();
  state.assets.forEach((asset, idx) => {
    const dayKey = (asset.taken_at || "").slice(0, 10) || "unknown";
    if (!groups.has(dayKey)) {
      groups.set(dayKey, { label: formatDateHeading(asset.taken_at), items: [] });
    }
    groups.get(dayKey).items.push({ asset, idx });
  });

  for (const [, group] of groups) {
    const sec = document.createElement("div");
    sec.className = "date-group";
    const h = document.createElement("div");
    h.className = "date-header";
    h.innerHTML = `<span>${group.label}</span><span class="date-count">${group.items.length}</span>`;
    sec.appendChild(h);

    const grid = document.createElement("div");
    grid.className = "photo-grid";

    for (const { asset, idx } of group.items) {
      const card = document.createElement("div");
      card.className = "thumb-card";
      if (!isMobile) {
        const ratio =
          asset.width && asset.height && asset.height > 0
            ? Math.max(0.55, Math.min(2.1, asset.width / asset.height))
            : 1.0;
        card.style.flexGrow = ratio.toFixed(3);
        card.style.flexBasis = `${Math.round(210 * ratio)}px`;
      }
      card.addEventListener("click", () => openLightbox(idx));

      const img = document.createElement("img");
      img.loading = "lazy";
      img.decoding = "async";
      img.src = `/api/assets/${asset.id}/thumb`;
      img.alt = asset.filename;
      img.onload = () => {
        card.classList.add("loaded");
        if (!isMobile && !asset.width && img.naturalWidth && img.naturalHeight) {
          const r = Math.max(0.55, Math.min(2.1, img.naturalWidth / img.naturalHeight));
          card.style.flexGrow = r.toFixed(3);
          card.style.flexBasis = `${Math.round(210 * r)}px`;
        }
      };
      img.onerror = () => {
        card.classList.add("loaded");
        img.remove();
        const ph = document.createElement("div");
        ph.className = "video-placeholder";
        ph.innerHTML = `<div style="font-size:1.3rem;">${asset.media_type === "video" ? "▷" : "🖼"}</div>`;
        card.prepend(ph);
      };
      card.appendChild(img);

      const overlay = document.createElement("div");
      overlay.className = "thumb-overlay";
      card.appendChild(overlay);

      if (asset.media_type === "video") {
        const b = document.createElement("span");
        b.className = "badge-video";
        b.innerHTML = `<span>${formatDuration(asset.duration_ms)}</span><svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="9"/><polygon points="10 8.5 16 12 10 15.5 10 8.5" fill="currentColor" stroke="none"/></svg>`;
        card.appendChild(b);
      }

      const favBtn = document.createElement("button");
      favBtn.className = `badge-fav-btn${asset.is_favorite ? " active" : ""}`;
      favBtn.title = "Toggle favorite";
      favBtn.textContent = asset.is_favorite ? "♥" : "♡";
      favBtn.addEventListener("click", async (e) => {
        e.stopPropagation();
        try {
          const res = await api(`/api/assets/${asset.id}/favorite`, { method: "POST" });
          asset.is_favorite = res.is_favorite;
          favBtn.classList.toggle("active", asset.is_favorite);
          favBtn.textContent = asset.is_favorite ? "♥" : "♡";
        } catch {}
      });
      card.appendChild(favBtn);

      const syncBadge = document.createElement("span");
      syncBadge.className = "badge-synced";
      syncBadge.title = "Backed up in cloud";
      syncBadge.innerHTML = `<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 10h-1.26A8 8 0 1 0 9 20h9a5 5 0 0 0 0-10z"/><polyline points="9.5 14.5 11.5 16.5 15.5 12.5"/></svg>`;
      card.appendChild(syncBadge);

      grid.appendChild(card);
    }

    sec.appendChild(grid);
    container.appendChild(sec);
  }
}

// Search (Desktop + Mobile Toggle)
function handleSearchInput(srcEl) {
  if (srcEl === $("search-input")) $("mobile-search-input").value = srcEl.value;
  else $("search-input").value = srcEl.value;
  clearTimeout(state.searchTimer);
  state.searchTimer = setTimeout(() => {
    if (!["timeline", "favorites", "videos"].includes(state.view)) {
      switchView("timeline");
    } else {
      loadAssets();
    }
  }, 250);
}
$("search-input").addEventListener("input", (e) => handleSearchInput(e.target));
$("mobile-search-input").addEventListener("input", (e) => handleSearchInput(e.target));
$("mobile-search-toggle").addEventListener("click", () => {
  const bar = $("mobile-search-bar");
  bar.classList.toggle("hidden");
  if (!bar.classList.contains("hidden")) $("mobile-search-input").focus();
});

// Upload (with Screen Wake Lock on mobile!)
$("file-input").addEventListener("change", (e) => {
  if (e.target.files?.length) uploadFiles(Array.from(e.target.files));
  e.target.value = "";
});

document.body.addEventListener("dragover", (e) => e.preventDefault());
document.body.addEventListener("drop", (e) => {
  e.preventDefault();
  if (!state.user) return;
  if (e.dataTransfer?.files?.length) uploadFiles(Array.from(e.dataTransfer.files));
});

async function uploadFiles(files) {
  let wakeLock = null;
  try {
    if ("wakeLock" in navigator) wakeLock = await navigator.wakeLock.request("screen");
  } catch {}

  $("upload-bar").classList.remove("hidden");
  let uploaded = 0;
  let duplicates = 0;
  let errors = 0;

  for (let i = 0; i < files.length; i++) {
    const f = files[i];
    const pctStart = Math.round(((i + 0.2) / files.length) * 100);
    $("upload-status").textContent = `Uploading ${i + 1}/${files.length}: ${f.name}`;
    $("upload-pct").textContent = `${pctStart}%`;
    $("upload-progress").style.width = `${pctStart}%`;

    const fd = new FormData();
    fd.append("file", f, f.name);
    try {
      const res = await api("/api/assets/upload", { method: "POST", body: fd });
      uploaded += res.uploaded || 0;
      duplicates += res.duplicates || 0;
      errors += (res.errors || []).length;
    } catch {
      errors++;
    }
    const pctEnd = Math.round(((i + 1) / files.length) * 100);
    $("upload-pct").textContent = `${pctEnd}%`;
    $("upload-progress").style.width = `${pctEnd}%`;
  }

  try {
    if (wakeLock) await wakeLock.release();
  } catch {}

  setTimeout(() => $("upload-bar").classList.add("hidden"), 800);
  showToast(`Done: ${uploaded} uploaded · ${duplicates} skipped · ${errors} errors`);
  loadStats();
  loadAssets();
}

// Scan local folder
async function runScan() {
  showToast("Scanning local library...");
  $("scan-result").textContent = "Scanning...";
  try {
    const r = await api("/api/scan", { method: "POST" });
    const msg = `Scanned ${r.scanned_files} files: ${r.imported} imported, ${r.skipped_existing} existing, ${r.errors} errors`;
    $("scan-result").textContent = msg;
    showToast(msg);
    loadStats();
    loadAssets();
  } catch (err) {
    $("scan-result").textContent = err.message;
    showToast("Scan error: " + err.message);
  }
}
$("scan-btn").addEventListener("click", runScan);
$("scan-btn-2").addEventListener("click", runScan);

// Albums
async function loadAlbums() {
  try {
    const data = await api("/api/web/albums");
    state.albums = data.albums || [];
    renderAlbums();
    renderAlbumPicker();
  } catch {}
}

function renderAlbums() {
  const grid = $("albums-grid");
  grid.innerHTML = "";
  if (state.albums.length === 0) {
    grid.innerHTML = `<p class="muted">No albums yet. Create one above!</p>`;
    return;
  }
  for (const al of state.albums) {
    const card = document.createElement("div");
    card.className = "album-card";
    const cover = al.cover_asset_id
      ? `<img src="/api/assets/${al.cover_asset_id}/thumb" loading="lazy" />`
      : `<span>Empty</span>`;
    card.innerHTML = `
      <div class="album-cover">${cover}</div>
      <div class="album-info">
        <div style="min-width:0;">
          <strong style="display:block;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${al.name}</strong>
          <div class="muted">${al.asset_count} items</div>
        </div>
        <button class="btn-danger small" data-del="${al.id}">Del</button>
      </div>
    `;
    card.addEventListener("click", (e) => {
      if (e.target.dataset.del) return;
      state.activeAlbum = al;
      switchView("timeline", true);
    });
    card.querySelector("[data-del]").addEventListener("click", async (e) => {
      e.stopPropagation();
      if (!confirm(`Delete album "${al.name}"? (Photos will NOT be deleted)`)) return;
      await api(`/api/web/albums/${al.id}`, { method: "DELETE" });
      loadAlbums();
    });
    grid.appendChild(card);
  }
}

function renderAlbumPicker() {
  const sel = $("lb-album-select");
  sel.innerHTML = `<option value="">+ Album</option>`;
  for (const al of state.albums) {
    const opt = document.createElement("option");
    opt.value = al.id;
    opt.textContent = al.name;
    sel.appendChild(opt);
  }
}

async function createAlbumFromUi() {
  const input = $("new-album-name");
  const name = input.value.trim();
  if (!name) {
    showToast("Masukkan nama album dulu");
    input.focus();
    return;
  }
  try {
    await api("/api/web/albums", { method: "POST", body: JSON.stringify({ name }) });
    input.value = "";
    showToast(`Album "${name}" berhasil dibuat`);
    await loadAlbums();
  } catch (err) {
    showToast("Gagal membuat album: " + err.message);
  }
}

$("create-album-btn").addEventListener("click", createAlbumFromUi);
$("new-album-name").addEventListener("keydown", (e) => {
  if (e.key === "Enter") {
    e.preventDefault();
    createAlbumFromUi();
  }
});

$("album-back-btn").addEventListener("click", () => {
  state.activeAlbum = null;
  switchView("albums");
});

// Admin Users
async function loadUsers() {
  try {
    const data = await api("/api/web/users");
    const ul = $("users-list");
    ul.innerHTML = "";
    for (const u of data.users || []) {
      const li = document.createElement("li");
      li.innerHTML = `<span><strong>${u.username}</strong></span><span class="muted">${u.role}</span>`;
      ul.appendChild(li);
    }
  } catch {}
}

$("add-user-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const username = $("new-user-name").value.trim();
  const password = $("new-user-pass").value;
  const role = $("new-user-role").value;
  try {
    await api("/api/auth/register", {
      method: "POST",
      body: JSON.stringify({ username, password, role }),
    });
    $("new-user-name").value = "";
    $("new-user-pass").value = "";
    $("add-user-msg").textContent = `User "${username}" created!`;
    loadUsers();
  } catch (err) {
    $("add-user-msg").textContent = err.message;
  }
});

// Native-Style Lightbox with Touch Swipe
function openLightbox(idx) {
  state.lightboxIdx = idx;
  const a = state.assets[idx];
  if (!a) return;

  $("lightbox").classList.remove("hidden");
  $("lb-title").textContent = a.filename;
  $("lb-date").textContent = new Date(a.taken_at).toLocaleString(undefined, {
    day: "numeric",
    month: "short",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
  $("lb-fav-icon").textContent = a.is_favorite ? "♥" : "♡";
  $("lb-fav-icon").style.color = a.is_favorite ? "#ff5c77" : "";
  $("lb-download").href = `/api/assets/${a.id}/original`;
  $("lb-download").download = a.filename;
  const dlLabel = $("lb-download-label");
  if (dlLabel) dlLabel.textContent = a.media_type === "video" ? "Ori" : "Save";
  const dlProxy = $("lb-download-proxy");
  if (dlProxy) {
    if (a.media_type === "video") {
      const baseName = a.filename.replace(/\.[^.]+$/, "") + "-proxy.mp4";
      dlProxy.href = `/api/assets/${a.id}/video/playback`;
      dlProxy.download = baseName;
      dlProxy.classList.remove("hidden");
    } else {
      dlProxy.classList.add("hidden");
    }
  }
  $("lb-album-select").value = "";

  const media = $("lb-media");
  media.innerHTML = "";
  if (a.media_type === "video") {
    const v = document.createElement("video");
    v.src = `/api/assets/${a.id}/video/playback`;
    v.poster = `/api/assets/${a.id}/thumb`;
    v.controls = true;
    v.playsInline = true;
    v.preload = "auto";
    v.onerror = () => {
      const note = document.createElement("div");
      note.className = "muted";
      note.innerHTML = `Codec not supported in browser. <a href="/api/assets/${a.id}/original" download style="color:#a5b8ff;">Download video</a>`;
      media.appendChild(note);
    };
    media.appendChild(v);
    v.play().catch(() => {});
  } else {
    const img = document.createElement("img");
    img.src = `/api/assets/${a.id}/original`;
    img.alt = a.filename;
    img.onerror = () => {
      if (img.dataset.fallbackDone) return;
      img.dataset.fallbackDone = "1";
      // Chrome/Firefox/Edge cannot render raw .HEIC inline; fall back to the JPEG thumbnail.
      img.src = `/api/assets/${a.id}/thumb`;
    };
    media.appendChild(img);
  }

  const parts = [
    a.width && a.height ? `${a.width} × ${a.height}` : null,
    a.media_type === "video" && a.duration_ms ? formatDuration(a.duration_ms) : null,
    formatBytes(a.file_size),
    [a.camera_make, a.camera_model].filter(Boolean).join(" ") || null,
    a.source === "scan" ? "Local Library" : "Uploaded",
  ].filter(Boolean);
  $("lb-meta").textContent = parts.join("  ·  ");
  prefetchAdjacentVideos(idx);
}

const prefetchedVideoIds = new Set();
function prefetchAdjacentVideos(idx) {
  const token = localStorage.getItem("immich_rs_token") || "";
  const headers = { Range: "bytes=0-1048575" };
  if (token) headers["Authorization"] = `Bearer ${token}`;

  [idx + 1, idx - 1].forEach((n) => {
    const item = state.assets[n];
    if (!item || item.media_type !== "video") return;
    if (prefetchedVideoIds.has(item.id)) return;
    if (prefetchedVideoIds.size > 64) prefetchedVideoIds.clear();
    prefetchedVideoIds.add(item.id);
    // Warm the first 1 MiB into browser cache (matches Cache-Control from server).
    fetch(`/api/assets/${item.id}/video/playback`, {
      method: "GET",
      headers,
      credentials: "same-origin",
      priority: "low",
    })
      .then((res) => res.arrayBuffer())
      .catch(() => prefetchedVideoIds.delete(item.id));
  });
}

function closeLightbox() {
  $("lightbox").classList.add("hidden");
  $("lb-media").innerHTML = "";
  $("lb-meta").classList.add("hidden");
  state.lightboxIdx = -1;
}

$("lb-close").addEventListener("click", closeLightbox);
$("lb-info-btn").addEventListener("click", () => $("lb-meta").classList.toggle("hidden"));
$("lb-prev").addEventListener("click", () => {
  if (state.lightboxIdx > 0) openLightbox(state.lightboxIdx - 1);
});
$("lb-next").addEventListener("click", () => {
  if (state.lightboxIdx < state.assets.length - 1) openLightbox(state.lightboxIdx + 1);
});

// Touch swipe in lightbox for mobile
$("lb-body").addEventListener(
  "touchstart",
  (e) => {
    state.touchStartX = e.changedTouches[0].screenX;
  },
  { passive: true }
);
$("lb-body").addEventListener(
  "touchend",
  (e) => {
    const dx = e.changedTouches[0].screenX - state.touchStartX;
    if (Math.abs(dx) > 55) {
      if (dx < 0 && state.lightboxIdx < state.assets.length - 1) {
        openLightbox(state.lightboxIdx + 1);
      } else if (dx > 0 && state.lightboxIdx > 0) {
        openLightbox(state.lightboxIdx - 1);
      }
    }
  },
  { passive: true }
);

$("lb-fav").addEventListener("click", async () => {
  const a = state.assets[state.lightboxIdx];
  if (!a) return;
  const res = await api(`/api/assets/${a.id}/favorite`, { method: "POST" });
  a.is_favorite = res.is_favorite;
  $("lb-fav-icon").textContent = a.is_favorite ? "♥" : "♡";
  $("lb-fav-icon").style.color = a.is_favorite ? "#ff5c77" : "";
  renderTimeline();
});

$("lb-album-select").addEventListener("change", async (e) => {
  const albumId = e.target.value;
  const a = state.assets[state.lightboxIdx];
  if (!albumId || !a) return;
  await api(`/api/web/albums/${albumId}/assets`, {
    method: "POST",
    body: JSON.stringify({ asset_ids: [a.id] }),
  });
  showToast("Added to album");
  e.target.value = "";
  loadAlbums();
});

$("lb-delete").addEventListener("click", async () => {
  const a = state.assets[state.lightboxIdx];
  if (!a) return;
  if (!confirm(`Delete "${a.filename}"?`)) return;
  await api(`/api/web/assets/${a.id}`, { method: "DELETE" });
  closeLightbox();
  loadStats();
  loadAssets();
  showToast("Deleted");
});

document.addEventListener("keydown", (e) => {
  if ($("lightbox").classList.contains("hidden")) return;
  if (e.key === "Escape") closeLightbox();
  if (e.key === "ArrowLeft" && state.lightboxIdx > 0) openLightbox(state.lightboxIdx - 1);
  if (e.key === "ArrowRight" && state.lightboxIdx < state.assets.length - 1)
    openLightbox(state.lightboxIdx + 1);
});

// ========================
// Sync & Remainder Checker (Streaming SHA-1 + /api/assets/bulk-upload-check)
// ========================
const syncState = {
  items: [], // { id, file, sha1, status: 'unsynced'|'synced'|'uploading'|'error', selected, progress, thumbUrl, error }
  filter: "unsynced",
  running: false,
};

// Pure-JS streaming SHA-1 (4 MB chunks) so 500MB+ videos on iPhone Safari use <5 MB RAM
async function computeFileSha1Base64(file) {
  let h0 = 0x67452301 | 0;
  let h1 = 0xefcdab89 | 0;
  let h2 = 0x98badcfe | 0;
  let h3 = 0x10325476 | 0;
  let h4 = 0xc3d2e1f0 | 0;
  const w = new Int32Array(80);
  const block = new Uint8Array(64);
  let blockLen = 0;
  let totalBytes = 0;

  function processBlock(buf, off) {
    for (let i = 0; i < 16; i++) {
      w[i] =
        (buf[off + i * 4] << 24) |
        (buf[off + i * 4 + 1] << 16) |
        (buf[off + i * 4 + 2] << 8) |
        buf[off + i * 4 + 3];
    }
    for (let i = 16; i < 80; i++) {
      const n = w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16];
      w[i] = (n << 1) | (n >>> 31);
    }
    let a = h0, b = h1, c = h2, d = h3, e = h4;
    for (let i = 0; i < 80; i++) {
      let f, k;
      if (i < 20) { f = (b & c) | (~b & d); k = 0x5a827999; }
      else if (i < 40) { f = b ^ c ^ d; k = 0x6ed9eba1; }
      else if (i < 60) { f = (b & c) | (b & d) | (c & d); k = 0x8f1bbcdc; }
      else { f = b ^ c ^ d; k = 0xca62c1d6; }
      const temp = (((a << 5) | (a >>> 27)) + f + e + k + w[i]) | 0;
      e = d; d = c; c = (b << 30) | (b >>> 2); b = a; a = temp;
    }
    h0 = (h0 + a) | 0;
    h1 = (h1 + b) | 0;
    h2 = (h2 + c) | 0;
    h3 = (h3 + d) | 0;
    h4 = (h4 + e) | 0;
  }

  function update(bytes) {
    totalBytes += bytes.length;
    let offset = 0;
    if (blockLen > 0) {
      const take = Math.min(64 - blockLen, bytes.length);
      block.set(bytes.subarray(0, take), blockLen);
      blockLen += take;
      offset += take;
      if (blockLen === 64) {
        processBlock(block, 0);
        blockLen = 0;
      }
    }
    while (offset + 64 <= bytes.length) {
      processBlock(bytes, offset);
      offset += 64;
    }
    if (offset < bytes.length) {
      block.set(bytes.subarray(offset), 0);
      blockLen = bytes.length - offset;
    }
  }

  // Fast path for smaller files on HTTPS via native WebCrypto
  if (file.size <= 32 * 1024 * 1024 && window.crypto?.subtle) {
    const ab = await file.arrayBuffer();
    const digest = new Uint8Array(await crypto.subtle.digest("SHA-1", ab));
    let bin = "";
    for (let i = 0; i < digest.length; i++) bin += String.fromCharCode(digest[i]);
    return btoa(bin);
  }

  const CHUNK = 4 * 1024 * 1024;
  for (let pos = 0; pos < file.size; pos += CHUNK) {
    const slice = file.slice(pos, Math.min(pos + CHUNK, file.size));
    const ab = await slice.arrayBuffer();
    update(new Uint8Array(ab));
  }

  // Finalize SHA-1 padding
  const totalBitsHi = Math.floor(totalBytes / 0x20000000);
  const totalBitsLo = (totalBytes << 3) >>> 0;
  block[blockLen++] = 0x80;
  if (blockLen > 56) {
    block.fill(0, blockLen, 64);
    processBlock(block, 0);
    blockLen = 0;
  }
  block.fill(0, blockLen, 56);
  const dv = new DataView(block.buffer);
  dv.setUint32(56, totalBitsHi, false);
  dv.setUint32(60, totalBitsLo, false);
  processBlock(block, 0);

  const out = new Uint8Array(20);
  const outDv = new DataView(out.buffer);
  outDv.setInt32(0, h0, false);
  outDv.setInt32(4, h1, false);
  outDv.setInt32(8, h2, false);
  outDv.setInt32(12, h3, false);
  outDv.setInt32(16, h4, false);
  let bin = "";
  for (let i = 0; i < 20; i++) bin += String.fromCharCode(out[i]);
  return btoa(bin);
}

function renderSyncView() {
  const unsynced = syncState.items.filter((i) => i.status === "unsynced" || i.status === "uploading" || i.status === "error");
  const synced = syncState.items.filter((i) => i.status === "synced");
  const selected = unsynced.filter((i) => i.selected);
  const remBytes = unsynced.reduce((acc, i) => acc + i.file.size, 0);

  $("sync-rem-count").textContent = String(unsynced.length);
  $("sync-rem-size").textContent = formatBytes(remBytes);
  $("sync-done-count").textContent = String(synced.length);

  $("f-unsynced").textContent = String(unsynced.length);
  $("f-synced").textContent = String(synced.length);
  $("f-all").textContent = String(syncState.items.length);

  $("sync-toolbar").classList.toggle("hidden", syncState.items.length === 0);
  $("sync-empty").classList.toggle("hidden", syncState.items.length > 0);
  const startBtn = $("sync-start-btn");
  startBtn.textContent = syncState.running
    ? "Menyinkronkan..."
    : `Sync Terpilih (${selected.length})`;
  startBtn.disabled = syncState.running || selected.length === 0;

  const list = $("sync-list");
  list.innerHTML = "";
  const visible = syncState.items.filter((item) => {
    if (syncState.filter === "unsynced") return item.status !== "synced";
    if (syncState.filter === "synced") return item.status === "synced";
    return true;
  });

  for (const item of visible) {
    const row = document.createElement("div");
    row.className = `sync-item ${item.status === "synced" ? "is-synced" : ""}`;
    row.dataset.syncId = item.id;

    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.className = "sync-check";
    cb.checked = item.selected;
    cb.disabled = item.status === "synced" || syncState.running;
    cb.addEventListener("change", () => {
      item.selected = cb.checked;
      renderSyncView();
    });
    row.appendChild(cb);

    const thumb = document.createElement("div");
    thumb.className = "sync-thumb";
    if (item.thumbUrl) {
      const img = document.createElement("img");
      img.src = item.thumbUrl;
      thumb.appendChild(img);
    } else {
      thumb.textContent = item.file.type.startsWith("video/") ? "VID" : "IMG";
    }
    row.appendChild(thumb);

    const info = document.createElement("div");
    info.className = "sync-info";
    const nameEl = document.createElement("div");
    nameEl.className = "sync-name";
    nameEl.textContent = item.file.name;
    const metaEl = document.createElement("div");
    metaEl.className = "sync-meta";
    metaEl.textContent = item.error
      ? `${formatBytes(item.file.size)} · ${item.error}`
      : formatBytes(item.file.size);
    info.appendChild(nameEl);
    info.appendChild(metaEl);

    if (item.status === "uploading") {
      const track = document.createElement("div");
      track.className = "sync-mini-track";
      const fill = document.createElement("div");
      fill.className = "sync-mini-fill";
      fill.style.width = `${item.progress}%`;
      track.appendChild(fill);
      info.appendChild(track);
    }
    row.appendChild(info);

    const badge = document.createElement("span");
    badge.className = `sync-badge ${item.status}`;
    if (item.status === "synced") badge.textContent = "Synced ✓";
    else if (item.status === "uploading") badge.textContent = `${item.progress}%`;
    else if (item.status === "error") badge.textContent = "Gagal";
    else badge.textContent = "Belum Sync";
    row.appendChild(badge);

    list.appendChild(row);
  }
}

document.querySelectorAll("[data-sync-filter]").forEach((btn) => {
  btn.addEventListener("click", () => {
    syncState.filter = btn.dataset.syncFilter;
    document.querySelectorAll("[data-sync-filter]").forEach((b) =>
      b.classList.toggle("active", b === btn)
    );
    renderSyncView();
  });
});

$("sync-select-all").addEventListener("click", () => {
  const unsynced = syncState.items.filter((i) => i.status !== "synced");
  const allSelected = unsynced.every((i) => i.selected);
  unsynced.forEach((i) => (i.selected = !allSelected));
  renderSyncView();
});

$("sync-clear-btn").addEventListener("click", () => {
  if (syncState.running) return;
  syncState.items.forEach((i) => {
    if (i.thumbUrl) URL.revokeObjectURL(i.thumbUrl);
  });
  syncState.items = [];
  renderSyncView();
});

$("sync-file-input").addEventListener("change", async (e) => {
  const files = Array.from(e.target.files || []);
  e.target.value = "";
  if (!files.length) return;

  const progBox = $("sync-scan-progress");
  const progLabel = $("sync-scan-label");
  const progPct = $("sync-scan-pct");
  const progBar = $("sync-scan-bar");
  progBox.classList.remove("hidden");

  const batch = [];
  for (let i = 0; i < files.length; i++) {
    const f = files[i];
    const pct = Math.round(((i + 1) / files.length) * 100);
    progLabel.textContent = `Memeriksa ${i + 1}/${files.length}: ${f.name}`;
    progPct.textContent = `${pct}%`;
    progBar.style.width = `${pct}%`;

    const sha1 = await computeFileSha1Base64(f);
    const id = `local-${Date.now()}-${i}-${Math.random().toString(36).slice(2, 7)}`;
    const thumbUrl = f.type.startsWith("image/") && f.size < 25 * 1024 * 1024 ? URL.createObjectURL(f) : null;
    batch.push({ id, file: f, sha1, thumbUrl });
  }

  progLabel.textContent = "Mencocokkan dengan server...";
  try {
    const check = await api("/api/assets/bulk-upload-check", {
      method: "POST",
      body: JSON.stringify({
        assets: batch.map((b) => ({ id: b.id, checksum: b.sha1 })),
      }),
    });
    const resultMap = new Map((check.results || []).map((r) => [r.id, r]));
    const existingHashes = new Set(syncState.items.map((x) => x.sha1));

    let addedUnsynced = 0;
    let addedSynced = 0;
    for (const b of batch) {
      if (existingHashes.has(b.sha1)) {
        if (b.thumbUrl) URL.revokeObjectURL(b.thumbUrl);
        continue;
      }
      existingHashes.add(b.sha1);
      const res = resultMap.get(b.id);
      const isSynced = res && res.action === "reject";
      if (isSynced) addedSynced++;
      else addedUnsynced++;
      syncState.items.push({
        id: b.id,
        file: b.file,
        sha1: b.sha1,
        status: isSynced ? "synced" : "unsynced",
        selected: !isSynced,
        progress: 0,
        thumbUrl: b.thumbUrl,
        error: null,
      });
    }
    showToast(`Hasil cek: ${addedUnsynced} belum sync, ${addedSynced} sudah ada`);
  } catch (err) {
    showToast("Gagal cek server: " + err.message);
  } finally {
    progBox.classList.add("hidden");
    renderSyncView();
  }
});

function uploadSingleAssetXhr(file, onProgress) {
  return new Promise((resolve, reject) => {
    const fd = new FormData();
    fd.append("deviceAssetId", `web-${file.name}-${file.size}`);
    fd.append("deviceId", "web-sync");
    fd.append("fileCreatedAt", new Date(file.lastModified || Date.now()).toISOString());
    fd.append("assetData", file, file.name);

    const xhr = new XMLHttpRequest();
    xhr.open("POST", "/api/assets");
    xhr.withCredentials = true;
    xhr.upload.onprogress = (ev) => {
      if (ev.lengthComputable && onProgress) {
        onProgress(Math.round((ev.loaded / ev.total) * 100));
      }
    };
    xhr.onload = () => {
      if (xhr.status >= 200 && xhr.status < 300) resolve();
      else reject(new Error(xhr.responseText || `HTTP ${xhr.status}`));
    };
    xhr.onerror = () => reject(new Error("Network error"));
    xhr.send(fd);
  });
}

$("sync-start-btn").addEventListener("click", async () => {
  const queue = syncState.items.filter((i) => i.selected && i.status !== "synced");
  if (!queue.length || syncState.running) return;
  syncState.running = true;
  renderSyncView();

  let wakeLock = null;
  try {
    if (navigator.wakeLock) wakeLock = await navigator.wakeLock.request("screen");
  } catch {}

  let okCount = 0;
  let failCount = 0;
  for (const item of queue) {
    item.status = "uploading";
    item.progress = 0;
    item.error = null;
    renderSyncView();
    try {
      await uploadSingleAssetXhr(item.file, (pct) => {
        item.progress = pct;
        const row = document.querySelector(`.sync-item[data-sync-id="${item.id}"]`);
        if (row) {
          const fill = row.querySelector(".sync-mini-fill");
          const badge = row.querySelector(".sync-badge");
          if (fill) fill.style.width = `${pct}%`;
          if (badge) badge.textContent = `${pct}%`;
        }
      });
      item.status = "synced";
      item.selected = false;
      item.progress = 100;
      okCount++;
    } catch (err) {
      item.status = "error";
      item.error = err.message;
      failCount++;
    }
    renderSyncView();
  }

  if (wakeLock) {
    try { await wakeLock.release(); } catch {}
  }
  syncState.running = false;
  renderSyncView();
  loadStats();
  showToast(
    failCount > 0
      ? `Sync selesai: ${okCount} berhasil, ${failCount} gagal`
      : `Semua ${okCount} file berhasil disync!`
  );
});

function escapeHtml(str) {
  return String(str ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

async function openBlogById(rawInput) {
  const readerBox = $("blog-reader-box");
  const trimmed = String(rawInput || "").trim();
  if (!trimmed) return;
  const m = trimmed.match(/\/blog\/([^/?#]+)/);
  const id = m ? m[1] : trimmed;
  readerBox.classList.remove("hidden");
  readerBox.innerHTML = '<div class="muted" style="font-size:13px;">Loading shared note...</div>';
  try {
    const res = await fetch(`/api/blog/${encodeURIComponent(id)}`);
    if (res.status === 410) {
      readerBox.innerHTML = '<div style="color:#ff6b78;font-weight:700;font-size:16px;">Link Expired</div><p class="muted" style="margin-top:6px;font-size:13px;">This shared URL has expired and is no longer accessible.</p>';
      return;
    }
    if (!res.ok) {
      readerBox.innerHTML = '<div style="color:#ff6b78;font-weight:700;font-size:16px;">Note Not Found</div><p class="muted" style="margin-top:6px;font-size:13px;">Invalid or revoked share URL.</p>';
      return;
    }
    const data = await res.json();
    const p = data.post;
    const exp = p.expires_at ? `Expires ${new Date(p.expires_at).toLocaleString()}` : "Permanent";
    readerBox.innerHTML = `
      <div style="display:flex;justify-content:space-between;align-items:flex-start;gap:14px;flex-wrap:wrap;padding-bottom:16px;margin-bottom:18px;border-bottom:1px solid rgba(255,255,255,0.08);">
        <div>
          <div style="font-size:11.5px;color:#8e8e93;margin-bottom:6px;text-transform:uppercase;letter-spacing:0.05em;">Blog / ${escapeHtml(p.folder)}</div>
          <h3 style="margin:0;font-size:22px;color:#fff;letter-spacing:-0.02em;">${escapeHtml(p.title)}</h3>
          <div class="muted" style="font-size:12px;margin-top:6px;">${exp} · ${p.views} views</div>
        </div>
        <div style="display:flex;gap:8px;">
          <a href="/blog/${encodeURIComponent(p.id)}" target="_blank" class="btn-secondary small" style="text-decoration:none;border-radius:8px;">Open Public Page ↗</a>
          <button type="button" class="btn-secondary small" style="border-radius:8px;" onclick="document.getElementById('blog-reader-box').classList.add('hidden')">Close</button>
        </div>
      </div>
      <div class="blog-prose" style="line-height:1.6;color:#e4e4e7;font-size:14.5px;">${p.content_html}</div>
    `;
  } catch (err) {
    readerBox.innerHTML = `<div style="color:#ff6b78;">Failed loading note: ${escapeHtml(err.message)}</div>`;
  }
}

async function loadBlogPosts() {
  const listEl = $("blog-posts-list");
  const statsEl = $("blog-stats-bar");
  listEl.innerHTML = '<div class="muted" style="font-size:13px;">Loading shared notes...</div>';
  try {
    const [data, notesRes] = await Promise.all([
      api("/api/blog"),
      api("/api/blog/notes").catch(() => ({ notes: [] })),
    ]);
    const posts = Array.isArray(data?.posts) ? data.posts : [];
    const integratedNotes = Array.isArray(notesRes?.notes) ? notesRes.notes : [];
    const activeCount = posts.filter((p) => !p.expired).length;
    const totalViews = posts.reduce((acc, p) => acc + (Number(p.views) || 0), 0);

    if (statsEl) {
      statsEl.innerHTML = `
        <div style="background:#111114;border:1px solid rgba(255,255,255,0.08);border-radius:12px;padding:14px 16px;">
          <div class="muted" style="font-size:11.5px;text-transform:uppercase;letter-spacing:0.05em;">Integrated Notes</div>
          <div style="font-size:22px;font-weight:700;color:#fff;margin-top:4px;">${integratedNotes.length}</div>
        </div>
        <div style="background:#111114;border:1px solid rgba(255,255,255,0.08);border-radius:12px;padding:14px 16px;">
          <div class="muted" style="font-size:11.5px;text-transform:uppercase;letter-spacing:0.05em;">Active Share Links</div>
          <div style="font-size:22px;font-weight:700;color:#34d399;margin-top:4px;">${activeCount}</div>
        </div>
        <div style="background:#111114;border:1px solid rgba(255,255,255,0.08);border-radius:12px;padding:14px 16px;">
          <div class="muted" style="font-size:11.5px;text-transform:uppercase;letter-spacing:0.05em;">Total Views</div>
          <div style="font-size:22px;font-weight:700;color:#60a5fa;margin-top:4px;">${totalViews}</div>
        </div>
      `;
    }

    const extractThumb = (html) => {
      const m = String(html || "").match(/<img[^>]+src=["']([^"']+)["']/i);
      if (!m) return null;
      const src = m[1].trim();
      if (!src || src.startsWith("zilog-media://localhost/apple/")) return null;
      return src;
    };

    const renderThumbBox = (src) =>
      src
        ? `<div style="height:152px;overflow:hidden;border-bottom:1px solid rgba(255,255,255,0.06);background:#09090b;"><img src="${escapeHtml(src)}" alt="" loading="lazy" decoding="async" style="width:100%;height:100%;object-fit:cover;display:block;" /></div>`
        : `<div style="height:152px;border-bottom:1px solid rgba(255,255,255,0.05);background:linear-gradient(135deg,#16161a,#0e0e11);"></div>`;

    const sharedSectionHtml = posts.length
      ? `
        <div style="grid-column:1/-1;font-size:12px;font-weight:700;color:#a1a1aa;text-transform:uppercase;letter-spacing:0.06em;margin-top:4px;">Published Share Links (${posts.length})</div>
        ${posts
          .map((p) => {
            const shareUrl = `${window.location.origin}/blog/${p.id}`;
            const thumb = p.thumbnail || extractThumb(p.content_html);
            const pill = p.expired
              ? '<span style="background:rgba(255,79,94,0.14);color:#ff6b78;border:1px solid rgba(255,79,94,0.3);padding:2px 8px;border-radius:999px;font-size:11px;font-weight:600;">EXPIRED</span>'
              : p.expires_at
              ? '<span style="background:rgba(16,185,129,0.14);color:#34d399;border:1px solid rgba(16,185,129,0.3);padding:2px 8px;border-radius:999px;font-size:11px;font-weight:600;">ACTIVE</span>'
              : '<span style="background:rgba(59,130,246,0.14);color:#60a5fa;border:1px solid rgba(59,130,246,0.3);padding:2px 8px;border-radius:999px;font-size:11px;font-weight:600;">PERMANENT</span>';
            const expText = p.expires_at ? new Date(p.expires_at).toLocaleString() : "Never expires";
            return `
              <div style="background:#111114;border:1px solid rgba(255,255,255,0.08);border-radius:14px;overflow:hidden;display:flex;flex-direction:column;justify-content:space-between;">
                ${renderThumbBox(thumb)}
                <div style="padding:16px 18px;display:flex;flex-direction:column;justify-content:space-between;flex:1;gap:12px;">
                  <div>
                    <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;margin-bottom:8px;">
                      <span style="background:rgba(255,255,255,0.06);color:#d4d4d8;padding:2px 8px;border-radius:6px;font-size:11px;font-weight:600;">${escapeHtml(p.folder)}</span>
                      ${pill}
                    </div>
                    <div style="font-weight:700;color:#fff;font-size:15.5px;line-height:1.35;margin-bottom:6px;">${escapeHtml(p.title)}</div>
                    <div class="muted" style="font-size:12px;">${expText} · ${p.views || 0} views</div>
                  </div>
                  <div style="display:flex;gap:8px;align-items:center;padding-top:12px;border-top:1px solid rgba(255,255,255,0.06);flex-wrap:wrap;">
                    <button type="button" class="btn-primary small" style="border-radius:8px;" data-blog-read="${escapeHtml(p.id)}">Read</button>
                    <a href="/blog/${escapeHtml(p.id)}" target="_blank" class="btn-secondary small" style="border-radius:8px;text-decoration:none;">Open ↗</a>
                    <button type="button" class="btn-secondary small" style="border-radius:8px;" data-blog-copy="${escapeHtml(shareUrl)}">Copy URL</button>
                    <button type="button" class="btn-danger small" style="border-radius:8px;margin-left:auto;" data-blog-del="${escapeHtml(p.id)}">Revoke</button>
                  </div>
                </div>
              </div>
            `;
          })
          .join("")}
      `
      : "";

    const BLOG_PAGE_SIZE = 24;
    let visibleNotesCount = BLOG_PAGE_SIZE;

    const renderBlogList = () => {
      const visibleNotes = integratedNotes.slice(0, visibleNotesCount);
      const remaining = integratedNotes.length - visibleNotes.length;
      const notesSectionHtml = integratedNotes.length
        ? `
          <div style="grid-column:1/-1;font-size:12px;font-weight:700;color:#a1a1aa;text-transform:uppercase;letter-spacing:0.06em;margin-top:14px;">My Notes from .zilog-notes (${integratedNotes.length})</div>
          ${visibleNotes
            .map((n, idx) => `
              <div style="background:#111114;border:1px solid rgba(255,255,255,0.08);border-radius:14px;overflow:hidden;display:flex;flex-direction:column;justify-content:space-between;content-visibility:auto;contain-intrinsic-size:280px;">
                ${renderThumbBox(n.thumbnail)}
                <div style="padding:16px 18px;display:flex;flex-direction:column;justify-content:space-between;flex:1;gap:12px;">
                  <div>
                    <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;margin-bottom:8px;">
                      <span style="background:rgba(255,79,94,0.14);color:#ff6b78;border:1px solid rgba(255,79,94,0.28);padding:2px 8px;border-radius:6px;font-size:11px;font-weight:600;">${escapeHtml(n.folder)}</span>
                      <span class="muted" style="font-size:11px;">${n.updated_at ? new Date(n.updated_at).toLocaleDateString() : ""}</span>
                    </div>
                    <div style="font-weight:700;color:#fff;font-size:15.5px;line-height:1.35;">${escapeHtml(n.title)}</div>
                  </div>
                  <div style="display:flex;gap:8px;align-items:center;padding-top:10px;border-top:1px solid rgba(255,255,255,0.06);">
                    <button type="button" class="btn-secondary small" style="border-radius:8px;" data-note-read="${idx}">Read Note</button>
                    <button type="button" class="btn-primary small" style="border-radius:8px;margin-left:auto;" data-note-share="${idx}">Share URL</button>
                  </div>
                </div>
              </div>
            `)
            .join("")}
          ${remaining > 0 ? `<div style="grid-column:1/-1;text-align:center;margin-top:8px;"><button type="button" class="btn-secondary" id="blog-load-more-btn" style="border-radius:10px;padding:10px 22px;">Load More Notes (${remaining} remaining)</button></div>` : ""}
        `
        : '<div style="grid-column:1/-1;background:#111114;border:1px solid rgba(255,255,255,0.08);border-radius:14px;padding:24px;text-align:center;" class="muted">No synced notes found in .zilog-notes yet.</div>';

      listEl.innerHTML = sharedSectionHtml + notesSectionHtml;

      $("blog-load-more-btn")?.addEventListener("click", () => {
        visibleNotesCount += BLOG_PAGE_SIZE;
        renderBlogList();
      });

      listEl.querySelectorAll("[data-note-read]").forEach((btn) => {
        btn.addEventListener("click", async () => {
          const n = integratedNotes[Number(btn.getAttribute("data-note-read"))];
          if (!n) return;
          const readerBox = $("blog-reader-box");
          readerBox.classList.remove("hidden");
          readerBox.innerHTML = `<div class="muted" style="font-size:13px;">Loading note...</div>`;
          readerBox.scrollIntoView({ behavior: "smooth", block: "start" });
          try {
            const detail = await api(`/api/blog/note?path=${encodeURIComponent(n.path)}`);
            const full = detail?.note || n;
            readerBox.innerHTML = `
              <div style="display:flex;justify-content:space-between;align-items:flex-start;gap:14px;padding-bottom:14px;margin-bottom:16px;border-bottom:1px solid rgba(255,255,255,0.08);">
                <div>
                  <div style="font-size:11.5px;color:#8e8e93;margin-bottom:4px;text-transform:uppercase;">Notes / ${escapeHtml(full.folder)}</div>
                  <h3 style="margin:0;font-size:21px;color:#fff;">${escapeHtml(full.title)}</h3>
                </div>
                <button type="button" class="btn-secondary small" style="border-radius:8px;" onclick="document.getElementById('blog-reader-box').classList.add('hidden')">Close</button>
              </div>
              <div class="blog-prose" style="line-height:1.6;color:#e4e4e7;font-size:14.5px;">${full.content_html || ""}</div>
            `;
          } catch (err) {
            readerBox.innerHTML = `<div style="color:#ff6b78;">Failed loading note: ${escapeHtml(err.message)}</div>`;
          }
        });
      });

      listEl.querySelectorAll("[data-note-share]").forEach((btn) => {
        btn.addEventListener("click", async () => {
          const n = integratedNotes[Number(btn.getAttribute("data-note-share"))];
          if (!n) return;
          const choice = window.prompt(
            `Expire link for "${n.title}" in:\n1 = 1 Hour\n2 = 24 Hours\n3 = 7 Days\n4 = 30 Days\n0 = Permanent`,
            "2"
          );
          if (choice === null) return;
          const map = { "1": 3600, "2": 86400, "3": 604800, "4": 2592000, "0": null };
          const expSecs = choice.trim() in map ? map[choice.trim()] : 86400;
          const res = await api("/api/blog/share", {
            method: "POST",
            body: JSON.stringify({ note_path: n.path, expires_in_seconds: expSecs }),
          });
          const fullUrl = `${window.location.origin}${res.path}`;
          await navigator.clipboard.writeText(fullUrl).catch(() => {});
          showToast(`Shared! URL copied: ${fullUrl}`);
          loadBlogPosts();
        });
      });

      listEl.querySelectorAll("[data-blog-read]").forEach((btn) => {
        btn.addEventListener("click", () => openBlogById(btn.getAttribute("data-blog-read")));
      });
      listEl.querySelectorAll("[data-blog-copy]").forEach((btn) => {
        btn.addEventListener("click", async () => {
          await navigator.clipboard.writeText(btn.getAttribute("data-blog-copy"));
          showToast("Share URL copied!");
        });
      });
      listEl.querySelectorAll("[data-blog-del]").forEach((btn) => {
        btn.addEventListener("click", async () => {
          const id = btn.getAttribute("data-blog-del");
          await api(`/api/blog/${encodeURIComponent(id)}`, { method: "DELETE" });
          showToast("Share link revoked");
          loadBlogPosts();
        });
      });
    };

    renderBlogList();
  } catch (err) {
    listEl.innerHTML = `<div style="color:#ff6b78;">Failed loading blog posts: ${escapeHtml(err.message)}</div>`;
  }
}

$("blog-open-url-btn")?.addEventListener("click", () => {
  openBlogById($("blog-url-lookup").value);
});

// ============================================================================
// iPhone USB Direct Import UI (in /sync view)
// ============================================================================
let iphonePollTimer = null;
let iphoneActiveJobId = null;
let iphonePendingUdid = null;

function setupIphoneUserBadge() {
  const badge = $("iphone-target-user-badge");
  const ftpUser = $("iphone-ftp-user");
  const currentName = state.user?.username || "-";
  if (ftpUser) ftpUser.textContent = currentName;
  if (badge) badge.textContent = currentName;
}

function openIphoneConfirmModal(udid, deviceName) {
  iphonePendingUdid = udid;
  const currentName = state.user?.username || "-";
  const modal = $("iphone-confirm-modal");
  if (!modal) return;
  $("iphone-modal-user").textContent = currentName;
  $("iphone-modal-path").textContent = `ftp/${currentName}/`;
  $("iphone-modal-device").textContent = `Device: ${deviceName || "iPhone"} (${udid})`;
  $("iphone-modal-confirm").textContent = `Ya, Sync ke ${currentName}`;
  modal.classList.remove("hidden");
}

function closeIphoneConfirmModal() {
  iphonePendingUdid = null;
  $("iphone-confirm-modal")?.classList.add("hidden");
}

$("iphone-modal-cancel")?.addEventListener("click", closeIphoneConfirmModal);
$("iphone-confirm-modal")?.addEventListener("click", (e) => {
  if (e.target === $("iphone-confirm-modal")) closeIphoneConfirmModal();
});
$("iphone-modal-confirm")?.addEventListener("click", async () => {
  const udid = iphonePendingUdid;
  const currentName = state.user?.username || "-";
  closeIphoneConfirmModal();
  if (!udid) return;
  try {
    const job = await api("/api/iphone/import", {
      method: "POST",
      body: JSON.stringify({ udid }),
    });
    showToast(`Sync iPhone dimulai ke user ${currentName} (${job.job_id})`);
    renderIphoneJob(job);
  } catch (e) {
    showToast("Start sync gagal: " + e.message);
  }
});

function renderIphoneJob(job) {
  const box = $("iphone-job-box");
  if (!box || !job) return;
  box.classList.remove("hidden");
  const total = job.total_files || 0;
  const done = (job.copied || 0) + (job.skipped || 0) + (job.errors || 0);
  const pct = total > 0 ? Math.min(100, Math.round((done / total) * 100)) : (job.state === "done" ? 100 : 0);
  $("iphone-job-pct").textContent = `${pct}%`;
  $("iphone-job-bar").style.width = `${pct}%`;
  $("iphone-job-label").textContent =
    job.state === "running"
      ? `Importing ke ${job.username}...${job.current_file ? ` (${job.current_file})` : ""}`
      : `Import ${job.state.toUpperCase()} — user: ${job.username}`;
  $("iphone-job-detail").textContent =
    `Total: ${total} · Copied: ${job.copied} · Processed: ${job.processed} · Skipped: ${job.skipped} · Errors: ${job.errors}` +
    (job.error ? ` · ${job.error}` : "");
  const cancelBtn = $("iphone-cancel-btn");
  if (cancelBtn) cancelBtn.classList.toggle("hidden", job.state !== "running");

  if (job.state === "running") {
    iphoneActiveJobId = job.job_id;
    if (!iphonePollTimer) {
      iphonePollTimer = setInterval(pollIphoneJob, 1500);
    }
  } else {
    iphoneActiveJobId = null;
    if (iphonePollTimer) {
      clearInterval(iphonePollTimer);
      iphonePollTimer = null;
    }
    if (job.state === "done") {
      loadStats();
      playBrowserSyncChime();
    }
  }
}

function playBrowserSyncChime() {
  try {
    const AudioCtx = window.AudioContext || window.webkitAudioContext;
    if (!AudioCtx) return;
    const ctx = new AudioCtx();
    const notes = [
      { f: 880, t: 0, d: 0.18 },
      { f: 1174.7, t: 0.18, d: 0.22 },
      { f: 1568, t: 0.38, d: 0.35 },
    ];
    for (const n of notes) {
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type = "sine";
      osc.frequency.setValueAtTime(n.f, ctx.currentTime + n.t);
      gain.gain.setValueAtTime(0.001, ctx.currentTime + n.t);
      gain.gain.exponentialRampToValueAtTime(0.2, ctx.currentTime + n.t + 0.02);
      gain.gain.exponentialRampToValueAtTime(0.001, ctx.currentTime + n.t + n.d);
      osc.connect(gain);
      gain.connect(ctx.destination);
      osc.start(ctx.currentTime + n.t);
      osc.stop(ctx.currentTime + n.t + n.d);
    }
  } catch {}
}

async function pollIphoneJob() {
  if (!iphoneActiveJobId) return;
  try {
    const job = await api(`/api/iphone/jobs/${encodeURIComponent(iphoneActiveJobId)}`);
    renderIphoneJob(job);
  } catch {
    if (iphonePollTimer) {
      clearInterval(iphonePollTimer);
      iphonePollTimer = null;
    }
  }
}

async function loadIphoneStatus() {
  const box = $("iphone-devices-box");
  if (!box) return;
  setupIphoneUserBadge();
  try {
    const data = await api("/api/iphone/status");
    const devices = data.devices || [];
    if (devices.length === 0) {
      box.innerHTML = `<span class="muted">Belum ada iPhone terdeteksi. Colok iPhone via USB lalu klik <strong>Refresh</strong>.</span>`;
    } else {
      box.innerHTML = devices
        .map((d) => {
          const title = escapeHtml(d.name || "iPhone");
          const meta = [d.product_type, d.ios_version ? `iOS ${d.ios_version}` : null, d.udid].filter(Boolean).map(escapeHtml).join(" · ");
          const statusBadge = d.paired
            ? `<span style="color:#4ade80;font-weight:600;">Trusted</span>`
            : `<span style="color:#fbbf24;font-weight:600;">Belum Trusted</span>`;
          const pairBtn = d.paired
            ? ""
            : `<button class="btn-secondary small" type="button" data-iphone-pair="${escapeHtml(d.udid)}">Trust / Pair</button>`;
          const importBtn = d.paired
            ? `<button class="btn-primary small" type="button" data-iphone-import="${escapeHtml(d.udid)}" data-iphone-name="${escapeHtml(d.name || "iPhone")}">Sync Semua</button>`
            : "";
          const rememberBtn = d.paired
            ? d.remembered_by_me
              ? `<button class="btn-ghost small" type="button" data-iphone-forget="${escapeHtml(d.udid)}" style="color:#4ade80;border-color:rgba(74,222,128,0.35);">Auto-Sync ✓ (Lupakan)</button>`
              : `<button class="btn-secondary small" type="button" data-iphone-remember="${escapeHtml(d.udid)}" data-iphone-name="${escapeHtml(d.name || "iPhone")}">Remember iPhone</button>`
            : "";
          return `<div style="display:flex;justify-content:space-between;align-items:center;gap:10px;flex-wrap:wrap;padding:10px 12px;background:rgba(255,255,255,0.03);border:1px solid rgba(255,255,255,0.08);border-radius:10px;margin-top:6px;">
            <div>
              <div style="color:#fff;font-weight:600;">${title} · ${statusBadge}${d.remembered_username ? ` · <span style="color:#93c5fd;font-size:0.78rem;">Auto-sync: ${escapeHtml(d.remembered_username)}</span>` : ""}</div>
              <div class="muted" style="font-size:0.78rem;">${meta}</div>
            </div>
            <div style="display:flex;gap:8px;flex-wrap:wrap;">${pairBtn}${rememberBtn}${importBtn}</div>
          </div>`;
        })
        .join("");

      box.querySelectorAll("[data-iphone-remember]").forEach((btn) => {
        btn.addEventListener("click", async () => {
          const udid = btn.getAttribute("data-iphone-remember");
          const device_name = btn.getAttribute("data-iphone-name") || "iPhone";
          try {
            await api("/api/iphone/remember", {
              method: "POST",
              body: JSON.stringify({ udid, device_name, auto_sync: true }),
            });
            showToast(`iPhone disimpan untuk auto-sync user ${state.user?.username}!`);
            loadIphoneStatus();
          } catch (e) {
            showToast("Gagal remember iPhone: " + e.message);
          }
        });
      });

      box.querySelectorAll("[data-iphone-forget]").forEach((btn) => {
        btn.addEventListener("click", async () => {
          const udid = btn.getAttribute("data-iphone-forget");
          try {
            await api(`/api/iphone/remember/${encodeURIComponent(udid)}`, { method: "DELETE" });
            showToast("Auto-sync iPhone dinonaktifkan.");
            loadIphoneStatus();
          } catch (e) {
            showToast("Gagal melupakan iPhone: " + e.message);
          }
        });
      });

      box.querySelectorAll("[data-iphone-pair]").forEach((btn) => {
        btn.addEventListener("click", async () => {
          const udid = btn.getAttribute("data-iphone-pair");
          showToast("Tekan 'Trust' di layar iPhone...");
          try {
            const res = await api("/api/iphone/pair", {
              method: "POST",
              body: JSON.stringify({ udid }),
            });
            showToast(res.success ? "iPhone berhasil di-trust!" : `Pair: ${res.message}`);
            loadIphoneStatus();
          } catch (e) {
            showToast("Pair gagal: " + e.message);
          }
        });
      });

      box.querySelectorAll("[data-iphone-import]").forEach((btn) => {
        btn.addEventListener("click", () => {
          const udid = btn.getAttribute("data-iphone-import");
          const name = btn.getAttribute("data-iphone-name") || "iPhone";
          openIphoneConfirmModal(udid, name);
        });
      });
    }

    const remBox = $("iphone-remembered-box");
    const remembered = data.remembered || [];
    if (remBox) {
      if (remembered.length === 0) {
        remBox.classList.add("hidden");
        remBox.innerHTML = "";
      } else {
        remBox.classList.remove("hidden");
        remBox.innerHTML =
          `<div class="muted" style="font-size:0.76rem;text-transform:uppercase;letter-spacing:0.04em;margin-bottom:6px;">iPhone Tersimpan (Auto-Sync saat dicolok)</div>` +
          remembered
            .map((r) => `<div style="display:flex;justify-content:space-between;align-items:center;gap:8px;font-size:0.8rem;padding:4px 0;">
              <span><strong style="color:#fff;">${escapeHtml(r.device_name || "iPhone")}</strong> <span class="muted">(${escapeHtml(r.udid)}) → user <strong>${escapeHtml(r.username)}</strong>${r.last_sync_at ? ` · terakhir sync ${escapeHtml(r.last_sync_at.slice(0,16).replace("T"," "))}` : ""}</span></span>
              <button class="btn-ghost small" type="button" data-iphone-forget="${escapeHtml(r.udid)}">Lupakan</button>
            </div>`)
            .join("");
        remBox.querySelectorAll("[data-iphone-forget]").forEach((btn) => {
          btn.addEventListener("click", async () => {
            const udid = btn.getAttribute("data-iphone-forget");
            await api(`/api/iphone/remember/${encodeURIComponent(udid)}`, { method: "DELETE" });
            showToast("Auto-sync iPhone dinonaktifkan.");
            loadIphoneStatus();
          });
        });
      }
    }

    const jobs = data.jobs || [];
    const running = jobs.find((j) => j.state === "running") || jobs[jobs.length - 1];
    if (running) renderIphoneJob(running);
  } catch (e) {
    box.innerHTML = `<span style="color:#ff6b78;">Gagal cek status iPhone: ${escapeHtml(e.message)}</span>`;
  }
}

$("iphone-refresh-btn")?.addEventListener("click", loadIphoneStatus);
$("iphone-cancel-btn")?.addEventListener("click", async () => {
  if (!iphoneActiveJobId) return;
  try {
    await api(`/api/iphone/jobs/${encodeURIComponent(iphoneActiveJobId)}/cancel`, { method: "POST" });
    showToast("Membatalkan import iPhone...");
  } catch (e) {
    showToast("Cancel gagal: " + e.message);
  }
});

// =====================================================================
// Storage & Connection Config + RBAC UI
// =====================================================================

function hasRbacPerm(permsMap, resource, perm) {
  const arr = permsMap?.[resource] || [];
  return arr.includes(perm) || arr.includes("admin");
}

function toggleStorageModeFields() {
  const mode = $("sc-mode")?.value || "local";
  $("sc-nfs-fields")?.classList.toggle("hidden", mode !== "nfs");
  $("sc-s3-fields")?.classList.toggle("hidden", mode !== "s3a");
  document.querySelectorAll("[data-sc-mode]").forEach((card) => {
    card.classList.toggle("active", card.getAttribute("data-sc-mode") === mode);
  });
}

function setStorageStatus(text, kind = "") {
  const msg = $("sc-status-msg");
  if (!msg) return;
  msg.textContent = text;
  msg.className = "console-status" + (kind ? ` ${kind}` : " muted");
}

function collectStorageForm() {
  return {
    storage_mode: $("sc-mode")?.value || "local",
    library_dir: $("sc-library-dir")?.value?.trim() || undefined,
    uploads_dir: $("sc-uploads-dir")?.value?.trim() || undefined,
    thumbs_dir: $("sc-thumbs-dir")?.value?.trim() || undefined,
    ftp_dir: $("sc-ftp-dir")?.value?.trim() || undefined,
    nfs_server: $("sc-nfs-server")?.value?.trim() || "",
    nfs_mount_point: $("sc-nfs-mount")?.value?.trim() || "",
    nfs_options: $("sc-nfs-options")?.value?.trim() || undefined,
    s3_endpoint: $("sc-s3-endpoint")?.value?.trim() || undefined,
    s3_region: $("sc-s3-region")?.value?.trim() || undefined,
    s3_bucket: $("sc-s3-bucket")?.value?.trim() || undefined,
    s3_access_key: $("sc-s3-ak")?.value?.trim() || "",
    s3_secret_key: $("sc-s3-sk")?.value || "",
    s3_force_path_style: Boolean($("sc-s3-pathstyle")?.checked),
    video_stream_buffer_kb: $("sc-video-buf-kb")?.value ? parseInt($("sc-video-buf-kb").value, 10) : undefined,
    thumb_stream_buffer_kb: $("sc-thumb-buf-kb")?.value ? parseInt($("sc-thumb-buf-kb").value, 10) : undefined,
    stream_cache_max_age_secs: $("sc-cache-max-age")?.value !== "" ? parseInt($("sc-cache-max-age").value, 10) : undefined,
  };
}

async function loadStorageConfig() {
  const panel = $("storage-config-panel");
  if (!panel) return;
  try {
    const c = await api("/api/system/storage");
    panel.classList.remove("hidden");
    $("sc-source-badge").textContent = `source: ${c.config_source || "-"}`;
    $("sc-mode").value = c.storage_mode || "local";
    $("sc-library-dir").value = c.library_dir || "";
    $("sc-uploads-dir").value = c.uploads_dir || "";
    $("sc-thumbs-dir").value = c.thumbs_dir || "";
    $("sc-ftp-dir").value = c.ftp_dir || "";
    $("sc-nfs-server").value = c.nfs_server || "";
    $("sc-nfs-mount").value = c.nfs_mount_point || "";
    $("sc-nfs-options").value = c.nfs_options || "";
    $("sc-s3-endpoint").value = c.s3_endpoint || "";
    $("sc-s3-region").value = c.s3_region || "";
    $("sc-s3-bucket").value = c.s3_bucket || "";
    $("sc-s3-ak").value = c.s3_access_key || "";
    $("sc-s3-sk").value = "";
    $("sc-s3-sk-hint").textContent = c.s3_secret_key_set ? "(tersimpan)" : "";
    $("sc-s3-pathstyle").checked = c.s3_force_path_style !== false;
    if ($("sc-video-buf-kb")) $("sc-video-buf-kb").value = c.video_stream_buffer_kb ?? 512;
    if ($("sc-thumb-buf-kb")) $("sc-thumb-buf-kb").value = c.thumb_stream_buffer_kb ?? 64;
    if ($("sc-cache-max-age")) $("sc-cache-max-age").value = c.stream_cache_max_age_secs ?? 86400;
    toggleStorageModeFields();
  } catch {
    panel.classList.add("hidden");
  }
}

async function loadRbacPolicies() {
  const list = $("rbac-policies-list");
  if (!list) return;
  try {
    const data = await api("/api/rbac/policies");
    const policies = data.policies || [];
    list.innerHTML = policies.map((p) => {
      const isDeny = p.effect === "deny";
      const subjectChips = [
        ...(p.groups || []).map((g) => `<span class="meta-chip">group:${escapeHtml(g)}</span>`),
        ...(p.users || []).map((u) => `<span class="meta-chip">user:${escapeHtml(u)}</span>`),
      ].join("");
      const permChips = (p.perms || []).map((pm) => `<span class="meta-chip perm">${escapeHtml(pm)}</span>`).join("");
      return `<div class="policy-card${isDeny ? " deny" : ""}">
        <div style="font-size:0.84rem;min-width:0;flex:1;">
          <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap;">
            <span class="effect-badge ${isDeny ? "deny" : "allow"}">${escapeHtml(p.effect.toUpperCase())}</span>
            <strong style="color:#fff;">${escapeHtml(p.name)}</strong>
            <span class="muted">${escapeHtml(p.service)} / <code>${escapeHtml(p.resource)}</code></span>
            ${p.is_enabled ? "" : `<span class="meta-chip" style="color:#fbbf24;">DISABLED</span>`}
          </div>
          <div class="chip-row">${subjectChips}${permChips}</div>
        </div>
        <button class="btn-ghost small" type="button" data-del-policy="${escapeHtml(p.id)}" style="color:#f87171;border:1px solid rgba(248,113,113,0.28);">Delete</button>
      </div>`;
    }).join("") || `<div class="muted" style="font-size:0.82rem;">Belum ada policy.</div>`;
    list.querySelectorAll("[data-del-policy]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const id = btn.getAttribute("data-del-policy");
        try {
          await api(`/api/rbac/policies/${encodeURIComponent(id)}`, { method: "DELETE" });
          showToast("Policy dihapus");
          loadRbacPolicies();
        } catch (e) {
          showToast("Gagal hapus policy: " + e.message);
        }
      });
    });
  } catch (e) {
    list.innerHTML = `<div class="muted">${escapeHtml(e.message)}</div>`;
  }
}

async function loadRbacGroupsAndUsers() {
  const gList = $("rbac-groups-list");
  const uList = $("rbac-users-groups-list");
  if (!gList || !uList) return;
  try {
    const [gData, uData] = await Promise.all([api("/api/rbac/groups"), api("/api/rbac/users")]);
    gList.innerHTML = (gData.groups || []).map((g) =>
      `<span class="group-pill">
        <span>${escapeHtml(g.name)}</span>
        <span class="muted" style="font-size:0.72rem;">${g.member_count}</span>
        ${["admins", "users"].includes(g.name) ? "" : `<button type="button" data-del-group="${escapeHtml(g.id)}" style="background:none;border:none;color:#f87171;cursor:pointer;font-size:0.95rem;line-height:1;">×</button>`}
      </span>`
    ).join("");
    gList.querySelectorAll("[data-del-group]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        try {
          await api(`/api/rbac/groups/${encodeURIComponent(btn.getAttribute("data-del-group"))}`, { method: "DELETE" });
          loadRbacGroupsAndUsers();
        } catch (e) { showToast(e.message); }
      });
    });
    uList.innerHTML = (uData.users || []).map((u) =>
      `<div style="display:flex;justify-content:space-between;align-items:center;gap:10px;flex-wrap:wrap;padding:10px 14px;border:1px solid rgba(255,255,255,0.08);border-radius:12px;background:rgba(255,255,255,0.025);font-size:0.83rem;">
        <span><strong style="color:#fff;">${escapeHtml(u.username)}</strong> <span class="meta-chip" style="margin-left:6px;">${escapeHtml(u.role)}</span></span>
        <div style="display:flex;gap:8px;align-items:center;">
          <input class="console-input" type="text" data-ug-input="${escapeHtml(u.id)}" value="${escapeHtml((u.groups || []).join(", "))}" placeholder="admins, users" style="width:200px;padding:6px 10px;font-size:0.79rem;" />
          <button type="button" class="btn-ghost small" data-ug-save="${escapeHtml(u.id)}" style="border:1px solid rgba(255,255,255,0.14);">Save</button>
        </div>
      </div>`
    ).join("");
    uList.querySelectorAll("[data-ug-save]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const uid = btn.getAttribute("data-ug-save");
        const inp = uList.querySelector(`[data-ug-input="${uid}"]`);
        const groups = (inp?.value || "").split(",").map((s) => s.trim()).filter(Boolean);
        try {
          await api(`/api/rbac/users/${encodeURIComponent(uid)}/groups`, {
            method: "PUT",
            body: JSON.stringify({ groups }),
          });
          showToast("Groups updated");
          loadRbacGroupsAndUsers();
        } catch (e) { showToast(e.message); }
      });
    });
  } catch (e) {
    uList.innerHTML = `<div class="muted">${escapeHtml(e.message)}</div>`;
  }
}

async function loadRbacAudit() {
  const box = $("rbac-audit-list");
  if (!box) return;
  try {
    const data = await api("/api/rbac/audit?limit=50");
    box.innerHTML = (data.logs || []).map((l) => {
      const color = l.decision === "deny" ? "#f87171" : "#4ade80";
      return `<div style="padding:6px 10px;border-left:2px solid ${color};background:rgba(255,255,255,0.02);">
        <span style="color:${color};font-weight:700;">${escapeHtml(l.decision.toUpperCase())}</span>
        <strong>${escapeHtml(l.username)}</strong> · <code>${escapeHtml(l.resource)}:${escapeHtml(l.perm)}</code>
        <span class="muted"> · ${escapeHtml(l.detail || "")} (${escapeHtml((l.created_at || "").slice(0, 19).replace("T", " "))})</span>
      </div>`;
    }).join("") || `<div class="muted">Belum ada audit log.</div>`;
  } catch (e) {
    box.innerHTML = `<div class="muted">${escapeHtml(e.message)}</div>`;
  }
}

async function loadSystemRbacAndStorage() {
  try {
    const me = await api("/api/rbac/me");
    const perms = me.permissions || {};
    if (hasRbacPerm(perms, "system:storage", "read")) {
      loadStorageConfig();
    } else {
      $("storage-config-panel")?.classList.add("hidden");
    }
    const rbacPanel = $("rbac-admin-panel");
    if (rbacPanel && hasRbacPerm(perms, "system:rbac", "read")) {
      rbacPanel.classList.remove("hidden");
      loadRbacPolicies();
    } else {
      rbacPanel?.classList.add("hidden");
    }
  } catch {
    // ignore if unauthenticated
  }
}

document.querySelectorAll("[data-sc-mode]").forEach((card) => {
  card.addEventListener("click", () => {
    const mode = card.getAttribute("data-sc-mode");
    if ($("sc-mode")) $("sc-mode").value = mode;
    toggleStorageModeFields();
    setStorageStatus(`Mode dipilih: ${mode.toUpperCase()} — klik Save & Apply untuk menyimpan`, "");
  });
});

$("sc-mode")?.addEventListener("change", toggleStorageModeFields);
$("sc-test-btn")?.addEventListener("click", async () => {
  setStorageStatus("Menguji koneksi storage...", "");
  try {
    const res = await api("/api/system/storage/test", {
      method: "POST",
      body: JSON.stringify(collectStorageForm()),
    });
    setStorageStatus(res.message || (res.ok ? "OK" : "Failed"), res.ok ? "ok" : "err");
  } catch (e) {
    setStorageStatus(e.message, "err");
  }
});
$("storage-config-form")?.addEventListener("submit", async (e) => {
  e.preventDefault();
  setStorageStatus("Menyimpan konfigurasi...", "");
  try {
    const res = await api("/api/system/storage", {
      method: "PUT",
      body: JSON.stringify(collectStorageForm()),
    });
    setStorageStatus(res.message || "Saved", res.restart_required ? "warn" : "ok");
    $("sc-source-badge").textContent = `source: ${res.config?.config_source || "database"}`;
    showToast("Konfigurasi storage disimpan!");
  } catch (err) {
    setStorageStatus(err.message, "err");
  }
});

document.querySelectorAll("[data-rbac-tab]").forEach((btn) => {
  btn.addEventListener("click", () => {
    const tab = btn.getAttribute("data-rbac-tab");
    document.querySelectorAll("[data-rbac-tab]").forEach((b) => b.classList.toggle("active", b === btn));
    ["policies", "groups", "simulator", "audit"].forEach((t) => {
      $(`rbac-tab-${t}`)?.classList.toggle("hidden", t !== tab);
    });
    if (tab === "policies") loadRbacPolicies();
    if (tab === "groups") loadRbacGroupsAndUsers();
    if (tab === "audit") loadRbacAudit();
  });
});

$("rbac-policy-form")?.addEventListener("submit", async (e) => {
  e.preventDefault();
  const users = $("rp-users").value.split(",").map((s) => s.trim()).filter(Boolean);
  const groups = $("rp-groups").value.split(",").map((s) => s.trim()).filter(Boolean);
  const perms = $("rp-perms").value.split(",").map((s) => s.trim()).filter(Boolean);
  try {
    await api("/api/rbac/policies", {
      method: "POST",
      body: JSON.stringify({
        name: $("rp-name").value.trim(),
        service: $("rp-service").value.trim() || "*",
        resource: $("rp-resource").value.trim(),
        effect: $("rp-effect").value,
        users,
        groups,
        perms,
        is_enabled: true,
        priority: 100,
      }),
    });
    $("rp-name").value = "";
    $("rp-resource").value = "";
    showToast("Policy ditambahkan");
    loadRbacPolicies();
  } catch (err) {
    showToast("Gagal tambah policy: " + err.message);
  }
});

$("rbac-group-form")?.addEventListener("submit", async (e) => {
  e.preventDefault();
  try {
    await api("/api/rbac/groups", {
      method: "POST",
      body: JSON.stringify({ name: $("rg-name").value.trim(), description: $("rg-desc").value.trim() }),
    });
    $("rg-name").value = "";
    $("rg-desc").value = "";
    showToast("Group dibuat");
    loadRbacGroupsAndUsers();
  } catch (err) {
    showToast("Gagal buat group: " + err.message);
  }
});

$("rbac-sim-form")?.addEventListener("submit", async (e) => {
  e.preventDefault();
  const out = $("rbac-sim-result");
  try {
    const res = await api("/api/rbac/evaluate", {
      method: "POST",
      body: JSON.stringify({
        username: $("rs-user").value.trim(),
        resource: $("rs-resource").value.trim(),
        perm: $("rs-perm").value,
      }),
    });
    const ok = res.result?.allowed;
    out.innerHTML = `<div class="sim-result-card ${ok ? "allow" : "deny"}">
      <div style="display:flex;align-items:center;gap:8px;margin-bottom:4px;">
        <span class="effect-badge ${ok ? "allow" : "deny"}">${ok ? "ALLOW" : "DENY"}</span>
        <strong style="color:#fff;">${escapeHtml(res.username)}</strong>
        <span class="muted">→ <code>${escapeHtml(res.resource)}</code> : <code>${escapeHtml(res.perm)}</code></span>
      </div>
      <div class="muted">${escapeHtml(res.result?.reason || "")} · groups: ${escapeHtml((res.groups || []).join(", ") || "none")}</div>
    </div>`;
  } catch (err) {
    out.textContent = err.message;
  }
});

init();

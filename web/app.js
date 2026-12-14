const state = {
  user: null,
  needsSetup: false,
  libraryDir: "",
  view: "timeline",
  activeAlbum: null,
  assets: [],
  albums: [],
  lightboxIdx: -1,
  searchTimer: null,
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
    month: "long",
    year: "numeric",
  });
}

async function api(url, opts = {}) {
  const res = await fetch(url, {
    credentials: "same-origin",
    ...opts,
    headers: {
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
    ? "First-time setup for your Raspberry Pi photo server"
    : "Self-hosted photo & video library";
  $("auth-submit").textContent = isSetup ? "Create Admin & Start" : "Sign In";
  $("auth-error").classList.add("hidden");
}

function enterApp() {
  $("auth-view").classList.add("hidden");
  $("app-shell").classList.remove("hidden");
  $("user-badge").textContent = `${state.user.username} (${state.user.role})`;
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
  loadAssets();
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
    state.needsSetup = false;
    enterApp();
  } catch (err) {
    $("auth-error").textContent = err.message;
    $("auth-error").classList.remove("hidden");
  }
});

$("logout-btn").addEventListener("click", async () => {
  await api("/api/auth/logout", { method: "POST" });
  state.user = null;
  showAuth(false);
});

// Navigation
document.querySelectorAll(".nav-item").forEach((btn) => {
  btn.addEventListener("click", () => {
    const view = btn.dataset.view;
    switchView(view);
  });
});

function switchView(view) {
  state.view = view;
  if (view !== "timeline") state.activeAlbum = null;

  document.querySelectorAll(".nav-item").forEach((b) => {
    b.classList.toggle("active", b.dataset.view === view);
  });

  $("view-timeline").classList.toggle(
    "hidden",
    !["timeline", "favorites", "videos"].includes(view)
  );
  $("view-albums").classList.toggle("hidden", view !== "albums");
  $("view-library").classList.toggle("hidden", view !== "library");

  if (["timeline", "favorites", "videos"].includes(view)) {
    loadAssets();
  } else if (view === "albums") {
    loadAlbums();
  } else if (view === "library" && state.user?.role === "admin") {
    loadUsers();
  }
}

async function loadStats() {
  try {
    const s = await api("/api/stats");
    $("stats-box").textContent = `${s.total_images} photos · ${s.total_videos} videos (${formatBytes(s.total_bytes)})`;
    if (s.app_rss_bytes !== undefined) {
      $("mem-app").textContent = `immich-rs: ${formatBytes(s.app_rss_bytes)}`;
    }
    if (s.sys_mem_total_bytes > 0) {
      const pct = Math.min(100, Math.round((s.sys_mem_used_bytes / s.sys_mem_total_bytes) * 100));
      $("mem-sys").textContent = `Pi RAM: ${formatBytes(s.sys_mem_used_bytes)} / ${formatBytes(s.sys_mem_total_bytes)} (${pct}%)`;
      const bar = $("mem-bar");
      bar.style.width = `${pct}%`;
      bar.style.background = pct >= 85 ? "#ef4444" : pct >= 65 ? "#f59e0b" : "#22c55e";
    }
    if (s.cpu_usage_pct !== null && s.cpu_usage_pct !== undefined) {
      $("cpu-badge").textContent = `${Math.round(s.cpu_usage_pct)}%`;
    }
    if (s.cpu_temp_c !== null && s.cpu_temp_c !== undefined) {
      $("temp-badge").textContent = `${Number(s.cpu_temp_c).toFixed(1)}°C`;
    }
  } catch {}
}

async function loadAssets() {
  const params = new URLSearchParams();
  if (state.view === "favorites") params.set("favorite", "true");
  if (state.view === "videos") params.set("media_type", "video");
  if (state.activeAlbum) params.set("album_id", state.activeAlbum.id);
  const q = $("search-input").value.trim();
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
    showToast("Failed to load assets: " + err.message);
  }
}

function renderTimeline() {
  const container = $("timeline-container");
  container.innerHTML = "";
  $("empty-state").classList.toggle("hidden", state.assets.length > 0);
  if (state.assets.length === 0) return;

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
    const h = document.createElement("h3");
    h.className = "date-header";
    h.textContent = group.label;
    sec.appendChild(h);

    const grid = document.createElement("div");
    grid.className = "photo-grid";

    for (const { asset, idx } of group.items) {
      const card = document.createElement("div");
      card.className = "thumb-card";
      // Justified aspect-ratio sizing like official Immich
      const ratio =
        asset.width && asset.height && asset.height > 0
          ? Math.max(0.55, Math.min(2.1, asset.width / asset.height))
          : 1.0;
      const baseH = window.innerWidth <= 768 ? 130 : 210;
      const basis = Math.round(baseH * ratio);
      card.style.flexGrow = ratio.toFixed(3);
      card.style.flexBasis = `${basis}px`;
      card.addEventListener("click", () => openLightbox(idx));

      const img = document.createElement("img");
      img.loading = "lazy";
      img.decoding = "async";
      img.src = `/api/assets/${asset.id}/thumb`;
      img.alt = asset.filename;
      img.onload = () => {
        card.classList.add("loaded");
        if (!asset.width && img.naturalWidth && img.naturalHeight) {
          const r = Math.max(0.55, Math.min(2.1, img.naturalWidth / img.naturalHeight));
          card.style.flexGrow = r.toFixed(3);
          card.style.flexBasis = `${Math.round(baseH * r)}px`;
        }
      };
      img.onerror = () => {
        card.classList.add("loaded");
        img.remove();
        const ph = document.createElement("div");
        ph.className = "video-placeholder";
        ph.innerHTML = `<div style="font-size:1.3rem;">${asset.media_type === "video" ? "▷" : "🖼"}</div><div>${asset.filename}</div>`;
        card.prepend(ph);
      };
      card.appendChild(img);

      const overlay = document.createElement("div");
      overlay.className = "thumb-overlay";
      card.appendChild(overlay);

      if (asset.media_type === "video") {
        const b = document.createElement("span");
        b.className = "badge-video";
        b.innerHTML = `<svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="9"/><polygon points="10 8.5 16 12 10 15.5 10 8.5" fill="currentColor" stroke="none"/></svg>`;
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

      grid.appendChild(card);
    }

    sec.appendChild(grid);
    container.appendChild(sec);
  }
}

// Search
$("search-input").addEventListener("input", () => {
  clearTimeout(state.searchTimer);
  state.searchTimer = setTimeout(() => {
    if (!["timeline", "favorites", "videos"].includes(state.view)) {
      switchView("timeline");
    } else {
      loadAssets();
    }
  }, 250);
});

// Upload (picker + drag & drop)
$("file-input").addEventListener("change", (e) => {
  if (e.target.files?.length) uploadFiles(Array.from(e.target.files));
  e.target.value = "";
});

document.body.addEventListener("dragover", (e) => e.preventDefault());
document.body.addEventListener("drop", (e) => {
  e.preventDefault();
  if (!state.user) return;
  if (e.dataTransfer?.files?.length) {
    uploadFiles(Array.from(e.dataTransfer.files));
  }
});

async function uploadFiles(files) {
  $("upload-bar").classList.remove("hidden");
  let uploaded = 0;
  let duplicates = 0;
  let errors = 0;

  // Upload one by one so RPi 3B memory stays flat
  for (let i = 0; i < files.length; i++) {
    const f = files[i];
    $("upload-status").textContent = `Uploading ${i + 1}/${files.length}: ${f.name}`;
    $("upload-progress").style.width = `${Math.round(((i + 0.3) / files.length) * 100)}%`;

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
    $("upload-progress").style.width = `${Math.round(((i + 1) / files.length) * 100)}%`;
  }

  setTimeout(() => $("upload-bar").classList.add("hidden"), 800);
  showToast(`Done: ${uploaded} uploaded, ${duplicates} skipped (duplicate), ${errors} errors`);
  loadStats();
  loadAssets();
}

// Scan local folder
async function runScan() {
  showToast("Scanning local library folder...");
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
        <div>
          <strong>${al.name}</strong>
          <div class="muted">${al.asset_count} items</div>
        </div>
        <button class="btn-danger small" data-del="${al.id}">Del</button>
      </div>
    `;
    card.addEventListener("click", (e) => {
      if (e.target.dataset.del) return;
      state.activeAlbum = al;
      switchView("timeline");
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
  sel.innerHTML = `<option value="">+ Add to album</option>`;
  for (const al of state.albums) {
    const opt = document.createElement("option");
    opt.value = al.id;
    opt.textContent = al.name;
    sel.appendChild(opt);
  }
}

$("create-album-btn").addEventListener("click", async () => {
  const name = $("new-album-name").value.trim();
  if (!name) return;
  await api("/api/web/albums", { method: "POST", body: JSON.stringify({ name }) });
  $("new-album-name").value = "";
  loadAlbums();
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

// Lightbox
function openLightbox(idx) {
  state.lightboxIdx = idx;
  const a = state.assets[idx];
  if (!a) return;

  $("lightbox").classList.remove("hidden");
  $("lb-title").textContent = a.filename;
  $("lb-fav").textContent = a.is_favorite ? "♥" : "♡";
  $("lb-fav").style.color = a.is_favorite ? "#ff5c77" : "";
  $("lb-download").href = `/api/assets/${a.id}/original`;
  $("lb-download").download = a.filename;
  $("lb-album-select").value = "";

  const media = $("lb-media");
  media.innerHTML = "";
  if (a.media_type === "video") {
    const v = document.createElement("video");
    v.src = `/api/assets/${a.id}/original`;
    v.poster = `/api/assets/${a.id}/thumb`;
    v.controls = true;
    v.playsInline = true;
    v.preload = "auto";
    v.onerror = () => {
      const note = document.createElement("div");
      note.className = "muted";
      note.innerHTML = `Browser cannot decode this video codec directly. <a href="/api/assets/${a.id}/original" download style="color:#a5b4fc;">Download video</a>`;
      media.appendChild(note);
    };
    media.appendChild(v);
    v.play().catch(() => {});
  } else {
    const img = document.createElement("img");
    img.src = `/api/assets/${a.id}/original`;
    img.alt = a.filename;
    media.appendChild(img);
  }

  const parts = [
    new Date(a.taken_at).toLocaleString(),
    a.width && a.height ? `${a.width}×${a.height}` : null,
    formatBytes(a.file_size),
    [a.camera_make, a.camera_model].filter(Boolean).join(" ") || null,
    a.source === "scan" ? "Local Folder" : "Web Upload",
  ].filter(Boolean);
  $("lb-meta").textContent = parts.join("  ·  ");
}

function closeLightbox() {
  $("lightbox").classList.add("hidden");
  $("lb-media").innerHTML = "";
  state.lightboxIdx = -1;
}

$("lb-close").addEventListener("click", closeLightbox);
$("lb-prev").addEventListener("click", () => {
  if (state.lightboxIdx > 0) openLightbox(state.lightboxIdx - 1);
});
$("lb-next").addEventListener("click", () => {
  if (state.lightboxIdx < state.assets.length - 1) openLightbox(state.lightboxIdx + 1);
});

$("lb-fav").addEventListener("click", async () => {
  const a = state.assets[state.lightboxIdx];
  if (!a) return;
  const res = await api(`/api/assets/${a.id}/favorite`, { method: "POST" });
  a.is_favorite = res.is_favorite;
  $("lb-fav").textContent = a.is_favorite ? "♥" : "♡";
  $("lb-fav").style.color = a.is_favorite ? "#ff5c77" : "";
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

init();

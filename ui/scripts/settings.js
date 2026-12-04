(() => {
  const { invoke, currentLabel, pickFolder, queryParam, applyThemeFromSettings } = window.VDM;
  let settings = null;

  const folderKeys = ["General", "Video", "Music", "Programs", "Compressed", "Documents"];

  async function init() {
    settings = await applyThemeFromSettings();
    const sys = await invoke("get_system_status", { checkDir: null });

    document.getElementById("s-autostart").checked = !!settings.start_with_windows;
    document.getElementById("s-autostart-dl").checked = settings.auto_start_downloads !== false;
    document.getElementById("s-intercept").checked = !!settings.intercept_browser_downloads;
    document.getElementById("s-clipboard").checked = !!settings.monitor_clipboard;
    document.getElementById("s-progwin").checked = !!settings.show_progress_window_on_start;
    document.getElementById("s-popup").checked = !!settings.show_complete_popup;
    document.getElementById("s-sound").checked = !!settings.play_complete_sound;
    document.getElementById("s-nosleep").checked = !!settings.prevent_sleep_while_downloading;
    document.getElementById("s-theme").value = settings.theme || "dark";

    document.getElementById("s-conns").value = String(settings.default_connections || 32);
    document.getElementById("s-maxconc").value = settings.max_concurrent_downloads || 4;
    document.getElementById("s-glimit").value = settings.global_speed_limit_kbps || 0;
    document.getElementById("s-ffmpeg").value = settings.ffmpeg_path || "";
    document.getElementById("s-http1").checked = !!settings.aggressive_http1_sockets;
    document.getElementById("s-maxprio").checked = settings.max_bandwidth_priority !== false;
    document.getElementById("ff-detect-info").textContent = sys.ffmpeg_found
      ? `Detected FFmpeg: ${sys.ffmpeg_path}`
      : "FFmpeg not found automatically. Set path above or install FFmpeg to merge YouTube/Facebook HD audio+video.";

    document.getElementById("s-autocat").checked = !!settings.auto_categorize;
    buildFolderGrid();

    document.getElementById("s-sched-on").checked = !!settings.scheduler_enabled;
    document.getElementById("s-sched-start").value = settings.scheduler_start_time || "";
    document.getElementById("s-sched-stop").value = settings.scheduler_stop_time || "";

    document.getElementById("ext-path-box").value = sys.default_ext_dir;
    const ffBox = document.getElementById("ff-ext-path-box");
    if (ffBox && sys.firefox_ext_dir) ffBox.value = sys.firefox_ext_dir;
    const badge = document.getElementById("ext-conn-badge");
    badge.textContent = sys.extension_connected
      ? `Connected (:${sys.bridge_port})`
      : `Bridge Listening (:${sys.bridge_port})`;
    badge.style.color = sys.extension_connected ? "#34d399" : "#38bdf8";

    const initialTab = queryParam("tab");
    if (initialTab) switchTab(initialTab);
  }

  function buildFolderGrid() {
    const grid = document.getElementById("folders-grid");
    grid.innerHTML = `
      <label>Default Folder</label>
      <div class="input-row">
        <input type="text" id="dir-default" value="${settings.default_download_dir || ""}" />
        <button class="btn" data-browse="dir-default">Browse</button>
      </div>
    ` + folderKeys.map((k) => `
      <label>${k}</label>
      <div class="input-row">
        <input type="text" id="dir-${k}" value="${(settings.category_dirs && settings.category_dirs[k]) || ""}" />
        <button class="btn" data-browse="dir-${k}">Browse</button>
      </div>
    `).join("");

    grid.querySelectorAll("button[data-browse]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const target = document.getElementById(btn.getAttribute("data-browse"));
        const picked = await pickFolder(target.value);
        if (picked) target.value = picked;
      });
    });
  }

  function switchTab(name) {
    document.querySelectorAll(".tab-btn").forEach((b) => {
      b.classList.toggle("active", b.getAttribute("data-tab") === name);
    });
    for (const t of ["general", "engine", "folders", "scheduler", "extension"]) {
      document.getElementById(`tab-${t}`).style.display = t === name ? "flex" : "none";
    }
  }

  document.querySelectorAll(".tab-btn").forEach((b) => {
    b.addEventListener("click", () => switchTab(b.getAttribute("data-tab")));
  });

  document.getElementById("btn-open-ext").addEventListener("click", () => {
    invoke("open_directory", { dir: document.getElementById("ext-path-box").value });
  });

  document.getElementById("btn-open-ff-ext").addEventListener("click", () => {
    invoke("open_directory", { dir: document.getElementById("ff-ext-path-box").value });
  });

  document.getElementById("btn-export-custom").addEventListener("click", async () => {
    const folder = await pickFolder();
    if (folder) {
      const out = await invoke("export_browser_extension", { dir: folder, browser: "chromium" });
      document.getElementById("save-msg").textContent = `Exported Chromium extension to ${out}`;
    }
  });

  document.getElementById("btn-export-firefox").addEventListener("click", async () => {
    const folder = await pickFolder();
    if (folder) {
      const out = await invoke("export_browser_extension", { dir: folder, browser: "firefox" });
      document.getElementById("save-msg").textContent = `Exported Firefox extension to ${out}`;
    }
  });

  document.getElementById("btn-copy-chrome").addEventListener("click", () => {
    navigator.clipboard.writeText("chrome://extensions");
    document.getElementById("save-msg").textContent = "Copied chrome://extensions to clipboard";
  });
  document.getElementById("btn-copy-edge").addEventListener("click", () => {
    navigator.clipboard.writeText("edge://extensions");
    document.getElementById("save-msg").textContent = "Copied edge://extensions to clipboard";
  });
  document.getElementById("btn-copy-brave").addEventListener("click", () => {
    navigator.clipboard.writeText("brave://extensions");
    document.getElementById("save-msg").textContent = "Copied brave://extensions to clipboard";
  });
  document.getElementById("btn-copy-opera").addEventListener("click", () => {
    navigator.clipboard.writeText("opera://extensions");
    document.getElementById("save-msg").textContent = "Copied opera://extensions to clipboard";
  });
  document.getElementById("btn-copy-firefox").addEventListener("click", () => {
    navigator.clipboard.writeText("about:debugging#/runtime/this-firefox");
    document.getElementById("save-msg").textContent = "Copied about:debugging#/runtime/this-firefox to clipboard";
  });

  document.getElementById("btn-save").addEventListener("click", async () => {
    settings.start_with_windows = document.getElementById("s-autostart").checked;
    settings.auto_start_downloads = document.getElementById("s-autostart-dl").checked;
    settings.intercept_browser_downloads = document.getElementById("s-intercept").checked;
    settings.monitor_clipboard = document.getElementById("s-clipboard").checked;
    settings.show_progress_window_on_start = document.getElementById("s-progwin").checked;
    settings.show_complete_popup = document.getElementById("s-popup").checked;
    settings.play_complete_sound = document.getElementById("s-sound").checked;
    settings.prevent_sleep_while_downloading = document.getElementById("s-nosleep").checked;
    settings.theme = document.getElementById("s-theme").value;

    settings.default_connections = parseInt(document.getElementById("s-conns").value, 10) || 32;
    settings.max_concurrent_downloads = Math.max(1, parseInt(document.getElementById("s-maxconc").value, 10) || 4);
    const gl = parseInt(document.getElementById("s-glimit").value, 10) || 0;
    settings.global_speed_limit_kbps = gl > 0 ? gl : null;
    const ff = document.getElementById("s-ffmpeg").value.trim();
    settings.ffmpeg_path = ff || null;
    settings.aggressive_http1_sockets = document.getElementById("s-http1").checked;
    settings.max_bandwidth_priority = document.getElementById("s-maxprio").checked;

    settings.auto_categorize = document.getElementById("s-autocat").checked;
    settings.default_download_dir = document.getElementById("dir-default").value.trim();
    settings.category_dirs = settings.category_dirs || {};
    for (const k of folderKeys) {
      settings.category_dirs[k] = document.getElementById(`dir-${k}`).value.trim();
    }

    settings.scheduler_enabled = document.getElementById("s-sched-on").checked;
    settings.scheduler_start_time = document.getElementById("s-sched-start").value || null;
    settings.scheduler_stop_time = document.getElementById("s-sched-stop").value || null;

    await invoke("save_settings", { settings });
    document.getElementById("save-msg").textContent = "Settings saved!";
    setTimeout(() => { document.getElementById("save-msg").textContent = ""; }, 2500);
  });

  document.getElementById("btn-close").addEventListener("click", () => {
    invoke("close_current_window", { label: currentLabel() });
  });

  init();
})();

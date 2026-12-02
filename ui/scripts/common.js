window.VDM = (() => {
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;
  const { getCurrentWindow } = window.__TAURI__.window;
  const dialog = window.__TAURI__.dialog;

  function fmtBytes(bytes) {
    if (bytes === null || bytes === undefined || isNaN(bytes)) return "Unknown";
    if (bytes === 0) return "0 B";
    const units = ["B", "KB", "MB", "GB", "TB"];
    let idx = 0;
    let val = Number(bytes);
    while (val >= 1024 && idx < units.length - 1) {
      val /= 1024;
      idx++;
    }
    return `${val >= 100 || idx === 0 ? val.toFixed(0) : val.toFixed(2)} ${units[idx]}`;
  }

  function fmtSpeed(bps) {
    if (!bps || bps <= 0) return "0 KB/s";
    if (bps >= 1048576) return `${(bps / 1048576).toFixed(2)} MB/s`;
    return `${(bps / 1024).toFixed(1)} KB/s`;
  }

  function fmtEta(secs) {
    if (secs === null || secs === undefined) return "—";
    const s = Math.max(0, Math.floor(secs));
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const sec = s % 60;
    if (h > 0) return `${h}h ${String(m).padStart(2, "0")}m`;
    if (m > 0) return `${m}m ${String(sec).padStart(2, "0")}s`;
    return `${sec}s`;
  }

  function escapeHtml(s) {
    return String(s ?? "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  async function applyThemeFromSettings() {
    try {
      const s = await invoke("get_settings");
      document.documentElement.setAttribute("data-theme", s.theme || "dark");
      return s;
    } catch {
      return null;
    }
  }

  listen("settings-updated", (ev) => {
    if (ev.payload && ev.payload.theme) {
      document.documentElement.setAttribute("data-theme", ev.payload.theme);
    }
  });

  function currentLabel() {
    try {
      return getCurrentWindow().label;
    } catch {
      return "main";
    }
  }

  async function pickFolder(defaultPath) {
    return await dialog.open({
      directory: true,
      multiple: false,
      defaultPath: defaultPath || undefined
    });
  }

  function queryParam(name) {
    return new URLSearchParams(location.search).get(name);
  }

  return {
    invoke,
    listen,
    currentLabel,
    pickFolder,
    queryParam,
    fmtBytes,
    fmtSpeed,
    fmtEta,
    escapeHtml,
    applyThemeFromSettings
  };
})();

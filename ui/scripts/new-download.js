(() => {
  const { invoke, currentLabel, pickFolder, queryParam, fmtBytes, applyThemeFromSettings } = window.VDM;

  const promptId = queryParam("prompt");
  let currentPrompt = null;
  let settings = null;

  const urlInput = document.getElementById("url-input");
  const dirInput = document.getElementById("dir-input");
  const filenameInput = document.getElementById("filename-input");
  const catSelect = document.getElementById("category-select");
  const connsSelect = document.getElementById("conns-select");
  const qualitySel = document.getElementById("quality-select");
  const infoStatus = document.getElementById("info-status");

  async function init() {
    settings = await applyThemeFromSettings();
    if (settings) {
      connsSelect.value = String(settings.default_connections || 32);
      dirInput.value = settings.default_download_dir || "";
    }

    if (promptId) {
      const p = await invoke("get_pending_prompt", { promptId });
      if (p) {
        applyPromptToUi(p);
        if (p.url && !p.filename && p.media_options.length === 0) {
          runAnalyze();
        }
      }
    }
    refreshDiskFree();
  }

  function applyPromptToUi(p) {
    currentPrompt = p;
    urlInput.value = p.url || "";
    dirInput.value = p.save_dir || (settings && settings.default_download_dir) || "";
    filenameInput.value = p.filename || "";
    catSelect.value = p.category || "General";
    document.getElementById("plat-badge").textContent = p.source_platform || "Direct";
    document.getElementById("info-size").textContent = p.total_bytes ? fmtBytes(p.total_bytes) : "Unknown";
    document.getElementById("info-resume").textContent = p.resumable ? "Yes (Segmented)" : "Single Stream";

    const thumb = document.getElementById("thumb-img");
    if (p.thumbnail_url) {
      thumb.src = p.thumbnail_url;
      thumb.style.display = "block";
    } else {
      thumb.style.display = "none";
    }

    const opts = p.media_options || [];
    const lblQ = document.getElementById("lbl-quality");
    const rowQ = document.getElementById("row-quality");
    if (opts.length > 0) {
      lblQ.style.display = "";
      rowQ.style.display = "flex";
      qualitySel.innerHTML = opts
        .map((o, idx) => `<option value="${idx}">${o.label}</option>`)
        .join("");
      qualitySel.value = String(p.selected_option_idx || 0);
      applySelectedQuality(p.selected_option_idx || 0);
      infoStatus.textContent = `${p.source_platform}: ${p.title || p.filename} (${opts.length} stream option${opts.length > 1 ? "s" : ""})`;
    } else {
      lblQ.style.display = "none";
      rowQ.style.display = "none";
      infoStatus.textContent = p.filename
        ? `Ready to download (${p.source_platform})`
        : "Enter URL and click Analyze";
    }
    refreshDiskFree();
  }

  function applySelectedQuality(idx) {
    if (!currentPrompt || !currentPrompt.media_options || !currentPrompt.media_options[idx]) return;
    const opt = currentPrompt.media_options[idx];
    currentPrompt.selected_option_idx = idx;
    document.getElementById("info-size").textContent = opt.total_bytes ? fmtBytes(opt.total_bytes) : "Unknown";

    const curName = filenameInput.value.trim() || currentPrompt.title || "video";
    const base = curName.replace(/\.[^/.]+$/, "");
    if (opt.ext) {
      filenameInput.value = `${base}.${opt.ext}`;
    }
    if (opt.transcode_mp3 || opt.ext === "m4a" || opt.ext === "mp3") {
      catSelect.value = "Music";
    } else if (opt.ext === "mp4" || opt.ext === "mkv" || opt.ext === "webm") {
      catSelect.value = "Video";
    }
  }

  qualitySel.addEventListener("change", () => {
    applySelectedQuality(parseInt(qualitySel.value, 10));
  });

  catSelect.addEventListener("change", () => {
    if (settings && settings.auto_categorize && settings.category_dirs && settings.category_dirs[catSelect.value]) {
      dirInput.value = settings.category_dirs[catSelect.value];
      refreshDiskFree();
    }
  });

  async function refreshDiskFree() {
    try {
      const free = await invoke("get_disk_free", { path: dirInput.value });
      document.getElementById("info-free").textContent = free ? fmtBytes(free) : "—";
    } catch {}
  }

  async function runAnalyze() {
    const u = urlInput.value.trim();
    if (!u) return;
    const btn = document.getElementById("btn-analyze");
    btn.disabled = true;
    btn.textContent = "Analyzing...";
    infoStatus.textContent = "Inspecting URL / extracting streams (YouTube, FB, GDrive, GitHub, Direct)...";
    try {
      const p = await invoke("analyze_download_url", { promptId: promptId || "manual", url: u });
      applyPromptToUi(p);
    } catch (e) {
      infoStatus.textContent = `Analysis note: ${e} — you can still try Start Download directly.`;
    } finally {
      btn.disabled = false;
      btn.textContent = "Analyze";
    }
  }

  document.getElementById("btn-analyze").addEventListener("click", runAnalyze);
  urlInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter") runAnalyze();
  });

  document.getElementById("btn-browse").addEventListener("click", async () => {
    const folder = await pickFolder(dirInput.value);
    if (folder) {
      dirInput.value = folder;
      refreshDiskFree();
    }
  });

  async function submitDownload(startNow) {
    const rawUrl = urlInput.value.trim();
    if (!rawUrl) {
      infoStatus.textContent = "Please enter a URL first.";
      return;
    }

    // Auto-analyze if URL changed or not yet analyzed
    if (!currentPrompt || currentPrompt.url !== rawUrl) {
      const customFname = filenameInput.value.trim();
      await runAnalyze();
      if (customFname) filenameInput.value = customFname;
    }

    const opts = (currentPrompt && currentPrompt.media_options) || [];
    const chosen = opts.length > 0 ? opts[parseInt(qualitySel.value, 10) || 0] : null;
    const fname = filenameInput.value.trim() || (currentPrompt && currentPrompt.filename) || "download.bin";

    const req = {
      prompt_id: promptId || null,
      url: rawUrl,
      resolved_url: chosen ? chosen.video_url : (currentPrompt && currentPrompt.resolved_direct_url) || rawUrl,
      audio_url: chosen ? chosen.audio_url : null,
      hls_url: chosen ? chosen.hls_url : null,
      filename: fname,
      save_dir: dirInput.value.trim(),
      category: catSelect.value,
      connections: parseInt(connsSelect.value, 10) || 32,
      start_immediately: startNow,
      completion_action: null,
      speed_limit_kbps: null,
      headers: chosen ? chosen.headers : (currentPrompt ? currentPrompt.headers : {}),
      source_platform: currentPrompt ? currentPrompt.source_platform : "Direct",
      media_label: chosen ? chosen.label : null,
      transcode_mp3: chosen ? chosen.transcode_mp3 : false,
      total_bytes: chosen ? chosen.total_bytes : (currentPrompt ? currentPrompt.total_bytes : null),
      video_bytes: chosen ? chosen.video_bytes : null,
      audio_bytes: chosen ? chosen.audio_bytes : null,
      resumable: currentPrompt ? currentPrompt.resumable : true,
      etag: currentPrompt ? currentPrompt.etag : null,
      last_modified: currentPrompt ? currentPrompt.last_modified : null,
      queue_name: "Main"
    };

    try {
      await invoke("start_download", { req });
      await invoke("close_current_window", { label: currentLabel() });
    } catch (e) {
      infoStatus.textContent = `Error: ${e}`;
    }
  }

  document.getElementById("btn-start").addEventListener("click", () => submitDownload(true));
  document.getElementById("btn-later").addEventListener("click", () => submitDownload(false));
  document.getElementById("btn-cancel").addEventListener("click", () => {
    invoke("close_current_window", { label: currentLabel() });
  });

  init();
})();

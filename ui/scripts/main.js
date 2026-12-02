(() => {
  const { invoke, listen, pickFolder, fmtBytes, fmtSpeed, fmtEta, escapeHtml, applyThemeFromSettings } = window.VDM;

  let allTasks = [];
  let selectedIds = new Set();
  let lastClickedId = null;
  let activeFilter = "all";
  let activeCategory = null;
  let searchQuery = "";
  let sortKey = "added";
  let sortAsc = false;
  let lastRenderedIdsKey = "";
  const speedHistory = new Array(40).fill(0);

  const tbody = document.getElementById("dl-tbody");
  const tableArea = document.getElementById("table-area");
  const emptyState = document.getElementById("empty-state");
  const ctxMenu = document.getElementById("ctx-menu");
  const selBox = document.getElementById("selection-box");
  const quickUrlInput = document.getElementById("quick-url");

  async function init() {
    const settings = await applyThemeFromSettings();
    if (settings) {
      const sel = document.getElementById("global-limit-sel");
      const val = String(settings.global_speed_limit_kbps || 0);
      if ([...sel.options].some((o) => o.value === val)) sel.value = val;
    }

    allTasks = await invoke("get_tasks");
    renderAll(true);
    refreshSysStatus();

    listen("tasks-snapshot", (ev) => {
      allTasks = ev.payload || [];
      renderAll(false);
    });

    listen("task-updated", (ev) => {
      const updated = ev.payload;
      if (!updated) return;
      const idx = allTasks.findIndex((t) => t.id === updated.id);
      if (idx >= 0) {
        allTasks[idx] = updated;
        patchSingleRow(updated);
        updateCountsAndSelection();
      } else {
        allTasks.unshift(updated);
        renderAll(true);
      }
    });

    listen("extension-status", () => refreshSysStatus());
    setInterval(refreshSysStatus, 5000);
    setInterval(updateSparklineTick, 600);
  }

  async function refreshSysStatus() {
    try {
      const st = await invoke("get_system_status", { checkDir: null });
      document.getElementById("ext-dot").className = "dot ok";
      document.getElementById("ext-status").textContent = `Extension Bridge :${st.bridge_port}`;
      document.getElementById("ff-dot").className = st.ffmpeg_found ? "dot ok" : "dot warn";
      document.getElementById("ff-status").textContent = st.ffmpeg_found ? "FFmpeg Ready" : "FFmpeg Missing";
      document.getElementById("disk-free").textContent = st.disk_free_bytes
        ? `Free: ${fmtBytes(st.disk_free_bytes)}`
        : "Free: —";
    } catch {}
  }

  function updateSparklineTick() {
    const totalSpd = allTasks.reduce((acc, t) => acc + (t.speed_bps || 0), 0);
    speedHistory.push(totalSpd);
    if (speedHistory.length > 40) speedHistory.shift();
    document.getElementById("spark-speed").textContent = fmtSpeed(totalSpd);
    document.getElementById("total-speed-bar").textContent = fmtSpeed(totalSpd);

    const canvas = document.getElementById("spark-canvas");
    const ctx = canvas.getContext("2d");
    const w = canvas.width;
    const h = canvas.height;
    ctx.clearRect(0, 0, w, h);
    const maxVal = Math.max(102400, ...speedHistory);

    ctx.beginPath();
    speedHistory.forEach((v, i) => {
      const x = (i / (speedHistory.length - 1)) * w;
      const y = h - (v / maxVal) * (h - 6) - 3;
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    });
    ctx.strokeStyle = "#38bdf8";
    ctx.lineWidth = 2;
    ctx.stroke();

    ctx.lineTo(w, h);
    ctx.lineTo(0, h);
    ctx.closePath();
    ctx.fillStyle = "rgba(56, 189, 248, 0.14)";
    ctx.fill();
  }

  function filteredTasks() {
    let list = allTasks.filter((t) => {
      if (activeFilter === "unfinished" && t.status === "Completed") return false;
      if (activeFilter === "finished" && t.status !== "Completed") return false;
      if (activeCategory && t.category !== activeCategory) return false;
      if (searchQuery) {
        const q = searchQuery.toLowerCase();
        if (
          !t.filename.toLowerCase().includes(q) &&
          !t.url.toLowerCase().includes(q) &&
          !(t.source_platform || "").toLowerCase().includes(q)
        ) return false;
      }
      return true;
    });

    if (sortKey !== "added") {
      list = [...list].sort((a, b) => {
        let va = 0, vb = 0;
        if (sortKey === "filename") return sortAsc ? a.filename.localeCompare(b.filename) : b.filename.localeCompare(a.filename);
        if (sortKey === "size") { va = a.total_bytes || 0; vb = b.total_bytes || 0; }
        else if (sortKey === "speed") { va = a.speed_bps || 0; vb = b.speed_bps || 0; }
        else if (sortKey === "status") return sortAsc ? a.status.localeCompare(b.status) : b.status.localeCompare(a.status);
        return sortAsc ? va - vb : vb - va;
      });
    }
    return list;
  }

  function platformBadge(plat) {
    const p = (plat || "Direct").toLowerCase();
    if (p.includes("youtube")) return `<span class="plat-badge yt">YT</span>`;
    if (p.includes("facebook")) return `<span class="plat-badge fb">FB</span>`;
    if (p.includes("drive")) return `<span class="plat-badge gd">GD</span>`;
    if (p.includes("github")) return `<span class="plat-badge gh">GH</span>`;
    if (p.includes("hls")) return `<span class="plat-badge">HLS</span>`;
    return `<span class="plat-badge">URL</span>`;
  }

  function computeRowDisplay(t) {
    const pct = t.total_bytes && t.total_bytes > 0
      ? Math.min(100, (t.downloaded_bytes / t.total_bytes) * 100)
      : t.status === "Completed" ? 100 : 0;

    let fillCls = "";
    let statusLabel = t.status;
    if (t.status === "Completed") {
      fillCls = "done";
      statusLabel = "Completed";
    } else if (t.status === "Paused") {
      fillCls = "paused";
      statusLabel = `Paused • ${pct.toFixed(1)}%`;
    } else if (t.status === "Error") {
      fillCls = "error";
      statusLabel = t.error_message || "Error";
    } else if (t.status === "Merging") {
      fillCls = "merging";
      statusLabel = "Merging Video + Audio (FFmpeg)...";
    } else if (t.status === "Downloading") {
      fillCls = "active";
      statusLabel = t.total_bytes
        ? `${pct.toFixed(1)}% • ${fmtBytes(t.downloaded_bytes)}`
        : `${fmtBytes(t.downloaded_bytes)} received`;
    }

    const thrInfo = t.status === "Downloading" ? ` (${t.active_connections}t)` : "";
    const sizeText = t.total_bytes ? fmtBytes(t.total_bytes) : (t.downloaded_bytes ? fmtBytes(t.downloaded_bytes) : "—");
    const etaText = t.status === "Downloading" ? fmtEta(t.eta_seconds) : "—";
    const spdText = t.status === "Downloading"
      ? fmtSpeed(t.speed_bps)
      : (t.status === "Completed" && t.avg_speed_bps ? `avg ${fmtSpeed(t.avg_speed_bps)}` : "—");
    const subText = `${t.source_platform || "Direct"}${t.media_label ? " • " + t.media_label : ""} • ${t.save_dir}`;
    const barWidth = t.status === "Merging" ? "100%" : `${pct.toFixed(1)}%`;

    let toggleMode = "resume";
    if (t.status === "Completed") toggleMode = "open";
    else if (t.status === "Downloading" || t.status === "Queued" || t.status === "Probing" || t.status === "Merging") toggleMode = "pause";

    return { fillCls, statusText: `${statusLabel}${thrInfo}`, sizeText, etaText, spdText, subText, barWidth, toggleMode };
  }

  function updateCountsAndSelection() {
    document.getElementById("cnt-all").textContent = allTasks.length;
    document.getElementById("cnt-unfinished").textContent = allTasks.filter((t) => t.status !== "Completed").length;
    document.getElementById("cnt-finished").textContent = allTasks.filter((t) => t.status === "Completed").length;
    for (const cat of ["Video", "Music", "Programs", "Compressed", "Documents", "General"]) {
      const el = document.getElementById(`cnt-${cat}`);
      if (el) el.textContent = allTasks.filter((t) => t.category === cat).length;
    }
    updateSelectionUi();
  }

  // Update an existing <tr> IN PLACE so hover/mousedown/click on Pause/Cancel buttons NEVER gets dropped!
  function patchSingleRow(t) {
    const tr = tbody.querySelector(`tr[data-id="${CSS.escape(t.id)}"]`);
    if (!tr) return;
    const d = computeRowDisplay(t);
    tr.querySelector(".file-name-text").textContent = t.filename;
    tr.querySelector(".file-sub-text").textContent = d.subText;
    tr.querySelector(".col-size").textContent = d.sizeText;
    const fill = tr.querySelector(".pbar-fill");
    fill.className = `pbar-fill ${d.fillCls}`;
    fill.style.width = d.barWidth;
    tr.querySelector(".col-status").textContent = d.statusText;
    tr.querySelector(".col-speed").textContent = d.spdText;
    tr.querySelector(".col-eta").textContent = d.etaText;

    const togBtn = tr.querySelector(".btn-toggle");
    if (togBtn && togBtn.getAttribute("data-act") !== d.toggleMode) {
      togBtn.setAttribute("data-act", d.toggleMode);
      if (d.toggleMode === "open") {
        togBtn.title = "Open File";
        togBtn.innerHTML = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M5 12h14M13 6l6 6-6 6"/></svg>`;
      } else if (d.toggleMode === "pause") {
        togBtn.title = "Pause";
        togBtn.innerHTML = `<svg viewBox="0 0 24 24" fill="currentColor"><rect x="6" y="4" width="4" height="16"/><rect x="14" y="4" width="4" height="16"/></svg>`;
      } else {
        togBtn.title = "Resume";
        togBtn.innerHTML = `<svg viewBox="0 0 24 24" fill="currentColor"><polygon points="6,4 20,12 6,20"/></svg>`;
      }
    }
  }

  function renderAll(forceRebuild) {
    updateCountsAndSelection();
    const visible = filteredTasks();
    emptyState.style.display = visible.length === 0 ? "flex" : "none";

    const validIds = new Set(allTasks.map((t) => t.id));
    for (const id of [...selectedIds]) {
      if (!validIds.has(id)) selectedIds.delete(id);
    }

    const idsKey = visible.map((t) => t.id).join("|");
    if (!forceRebuild && idsKey === lastRenderedIdsKey) {
      for (const t of visible) patchSingleRow(t);
      syncRowClasses();
      return;
    }
    lastRenderedIdsKey = idsKey;

    tbody.innerHTML = visible
      .map((t) => {
        const isSel = selectedIds.has(t.id);
        const d = computeRowDisplay(t);
        const togSvg = d.toggleMode === "open"
          ? `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M5 12h14M13 6l6 6-6 6"/></svg>`
          : d.toggleMode === "pause"
            ? `<svg viewBox="0 0 24 24" fill="currentColor"><rect x="6" y="4" width="4" height="16"/><rect x="14" y="4" width="4" height="16"/></svg>`
            : `<svg viewBox="0 0 24 24" fill="currentColor"><polygon points="6,4 20,12 6,20"/></svg>`;
        const togTitle = d.toggleMode === "open" ? "Open File" : d.toggleMode === "pause" ? "Pause" : "Resume";

        return `
          <tr data-id="${escapeHtml(t.id)}" class="${isSel ? "selected" : ""}">
            <td><input type="checkbox" class="row-chk" ${isSel ? "checked" : ""} /></td>
            <td>
              <div class="file-cell" title="${escapeHtml(t.full_path)}">
                ${platformBadge(t.source_platform)}
                <div class="file-meta">
                  <span class="file-name-text">${escapeHtml(t.filename)}</span>
                  <span class="file-sub-text">${escapeHtml(d.subText)}</span>
                </div>
              </div>
            </td>
            <td class="tabular col-size">${d.sizeText}</td>
            <td>
              <div class="progress-cell">
                <div class="pbar"><div class="pbar-fill ${d.fillCls}" style="width:${d.barWidth}"></div></div>
                <div class="status-line"><span class="col-status">${escapeHtml(d.statusText)}</span></div>
              </div>
            </td>
            <td class="tabular col-speed">${d.spdText}</td>
            <td class="tabular col-eta">${d.etaText}</td>
            <td>
              <div class="row-actions">
                <button class="icon-btn row-act btn-toggle" data-act="${d.toggleMode}" title="${togTitle}">${togSvg}</button>
                <button class="icon-btn row-act" data-act="cancel" title="Cancel & Delete" style="color:#f87171;"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2"><path d="M18 6L6 18M6 6l12 12"/></svg></button>
                <button class="icon-btn row-act" data-act="folder" title="Open Folder"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg></button>
                <button class="icon-btn row-act" data-act="popup" title="Open Popup"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="3" y="4" width="18" height="14" rx="2"/><path d="M8 20h8"/></svg></button>
              </div>
            </td>
          </tr>
        `;
      })
      .join("");

    updateSelectionUi();
  }

  function updateSelectionUi() {
    const selList = allTasks.filter((t) => selectedIds.has(t.id));
    document.getElementById("sel-summary").textContent = `${selList.length} selected • ${allTasks.length} total`;
    document.getElementById("btn-resume").disabled = !selList.some((t) => t.status === "Paused" || t.status === "Error" || t.status === "Queued");
    document.getElementById("btn-pause").disabled = !selList.some((t) => t.status === "Downloading" || t.status === "Queued" || t.status === "Probing");
    document.getElementById("btn-cancel-sel").disabled = selList.length === 0;
    document.getElementById("btn-del-list").disabled = selList.length === 0;
    document.getElementById("btn-del-perm").disabled = selList.length === 0;
    const visible = filteredTasks();
    document.getElementById("chk-all").checked = visible.length > 0 && visible.every((t) => selectedIds.has(t.id));
  }

  async function triggerQuickUrl(chooseOptions) {
    const url = quickUrlInput.value.trim();
    if (!url) {
      if (chooseOptions) invoke("open_new_download_dialog", { initialUrl: null });
      else quickUrlInput.focus();
      return;
    }
    const btn = document.getElementById("btn-quick-go");
    btn.disabled = true;
    btn.textContent = "Starting...";
    try {
      await invoke("quick_start_url", { url, chooseOptions: !!chooseOptions });
      quickUrlInput.value = "";
    } catch (e) {
      showConfirm("Download Notice", String(e), "OK", false);
    } finally {
      btn.disabled = false;
      btn.textContent = "Download";
    }
  }

  document.getElementById("btn-quick-go").addEventListener("click", () => triggerQuickUrl(false));
  document.getElementById("btn-add-options").addEventListener("click", () => triggerQuickUrl(true));
  quickUrlInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter") triggerQuickUrl(false);
  });

  // Row quick buttons (DOM stays alive via patchSingleRow, so clicks always land!)
  tbody.addEventListener("click", async (e) => {
    const btn = e.target.closest(".row-act");
    if (!btn) return;
    e.stopPropagation();
    const tr = btn.closest("tr[data-id]");
    const id = tr.getAttribute("data-id");
    const t = allTasks.find((x) => x.id === id);
    if (!t) return;
    const act = btn.getAttribute("data-act");
    if (act === "open") invoke("open_downloaded_file", { path: t.full_path });
    else if (act === "pause") await invoke("pause_download", { id });
    else if (act === "resume") await invoke("resume_download", { id });
    else if (act === "cancel") {
      if (t.status === "Completed") {
        const ok = await showConfirm("Cancel / Delete", `Delete "${t.filename}" permanently from disk?`, "Delete", true);
        if (!ok) return;
      }
      await invoke("delete_downloads", { ids: [id], permanentFromDisk: true });
    } else if (act === "folder") invoke("open_downloaded_folder", { path: t.full_path });
    else if (act === "popup") invoke("open_progress_window", { id });
  });

  tbody.addEventListener("mousedown", (e) => {
    if (e.target.closest(".row-act")) return;
    const tr = e.target.closest("tr[data-id]");
    if (!tr) return;
    const id = tr.getAttribute("data-id");

    if (e.target.classList.contains("row-chk")) {
      if (selectedIds.has(id)) selectedIds.delete(id);
      else selectedIds.add(id);
      lastClickedId = id;
      syncRowClasses();
      return;
    }

    if (e.button === 2) {
      if (!selectedIds.has(id)) {
        selectedIds.clear();
        selectedIds.add(id);
        lastClickedId = id;
        syncRowClasses();
      }
      return;
    }

    if (e.ctrlKey || e.metaKey) {
      if (selectedIds.has(id)) selectedIds.delete(id);
      else selectedIds.add(id);
      lastClickedId = id;
    } else if (e.shiftKey && lastClickedId) {
      const visible = filteredTasks().map((t) => t.id);
      const a = visible.indexOf(lastClickedId);
      const b = visible.indexOf(id);
      if (a >= 0 && b >= 0) {
        const [lo, hi] = a < b ? [a, b] : [b, a];
        selectedIds.clear();
        for (let i = lo; i <= hi; i++) selectedIds.add(visible[i]);
      }
    } else {
      selectedIds.clear();
      selectedIds.add(id);
      lastClickedId = id;
    }
    syncRowClasses();
  });

  tbody.addEventListener("dblclick", (e) => {
    if (e.target.closest(".row-act")) return;
    const tr = e.target.closest("tr[data-id]");
    if (!tr) return;
    const t = allTasks.find((x) => x.id === tr.getAttribute("data-id"));
    if (!t) return;
    if (t.status === "Completed") invoke("open_downloaded_file", { path: t.full_path }).catch(() => {});
    else invoke("open_progress_window", { id: t.id }).catch(() => {});
  });

  function syncRowClasses() {
    tbody.querySelectorAll("tr[data-id]").forEach((tr) => {
      const id = tr.getAttribute("data-id");
      const sel = selectedIds.has(id);
      tr.classList.toggle("selected", sel);
      const chk = tr.querySelector(".row-chk");
      if (chk) chk.checked = sel;
    });
    updateSelectionUi();
  }

  let dragStart = null;
  let marqueeActive = false;
  let baseSelectionOnDrag = new Set();

  tableArea.addEventListener("mousedown", (e) => {
    if (e.button !== 0) return;
    if (e.target.closest("thead") || e.target.classList.contains("row-chk") || e.target.closest(".row-act")) return;
    dragStart = { x: e.clientX, y: e.clientY };
    marqueeActive = false;
    baseSelectionOnDrag = e.ctrlKey || e.shiftKey ? new Set(selectedIds) : new Set();
    if (!e.target.closest("tr[data-id]") && !e.ctrlKey && !e.shiftKey) {
      selectedIds.clear();
      syncRowClasses();
    }
  });

  window.addEventListener("mousemove", (e) => {
    if (!dragStart) return;
    if (!marqueeActive && (Math.abs(e.clientX - dragStart.x) > 6 || Math.abs(e.clientY - dragStart.y) > 6)) {
      marqueeActive = true;
      selBox.style.display = "block";
    }
    if (!marqueeActive) return;

    const left = Math.min(dragStart.x, e.clientX);
    const top = Math.min(dragStart.y, e.clientY);
    const right = Math.max(dragStart.x, e.clientX);
    const bottom = Math.max(dragStart.y, e.clientY);

    selBox.style.left = `${left}px`;
    selBox.style.top = `${top}px`;
    selBox.style.width = `${right - left}px`;
    selBox.style.height = `${bottom - top}px`;

    const nextSel = new Set(baseSelectionOnDrag);
    tbody.querySelectorAll("tr[data-id]").forEach((tr) => {
      const r = tr.getBoundingClientRect();
      if (!(r.right < left || r.left > right || r.bottom < top || r.top > bottom)) {
        nextSel.add(tr.getAttribute("data-id"));
      }
    });
    selectedIds = nextSel;
    syncRowClasses();
  });

  window.addEventListener("mouseup", () => {
    if (dragStart) {
      dragStart = null;
      marqueeActive = false;
      selBox.style.display = "none";
    }
  });

  document.getElementById("chk-all").addEventListener("change", (e) => {
    if (e.target.checked) filteredTasks().forEach((t) => selectedIds.add(t.id));
    else filteredTasks().forEach((t) => selectedIds.delete(t.id));
    syncRowClasses();
  });

  function selectAllVisible() {
    filteredTasks().forEach((t) => selectedIds.add(t.id));
    syncRowClasses();
  }

  document.getElementById("btn-select-all").addEventListener("click", selectAllVisible);
  document.getElementById("btn-resume").addEventListener("click", () => selectedIds.forEach((id) => invoke("resume_download", { id })));
  document.getElementById("btn-pause").addEventListener("click", () => selectedIds.forEach((id) => invoke("pause_download", { id })));
  document.getElementById("btn-cancel-sel").addEventListener("click", () => deleteSelected(true));
  document.getElementById("btn-pause-all").addEventListener("click", () => invoke("pause_all_downloads"));
  document.getElementById("btn-del-list").addEventListener("click", () => deleteSelected(false));
  document.getElementById("btn-del-perm").addEventListener("click", () => deleteSelected(true));
  document.getElementById("btn-del-done").addEventListener("click", () => invoke("delete_completed_downloads", { permanentFromDisk: false }));
  document.getElementById("btn-batch").addEventListener("click", () => invoke("open_batch_window"));
  document.getElementById("btn-ext").addEventListener("click", () => invoke("open_settings_window", { tab: "extension" }));
  document.getElementById("btn-settings").addEventListener("click", () => invoke("open_settings_window", { tab: null }));

  document.getElementById("global-limit-sel").addEventListener("change", async (e) => {
    const kbps = parseInt(e.target.value, 10) || 0;
    const s = await invoke("get_settings");
    s.global_speed_limit_kbps = kbps > 0 ? kbps : null;
    await invoke("save_settings", { settings: s });
  });

  async function deleteSelected(permanent) {
    const ids = [...selectedIds];
    if (ids.length === 0) return;
    if (permanent) {
      const hasCompleted = allTasks.some((t) => selectedIds.has(t.id) && t.status === "Completed");
      if (hasCompleted || ids.length > 1) {
        const ok = await showConfirm(
          "Permanent Delete / Cancel",
          `Cancel & permanently delete ${ids.length} item(s) and their files from disk?`,
          "Delete Permanently",
          true
        );
        if (!ok) return;
      }
    }
    await invoke("delete_downloads", { ids, permanentFromDisk: permanent });
    selectedIds.clear();
  }

  tableArea.addEventListener("contextmenu", (e) => {
    const tr = e.target.closest("tr[data-id]");
    if (!tr) return;
    e.preventDefault();
    ctxMenu.style.display = "block";
    ctxMenu.style.left = `${Math.min(window.innerWidth - 245, e.clientX)}px`;
    ctxMenu.style.top = `${Math.min(window.innerHeight - 330, e.clientY)}px`;
  });

  window.addEventListener("click", (e) => {
    if (!e.target.closest("#ctx-menu")) ctxMenu.style.display = "none";
  });

  ctxMenu.addEventListener("click", async (e) => {
    const item = e.target.closest(".ctx-item");
    if (!item) return;
    ctxMenu.style.display = "none";
    const act = item.getAttribute("data-act");
    const firstTask = allTasks.find((t) => selectedIds.has(t.id));

    if (act === "open" && firstTask) invoke("open_downloaded_file", { path: firstTask.full_path });
    else if (act === "open-folder" && firstTask) invoke("open_downloaded_folder", { path: firstTask.full_path });
    else if (act === "show-progress" && firstTask) invoke("open_progress_window", { id: firstTask.id });
    else if (act === "resume") selectedIds.forEach((id) => invoke("resume_download", { id }));
    else if (act === "pause") selectedIds.forEach((id) => invoke("pause_download", { id }));
    else if (act === "change-path" && firstTask) {
      const folder = await pickFolder(firstTask.save_dir);
      if (folder) {
        for (const id of selectedIds) await invoke("change_download_path", { id, newDir: folder, newFilename: null });
      }
    } else if (act === "copy-url" && firstTask) navigator.clipboard.writeText(firstTask.url).catch(() => {});
    else if (act === "properties" && firstTask) showPropertiesModal(firstTask);
    else if (act === "select-all") selectAllVisible();
    else if (act === "del-list") deleteSelected(false);
    else if (act === "del-perm") deleteSelected(true);
  });

  window.addEventListener("keydown", (e) => {
    if (document.activeElement && (document.activeElement.tagName === "INPUT" || document.activeElement.tagName === "TEXTAREA")) return;
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "a") { e.preventDefault(); selectAllVisible(); }
    else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "n") { e.preventDefault(); quickUrlInput.focus(); }
    else if (e.key === "Delete") { e.preventDefault(); deleteSelected(e.shiftKey); }
    else if (e.key === "Enter" && selectedIds.size === 1) {
      const t = allTasks.find((x) => selectedIds.has(x.id));
      if (t && t.status === "Completed") invoke("open_downloaded_file", { path: t.full_path });
      else if (t) invoke("open_progress_window", { id: t.id });
    }
  });

  document.querySelectorAll(".side-item").forEach((el) => {
    el.addEventListener("click", () => {
      document.querySelectorAll(".side-item").forEach((x) => x.classList.remove("active"));
      el.classList.add("active");
      if (el.dataset.filter) { activeFilter = el.dataset.filter; activeCategory = null; }
      else if (el.dataset.cat) { activeFilter = "all"; activeCategory = el.dataset.cat; }
      renderAll(true);
    });
  });

  document.getElementById("search-input").addEventListener("input", (e) => {
    searchQuery = e.target.value.trim();
    renderAll(true);
  });

  document.querySelectorAll("th[data-sort]").forEach((th) => {
    th.addEventListener("click", () => {
      const k = th.getAttribute("data-sort");
      if (sortKey === k) sortAsc = !sortAsc;
      else { sortKey = k; sortAsc = true; }
      renderAll(true);
    });
  });

  function showConfirm(title, text, okLabel, isDanger) {
    return new Promise((resolve) => {
      const bd = document.getElementById("modal-backdrop");
      document.getElementById("modal-title").textContent = title;
      document.getElementById("modal-body").textContent = text;
      const acts = document.getElementById("modal-actions");
      acts.innerHTML = "";
      if (isDanger) {
        const cancelBtn = document.createElement("button");
        cancelBtn.className = "btn";
        cancelBtn.textContent = "Cancel";
        cancelBtn.onclick = () => { bd.style.display = "none"; resolve(false); };
        acts.appendChild(cancelBtn);
      }
      const okBtn = document.createElement("button");
      okBtn.className = `btn ${isDanger ? "danger" : "primary"}`;
      okBtn.textContent = okLabel;
      okBtn.onclick = () => { bd.style.display = "none"; resolve(true); };
      acts.appendChild(okBtn);
      bd.style.display = "flex";
    });
  }

  function showPropertiesModal(t) {
    const bd = document.getElementById("modal-backdrop");
    document.getElementById("modal-title").textContent = "Download Properties";
    document.getElementById("modal-body").innerHTML = `
      <div><b>File:</b> ${escapeHtml(t.filename)}</div>
      <div style="margin-top:6px;"><b>Source:</b> ${escapeHtml(t.source_platform)} ${t.media_label ? `(${escapeHtml(t.media_label)})` : ""}</div>
      <div style="margin-top:6px;"><b>URL:</b> ${escapeHtml(t.url)}</div>
      <div style="margin-top:6px;"><b>Path:</b> ${escapeHtml(t.full_path)}</div>
      <div style="margin-top:6px;"><b>Size:</b> ${fmtBytes(t.total_bytes)} (${fmtBytes(t.downloaded_bytes)} downloaded)</div>
      <div style="margin-top:6px;"><b>SHA-256:</b> ${escapeHtml(t.sha256 || "Calculated when complete")}</div>
    `;
    const acts = document.getElementById("modal-actions");
    acts.innerHTML = "";
    const closeBtn = document.createElement("button");
    closeBtn.className = "btn primary";
    closeBtn.textContent = "Close";
    closeBtn.onclick = () => { bd.style.display = "none"; };
    acts.appendChild(closeBtn);
    bd.style.display = "flex";
  }

  init();
})();

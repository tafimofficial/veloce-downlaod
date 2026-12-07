(() => {
  const { invoke, listen, currentLabel, pickFolder, queryParam, fmtBytes, fmtSpeed, fmtEta, escapeHtml, applyThemeFromSettings } = window.VDM;

  const taskId = queryParam("id");
  let task = null;
  let drawerOpen = false;

  async function init() {
    await applyThemeFromSettings();
    task = await invoke("get_task", { id: taskId });
    if (task) {
      renderTask(task);
      const lim = String(task.speed_limit_kbps || 0);
      const limSel = document.getElementById("lim-sel");
      if ([...limSel.options].some((o) => o.value === lim)) limSel.value = lim;
      document.getElementById("comp-action").value = task.completion_action || "None";
    }

    listen("task-updated", (ev) => {
      if (ev.payload && ev.payload.id === taskId) {
        task = ev.payload;
        renderTask(task);
      }
    });
  }

  function renderTask(t) {
    const pct = t.status === "Completed"
      ? 100
      : (t.total_bytes && t.total_bytes > 0 ? Math.min(100, (t.downloaded_bytes / t.total_bytes) * 100) : 0);

    document.title = t.status === "Downloading"
      ? `${pct.toFixed(1)}% • ${t.filename}`
      : `${t.status}: ${t.filename}`;

    document.getElementById("p-name").textContent = t.filename;
    document.getElementById("p-path").textContent = t.full_path;
    document.getElementById("p-path").title = t.full_path;
    document.getElementById("p-pct").textContent = `${pct.toFixed(1)}%`;
    document.getElementById("p-bytes").textContent = t.total_bytes
      ? `${fmtBytes(t.downloaded_bytes)} / ${fmtBytes(t.total_bytes)}`
      : `${fmtBytes(t.downloaded_bytes)} downloaded`;

    const speedPill = document.getElementById("p-speed-pill");
    const statusEl = document.getElementById("p-status");
    const bar = document.getElementById("p-bar");
    const prBtn = document.getElementById("btn-pause-resume");
    const fActive = document.getElementById("footer-active");
    const fDone = document.getElementById("footer-done");

    bar.style.width = `${t.status === "Merging" ? 100 : pct.toFixed(1)}%`;
    bar.className = "pbar-fill";
    speedPill.className = "speed-pill tabular";

    if (t.status === "Downloading") {
      statusEl.textContent = `${t.source_platform}${t.media_label ? " • " + t.media_label : ""} • Receiving data...`;
      statusEl.style.color = "var(--text-muted)";
      speedPill.textContent = fmtSpeed(t.speed_bps);
      document.getElementById("p-eta").textContent = `ETA: ${fmtEta(t.eta_seconds)}`;
      const cap = Math.max(t.active_connections, t.max_connections);
      const boostTag = t.active_connections > t.max_connections ? " (Boost)" : "";
      document.getElementById("p-conns").textContent = `${t.active_connections}/${cap} threads${boostTag}`;
      bar.classList.add("active");
      prBtn.textContent = "Pause";
      prBtn.disabled = false;
      fActive.style.display = "flex";
      fDone.style.display = "none";
    } else if (t.status === "Merging") {
      statusEl.textContent = "Merging Video & Audio via FFmpeg (Lossless)...";
      statusEl.style.color = "#c084fc";
      speedPill.textContent = "Merging";
      bar.classList.add("merging");
      prBtn.disabled = true;
    } else if (t.status === "Paused") {
      statusEl.textContent = "Paused — Click Resume anytime to continue";
      statusEl.style.color = "var(--warning)";
      speedPill.textContent = "Paused";
      document.getElementById("p-eta").textContent = "ETA: —";
      document.getElementById("p-conns").textContent = "0 threads";
      bar.classList.add("paused");
      prBtn.textContent = "Resume";
      prBtn.disabled = false;
      fActive.style.display = "flex";
      fDone.style.display = "none";
    } else if (t.status === "Completed") {
      statusEl.textContent = `Download Complete • Avg ${fmtSpeed(t.avg_speed_bps)}`;
      statusEl.style.color = "#34d399";
      speedPill.textContent = "✓ Complete";
      speedPill.classList.add("done");
      document.getElementById("p-eta").textContent = "Finished";
      document.getElementById("p-conns").textContent = `${t.source_platform}`;
      bar.classList.add("done");
      fActive.style.display = "none";
      fDone.style.display = "flex";
    } else if (t.status === "Error") {
      statusEl.textContent = `Error: ${t.error_message || "Failed"}`;
      statusEl.style.color = "#f87171";
      speedPill.textContent = "Error";
      bar.classList.add("error");
      prBtn.textContent = "Retry";
      prBtn.disabled = false;
      fActive.style.display = "flex";
      fDone.style.display = "none";
    } else {
      statusEl.textContent = t.status;
    }

    drawSegmentsMap(t);
    if (drawerOpen) renderConnTable(t);
  }

  function drawSegmentsMap(t) {
    const canvas = document.getElementById("seg-canvas");
    const ctx = canvas.getContext("2d");
    const w = canvas.width;
    const h = canvas.height;
    ctx.clearRect(0, 0, w, h);

    const total = t.video_bytes || t.total_bytes;
    if (!total || total <= 0) return;

    ctx.fillStyle = t.status === "Completed" ? "#10b981" : "#0284c7";
    for (const [s, e] of (t.completed_ranges || [])) {
      ctx.fillRect((s / total) * w, 0, Math.max(1.5, ((e - s) / total) * w), h);
    }

    for (const seg of (t.segments || [])) {
      if (seg.track === "audio") continue;
      const x1 = (seg.start / total) * w;
      const xCur = (seg.current / total) * w;
      ctx.fillStyle = "#38bdf8";
      ctx.fillRect(x1, 0, Math.max(1.5, xCur - x1), h);
      ctx.fillStyle = "#ffffff";
      ctx.fillRect(xCur, 0, 1.5, h);
    }
  }

  function renderConnTable(t) {
    const tbody = document.getElementById("conn-tbody");
    const segs = t.segments || [];
    if (segs.length === 0) {
      tbody.innerHTML = `<tr><td colspan="5" style="color:var(--text-dim);text-align:center;padding:12px;">${escapeHtml(t.status)}</td></tr>`;
      return;
    }
    tbody.innerHTML = segs.map((s) => `
      <tr>
        <td class="tabular">${s.id}</td>
        <td>${escapeHtml(s.track)}</td>
        <td class="tabular">${fmtBytes(Math.max(0, s.current - s.start))} / ${fmtBytes(Math.max(1, s.end - s.start))}</td>
        <td class="tabular">${fmtSpeed(s.speed_bps)}</td>
        <td>${escapeHtml(s.state)}</td>
      </tr>
    `).join("");
  }

  document.getElementById("btn-toggle-conns").addEventListener("click", () => {
    drawerOpen = !drawerOpen;
    document.getElementById("conn-drawer").style.display = drawerOpen ? "block" : "none";
    document.getElementById("btn-toggle-conns").textContent = drawerOpen ? "Threads ▴" : "Threads ▾";
    if (drawerOpen && task) renderConnTable(task);
  });

  document.getElementById("btn-pause-resume").addEventListener("click", async () => {
    if (!task) return;
    if (task.status === "Downloading" || task.status === "Queued" || task.status === "Probing") {
      await invoke("pause_download", { id: taskId });
    } else {
      await invoke("resume_download", { id: taskId });
    }
  });

  document.getElementById("btn-cancel").addEventListener("click", async () => {
    await invoke("delete_downloads", { ids: [taskId], permanentFromDisk: true });
    await invoke("close_current_window", { label: currentLabel() });
  });

  document.getElementById("btn-change-path").addEventListener("click", async () => {
    if (!task) return;
    const folder = await pickFolder(task.save_dir);
    if (folder) {
      task = await invoke("change_download_path", { id: taskId, newDir: folder, newFilename: null });
      renderTask(task);
    }
  });

  document.getElementById("lim-sel").addEventListener("change", async (e) => {
    const val = parseInt(e.target.value, 10) || 0;
    await invoke("set_task_speed_limit", { id: taskId, kbps: val > 0 ? val : null });
  });

  document.getElementById("comp-action").addEventListener("change", async (e) => {
    await invoke("set_task_completion_action", { id: taskId, action: e.target.value });
  });

  document.getElementById("btn-hide").addEventListener("click", () => {
    invoke("close_current_window", { label: currentLabel() });
  });

  document.getElementById("btn-open").addEventListener("click", async () => {
    if (task) await invoke("open_downloaded_file", { path: task.full_path });
    await invoke("close_current_window", { label: currentLabel() });
  });
  document.getElementById("btn-open-with").addEventListener("click", () => {
    if (task) invoke("open_with_file", { path: task.full_path });
  });
  document.getElementById("btn-open-folder").addEventListener("click", async () => {
    if (task) await invoke("open_downloaded_folder", { path: task.full_path });
    await invoke("close_current_window", { label: currentLabel() });
  });
  document.getElementById("btn-close-done").addEventListener("click", () => {
    invoke("close_current_window", { label: currentLabel() });
  });

  init();
})();

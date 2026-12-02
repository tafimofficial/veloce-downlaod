(() => {
  const { invoke, currentLabel, queryParam, fmtBytes, fmtSpeed, applyThemeFromSettings } = window.VDM;
  const taskId = queryParam("id");
  let task = null;

  async function init() {
    await applyThemeFromSettings();
    task = await invoke("get_task", { id: taskId });
    if (!task) return;
    document.getElementById("c-name").textContent = task.filename;
    document.getElementById("c-path").textContent = task.full_path;
    document.getElementById("c-size").textContent = fmtBytes(task.total_bytes || task.downloaded_bytes);
    document.getElementById("c-speed").textContent = fmtSpeed(task.avg_speed_bps);
    document.getElementById("c-plat").textContent = `${task.source_platform}${task.media_label ? " • " + task.media_label : ""}`;
  }

  document.getElementById("btn-open").addEventListener("click", async () => {
    if (task) await invoke("open_downloaded_file", { path: task.full_path });
    await invoke("close_current_window", { label: currentLabel() });
  });

  document.getElementById("btn-open-with").addEventListener("click", async () => {
    if (task) await invoke("open_with_file", { path: task.full_path });
  });

  document.getElementById("btn-folder").addEventListener("click", async () => {
    if (task) await invoke("open_downloaded_folder", { path: task.full_path });
    await invoke("close_current_window", { label: currentLabel() });
  });

  document.getElementById("btn-close").addEventListener("click", () => {
    invoke("close_current_window", { label: currentLabel() });
  });

  init();
})();

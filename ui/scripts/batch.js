(() => {
  const { invoke, currentLabel, pickFolder, escapeHtml, applyThemeFromSettings } = window.VDM;
  let items = [];

  async function init() {
    const s = await applyThemeFromSettings();
    if (s) document.getElementById("batch-dir").value = s.default_download_dir || "";
  }

  document.getElementById("btn-batch-browse").addEventListener("click", async () => {
    const f = await pickFolder(document.getElementById("batch-dir").value);
    if (f) document.getElementById("batch-dir").value = f;
  });

  document.getElementById("btn-expand").addEventListener("click", async () => {
    const input = document.getElementById("batch-input").value;
    const status = document.getElementById("batch-status");
    status.textContent = "Resolving links...";
    try {
      items = await invoke("expand_batch_urls", { input });
      renderList();
      status.textContent = `Found ${items.length} item(s).`;
    } catch (e) {
      status.textContent = `Error: ${e}`;
    }
  });

  function renderList() {
    const tbody = document.getElementById("batch-tbody");
    document.getElementById("batch-count").textContent = items.length;
    document.getElementById("btn-add-paused").disabled = items.length === 0;
    document.getElementById("btn-start-all").disabled = items.length === 0;

    tbody.innerHTML = items.map((it, idx) => `
      <tr>
        <td><input type="checkbox" class="b-chk" data-idx="${idx}" checked /></td>
        <td title="${escapeHtml(it.title)}">${escapeHtml(it.title)}</td>
        <td title="${escapeHtml(it.url)}" style="color:var(--text-muted);">${escapeHtml(it.url)}</td>
      </tr>
    `).join("");
  }

  document.getElementById("batch-chk-all").addEventListener("change", (e) => {
    document.querySelectorAll(".b-chk").forEach((c) => { c.checked = e.target.checked; });
  });

  async function submitBatch(startNow) {
    const urls = [];
    document.querySelectorAll(".b-chk").forEach((c) => {
      if (c.checked) {
        const it = items[parseInt(c.getAttribute("data-idx"), 10)];
        if (it) urls.push(it.url);
      }
    });
    if (urls.length === 0) return;

    const status = document.getElementById("batch-status");
    status.textContent = `Adding ${urls.length} download(s)...`;
    document.getElementById("btn-start-all").disabled = true;
    document.getElementById("btn-add-paused").disabled = true;

    try {
      await invoke("enqueue_batch_downloads", {
        urls,
        saveDir: document.getElementById("batch-dir").value.trim(),
        startImmediately: startNow
      });
      await invoke("close_current_window", { label: currentLabel() });
    } catch (e) {
      status.textContent = `Error: ${e}`;
      document.getElementById("btn-start-all").disabled = false;
      document.getElementById("btn-add-paused").disabled = false;
    }
  }

  document.getElementById("btn-start-all").addEventListener("click", () => submitBatch(true));
  document.getElementById("btn-add-paused").addEventListener("click", () => submitBatch(false));
  document.getElementById("btn-close").addEventListener("click", () => {
    invoke("close_current_window", { label: currentLabel() });
  });

  init();
})();

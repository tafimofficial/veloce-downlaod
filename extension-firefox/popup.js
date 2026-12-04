function fmtSpeed(bps) {
  if (!bps) return "0 KB/s";
  if (bps > 1048576) return `${(bps / 1048576).toFixed(2)} MB/s`;
  return `${(bps / 1024).toFixed(1)} KB/s`;
}

function safeSendMsg(msg, cb) {
  chrome.runtime.sendMessage(msg, (res) => {
    if (chrome.runtime.lastError) {
      if (cb) cb(null);
      return;
    }
    if (cb) cb(res);
  });
}

document.getElementById("open-app").addEventListener("click", () => {
  safeSendMsg({ type: "OPEN_MAIN" });
});

const toggle = document.getElementById("intercept-toggle");
toggle.addEventListener("change", () => {
  safeSendMsg({ type: "SET_INTERCEPT", enabled: toggle.checked });
});

safeSendMsg({ type: "GET_STATUS" }, (res) => {
  const dot = document.getElementById("dot");
  const st = document.getElementById("status-text");
  if (!res || !res.bridgeOnline) {
    dot.classList.remove("on");
    st.textContent = "Desktop app not detected (Start VeloceDM.exe)";
  } else {
    dot.classList.add("on");
    const active = (res.status.active && res.status.active.length) || 0;
    st.textContent = active > 0
      ? `Connected • ${active} active (${fmtSpeed(res.status.total_speed_bps)})`
      : "Connected • Ready";
  }
  if (res) toggle.checked = !!res.interceptEnabled;
});

chrome.tabs.query({ active: true, currentWindow: true }, (tabs) => {
  if (chrome.runtime.lastError || !tabs || !tabs[0]) return;
  const tab = tabs[0];

  document.getElementById("dl-current-page").addEventListener("click", () => {
    safeSendMsg({
      type: "SEND_URL_TO_VELOCEDM",
      url: tab.url,
      pageUrl: tab.url
    }, () => window.close());
  });

  safeSendMsg({ type: "GET_TAB_MEDIA", tabId: tab.id, pageUrl: tab.url }, (tabInfo) => {
    const targetUrl = (tabInfo && tabInfo.videoPageUrl) || tab.url;
    safeSendMsg({ type: "RESOLVE_PAGE_MEDIA", tabId: tab.id, pageUrl: targetUrl }, (res) => {
      const list = document.getElementById("media-list");
      const opts = (res && res.options && res.options.length > 0) ? res.options : (tabInfo && tabInfo.options) || [];
      if (opts.length === 0) return;
      list.innerHTML = "";
      opts.forEach((opt, idx) => {
        const div = document.createElement("div");
        div.className = "media-item";
        const safe = String(opt.label).replace(/</g, "&lt;");
        div.innerHTML = `<span>${safe}</span><span class="tag">${(opt.ext || "MP4").toUpperCase()}</span>`;
        div.addEventListener("click", () => {
          safeSendMsg({
            type: "DOWNLOAD_MEDIA_OPTION",
            tabId: tab.id,
            pageUrl: targetUrl,
            title: (res && res.title) || (tabInfo && tabInfo.title) || tab.title,
            platform: (res && res.platform) || (tabInfo && tabInfo.platform),
            option: opt,
            selectedIdx: idx,
            instantStart: true
          }, () => window.close());
        });
        list.appendChild(div);
      });
    });
  });
});

// Renders the floating IDM-style "Download this video" panel over active HTML5 videos (YouTube, Facebook, etc.)
(function () {
  if (window.__veloceUiInjected) return;
  window.__veloceUiInjected = true;

  let currentMedia = {
    platform: "Web",
    title: document.title || "Video",
    pageUrl: location.href,
    videoPageUrl: location.href,
    activeVideoId: null,
    options: []
  };

  let panelHost = null;
  let dropdownOpen = false;
  let dismissedUntil = 0;
  let lastVideoEl = null;
  let pollTimer = null;

  function isContextValid() {
    try {
      return !!(typeof chrome !== "undefined" && chrome.runtime && chrome.runtime.id);
    } catch {
      return false;
    }
  }

  function cleanupInvalidated() {
    if (pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
    if (panelHost && panelHost.parentNode) {
      panelHost.parentNode.removeChild(panelHost);
      panelHost = null;
    }
  }

  function safeSendMessage(msg, cb) {
    if (!isContextValid()) {
      cleanupInvalidated();
      return;
    }
    try {
      chrome.runtime.sendMessage(msg, (res) => {
        try {
          if (!isContextValid() || chrome.runtime.lastError) return;
          if (cb) cb(res);
        } catch {}
      });
    } catch {
      cleanupInvalidated();
    }
  }

  window.addEventListener("message", (ev) => {
    if (ev.source !== window || !ev.data || ev.data.source !== "VELOCEDM_PAGE") return;
    safeSendMessage({
      type: "PAGE_MEDIA_METADATA",
      platform: ev.data.platform,
      activeVideoId: ev.data.activeVideoId || null,
      videoPageUrl: ev.data.videoPageUrl || ev.data.pageUrl || location.href,
      title: ev.data.title,
      pageUrl: ev.data.pageUrl,
      thumbnailUrl: ev.data.thumbnailUrl,
      formats: ev.data.formats || []
    });
  });

  if (isContextValid()) {
    try {
      chrome.runtime.onMessage.addListener((msg) => {
        if (!msg || msg.type !== "VELOCEDM_MEDIA_UPDATE") return;
        currentMedia = {
          platform: msg.platform || "Web",
          title: msg.title || document.title,
          pageUrl: msg.pageUrl || location.href,
          videoPageUrl: msg.videoPageUrl || msg.pageUrl || location.href,
          activeVideoId: msg.activeVideoId || null,
          options: Array.isArray(msg.options) ? msg.options : []
        };
        renderPanelIfVideoVisible();
      });
    } catch {}
  }

  function findLargestVisibleVideo() {
    const videos = Array.from(document.querySelectorAll("video"));
    const vh = window.innerHeight || 800;
    let best = null;
    let bestScore = -1;
    for (const v of videos) {
      const rect = v.getBoundingClientRect();
      if (rect.width < 220 || rect.height < 140) continue;
      if (rect.bottom < 0 || rect.top > vh) continue;
      const visH = Math.min(rect.bottom, vh) - Math.max(rect.top, 0);
      const area = rect.width * Math.max(0, visH);
      const isPlaying = !v.paused && !v.ended && v.readyState >= 2;
      const centerDist = Math.abs((rect.top + rect.bottom) / 2 - vh / 2);
      const score = (isPlaying ? 1e9 : 0) + area - centerDist * 200;
      if (score > bestScore) {
        bestScore = score;
        best = { el: v, rect };
      }
    }
    return best;
  }

  function ensureHost() {
    if (panelHost && document.body && document.body.contains(panelHost)) return panelHost;
    panelHost = document.createElement("div");
    panelHost.id = "velocedm-floating-host";
    panelHost.style.cssText = "position:fixed;z-index:2147483647;pointer-events:auto;";
    const shadow = panelHost.attachShadow({ mode: "open" });
    shadow.innerHTML = `
      <style>
        .vdm-wrap { font-family: 'Segoe UI', system-ui, sans-serif; font-size: 12px; color: #f8fafc; user-select: none; }
        .vdm-bar {
          display: flex; align-items: center; gap: 6px;
          background: linear-gradient(135deg, rgba(15,23,42,0.95), rgba(30,41,59,0.95));
          border: 1px solid rgba(56,189,248,0.55);
          border-radius: 8px; padding: 5px 9px;
          box-shadow: 0 8px 24px rgba(0,0,0,0.45);
          backdrop-filter: blur(8px);
          cursor: pointer; transition: transform 0.12s ease, border-color 0.15s;
        }
        .vdm-bar:hover { border-color: #38bdf8; transform: translateY(-1px); }
        .vdm-badge {
          width: 18px; height: 18px; border-radius: 4px;
          background: linear-gradient(135deg, #0ea5e9, #2563eb);
          display: flex; align-items: center; justify-content: center;
          font-weight: 800; font-size: 11px; color: #fff;
        }
        .vdm-label { font-weight: 600; letter-spacing: 0.2px; white-space: nowrap; }
        .vdm-caret { opacity: 0.8; font-size: 10px; margin-left: 2px; }
        .vdm-close {
          margin-left: 4px; opacity: 0.65; border: none; background: transparent;
          color: #cbd5e1; cursor: pointer; padding: 0 3px; font-size: 13px; line-height: 1;
        }
        .vdm-close:hover { opacity: 1; color: #f87171; }
        .vdm-menu {
          margin-top: 6px; min-width: 285px; max-width: 350px; max-height: 300px; overflow-y: auto;
          background: rgba(15, 23, 42, 0.98); border: 1px solid rgba(56,189,248,0.45);
          border-radius: 9px; box-shadow: 0 12px 32px rgba(0,0,0,0.6); padding: 6px;
        }
        .vdm-menu-head {
          font-size: 11px; color: #94a3b8; padding: 4px 8px 6px; border-bottom: 1px solid rgba(148,163,184,0.18);
          white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
        }
        .vdm-item {
          display: flex; align-items: center; justify-content: space-between; gap: 8px;
          padding: 7px 9px; border-radius: 6px; cursor: pointer; color: #e2e8f0;
          transition: background 0.1s;
        }
        .vdm-item:hover { background: rgba(14, 165, 233, 0.22); color: #fff; }
        .vdm-tag {
          font-size: 10px; font-weight: 700; padding: 2px 5px; border-radius: 4px;
          background: rgba(14,165,233,0.2); color: #38bdf8; text-transform: uppercase;
        }
      </style>
      <div class="vdm-wrap">
        <div class="vdm-bar" id="vdm-btn">
          <div class="vdm-badge">↓</div>
          <span class="vdm-label" id="vdm-title">Download this video</span>
          <span class="vdm-caret">▾</span>
          <button class="vdm-close" id="vdm-hide" title="Hide panel">×</button>
        </div>
        <div class="vdm-menu" id="vdm-menu" style="display:none;"></div>
      </div>
    `;

    shadow.getElementById("vdm-btn").addEventListener("click", (e) => {
      if (e.target.id === "vdm-hide") return;
      dropdownOpen = !dropdownOpen;
      renderMenu();
      if (dropdownOpen) {
        const targetPage = currentMedia.videoPageUrl || location.href;
        safeSendMessage({ type: "RESOLVE_PAGE_MEDIA", pageUrl: targetPage }, (res) => {
          if (!res) return;
          if (Array.isArray(res.options) && res.options.length > 0) {
            currentMedia.options = res.options;
            if (res.title) currentMedia.title = res.title;
            if (res.platform) currentMedia.platform = res.platform;
            if (dropdownOpen) renderMenu();
          }
        });
      }
    });

    shadow.getElementById("vdm-hide").addEventListener("click", (e) => {
      e.stopPropagation();
      dismissedUntil = Date.now() + 20000;
      dropdownOpen = false;
      panelHost.style.display = "none";
    });

    (document.body || document.documentElement).appendChild(panelHost);
    return panelHost;
  }

  function renderMenu() {
    if (!panelHost) return;
    const shadow = panelHost.shadowRoot;
    const menu = shadow.getElementById("vdm-menu");
    if (!dropdownOpen) {
      menu.style.display = "none";
      return;
    }
    menu.style.display = "block";
    const opts = Array.isArray(currentMedia.options) ? currentMedia.options : [];
    const safeTitle = (currentMedia.title || document.title || "Video").replace(/</g, "&lt;");

    let html = `<div class="vdm-menu-head" title="${safeTitle}">${currentMedia.platform}: ${safeTitle}</div>`;
    if (opts.length === 0) {
      html += `<div class="vdm-item" data-idx="-1"><span>Resolving best qualities... (Click to Download Best)</span><span class="vdm-tag">FAST</span></div>`;
    } else {
      opts.forEach((o, i) => {
        const badge = o.needs_merge ? "MERGE" : (o.ext || "MP4").toUpperCase();
        html += `<div class="vdm-item" data-idx="${i}"><span>${String(o.label).replace(/</g, "&lt;")}</span><span class="vdm-tag">${badge}</span></div>`;
      });
    }
    menu.innerHTML = html;

    menu.querySelectorAll(".vdm-item").forEach((el) => {
      el.addEventListener("click", (e) => {
        e.stopPropagation();
        const idx = parseInt(el.getAttribute("data-idx"), 10);
        dropdownOpen = false;
        renderMenu();
        const targetPage = currentMedia.videoPageUrl || location.href;
        if (idx < 0) {
          safeSendMessage({
            type: "SEND_URL_TO_VELOCEDM",
            url: targetPage,
            pageUrl: targetPage
          });
        } else {
          const chosen = opts[idx];
          safeSendMessage({
            type: "DOWNLOAD_MEDIA_OPTION",
            pageUrl: targetPage,
            title: currentMedia.title || document.title,
            platform: currentMedia.platform,
            option: chosen,
            selectedIdx: idx,
            instantStart: true
          });
        }
      });
    });
  }

  function renderPanelIfVideoVisible() {
    if (!isContextValid()) {
      cleanupInvalidated();
      return;
    }
    if (Date.now() < dismissedUntil) return;
    const vid = findLargestVisibleVideo();
    if (vid && lastVideoEl && vid.el !== lastVideoEl) {
      dropdownOpen = false;
    }
    if (vid) lastVideoEl = vid.el;

    const isMediaSite =
      location.hostname.includes("youtube.com") ||
      location.hostname.includes("facebook.com");
    const opts = Array.isArray(currentMedia.options) ? currentMedia.options : [];

    if (!vid || (!isMediaSite && opts.length === 0)) {
      if (panelHost && !dropdownOpen) panelHost.style.display = "none";
      return;
    }

    const host = ensureHost();
    host.style.display = "block";
    const top = Math.max(8, vid.rect.top + 10);
    const left = Math.max(8, Math.min(window.innerWidth - 230, vid.rect.right - 200));
    host.style.top = `${top}px`;
    host.style.left = `${left}px`;

    const shadow = host.shadowRoot;
    const lbl = shadow.getElementById("vdm-title");
    lbl.textContent = opts.length > 0 ? `Download Video (${opts.length})` : "Download this video";
    if (dropdownOpen) renderMenu();
  }

  pollTimer = setInterval(() => {
    safeSendMessage({ type: "GET_TAB_MEDIA", pageUrl: location.href }, (res) => {
      if (!res) return;
      currentMedia = {
        platform: res.platform || "Web",
        title: res.title || document.title,
        pageUrl: res.pageUrl || location.href,
        videoPageUrl: res.videoPageUrl || res.pageUrl || location.href,
        activeVideoId: res.activeVideoId || null,
        options: Array.isArray(res.options) ? res.options : []
      };
      renderPanelIfVideoVisible();
    });
  }, 1500);

  window.addEventListener("scroll", renderPanelIfVideoVisible, { passive: true });
  window.addEventListener("resize", renderPanelIfVideoVisible, { passive: true });
})();

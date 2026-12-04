const BRIDGE_HTTP = "http://127.0.0.1:47890";
const extApi = typeof browser !== "undefined" ? browser : chrome;
const actionApi = extApi.action || extApi.browserAction;

let bridgeOnline = false;
let interceptEnabled = true;
let latestBridgeStatus = { active: [], total_speed_bps: 0, total_tasks: 0, intercept: true };

const tabMedia = new Map();
const recentInterceptedUrls = new Map();
const notifyTimers = new Map();

function storageGet(keys) {
  try {
    const res = extApi.storage.local.get(keys);
    if (res && typeof res.then === "function") return res;
  } catch {}
  return new Promise((resolve) => chrome.storage.local.get(keys, resolve));
}

function removeAllMenus() {
  return new Promise((resolve) => {
    try {
      const res = extApi.contextMenus.removeAll();
      if (res && typeof res.then === "function") {
        res.then(resolve, resolve);
        return;
      }
    } catch {}
    try {
      chrome.contextMenus.removeAll(resolve);
    } catch {
      resolve();
    }
  });
}

function sendTabMsgSafe(tabId, payload) {
  try {
    const res = extApi.tabs.sendMessage(tabId, payload);
    if (res && typeof res.catch === "function") {
      res.catch(() => {});
      return;
    }
  } catch {}
  try {
    chrome.tabs.sendMessage(tabId, payload, () => {
      void chrome.runtime.lastError;
    });
  } catch {}
}

storageGet(["interceptEnabled"]).then((res) => {
  if (res && typeof res.interceptEnabled === "boolean") {
    interceptEnabled = res.interceptEnabled;
  }
}).catch(() => {});

function getTabBucket(tabId) {
  if (!tabMedia.has(tabId)) {
    tabMedia.set(tabId, {
      pageUrl: "",
      videoPageUrl: "",
      activeVideoId: null,
      title: "",
      platform: "Web",
      thumbnailUrl: null,
      videoStreams: new Map(),
      audioStreams: new Map(),
      pageFormats: [],
      resolvedFormats: [],
      resolvedForUrl: "",
      directVideos: new Map(),
      updatedAt: Date.now()
    });
  }
  return tabMedia.get(tabId);
}

// Quiet HTTP health check ONLY on demand (never creates noisy WebSocket ERR_CONNECTION_REFUSED errors!)
async function checkBridgeHealth() {
  try {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 1200);
    const r = await fetch(`${BRIDGE_HTTP}/health`, {
      method: "GET",
      signal: controller.signal
    });
    clearTimeout(timer);
    if (r.ok) {
      const j = await r.json();
      bridgeOnline = !!j.ok;
      latestBridgeStatus.active = new Array(j.active_count || 0);
      latestBridgeStatus.total_speed_bps = j.total_speed_bps || 0;
      latestBridgeStatus.intercept = j.intercept_enabled;
      updateBadge();
      return true;
    }
  } catch {}
  bridgeOnline = false;
  updateBadge();
  return false;
}

function updateBadge() {
  if (!actionApi) return;
  if (!bridgeOnline) {
    actionApi.setBadgeText({ text: "" });
    return;
  }
  const activeCount = (latestBridgeStatus.active && latestBridgeStatus.active.length) || 0;
  if (activeCount > 0) {
    actionApi.setBadgeText({ text: String(activeCount) });
    actionApi.setBadgeBackgroundColor({ color: "#0ea5e9" });
  } else {
    actionApi.setBadgeText({ text: interceptEnabled ? "ON" : "" });
    actionApi.setBadgeBackgroundColor({ color: "#10b981" });
  }
}

async function recreateContextMenus() {
  try {
    await removeAllMenus();
    extApi.contextMenus.create({
      id: "velocedm-download-link",
      title: "Download with VeloceDM",
      contexts: ["link", "video", "audio", "image"]
    });
    extApi.contextMenus.create({
      id: "velocedm-download-page",
      title: "Download Page Video with VeloceDM",
      contexts: ["page"]
    });
  } catch {}
}

// Context Menu (registered cleanly on install and browser startup for Chrome, Edge, Brave, Opera, and Firefox)
extApi.runtime.onInstalled.addListener(() => {
  recreateContextMenus();
});
if (extApi.runtime.onStartup) {
  extApi.runtime.onStartup.addListener(() => {
    recreateContextMenus();
  });
}

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  const targetUrl = info.linkUrl || info.srcUrl || info.pageUrl;
  if (!targetUrl) return;
  const cookies = await getCookieHeader(targetUrl);
  await sendIntercept({
    url: targetUrl,
    page_url: info.pageUrl || (tab && tab.url) || null,
    referer: info.pageUrl || (tab && tab.url) || null,
    user_agent: navigator.userAgent,
    cookies
  });
});

async function getCookieHeader(targetUrl) {
  try {
    const cookies = await extApi.cookies.getAll({ url: targetUrl });
    if (!cookies || !cookies.length) return "";
    return cookies.map((c) => `${c.name}=${c.value}`).join("; ");
  } catch {
    return "";
  }
}

async function sendIntercept(payload) {
  try {
    const resp = await fetch(`${BRIDGE_HTTP}/api/intercept`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload)
    });
    if (resp.ok) {
      bridgeOnline = true;
      updateBadge();
    }
    return resp.ok;
  } catch {
    bridgeOnline = false;
    return false;
  }
}

// Intercept Chrome/Edge file downloads and start immediately in VeloceDM!
chrome.downloads.onCreated.addListener(async (item) => {
  if (!interceptEnabled) return;
  const url = item.finalUrl || item.url || "";
  if (!url.startsWith("http://") && !url.startsWith("https://")) return;
  if (url.startsWith(BRIDGE_HTTP)) return;

  const now = Date.now();
  if (recentInterceptedUrls.has(url) && now - recentInterceptedUrls.get(url) < 2500) {
    return;
  }

  const healthy = await checkBridgeHealth();
  if (!healthy || latestBridgeStatus.intercept === false) return;

  recentInterceptedUrls.set(url, now);
  try {
    await extApi.downloads.cancel(item.id);
    await extApi.downloads.erase({ id: item.id });
  } catch {}

  const cookies = await getCookieHeader(url);
  let filename = item.filename ? item.filename.split(/[\\/]/).pop() : null;
  if (!filename || filename.length === 0) filename = null;

  await sendIntercept({
    url,
    filename,
    page_url: item.referrer || null,
    referer: item.referrer || null,
    user_agent: navigator.userAgent,
    cookies,
    file_size: item.fileSize > 0 ? item.fileSize : null
  });
});

// IDM-style Network Media Sniffer
chrome.webRequest.onBeforeSendHeaders.addListener(
  (details) => {
    if (details.tabId < 0) return;
    const url = details.url || "";
    const low = url.toLowerCase();

    const headersObj = {};
    if (details.requestHeaders) {
      for (const h of details.requestHeaders) {
        if (h.name && h.value) headersObj[h.name] = h.value;
      }
    }

    if (low.includes("googlevideo.com/videoplayback")) {
      try {
        const u = new URL(url);
        if (u.searchParams.get("sabr") === "1" || u.searchParams.get("ump") === "1") return;
        const itag = u.searchParams.get("itag") || "0";
        const mime = decodeURIComponent(u.searchParams.get("mime") || "");
        const clen = parseInt(u.searchParams.get("clen") || "0", 10) || null;
        u.searchParams.delete("range");
        u.searchParams.delete("rn");
        u.searchParams.delete("rbuf");
        const cleanUrl = u.toString();

        const bucket = getTabBucket(details.tabId);
        bucket.platform = "YouTube";
        bucket.updatedAt = Date.now();

        if (mime.startsWith("audio/")) {
          const isM4a = mime.includes("audio/mp4");
          bucket.audioStreams.set(itag, {
            url: cleanUrl,
            mime,
            itag,
            bytes: clen,
            isM4a,
            bitrate: isM4a ? 128000 : 160000,
            headers: {
              "User-Agent": headersObj["User-Agent"] || navigator.userAgent,
              Referer: "https://www.youtube.com/"
            }
          });
        } else if (mime.startsWith("video/")) {
          const isMp4 = mime.includes("video/mp4");
          bucket.videoStreams.set(itag, {
            url: cleanUrl,
            mime,
            itag,
            label: itagToLabel(itag, mime),
            ext: isMp4 ? "mp4" : "mkv",
            bytes: clen,
            rank: itagToRank(itag),
            headers: {
              "User-Agent": headersObj["User-Agent"] || navigator.userAgent,
              Referer: "https://www.youtube.com/"
            }
          });
        }
        notifyTabPanel(details.tabId);
      } catch {}
      return;
    }

    if (low.includes("fbcdn.net") && (low.includes(".mp4") || low.includes("mime_type=video") || low.includes("mime_type=audio"))) {
      try {
        const u = new URL(url);
        u.searchParams.delete("bytestart");
        u.searchParams.delete("byteend");
        const cleanUrl = u.toString();
        const bucket = getTabBucket(details.tabId);
        bucket.platform = "Facebook";
        bucket.updatedAt = Date.now();

        const efg = u.searchParams.get("efg") || "";
        let isAudio = low.includes("audio") || efg.includes("audio");
        let efgAssetId = null;
        try {
          if (efg) {
            const decoded = atob(efg.replace(/-/g, "+").replace(/_/g, "/"));
            if (decoded.includes("audio")) isAudio = true;
            const parsedEfg = JSON.parse(decoded);
            if (parsedEfg && parsedEfg.xpv_asset_id) {
              efgAssetId = String(parsedEfg.xpv_asset_id);
            }
          }
        } catch {}

        // Ignore background-preloaded feed videos that don't match the currently watched Facebook video ID!
        if (bucket.activeVideoId && efgAssetId && efgAssetId !== String(bucket.activeVideoId)) {
          return;
        }

        // Keep ONLY the single active Facebook video/audio stream instead of accumulating all preloaded feed videos
        if (isAudio) {
          bucket.audioStreams.set("fb_active_audio", {
            url: cleanUrl,
            mime: "audio/mp4",
            itag: "fb_audio",
            bytes: null,
            isM4a: true,
            bitrate: 128000,
            headers: {
              "User-Agent": headersObj["User-Agent"] || navigator.userAgent,
              Referer: "https://www.facebook.com/"
            }
          });
        } else {
          bucket.directVideos.set("fb_active_video", {
            id: "fb_net_active",
            label: "Facebook Video (Sniffed MP4)",
            video_url: cleanUrl,
            audio_url: null,
            ext: "mp4",
            rank: 720,
            headers: {
              "User-Agent": headersObj["User-Agent"] || navigator.userAgent,
              Referer: "https://www.facebook.com/"
            }
          });
        }
        notifyTabPanel(details.tabId);
      } catch {}
      return;
    }

    const cleanPath = low.split("?")[0];
    if (
      cleanPath.endsWith(".m3u8") ||
      cleanPath.endsWith(".mp4") ||
      cleanPath.endsWith(".webm") ||
      cleanPath.endsWith(".m4a") ||
      cleanPath.endsWith(".mp3")
    ) {
      if (low.includes("googlevideo.com") || low.includes("fbcdn.net")) return;
      const bucket = getTabBucket(details.tabId);
      bucket.updatedAt = Date.now();
      const isHls = cleanPath.endsWith(".m3u8");
      const ext = isHls ? "mp4" : cleanPath.split(".").pop();
      const filePart = cleanPath.split("/").pop() || "video";
      bucket.directVideos.set(url.split("?")[0], {
        id: "web_" + bucket.directVideos.size,
        label: isHls ? `HLS Video (${filePart})` : `${ext.toUpperCase()} (${filePart})`,
        video_url: url,
        audio_url: null,
        hls_url: isHls ? url : null,
        ext,
        rank: isHls ? 800 : 600,
        headers: {
          "User-Agent": headersObj["User-Agent"] || navigator.userAgent,
          Referer: headersObj["Referer"] || bucket.pageUrl || ""
        }
      });
      notifyTabPanel(details.tabId);
    }
  },
  { urls: ["<all_urls>"] },
  ["requestHeaders"]
);

chrome.tabs.onUpdated.addListener((tabId, changeInfo, tab) => {
  if (changeInfo.url) {
    tabMedia.delete(tabId);
    const b = getTabBucket(tabId);
    b.pageUrl = changeInfo.url;
    b.title = tab.title || "";
    b.platform = detectPlatform(changeInfo.url);
  } else if (changeInfo.title && tabMedia.has(tabId)) {
    tabMedia.get(tabId).title = changeInfo.title;
  }
});

chrome.tabs.onRemoved.addListener((tabId) => {
  tabMedia.delete(tabId);
  const t = notifyTimers.get(tabId);
  if (t) {
    clearTimeout(t);
    notifyTimers.delete(tabId);
  }
});

function detectPlatform(url) {
  const l = (url || "").toLowerCase();
  if (l.includes("youtube.com") || l.includes("youtu.be")) return "YouTube";
  if (l.includes("facebook.com") || l.includes("fb.watch")) return "Facebook";
  if (l.includes("drive.google.com")) return "Google Drive";
  if (l.includes("github.com")) return "GitHub";
  return "Web";
}

function buildOptionsForTab(tabId) {
  const bucket = tabMedia.get(tabId);
  if (!bucket) return [];
  const matchUrl = bucket.videoPageUrl || bucket.pageUrl;
  if (
    bucket.resolvedFormats &&
    bucket.resolvedFormats.length > 0 &&
    (bucket.resolvedForUrl === matchUrl || bucket.resolvedForUrl === bucket.pageUrl)
  ) {
    return bucket.resolvedFormats;
  }

  const options = [];
  const seenIds = new Set();

  const audios = Array.from(bucket.audioStreams.values());
  const bestM4a = audios.find((a) => a.isM4a) || audios[0] || null;
  const bestOpus = audios.find((a) => !a.isM4a) || audios[0] || null;

  for (const v of bucket.videoStreams.values()) {
    const isMp4 = v.ext === "mp4";
    const audio = isMp4 ? bestM4a || bestOpus : bestOpus || bestM4a;
    const ext = isMp4 && audio && audio.isM4a ? "mp4" : audio ? "mkv" : v.ext;
    const total = v.bytes && audio && audio.bytes ? v.bytes + audio.bytes : v.bytes;
    const sizeStr = total ? ` ~${(total / 1048576).toFixed(1)} MB` : "";
    options.push({
      id: `sniff_${v.itag}`,
      label: `${v.label} ${ext.toUpperCase()}${sizeStr}`,
      video_url: v.url,
      audio_url: audio ? audio.url : null,
      hls_url: null,
      ext,
      total_bytes: total || null,
      video_bytes: v.bytes || null,
      audio_bytes: audio ? audio.bytes : null,
      needs_merge: !!audio,
      transcode_mp3: false,
      headers: v.headers || {},
      quality_rank: (v.rank || 500) + 50
    });
    seenIds.add(String(v.itag));
  }

  for (const pf of bucket.pageFormats) {
    if (pf.itag && seenIds.has(String(pf.itag))) continue;
    options.push(pf);
  }

  // On Facebook, if we already extracted the exact watched video's HD/SD URLs from its Fiber/JSON,
  // don't pollute the dropdown with background-preloaded fbcdn network chunks!
  if (!(bucket.platform === "Facebook" && bucket.pageFormats.length > 0)) {
    for (const dv of bucket.directVideos.values()) {
      const audio = bucket.platform === "Facebook" ? bestM4a : null;
      options.push({
        id: dv.id,
        label: audio ? `${dv.label} + Audio Merge` : dv.label,
        video_url: dv.video_url,
        audio_url: dv.audio_url || (audio ? audio.url : null),
        hls_url: dv.hls_url || null,
        ext: dv.ext || "mp4",
        total_bytes: null,
        video_bytes: null,
        audio_bytes: null,
        needs_merge: !!(dv.audio_url || audio),
        transcode_mp3: false,
        headers: dv.headers || {},
        quality_rank: dv.rank || 500
      });
    }
  }

  if (bestM4a) {
    options.push({
      id: "sniff_audio_m4a",
      label: "Audio Only (M4A)",
      video_url: bestM4a.url,
      audio_url: null,
      hls_url: null,
      ext: "m4a",
      total_bytes: bestM4a.bytes || null,
      video_bytes: bestM4a.bytes || null,
      audio_bytes: null,
      needs_merge: false,
      transcode_mp3: false,
      headers: bestM4a.headers || {},
      quality_rank: 5
    });
    options.push({
      id: "sniff_audio_mp3",
      label: "Audio Only (MP3 320k)",
      video_url: bestM4a.url,
      audio_url: null,
      hls_url: null,
      ext: "mp3",
      total_bytes: bestM4a.bytes || null,
      video_bytes: bestM4a.bytes || null,
      audio_bytes: null,
      needs_merge: false,
      transcode_mp3: true,
      headers: bestM4a.headers || {},
      quality_rank: 4
    });
  }

  options.sort((a, b) => (b.quality_rank || 0) - (a.quality_rank || 0));
  return options;
}

function notifyTabPanel(tabId) {
  const prevTimer = notifyTimers.get(tabId);
  if (prevTimer) clearTimeout(prevTimer);
  const timer = setTimeout(() => {
    notifyTimers.delete(tabId);
    const bucket = tabMedia.get(tabId);
    if (!bucket) return;
    const options = buildOptionsForTab(tabId);
    sendTabMsgSafe(tabId, {
      type: "VELOCEDM_MEDIA_UPDATE",
      platform: bucket.platform,
      title: bucket.title,
      pageUrl: bucket.pageUrl,
      videoPageUrl: bucket.videoPageUrl || bucket.pageUrl,
      activeVideoId: bucket.activeVideoId || null,
      options
    });
  }, 220);
  notifyTimers.set(tabId, timer);
}

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  const tabId = msg.tabId || (sender.tab && sender.tab.id);

  if (msg.type === "PAGE_MEDIA_METADATA" && tabId >= 0) {
    const bucket = getTabBucket(tabId);
    const nextVidId = msg.activeVideoId || null;
    if (nextVidId && bucket.activeVideoId && nextVidId !== bucket.activeVideoId) {
      // User switched to a new video in the feed/Reels -> clear previous video's streams!
      bucket.pageFormats = [];
      bucket.resolvedFormats = [];
      bucket.resolvedForUrl = "";
      bucket.directVideos.clear();
      bucket.audioStreams.clear();
      bucket.videoStreams.clear();
    }
    if (nextVidId) bucket.activeVideoId = nextVidId;
    if (msg.videoPageUrl) bucket.videoPageUrl = msg.videoPageUrl;
    if (msg.pageUrl) bucket.pageUrl = msg.pageUrl;
    if (msg.title) bucket.title = msg.title;
    if (msg.platform) bucket.platform = msg.platform;
    if (msg.thumbnailUrl) bucket.thumbnailUrl = msg.thumbnailUrl;
    if (Array.isArray(msg.formats) && msg.formats.length > 0) {
      bucket.pageFormats = msg.formats;
    }
    notifyTabPanel(tabId);
    sendResponse({ ok: true });
    return true;
  }

  if (msg.type === "GET_TAB_MEDIA" && tabId >= 0) {
    const bucket = getTabBucket(tabId);
    const options = buildOptionsForTab(tabId);
    sendResponse({
      platform: bucket ? bucket.platform : detectPlatform(msg.pageUrl || ""),
      title: (bucket && bucket.title) || "",
      pageUrl: (bucket && bucket.pageUrl) || msg.pageUrl || "",
      videoPageUrl: (bucket && bucket.videoPageUrl) || (bucket && bucket.pageUrl) || msg.pageUrl || "",
      activeVideoId: (bucket && bucket.activeVideoId) || null,
      options
    });
    return true;
  }

  if (msg.type === "RESOLVE_PAGE_MEDIA" && tabId >= 0) {
    (async () => {
      const pageUrl = msg.pageUrl || "";
      const bucket = getTabBucket(tabId);
      if (bucket.resolvedForUrl === pageUrl && bucket.resolvedFormats.length > 0) {
        sendResponse({ ok: true, title: bucket.title, platform: bucket.platform, options: bucket.resolvedFormats });
        return;
      }
      const cookies = await getCookieHeader(pageUrl);
      const r = await fetch(`${BRIDGE_HTTP}/api/media/resolve`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ page_url: pageUrl, cookies, user_agent: navigator.userAgent })
      });
      if (!r.ok) {
        sendResponse({ ok: false, options: buildOptionsForTab(tabId) });
        return;
      }
      const data = await r.json();
      if (data.ok && Array.isArray(data.options) && data.options.length > 0) {
        if (!bucket.pageUrl) bucket.pageUrl = pageUrl;
        bucket.title = data.title || bucket.title;
        bucket.platform = data.platform || bucket.platform;
        bucket.resolvedFormats = data.options;
        bucket.resolvedForUrl = pageUrl;
        bridgeOnline = true;
        sendResponse({ ok: true, title: bucket.title, platform: bucket.platform, options: bucket.resolvedFormats });
      } else {
        sendResponse({ ok: false, options: buildOptionsForTab(tabId) });
      }
    })().catch(() => sendResponse({ ok: false, options: buildOptionsForTab(tabId) }));
    return true;
  }

  if (msg.type === "DOWNLOAD_MEDIA_OPTION") {
    (async () => {
      const bucket = tabId >= 0 ? tabMedia.get(tabId) : null;
      const pageUrl = msg.pageUrl || (bucket && bucket.pageUrl) || "";
      const title = msg.title || (bucket && bucket.title) || "video";
      const cookies = await getCookieHeader(pageUrl);
      const allOptions = tabId >= 0 ? buildOptionsForTab(tabId) : [msg.option];

      const resp = await fetch(`${BRIDGE_HTTP}/api/media/download`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          page_url: pageUrl,
          title,
          platform: msg.platform || (bucket && bucket.platform) || "Web",
          thumbnail_url: (bucket && bucket.thumbnailUrl) || null,
          option: msg.option,
          all_options: allOptions,
          selected_idx: msg.selectedIdx || 0,
          cookies,
          user_agent: navigator.userAgent,
          referer: pageUrl,
          instant_start: true
        })
      });
      const json = await resp.json().catch(() => ({ ok: resp.ok }));
      sendResponse(json);
    })().catch((e) => sendResponse({ ok: false, error: String(e) }));
    return true;
  }

  if (msg.type === "GET_STATUS") {
    checkBridgeHealth().then(() => {
      sendResponse({
        bridgeOnline,
        interceptEnabled,
        status: latestBridgeStatus
      });
    });
    return true;
  }

  if (msg.type === "SET_INTERCEPT") {
    interceptEnabled = !!msg.enabled;
    try {
      const p = extApi.storage.local.set({ interceptEnabled });
      if (p && typeof p.catch === "function") p.catch(() => {});
    } catch {}
    updateBadge();
    sendResponse({ ok: true, interceptEnabled });
    return true;
  }

  if (msg.type === "OPEN_MAIN") {
    fetch(`${BRIDGE_HTTP}/api/open-main`, { method: "POST" }).catch(() => {});
    sendResponse({ ok: true });
    return true;
  }

  if (msg.type === "SEND_URL_TO_VELOCEDM") {
    (async () => {
      const cookies = await getCookieHeader(msg.url);
      const ok = await sendIntercept({
        url: msg.url,
        page_url: msg.pageUrl || msg.url,
        referer: msg.pageUrl || msg.url,
        user_agent: navigator.userAgent,
        cookies,
        silent_start: true
      });
      sendResponse({ ok });
    })();
    return true;
  }
});

function itagToLabel(itag, mime) {
  const map = {
    "18": "360p",
    "22": "720p HD",
    "133": "240p",
    "134": "360p",
    "135": "480p",
    "136": "720p HD",
    "137": "1080p Full HD",
    "298": "720p60 HD",
    "299": "1080p60 Full HD",
    "242": "240p",
    "243": "360p",
    "244": "480p",
    "247": "720p HD",
    "248": "1080p Full HD",
    "271": "1440p 2K",
    "302": "720p60 HD",
    "303": "1080p60 Full HD",
    "308": "1440p60 2K",
    "313": "2160p 4K",
    "315": "2160p60 4K",
    "394": "144p AV1",
    "395": "240p AV1",
    "396": "360p AV1",
    "397": "480p AV1",
    "398": "720p60 AV1",
    "399": "1080p60 AV1",
    "400": "1440p60 2K AV1",
    "401": "2160p60 4K AV1"
  };
  return map[String(itag)] || (mime.includes("mp4") ? "Video MP4" : "Video");
}

function itagToRank(itag) {
  const map = {
    "315": 2160, "313": 2150, "401": 2140,
    "308": 1440, "271": 1430, "400": 1420,
    "299": 1090, "137": 1080, "303": 1070, "248": 1060, "399": 1050,
    "298": 730, "136": 720, "302": 710, "247": 700, "398": 690, "22": 680,
    "135": 480, "244": 470, "397": 460,
    "134": 360, "243": 350, "18": 340
  };
  return map[String(itag)] || 400;
}

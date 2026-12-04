// Runs in MAIN world at document_start to inspect YouTube & ONLY the currently watched Facebook video!
(function () {
  if (window.__veloceMainHooked) return;
  window.__veloceMainHooked = true;

  const postMeta = (payload) => {
    window.postMessage({ source: "VELOCEDM_PAGE", ...payload }, "*");
  };

  function processYouTubePlayerResponse(data) {
    try {
      if (!data || !data.streamingData) return;
      const details = data.videoDetails || {};
      const title = details.title || document.title.replace(/ - YouTube$/, "");
      const thumbs = (details.thumbnail && details.thumbnail.thumbnails) || [];
      const thumb = thumbs.length ? thumbs[thumbs.length - 1].url : null;

      const formats = [];
      const adaptive = data.streamingData.adaptiveFormats || [];
      const prog = data.streamingData.formats || [];

      const audioTracks = adaptive.filter((a) => (a.mimeType || "").startsWith("audio/") && a.url);
      audioTracks.sort((a, b) => (b.bitrate || 0) - (a.bitrate || 0));
      const bestM4a = audioTracks.find((a) => (a.mimeType || "").includes("audio/mp4")) || audioTracks[0];
      const bestOpus = audioTracks.find((a) => !(a.mimeType || "").includes("audio/mp4")) || audioTracks[0];

      for (const v of adaptive) {
        if (!(v.mimeType || "").startsWith("video/") || !v.url) continue;
        const isMp4 = v.mimeType.includes("video/mp4");
        const aud = isMp4 ? bestM4a || bestOpus : bestOpus || bestM4a;
        const ext = isMp4 && aud && (aud.mimeType || "").includes("audio/mp4") ? "mp4" : aud ? "mkv" : isMp4 ? "mp4" : "webm";
        const vb = v.contentLength ? parseInt(v.contentLength, 10) : null;
        const ab = aud && aud.contentLength ? parseInt(aud.contentLength, 10) : null;
        const tot = vb && ab ? vb + ab : vb;
        const q = v.qualityLabel || `${v.height || 720}p`;
        formats.push({
          id: `yt_page_${v.itag}`,
          itag: v.itag,
          label: `${q} ${ext.toUpperCase()}${tot ? ` ~${(tot / 1048576).toFixed(1)} MB` : ""}`,
          video_url: v.url,
          audio_url: aud ? aud.url : null,
          hls_url: null,
          ext,
          total_bytes: tot,
          video_bytes: vb,
          audio_bytes: ab,
          needs_merge: !!aud,
          transcode_mp3: false,
          headers: { "User-Agent": navigator.userAgent, Referer: location.href },
          quality_rank: (v.height || 360) * 10 + (v.fps || 30)
        });
      }

      for (const p of prog) {
        if (!p.url) continue;
        const b = p.contentLength ? parseInt(p.contentLength, 10) : null;
        formats.push({
          id: `yt_prog_${p.itag}`,
          itag: p.itag,
          label: `${p.qualityLabel || "360p"} MP4 (Direct)`,
          video_url: p.url,
          audio_url: null,
          hls_url: null,
          ext: "mp4",
          total_bytes: b,
          video_bytes: b,
          audio_bytes: null,
          needs_merge: false,
          transcode_mp3: false,
          headers: { "User-Agent": navigator.userAgent, Referer: location.href },
          quality_rank: (p.height || 360) * 10
        });
      }

      if (formats.length > 0 || details.videoId) {
        postMeta({
          platform: "YouTube",
          activeVideoId: details.videoId || null,
          title,
          pageUrl: location.href,
          thumbnailUrl: thumb,
          formats
        });
      }
    } catch {}
  }

  // Hook fetch for YouTube /youtubei/v1/player
  const origFetch = window.fetch;
  window.fetch = async function (...args) {
    const resp = await origFetch.apply(this, args);
    try {
      const reqUrl = typeof args[0] === "string" ? args[0] : (args[0] && args[0].url) || "";
      if (reqUrl.includes("/youtubei/v1/player")) {
        resp.clone().json().then(processYouTubePlayerResponse).catch(() => {});
      }
    } catch {}
    return resp;
  };

  // Pick ONLY the single active/visible video element the user is watching
  function findActiveVisibleVideo() {
    const videos = Array.from(document.querySelectorAll("video"));
    const vh = window.innerHeight || 800;
    const vw = window.innerWidth || 1200;
    let best = null;
    let bestScore = -1;

    for (const v of videos) {
      const rect = v.getBoundingClientRect();
      if (rect.width < 180 || rect.height < 120) continue;
      if (rect.bottom < 0 || rect.top > vh || rect.right < 0 || rect.left > vw) continue;

      const visW = Math.min(rect.right, vw) - Math.max(rect.left, 0);
      const visH = Math.min(rect.bottom, vh) - Math.max(rect.top, 0);
      const visArea = Math.max(0, visW) * Math.max(0, visH);
      if (visArea < 20000) continue;

      const isPlaying = !v.paused && !v.ended && v.readyState >= 2;
      const centerDist = Math.abs((rect.top + rect.bottom) / 2 - vh / 2);
      // Strongly prefer currently playing visible video, then largest centered video
      const score = (isPlaying ? 1e9 : 0) + visArea - centerDist * 200;
      if (score > bestScore) {
        bestScore = score;
        best = v;
      }
    }
    return best;
  }

  function extractFbIdFromUrl(u) {
    if (!u) return null;
    let m = u.match(/\/reel\/(\d{6,})/) || u.match(/\/videos\/(\d{6,})/) || u.match(/[?&]v=(\d{6,})/);
    return m ? m[1] : null;
  }

  function scanObjectForFbMedia(obj, out, depth, seen) {
    if (!obj || typeof obj !== "object" || depth > 4 || seen.has(obj)) return;
    seen.add(obj);

    if (typeof obj.videoID === "string" && /^\d{6,}$/.test(obj.videoID) && !out.videoId) {
      out.videoId = obj.videoID;
    } else if (typeof obj.videoId === "string" && /^\d{6,}$/.test(obj.videoId) && !out.videoId) {
      out.videoId = obj.videoId;
    } else if (typeof obj.video_id === "string" && /^\d{6,}$/.test(obj.video_id) && !out.videoId) {
      out.videoId = obj.video_id;
    }

    for (const k of ["browser_native_hd_url", "playable_url_quality_hd", "hdSrc", "hd_src"]) {
      if (typeof obj[k] === "string" && obj[k].startsWith("http") && !out.hdUrl) {
        out.hdUrl = obj[k];
      }
    }
    for (const k of ["browser_native_sd_url", "playable_url", "sdSrc", "sd_src"]) {
      if (typeof obj[k] === "string" && obj[k].startsWith("http") && !out.sdUrl) {
        out.sdUrl = obj[k];
      }
    }
    if (typeof obj.dash_manifest === "string" && obj.dash_manifest.includes("BaseURL") && !out.dashXml) {
      out.dashXml = obj.dash_manifest;
    } else if (typeof obj.dashManifest === "string" && obj.dashManifest.includes("BaseURL") && !out.dashXml) {
      out.dashXml = obj.dashManifest;
    }

    if (Array.isArray(obj)) {
      for (let i = 0; i < Math.min(obj.length, 25); i++) {
        scanObjectForFbMedia(obj[i], out, depth + 1, seen);
      }
      return;
    }

    const keys = Object.keys(obj);
    for (let i = 0; i < Math.min(keys.length, 45); i++) {
      const k = keys[i];
      if (k === "return" || k === "_owner" || k === "stateNode" || k === "alternate") continue;
      const val = obj[k];
      if (val && typeof val === "object") {
        scanObjectForFbMedia(val, out, depth + 1, seen);
      }
    }
  }

  function extractFbMediaFromFiber(videoEl) {
    const out = { videoId: null, hdUrl: null, sdUrl: null, dashXml: null, title: null };
    try {
      const fiberKey = Object.keys(videoEl).find(
        (k) => k.startsWith("__reactFiber$") || k.startsWith("__reactProps$")
      );
      if (fiberKey) {
        let node = videoEl[fiberKey];
        const seen = new Set();
        for (let steps = 0; node && steps < 28; steps++) {
          if (node.memoizedProps) scanObjectForFbMedia(node.memoizedProps, out, 0, seen);
          if (node.pendingProps) scanObjectForFbMedia(node.pendingProps, out, 0, seen);
          if (out.hdUrl && out.sdUrl && out.videoId) break;
          node = node.return;
        }
      }

      // Check URL and nearby card links ONLY inside this video's own post container
      if (!out.videoId) {
        out.videoId = extractFbIdFromUrl(location.href);
      }
      if (!out.videoId) {
        const card = videoEl.closest('[role="article"]') || videoEl.closest('[data-pagelet]') || videoEl.parentElement?.parentElement?.parentElement?.parentElement;
        if (card) {
          const links = card.querySelectorAll('a[href]');
          for (const a of links) {
            const id = extractFbIdFromUrl(a.getAttribute("href") || "");
            if (id) {
              out.videoId = id;
              break;
            }
          }
        }
      }
    } catch {}
    return out;
  }

  function scanScriptsForSpecificFbVideo(videoId) {
    if (!videoId) return [];
    const formats = [];
    const seenUrls = new Set();
    try {
      const scripts = document.querySelectorAll("script");
      for (const sc of scripts) {
        const txt = sc.textContent || "";
        if (!txt.includes(videoId)) continue;

        let searchFrom = 0;
        while (true) {
          const idx = txt.indexOf(videoId, searchFrom);
          if (idx < 0) break;
          searchFrom = idx + videoId.length;
          const windowSlice = txt.slice(Math.max(0, idx - 1200), Math.min(txt.length, idx + 3500));

          const patterns = [
            [/"browser_native_hd_url":"((?:[^"\\]|\\.)+)"/, "Facebook HD MP4", 10800],
            [/"playable_url_quality_hd":"((?:[^"\\]|\\.)+)"/, "Facebook HD MP4", 10700],
            [/"browser_native_sd_url":"((?:[^"\\]|\\.)+)"/, "Facebook SD MP4", 4800],
            [/"playable_url":"((?:[^"\\]|\\.)+)"/, "Facebook SD MP4", 4700]
          ];
          for (const [re, label, rank] of patterns) {
            const m = re.exec(windowSlice);
            if (m) {
              try {
                const u = JSON.parse(`"${m[1]}"`);
                if (u.startsWith("http") && !seenUrls.has(u)) {
                  seenUrls.add(u);
                  formats.push({
                    id: `fb_vid_${videoId}_${rank}`,
                    label,
                    video_url: u,
                    audio_url: null,
                    hls_url: null,
                    ext: "mp4",
                    total_bytes: null,
                    video_bytes: null,
                    audio_bytes: null,
                    needs_merge: false,
                    transcode_mp3: false,
                    headers: { "User-Agent": navigator.userAgent, Referer: location.href },
                    quality_rank: rank
                  });
                }
              } catch {}
            }
          }
        }
      }
    } catch {}
    return formats;
  }

  function scanFacebookActiveVideo() {
    try {
      const vid = findActiveVisibleVideo();
      if (!vid) return;

      const info = extractFbMediaFromFiber(vid);
      const formats = [];
      const seen = new Set();

      if (info.hdUrl && !seen.has(info.hdUrl)) {
        seen.add(info.hdUrl);
        formats.push({
          id: `fb_hd_${info.videoId || "cur"}`,
          label: "Facebook HD MP4",
          video_url: info.hdUrl,
          audio_url: null,
          hls_url: null,
          ext: "mp4",
          total_bytes: null,
          video_bytes: null,
          audio_bytes: null,
          needs_merge: false,
          transcode_mp3: false,
          headers: { "User-Agent": navigator.userAgent, Referer: location.href },
          quality_rank: 10800
        });
      }
      if (info.sdUrl && !seen.has(info.sdUrl)) {
        seen.add(info.sdUrl);
        formats.push({
          id: `fb_sd_${info.videoId || "cur"}`,
          label: "Facebook SD MP4",
          video_url: info.sdUrl,
          audio_url: null,
          hls_url: null,
          ext: "mp4",
          total_bytes: null,
          video_bytes: null,
          audio_bytes: null,
          needs_merge: false,
          transcode_mp3: false,
          headers: { "User-Agent": navigator.userAgent, Referer: location.href },
          quality_rank: 4800
        });
      }

      if (formats.length === 0 && info.videoId) {
        for (const f of scanScriptsForSpecificFbVideo(info.videoId)) {
          if (!seen.has(f.video_url)) {
            seen.add(f.video_url);
            formats.push(f);
          }
        }
      }

      const videoPageUrl = info.videoId
        ? `https://www.facebook.com/watch/?v=${info.videoId}`
        : location.href;

      postMeta({
        platform: "Facebook",
        activeVideoId: info.videoId || null,
        videoPageUrl,
        title: document.title.replace(/ \| Facebook$/, "") || `Facebook_${info.videoId || "Video"}`,
        pageUrl: location.href,
        formats
      });
    } catch {}
  }

  function scanPageGlobals() {
    const host = location.hostname.toLowerCase();
    if (host.includes("youtube.com")) {
      if (window.ytInitialPlayerResponse) {
        processYouTubePlayerResponse(window.ytInitialPlayerResponse);
      }
    } else if (host.includes("facebook.com")) {
      scanFacebookActiveVideo();
    }
  }

  window.addEventListener("yt-navigate-finish", () => setTimeout(scanPageGlobals, 400));
  window.addEventListener("DOMContentLoaded", () => setTimeout(scanPageGlobals, 500));
  window.addEventListener("scroll", () => {
    if (location.hostname.toLowerCase().includes("facebook.com")) {
      setTimeout(scanFacebookActiveVideo, 180);
    }
  }, { passive: true });
  setInterval(scanPageGlobals, 1600);
})();

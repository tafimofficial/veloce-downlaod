use crate::models::MediaOption;
use crate::muxer::find_ytdlp;
use anyhow::{anyhow, Result};
use regex::Regex;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use tokio::process::Command;
use url::Url;

const IOS_UA: &str = "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";
const ANDROID_VR_UA: &str = "com.google.android.apps.youtube.vr.oculus/1.60.19 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

#[allow(dead_code)]
pub struct YouTubeResolved {
    pub video_id: String,
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub duration_text: Option<String>,
    pub options: Vec<MediaOption>,
}

pub fn is_youtube_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("youtube.com/")
        || lower.contains("youtu.be/")
        || lower.contains("youtube-nocookie.com/")
}

pub fn extract_video_id(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host.contains("youtu.be") {
        let seg = parsed.path().trim_start_matches('/').split('/').next()?;
        if !seg.is_empty() {
            return Some(seg.to_string());
        }
    }
    if host.contains("youtube.com") || host.contains("youtube-nocookie.com") {
        for (k, v) in parsed.query_pairs() {
            if k == "v" && !v.is_empty() {
                return Some(v.to_string());
            }
        }
        let parts: Vec<&str> = parsed.path().trim_matches('/').split('/').collect();
        if parts.len() >= 2 && (parts[0] == "shorts" || parts[0] == "embed" || parts[0] == "live")
        {
            return Some(parts[1].to_string());
        }
    }
    None
}

pub fn extract_playlist_id(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "list" && !v.is_empty() {
            return Some(v.to_string());
        }
    }
    None
}

pub async fn resolve_youtube(
    url: &str,
    browser_headers: &HashMap<String, String>,
) -> Result<YouTubeResolved> {
    resolve_youtube_with_mode(url, browser_headers, false).await
}

pub async fn resolve_youtube_with_mode(
    url: &str,
    browser_headers: &HashMap<String, String>,
    force_ytdlp_first: bool,
) -> Result<YouTubeResolved> {
    let video_id =
        extract_video_id(url).ok_or_else(|| anyhow!("Could not extract YouTube video ID"))?;

    if force_ytdlp_first {
        if let Some(ytdlp) = find_ytdlp() {
            if let Ok(resolved) = fetch_via_ytdlp(&ytdlp, &video_id, url).await {
                if !resolved.options.is_empty() {
                    return Ok(resolved);
                }
            }
        }
    }

    // Strategy 1: Native Rust Innertube IOS client (verify first option doesn't 403!)
    if let Ok(resolved) = fetch_innertube_ios(&video_id).await {
        if let Some(first) = resolved.options.first() {
            if verify_stream_accessible(&first.video_url, &first.headers).await {
                return Ok(resolved);
            }
        }
    }

    // Strategy 2: Native Rust Innertube ANDROID_VR fallback
    if let Ok(resolved) = fetch_innertube_android_vr(&video_id).await {
        if let Some(first) = resolved.options.first() {
            if verify_stream_accessible(&first.video_url, &first.headers).await {
                return Ok(resolved);
            }
        }
    }

    // Strategy 3: Watch page HTML scraping with browser cookies
    if let Ok(resolved) = fetch_watch_page(&video_id, browser_headers).await {
        if let Some(first) = resolved.options.first() {
            if verify_stream_accessible(&first.video_url, &first.headers).await {
                return Ok(resolved);
            }
        }
    }

    // Strategy 4: yt-dlp fallback if installed on user's machine (handles PO tokens / age-gate / VEVO)
    if let Some(ytdlp) = find_ytdlp() {
        if let Ok(resolved) = fetch_via_ytdlp(&ytdlp, &video_id, url).await {
            if !resolved.options.is_empty() {
                return Ok(resolved);
            }
        }
    }

    Err(anyhow!(
        "Could not extract playable YouTube streams for video {}.",
        video_id
    ))
}

async fn verify_stream_accessible(url: &str, headers: &HashMap<String, String>) -> bool {
    let Ok(client) = crate::engine::build_client(headers, false) else {
        return false;
    };
    match client
        .get(url)
        .header("Range", "bytes=0-0")
        .send()
        .await
    {
        Ok(r) => r.status().is_success(),
        Err(_) => false,
    }
}

async fn fetch_innertube_ios(video_id: &str) -> Result<YouTubeResolved> {
    let client = Client::builder().user_agent(IOS_UA).build()?;
    let payload = json!({
        "context": {
            "client": {
                "clientName": "IOS",
                "clientVersion": "20.10.4",
                "deviceModel": "iPhone16,2",
                "osName": "iPhone",
                "osVersion": "18.3.2.22D82",
                "hl": "en",
                "gl": "US"
            }
        },
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true
    });

    let resp = client
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header("Content-Type", "application/json")
        .json(&payload)
        .send()
        .await?;

    let data: Value = resp.json().await?;
    parse_innertube_response(video_id, &data, IOS_UA)
}

async fn fetch_innertube_android_vr(video_id: &str) -> Result<YouTubeResolved> {
    let client = Client::builder().user_agent(ANDROID_VR_UA).build()?;
    let payload = json!({
        "context": {
            "client": {
                "clientName": "ANDROID_VR",
                "clientVersion": "1.60.19",
                "deviceModel": "Quest 3",
                "osName": "Android",
                "osVersion": "12L",
                "hl": "en",
                "gl": "US"
            }
        },
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true
    });

    let resp = client
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header("Content-Type", "application/json")
        .json(&payload)
        .send()
        .await?;

    let data: Value = resp.json().await?;
    parse_innertube_response(video_id, &data, ANDROID_VR_UA)
}

async fn fetch_watch_page(
    video_id: &str,
    browser_headers: &HashMap<String, String>,
) -> Result<YouTubeResolved> {
    let client = crate::engine::build_client(browser_headers, false)?;
    let watch_url = format!("https://www.youtube.com/watch?v={}&hl=en", video_id);
    let html = client.get(&watch_url).send().await?.text().await?;
    let marker = "var ytInitialPlayerResponse = ";
    let idx = html
        .find(marker)
        .ok_or_else(|| anyhow!("ytInitialPlayerResponse not found"))?;
    let slice = &html[idx + marker.len()..];
    let end = slice
        .find(";</script>")
        .or_else(|| slice.find(";\n"))
        .ok_or_else(|| anyhow!("end of ytInitialPlayerResponse not found"))?;
    let json_str = &slice[..end];
    let data: Value = serde_json::from_str(json_str)?;
    let ua = browser_headers
        .get("User-Agent")
        .or_else(|| browser_headers.get("user-agent"))
        .map(|s| s.as_str())
        .unwrap_or(WEB_UA);
    parse_innertube_response(video_id, &data, ua)
}

pub fn parse_innertube_response(
    video_id: &str,
    data: &Value,
    ua: &str,
) -> Result<YouTubeResolved> {
    let status = data
        .pointer("/playabilityStatus/status")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if status != "OK" && data.get("streamingData").is_none() {
        let reason = data
            .pointer("/playabilityStatus/reason")
            .and_then(|v| v.as_str())
            .unwrap_or("Unavailable");
        return Err(anyhow!("YouTube playability {}: {}", status, reason));
    }

    let title = data
        .pointer("/videoDetails/title")
        .and_then(|v| v.as_str())
        .unwrap_or("YouTube Video")
        .to_string();

    let duration_secs = data
        .pointer("/videoDetails/lengthSeconds")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u64>().ok());
    let duration_text = duration_secs.map(|s| {
        if s >= 3600 {
            format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
        } else {
            format!("{}:{:02}", s / 60, s % 60)
        }
    });

    let thumbnail_url = data
        .pointer("/videoDetails/thumbnail/thumbnails")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.last())
        .and_then(|t| t.get("url"))
        .and_then(|u| u.as_str())
        .map(|s| s.to_string())
        .or_else(|| Some(format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", video_id)));

    let mut headers = HashMap::new();
    headers.insert("User-Agent".to_string(), ua.to_string());

    let sd = data
        .get("streamingData")
        .ok_or_else(|| anyhow!("No streamingData"))?;

    let formats = sd
        .get("formats")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let adaptive = sd
        .get("adaptiveFormats")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // Find best audio tracks (prefer M4A itag 140/139 for seamless MP4 muxing, and WebM Opus 251)
    #[derive(Clone)]
    struct AudioTrack {
        url: String,
        bitrate: u64,
        bytes: Option<u64>,
        is_m4a: bool,
    }

    let mut audio_tracks: Vec<AudioTrack> = Vec::new();
    for a in &adaptive {
        let mime = a.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
        if !mime.starts_with("audio/") {
            continue;
        }
        let Some(u) = a.get("url").and_then(|v| v.as_str()) else {
            continue;
        };
        let bitrate = a.get("bitrate").and_then(|v| v.as_u64()).unwrap_or(0);
        let bytes = a
            .get("contentLength")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok());
        let is_m4a = mime.contains("audio/mp4");
        audio_tracks.push(AudioTrack {
            url: u.to_string(),
            bitrate,
            bytes,
            is_m4a,
        });
    }

    audio_tracks.sort_by(|a, b| b.bitrate.cmp(&a.bitrate));
    let best_m4a = audio_tracks
        .iter()
        .find(|a| a.is_m4a)
        .or_else(|| audio_tracks.first())
        .cloned();
    let best_opus = audio_tracks
        .iter()
        .find(|a| !a.is_m4a)
        .or_else(|| audio_tracks.first())
        .cloned();

    let mut options: Vec<MediaOption> = Vec::new();
    let mut seen_labels = HashMap::<String, u64>::new();

    // Adaptive Video + Audio merge options (IDM signature: highest quality 4K/1440p/1080p/720p!)
    for v in &adaptive {
        let mime = v.get("mimeType").and_then(|x| x.as_str()).unwrap_or("");
        if !mime.starts_with("video/") {
            continue;
        }
        let Some(v_url) = v.get("url").and_then(|x| x.as_str()) else {
            continue;
        };
        let height = v.get("height").and_then(|x| x.as_u64()).unwrap_or(0);
        let fps = v.get("fps").and_then(|x| x.as_u64()).unwrap_or(30);
        let quality_label = v
            .get("qualityLabel")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("{}p", height));
        let itag = v.get("itag").and_then(|x| x.as_u64()).unwrap_or(0);
        let v_bytes = v
            .get("contentLength")
            .and_then(|x| x.as_str())
            .and_then(|s| s.parse::<u64>().ok());

        let is_mp4 = mime.contains("video/mp4");
        let codec_tag = if mime.contains("avc1") {
            "H.264"
        } else if mime.contains("av01") {
            "AV1"
        } else if mime.contains("vp9") || mime.contains("vp09") {
            "VP9"
        } else {
            "Video"
        };

        let paired_audio = if is_mp4 {
            best_m4a.as_ref().or(best_opus.as_ref())
        } else {
            best_opus.as_ref().or(best_m4a.as_ref())
        };

        let (audio_url, a_bytes, ext) = match paired_audio {
            Some(a) => {
                let ext = if is_mp4 && a.is_m4a { "mp4" } else { "mkv" };
                (Some(a.url.clone()), a.bytes, ext.to_string())
            }
            None => (None, None, if is_mp4 { "mp4" } else { "webm" }.to_string()),
        };

        let total_bytes = match (v_bytes, a_bytes) {
            (Some(vb), Some(ab)) => Some(vb + ab),
            (Some(vb), None) => Some(vb),
            _ => None,
        };

        let size_mb_str = total_bytes
            .map(|b| format!(" ~{:.1} MB", b as f64 / 1_048_576.0))
            .unwrap_or_default();

        let key = format!("{}_{}", quality_label, codec_tag);
        if let Some(&prev_b) = seen_labels.get(&key) {
            if v_bytes.unwrap_or(0) <= prev_b {
                continue;
            }
        }
        seen_labels.insert(key, v_bytes.unwrap_or(0));

        // Prefer H.264 MP4 slightly over AV1/VP9 for universal playback at same resolution
        let codec_bonus = if codec_tag == "H.264" {
            30
        } else if codec_tag == "VP9" {
            20
        } else {
            10
        };
        let rank = (height as u32) * 100 + (fps as u32) + codec_bonus;

        options.push(MediaOption {
            id: format!("yt_{}", itag),
            label: format!(
                "{} {} [{}]{}",
                quality_label,
                ext.to_ascii_uppercase(),
                codec_tag,
                size_mb_str
            ),
            video_url: v_url.to_string(),
            audio_url,
            hls_url: None,
            ext,
            total_bytes,
            video_bytes: v_bytes,
            audio_bytes: a_bytes,
            needs_merge: paired_audio.is_some(),
            transcode_mp3: false,
            headers: headers.clone(),
            quality_rank: rank,
        });
    }

    // Progressive formats (if any have audio+video muxed already)
    for f in &formats {
        let Some(u) = f.get("url").and_then(|x| x.as_str()) else {
            continue;
        };
        let height = f.get("height").and_then(|x| x.as_u64()).unwrap_or(360);
        let quality_label = f
            .get("qualityLabel")
            .and_then(|x| x.as_str())
            .unwrap_or("360p");
        let itag = f.get("itag").and_then(|x| x.as_u64()).unwrap_or(18);
        let bytes = f
            .get("contentLength")
            .and_then(|x| x.as_str())
            .and_then(|s| s.parse::<u64>().ok());
        let size_mb_str = bytes
            .map(|b| format!(" ~{:.1} MB", b as f64 / 1_048_576.0))
            .unwrap_or_default();

        options.push(MediaOption {
            id: format!("yt_prog_{}", itag),
            label: format!("{} MP4 (Direct){}", quality_label, size_mb_str),
            video_url: u.to_string(),
            audio_url: None,
            hls_url: None,
            ext: "mp4".into(),
            total_bytes: bytes,
            video_bytes: bytes,
            audio_bytes: None,
            needs_merge: false,
            transcode_mp3: false,
            headers: headers.clone(),
            quality_rank: (height as u32) * 100 + 5,
        });
    }

    // HLS fallback if no adaptive/progressive formats found
    if options.is_empty() {
        if let Some(hls) = sd.get("hlsManifestUrl").and_then(|x| x.as_str()) {
            options.push(MediaOption {
                id: "yt_hls".into(),
                label: "Best Quality (HLS Stream -> MP4)".into(),
                video_url: hls.to_string(),
                audio_url: None,
                hls_url: Some(hls.to_string()),
                ext: "mp4".into(),
                total_bytes: None,
                video_bytes: None,
                audio_bytes: None,
                needs_merge: false,
                transcode_mp3: false,
                headers: headers.clone(),
                quality_rank: 500,
            });
        }
    }

    options.sort_by(|a, b| b.quality_rank.cmp(&a.quality_rank));

    // Audio-only options (M4A & MP3 320k)
    if let Some(a) = best_m4a {
        let size_mb = a
            .bytes
            .map(|b| format!(" ~{:.1} MB", b as f64 / 1_048_576.0))
            .unwrap_or_default();
        options.push(MediaOption {
            id: "yt_audio_m4a".into(),
            label: format!("Audio Only (M4A {}kbps){}", a.bitrate / 1000, size_mb),
            video_url: a.url.clone(),
            audio_url: None,
            hls_url: None,
            ext: "m4a".into(),
            total_bytes: a.bytes,
            video_bytes: a.bytes,
            audio_bytes: None,
            needs_merge: false,
            transcode_mp3: false,
            headers: headers.clone(),
            quality_rank: 2,
        });
        options.push(MediaOption {
            id: "yt_audio_mp3".into(),
            label: "Audio Only (MP3 320kbps Converted)".to_string(),
            video_url: a.url,
            audio_url: None,
            hls_url: None,
            ext: "mp3".into(),
            total_bytes: a.bytes,
            video_bytes: a.bytes,
            audio_bytes: None,
            needs_merge: false,
            transcode_mp3: true,
            headers,
            quality_rank: 1,
        });
    }

    Ok(YouTubeResolved {
        video_id: video_id.to_string(),
        title,
        thumbnail_url,
        duration_text,
        options,
    })
}

async fn fetch_via_ytdlp(ytdlp: &std::path::Path, video_id: &str, url: &str) -> Result<YouTubeResolved> {
    let mut cmd = Command::new(ytdlp);
    cmd.args(["--dump-single-json", "--no-playlist", "--no-warnings", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(0x08000000);
    }
    let out = cmd.output().await?;
    if !out.status.success() {
        return Err(anyhow!("yt-dlp fallback failed"));
    }
    let json: Value = serde_json::from_slice(&out.stdout)?;
    let title = json
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("YouTube Video")
        .to_string();
    let thumb = json
        .get("thumbnail")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let formats = json
        .get("formats")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let best_audio = formats
        .iter()
        .filter(|f| {
            f.get("vcodec").and_then(|v| v.as_str()) == Some("none")
                && f.get("acodec").and_then(|v| v.as_str()) != Some("none")
                && f.get("url").is_some()
        })
        .max_by_key(|f| f.get("abr").and_then(|v| v.as_f64()).unwrap_or(0.0) as u64);

    let mut options = Vec::new();
    for f in &formats {
        let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
        let acodec = f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none");
        if vcodec == "none" {
            continue;
        }
        let Some(vurl) = f.get("url").and_then(|v| v.as_str()) else {
            continue;
        };
        let proto = f.get("protocol").and_then(|v| v.as_str()).unwrap_or("");
        if !proto.starts_with("http") {
            continue;
        }
        let height = f.get("height").and_then(|v| v.as_u64()).unwrap_or(0);
        if height < 240 {
            continue;
        }
        let ext = f.get("ext").and_then(|v| v.as_str()).unwrap_or("mp4");
        let vbytes = f
            .get("filesize")
            .or_else(|| f.get("filesize_approx"))
            .and_then(|v| v.as_u64());
        let (aurl, abytes) = if acodec == "none" {
            if let Some(a) = best_audio {
                (
                    a.get("url").and_then(|v| v.as_str()).map(|s| s.to_string()),
                    a.get("filesize")
                        .or_else(|| a.get("filesize_approx"))
                        .and_then(|v| v.as_u64()),
                )
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        let mut hdrs = HashMap::new();
        if let Some(obj) = f.get("http_headers").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(vs) = v.as_str() {
                    hdrs.insert(k.clone(), vs.to_string());
                }
            }
        }
        let total = match (vbytes, abytes) {
            (Some(v), Some(a)) => Some(v + a),
            (Some(v), None) => Some(v),
            _ => None,
        };
        let out_ext = if ext == "mp4" && aurl.is_some() {
            "mp4"
        } else if aurl.is_some() {
            "mkv"
        } else {
            ext
        };
        options.push(MediaOption {
            id: format!("ytdlp_{}", f.get("format_id").and_then(|v| v.as_str()).unwrap_or("0")),
            label: format!("{}p {} ({})", height, out_ext.to_ascii_uppercase(), vcodec),
            video_url: vurl.to_string(),
            audio_url: aurl.clone(),
            hls_url: None,
            ext: out_ext.to_string(),
            total_bytes: total,
            video_bytes: vbytes,
            audio_bytes: abytes,
            needs_merge: aurl.is_some(),
            transcode_mp3: false,
            headers: hdrs,
            quality_rank: (height as u32) * 100,
        });
    }
    options.sort_by(|a, b| b.quality_rank.cmp(&a.quality_rank));
    options.truncate(12);
    Ok(YouTubeResolved {
        video_id: video_id.to_string(),
        title,
        thumbnail_url: thumb,
        duration_text: None,
        options,
    })
}

/// Extract list of video URLs from a YouTube playlist URL
pub async fn extract_playlist_video_urls(playlist_url: &str) -> Result<Vec<(String, String)>> {
    let list_id = extract_playlist_id(playlist_url)
        .ok_or_else(|| anyhow!("Not a YouTube playlist URL"))?;
    let client = Client::builder().user_agent(WEB_UA).build()?;
    let url = format!("https://www.youtube.com/playlist?list={}&hl=en", list_id);
    let html = client.get(&url).send().await?.text().await?;

    let mut results = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let re = Regex::new(r#""videoId":"([a-zA-Z0-9_-]{11})"[^}]*?"title":\{"runs":\[\{"text":"([^"]+)""#)?;
    for cap in re.captures_iter(&html) {
        let vid = cap[1].to_string();
        if seen.insert(vid.clone()) {
            let title = cap[2].replace("\\\"", "\"");
            results.push((
                format!("https://www.youtube.com/watch?v={}", vid),
                title,
            ));
        }
    }
    if results.is_empty() {
        let re_simple = Regex::new(r#""videoId":"([a-zA-Z0-9_-]{11})""#)?;
        for cap in re_simple.captures_iter(&html) {
            let vid = cap[1].to_string();
            if seen.insert(vid.clone()) {
                results.push((
                    format!("https://www.youtube.com/watch?v={}", vid),
                    format!("YouTube_{}", vid),
                ));
            }
        }
    }
    Ok(results)
}

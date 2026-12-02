use crate::models::MediaOption;
use crate::muxer::find_ytdlp;
use anyhow::{anyhow, Result};
use regex::Regex;
use std::collections::HashMap;
use std::process::Stdio;
use tokio::process::Command;

pub struct FacebookResolved {
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub options: Vec<MediaOption>,
}

pub fn is_facebook_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("facebook.com/")
        || lower.contains("fb.watch/")
        || lower.contains("fb.com/")
}

pub async fn resolve_facebook(
    url: &str,
    browser_headers: &HashMap<String, String>,
) -> Result<FacebookResolved> {
    if let Ok(res) = scrape_facebook_html(url, browser_headers).await {
        if !res.options.is_empty() {
            return Ok(res);
        }
    }

    if let Some(ytdlp) = find_ytdlp() {
        if let Ok(res) = resolve_via_ytdlp(&ytdlp, url).await {
            if !res.options.is_empty() {
                return Ok(res);
            }
        }
    }

    Err(anyhow!(
        "Could not extract Facebook video directly. Open the video in Chrome/Edge with VeloceDM Extension and click the floating Download button!"
    ))
}

async fn scrape_facebook_html(
    url: &str,
    browser_headers: &HashMap<String, String>,
) -> Result<FacebookResolved> {
    let mut headers = browser_headers.clone();
    if !headers.contains_key("User-Agent") && !headers.contains_key("user-agent") {
        headers.insert(
            "User-Agent".into(),
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36".into(),
        );
    }
    headers.entry("Accept".into()).or_insert_with(|| {
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".into()
    });
    headers
        .entry("Accept-Language".into())
        .or_insert_with(|| "en-US,en;q=0.9".into());
    headers
        .entry("Sec-Fetch-Mode".into())
        .or_insert_with(|| "navigate".into());

    let client = crate::engine::build_client(&headers, false)?;
    let resp = client.get(url).send().await?;
    let html = resp.text().await?;

    let title = extract_title(&html).unwrap_or_else(|| "Facebook Video".to_string());
    let thumb = Regex::new(r#"<meta[^>]+property="og:image"[^>]+content="([^"]+)""#)
        .ok()
        .and_then(|r| r.captures(&html))
        .map(|c| html_decode(&c[1]));

    let mut options: Vec<MediaOption> = Vec::new();
    let mut seen_urls = std::collections::HashSet::new();

    // 1. Check for DASH manifest XML embedded in Facebook HTML (contains HD video + AAC audio separately!)
    let dash_re = Regex::new(r#""dash_manifest":"((?:[^"\\]|\\.)+)""#)?;
    for cap in dash_re.captures_iter(&html) {
        let xml = unescape_json_str(&cap[1]);
        let (videos, audios) = parse_fb_dash_xml(&xml);
        let best_audio = audios.into_iter().max_by_key(|a| a.bandwidth);
        for v in videos {
            if !seen_urls.insert(v.url.clone()) {
                continue;
            }
            let height = v.height.unwrap_or(720);
            let a_url = best_audio.as_ref().map(|a| a.url.clone());
            options.push(MediaOption {
                id: format!("fb_dash_{}", height),
                label: format!(
                    "{}p HD MP4{}",
                    height,
                    if a_url.is_some() { " (Video + Audio)" } else { "" }
                ),
                video_url: v.url,
                audio_url: a_url.clone(),
                hls_url: None,
                ext: "mp4".into(),
                total_bytes: None,
                video_bytes: None,
                audio_bytes: None,
                needs_merge: a_url.is_some(),
                transcode_mp3: false,
                headers: headers.clone(),
                quality_rank: height * 100 + 20,
            });
        }
    }

    // 2. Check progressive HD & SD URLs in inline JSON
    for (pattern, label, rank) in [
        (r#""browser_native_hd_url":"((?:[^"\\]|\\.)+)""#, "HD Quality MP4", 10800),
        (r#""playable_url_quality_hd":"((?:[^"\\]|\\.)+)""#, "HD Quality MP4", 10700),
        (r#""hd_src":"((?:[^"\\]|\\.)+)""#, "HD MP4", 10600),
        (r#""browser_native_sd_url":"((?:[^"\\]|\\.)+)""#, "SD Quality MP4", 4800),
        (r#""playable_url":"((?:[^"\\]|\\.)+)""#, "SD Quality MP4", 4700),
        (r#""sd_src":"((?:[^"\\]|\\.)+)""#, "SD MP4", 4600),
    ] {
        if let Ok(re) = Regex::new(pattern) {
            if let Some(cap) = re.captures(&html) {
                let u = unescape_json_str(&cap[1]);
                if u.starts_with("http") && seen_urls.insert(u.clone()) {
                    options.push(MediaOption {
                        id: format!("fb_{}", rank),
                        label: label.to_string(),
                        video_url: u,
                        audio_url: None,
                        hls_url: None,
                        ext: "mp4".into(),
                        total_bytes: None,
                        video_bytes: None,
                        audio_bytes: None,
                        needs_merge: false,
                        transcode_mp3: false,
                        headers: headers.clone(),
                        quality_rank: rank,
                    });
                }
            }
        }
    }

    // 3. Fallback OpenGraph og:video meta tag
    if options.is_empty() {
        if let Ok(re) = Regex::new(r#"<meta[^>]+property="og:video(?::secure_url)?"[^>]+content="([^"]+)""#) {
            for cap in re.captures_iter(&html) {
                let u = html_decode(&cap[1]);
                if (u.contains(".mp4") || u.contains("fbcdn")) && seen_urls.insert(u.clone()) {
                    options.push(MediaOption {
                        id: "fb_og".into(),
                        label: "Standard Video (MP4)".into(),
                        video_url: u,
                        audio_url: None,
                        hls_url: None,
                        ext: "mp4".into(),
                        total_bytes: None,
                        video_bytes: None,
                        audio_bytes: None,
                        needs_merge: false,
                        transcode_mp3: false,
                        headers: headers.clone(),
                        quality_rank: 3600,
                    });
                }
            }
        }
    }

    options.sort_by(|a, b| b.quality_rank.cmp(&a.quality_rank));
    Ok(FacebookResolved {
        title,
        thumbnail_url: thumb,
        options,
    })
}

struct DashRep {
    url: String,
    height: Option<u32>,
    bandwidth: u64,
}

fn parse_fb_dash_xml(xml: &str) -> (Vec<DashRep>, Vec<DashRep>) {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut videos = Vec::new();
    let mut audios = Vec::new();
    let mut reader = Reader::from_str(xml);
    let mut cur_mime = String::new();
    let mut cur_height: Option<u32> = None;
    let mut cur_bw: u64 = 0;
    let mut in_base_url = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name.ends_with("AdaptationSet") || name.ends_with("Representation") {
                    for attr in e.attributes().flatten() {
                        let k = String::from_utf8_lossy(attr.key.as_ref()).to_string();
                        let v = String::from_utf8_lossy(&attr.value).to_string();
                        if k == "mimeType" {
                            cur_mime = v;
                        } else if k == "height" {
                            cur_height = v.parse().ok();
                        } else if k == "bandwidth" {
                            cur_bw = v.parse().unwrap_or(0);
                        }
                    }
                } else if name.ends_with("BaseURL") {
                    in_base_url = true;
                }
            }
            Ok(Event::Text(e)) if in_base_url => {
                if let Ok(txt) = e.unescape() {
                    let u = txt.trim().to_string();
                    if u.starts_with("http") {
                        let rep = DashRep {
                            url: u,
                            height: cur_height,
                            bandwidth: cur_bw,
                        };
                        if cur_mime.starts_with("audio") {
                            audios.push(rep);
                        } else {
                            videos.push(rep);
                        }
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name.ends_with("BaseURL") {
                    in_base_url = false;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    (videos, audios)
}

async fn resolve_via_ytdlp(ytdlp: &std::path::Path, url: &str) -> Result<FacebookResolved> {
    let mut cmd = Command::new(ytdlp);
    cmd.args(["--dump-single-json", "--no-warnings", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(0x08000000);
    }
    let out = cmd.output().await?;
    if !out.status.success() {
        return Err(anyhow!("yt-dlp facebook failed"));
    }
    let json: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let title = json
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("Facebook Video")
        .to_string();
    let formats = json
        .get("formats")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let best_audio = formats
        .iter()
        .filter(|f| f.get("vcodec").and_then(|v| v.as_str()) == Some("none") && f.get("url").is_some())
        .max_by_key(|f| f.get("abr").and_then(|v| v.as_f64()).unwrap_or(0.0) as u64);
    let mut options = Vec::new();
    for (idx, f) in formats.iter().enumerate() {
        let Some(vurl) = f.get("url").and_then(|v| v.as_str()) else { continue; };
        let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
        if vcodec == "none" { continue; }
        let acodec = f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none");
        let aurl = if acodec == "none" {
            best_audio.and_then(|a| a.get("url")).and_then(|v| v.as_str()).map(|s| s.to_string())
        } else { None };
        let height = f.get("height").and_then(|v| v.as_u64()).unwrap_or(720);
        options.push(MediaOption {
            id: format!("fb_y_{}", idx),
            label: format!("{}p MP4{}", height, if aurl.is_some() { " (Video+Audio)" } else { "" }),
            video_url: vurl.to_string(),
            audio_url: aurl.clone(),
            hls_url: None,
            ext: "mp4".into(),
            total_bytes: f.get("filesize").and_then(|v| v.as_u64()),
            video_bytes: None,
            audio_bytes: None,
            needs_merge: aurl.is_some(),
            transcode_mp3: false,
            headers: HashMap::new(),
            quality_rank: (height as u32) * 100,
        });
    }
    options.sort_by(|a, b| b.quality_rank.cmp(&a.quality_rank));
    Ok(FacebookResolved { title, thumbnail_url: None, options })
}

fn extract_title(html: &str) -> Option<String> {
    let re = Regex::new(r#"<meta[^>]+property="og:title"[^>]+content="([^"]+)""#).ok()?;
    if let Some(c) = re.captures(html) {
        let t = html_decode(&c[1]).trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    let re2 = Regex::new(r#"<title>([^<]+)</title>"#).ok()?;
    re2.captures(html)
        .map(|c| html_decode(&c[1]).replace(" | Facebook", "").trim().to_string())
}

fn unescape_json_str(s: &str) -> String {
    serde_json::from_str::<String>(&format!("\"{}\"", s))
        .unwrap_or_else(|_| s.replace("\\/", "/"))
        .replace("\\u0025", "%")
        .replace("&amp;", "&")
}

fn html_decode(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

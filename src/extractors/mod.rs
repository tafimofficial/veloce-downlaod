pub mod facebook;
pub mod gdrive;
pub mod github;
pub mod hls_dash;
pub mod youtube;

use crate::engine::probe_url;
use crate::models::{sanitize_filename, AppSettings, Category, MediaOption, PendingPrompt};
use anyhow::Result;
use std::collections::HashMap;
use url::Url;

pub async fn analyze_url(
    url: &str,
    headers: HashMap<String, String>,
    settings: &AppSettings,
    filename_hint: Option<String>,
) -> Result<PendingPrompt> {
    let prompt_id = uuid::Uuid::new_v4().to_string();

    // 1. YouTube
    if youtube::is_youtube_url(url) && youtube::extract_video_id(url).is_some() {
        if let Ok(yt) = youtube::resolve_youtube(url, &headers).await {
            let first = yt.options.first().cloned();
            let ext = first.as_ref().map(|o| o.ext.as_str()).unwrap_or("mp4");
            let filename = sanitize_filename(&format!("{}.{}", yt.title, ext));
            let cat = Category::Video;
            let save_dir = pick_save_dir(cat, settings);
            return Ok(PendingPrompt {
                prompt_id,
                url: url.to_string(),
                page_url: Some(url.to_string()),
                title: Some(yt.title),
                filename,
                save_dir,
                category: cat,
                total_bytes: first.as_ref().and_then(|o| o.total_bytes),
                resumable: true,
                headers,
                source_platform: "YouTube".into(),
                media_options: yt.options,
                selected_option_idx: 0,
                thumbnail_url: yt.thumbnail_url,
                duration_text: yt.duration_text,
                resolved_direct_url: first.map(|o| o.video_url),
                etag: None,
                last_modified: None,
            });
        }
    }

    // 2. Facebook
    if facebook::is_facebook_url(url) {
        if let Ok(fb) = facebook::resolve_facebook(url, &headers).await {
            let first = fb.options.first().cloned();
            let ext = first.as_ref().map(|o| o.ext.as_str()).unwrap_or("mp4");
            let filename = sanitize_filename(&format!("{}.{}", fb.title, ext));
            let cat = Category::Video;
            let save_dir = pick_save_dir(cat, settings);
            return Ok(PendingPrompt {
                prompt_id,
                url: url.to_string(),
                page_url: Some(url.to_string()),
                title: Some(fb.title),
                filename,
                save_dir,
                category: cat,
                total_bytes: first.as_ref().and_then(|o| o.total_bytes),
                resumable: true,
                headers,
                source_platform: "Facebook".into(),
                media_options: fb.options,
                selected_option_idx: 0,
                thumbnail_url: fb.thumbnail_url,
                duration_text: None,
                resolved_direct_url: first.map(|o| o.video_url),
                etag: None,
                last_modified: None,
            });
        }
    }

    // 3. Google Drive
    if gdrive::is_gdrive_url(url) {
        if let Ok(gd) = gdrive::resolve_gdrive(url, &headers).await {
            let filename = sanitize_filename(&gd.filename);
            let cat = if settings.auto_categorize {
                Category::from_filename(&filename)
            } else {
                Category::General
            };
            let save_dir = pick_save_dir(cat, settings);
            let probe = probe_url(&gd.direct_url, &gd.headers).await.ok();
            return Ok(PendingPrompt {
                prompt_id,
                url: url.to_string(),
                page_url: Some(url.to_string()),
                title: Some(filename.clone()),
                filename,
                save_dir,
                category: cat,
                total_bytes: probe.as_ref().and_then(|p| p.total_bytes).or(gd.total_bytes),
                resumable: probe.as_ref().map(|p| p.resumable).unwrap_or(true),
                headers: gd.headers,
                source_platform: "Google Drive".into(),
                media_options: Vec::new(),
                selected_option_idx: 0,
                thumbnail_url: None,
                duration_text: None,
                resolved_direct_url: Some(probe.map(|p| p.final_url).unwrap_or(gd.direct_url)),
                etag: None,
                last_modified: None,
            });
        }
    }

    // 4. GitHub
    if github::is_github_url(url) {
        if let Ok(gh) = github::resolve_github(url, &headers).await {
            let filename = sanitize_filename(&gh.filename);
            let cat = if settings.auto_categorize {
                Category::from_filename(&filename)
            } else {
                Category::General
            };
            let save_dir = pick_save_dir(cat, settings);
            let probe = probe_url(&gh.direct_url, &headers).await.ok();
            let final_name = probe
                .as_ref()
                .and_then(|p| p.filename_hint.clone())
                .map(|n| sanitize_filename(&n))
                .unwrap_or(filename);
            return Ok(PendingPrompt {
                prompt_id,
                url: url.to_string(),
                page_url: Some(url.to_string()),
                title: Some(final_name.clone()),
                filename: final_name,
                save_dir,
                category: cat,
                total_bytes: probe
                    .as_ref()
                    .and_then(|p| p.total_bytes)
                    .or_else(|| gh.options.first().and_then(|o| o.total_bytes)),
                resumable: probe.as_ref().map(|p| p.resumable).unwrap_or(true),
                headers,
                source_platform: "GitHub".into(),
                media_options: gh.options,
                selected_option_idx: 0,
                thumbnail_url: None,
                duration_text: None,
                resolved_direct_url: Some(probe.map(|p| p.final_url).unwrap_or(gh.direct_url)),
                etag: None,
                last_modified: None,
            });
        }
    }

    // 5. HLS .m3u8
    if hls_dash::is_hls_url(url) {
        let filename = sanitize_filename(
            filename_hint
                .as_deref()
                .unwrap_or("stream_video.mp4"),
        );
        let cat = Category::Video;
        return Ok(PendingPrompt {
            prompt_id,
            url: url.to_string(),
            page_url: None,
            title: Some(filename.clone()),
            filename,
            save_dir: pick_save_dir(cat, settings),
            category: cat,
            total_bytes: None,
            resumable: false,
            headers: headers.clone(),
            source_platform: "HLS Stream".into(),
            media_options: vec![MediaOption {
                id: "hls_best".into(),
                label: "HLS Video Stream -> MP4".into(),
                video_url: url.to_string(),
                audio_url: None,
                hls_url: Some(url.to_string()),
                ext: "mp4".into(),
                total_bytes: None,
                video_bytes: None,
                audio_bytes: None,
                needs_merge: false,
                transcode_mp3: false,
                headers,
                quality_rank: 100,
            }],
            selected_option_idx: 0,
            thumbnail_url: None,
            duration_text: None,
            resolved_direct_url: Some(url.to_string()),
            etag: None,
            last_modified: None,
        });
    }

    // 6. Standard Direct HTTP/HTTPS URL probe
    let probe = probe_url(url, &headers).await.ok();
    let guessed_name = filename_hint
        .or_else(|| probe.as_ref().and_then(|p| p.filename_hint.clone()))
        .or_else(|| guess_filename_from_url(probe.as_ref().map(|p| p.final_url.as_str()).unwrap_or(url)))
        .unwrap_or_else(|| "download.bin".to_string());

    let filename = sanitize_filename(&guessed_name);
    let cat = if settings.auto_categorize {
        Category::from_filename(&filename)
    } else {
        Category::General
    };

    Ok(PendingPrompt {
        prompt_id,
        url: url.to_string(),
        page_url: None,
        title: Some(filename.clone()),
        filename,
        save_dir: pick_save_dir(cat, settings),
        category: cat,
        total_bytes: probe.as_ref().and_then(|p| p.total_bytes),
        resumable: probe.as_ref().map(|p| p.resumable).unwrap_or(false),
        headers,
        source_platform: "Direct".into(),
        media_options: Vec::new(),
        selected_option_idx: 0,
        thumbnail_url: None,
        duration_text: None,
        resolved_direct_url: Some(probe.as_ref().map(|p| p.final_url.clone()).unwrap_or_else(|| url.to_string())),
        etag: probe.as_ref().and_then(|p| p.etag.clone()),
        last_modified: probe.as_ref().and_then(|p| p.last_modified.clone()),
    })
}

pub fn pick_save_dir(cat: Category, settings: &AppSettings) -> String {
    if settings.auto_categorize {
        if let Some(dir) = settings.category_dirs.get(cat.as_str()) {
            return dir.clone();
        }
    }
    settings.default_download_dir.clone()
}

pub fn guess_filename_from_url(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let seg = parsed.path_segments()?.next_back()?;
    let decoded = percent_encoding::percent_decode_str(seg)
        .decode_utf8()
        .ok()?
        .trim()
        .to_string();
    if decoded.is_empty() || decoded == "/" {
        None
    } else {
        Some(decoded)
    }
}

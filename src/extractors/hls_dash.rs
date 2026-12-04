use crate::engine::{build_client, ProgressSnapshot, RateLimiter, TaskControl};
use crate::models::SegmentSnapshot;
use crate::muxer::remux_hls_segments;
use anyhow::{anyhow, Result};
use futures_util::stream::{self, StreamExt};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use url::Url;

pub fn is_hls_url(url: &str) -> bool {
    let clean = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    clean.ends_with(".m3u8") || url.to_ascii_lowercase().contains(".m3u8?")
}

pub async fn download_hls_stream<F>(
    playlist_url: &str,
    output_mp4_path: &Path,
    ffmpeg_custom: Option<&str>,
    headers: &HashMap<String, String>,
    max_connections: u8,
    control: Arc<TaskControl>,
    global_limiter: Arc<RateLimiter>,
    on_progress: F,
) -> Result<()>
where
    F: Fn(ProgressSnapshot) + Send + Sync + 'static,
{
    let client = build_client(headers, false)?;
    let text = client.get(playlist_url).send().await?.text().await?;
    let base_url = Url::parse(playlist_url)?;

    // If Master Playlist, choose highest bandwidth variant
    let media_playlist_url = if text.contains("#EXT-X-STREAM-INF") {
        pick_best_variant(&text, &base_url).unwrap_or_else(|| playlist_url.to_string())
    } else {
        playlist_url.to_string()
    };

    let media_text = if media_playlist_url == playlist_url {
        text
    } else {
        client.get(&media_playlist_url).send().await?.text().await?
    };
    let media_base = Url::parse(&media_playlist_url)?;

    let mut init_url: Option<String> = None;
    let mut seg_urls: Vec<String> = Vec::new();
    for line in media_text.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if l.starts_with("#EXT-X-MAP:") {
            if let Some(start) = l.find("URI=\"") {
                let rest = &l[start + 5..];
                if let Some(end) = rest.find('"') {
                    if let Ok(resolved) = media_base.join(&rest[..end]) {
                        init_url = Some(resolved.to_string());
                    }
                }
            }
            continue;
        }
        if l.starts_with('#') {
            continue;
        }
        if let Ok(resolved) = media_base.join(l) {
            seg_urls.push(resolved.to_string());
        }
    }

    if seg_urls.is_empty() {
        return Err(anyhow!("No segments found in HLS playlist"));
    }

    let seg_dir = output_mp4_path.with_extension("hls_segs");
    let _ = std::fs::create_dir_all(&seg_dir);

    let init_data = if let Some(iu) = init_url {
        Some(client.get(&iu).send().await?.bytes().await?.to_vec())
    } else {
        None
    };

    let total_segs = seg_urls.len();
    let done_count = Arc::new(AtomicUsize::new(0));
    let downloaded_bytes = Arc::new(AtomicU64::new(0));
    let on_progress = Arc::new(on_progress);
    let conns = (max_connections as usize).clamp(1, 32);
    let started_at = std::time::Instant::now();

    let indexed: Vec<(usize, String)> = seg_urls.into_iter().enumerate().collect();
    let results: Vec<Result<(usize, std::path::PathBuf)>> = stream::iter(indexed)
        .map(|(idx, seg_url)| {
            let client = client.clone();
            let seg_dir = seg_dir.clone();
            let control = control.clone();
            let global_limiter = global_limiter.clone();
            let done_count = done_count.clone();
            let downloaded_bytes = downloaded_bytes.clone();
            let on_progress = on_progress.clone();
            let init_data = init_data.clone();
            async move {
                if control.is_stopped() {
                    return Err(anyhow!("Paused"));
                }
                let seg_file = seg_dir.join(format!("seg_{:06}.ts", idx));
                if !seg_file.exists() {
                    let bytes = tokio::select! {
                        r = client.get(&seg_url).send() => r?.bytes().await?,
                        _ = control.wait_stop() => return Err(anyhow!("Paused")),
                    };
                    control.task_limiter.acquire(bytes.len(), &control).await;
                    global_limiter.acquire(bytes.len(), &control).await;
                    if control.is_stopped() {
                        return Err(anyhow!("Paused"));
                    }
                    if let Some(ref init) = init_data {
                        let mut combined = Vec::with_capacity(init.len() + bytes.len());
                        combined.extend_from_slice(init);
                        combined.extend_from_slice(&bytes);
                        tokio::fs::write(&seg_file, &combined).await?;
                    } else {
                        tokio::fs::write(&seg_file, &bytes).await?;
                    }
                    downloaded_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                } else if let Ok(meta) = tokio::fs::metadata(&seg_file).await {
                    downloaded_bytes.fetch_add(meta.len(), Ordering::Relaxed);
                }
                let d = done_count.fetch_add(1, Ordering::Relaxed) + 1;
                let dl = downloaded_bytes.load(Ordering::Relaxed);
                let elapsed = started_at.elapsed().as_secs_f64().max(0.2);
                let speed_bps = (dl as f64 / elapsed) as u64;
                let est_total = (dl as f64 / d as f64 * total_segs as f64) as u64;
                on_progress(ProgressSnapshot {
                    downloaded_bytes: dl,
                    total_bytes: Some(est_total.max(dl)),
                    speed_bps,
                    active_connections: conns as u8,
                    completed_ranges: vec![(0, dl)],
                    segments: vec![SegmentSnapshot {
                        id: 1,
                        start: 0,
                        current: d as u64,
                        end: total_segs as u64,
                        speed_bps,
                        state: format!("Segment {}/{}", d, total_segs),
                        track: "hls".to_string(),
                    }],
                });
                Ok((idx, seg_file))
            }
        })
        .buffer_unordered(conns)
        .collect()
        .await;

    if control.is_stopped() {
        return Err(anyhow!("Paused"));
    }

    let mut seg_paths = Vec::with_capacity(total_segs);
    for r in results {
        seg_paths.push(r?);
    }
    seg_paths.sort_by_key(|(idx, _)| *idx);

    let concat_list = seg_dir.join("concat.txt");
    let mut list_content = String::new();
    for (_, p) in &seg_paths {
        let s = p.to_string_lossy().replace('\'', "'\\''");
        list_content.push_str(&format!("file '{}'\n", s));
    }
    std::fs::write(&concat_list, list_content)?;

    remux_hls_segments(ffmpeg_custom, &concat_list, output_mp4_path).await?;
    let _ = std::fs::remove_dir_all(&seg_dir);
    Ok(())
}

fn pick_best_variant(master: &str, base: &Url) -> Option<String> {
    let lines: Vec<&str> = master.lines().collect();
    let mut best_bw = 0u64;
    let mut best_url = None;
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("#EXT-X-STREAM-INF:") {
            let bw = line
                .split(',')
                .find_map(|p| p.trim().strip_prefix("BANDWIDTH="))
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            if let Some(next) = lines.get(i + 1) {
                let nu = next.trim();
                if !nu.is_empty() && !nu.starts_with('#') && bw >= best_bw {
                    if let Ok(u) = base.join(nu) {
                        best_bw = bw;
                        best_url = Some(u.to_string());
                    }
                }
            }
        }
    }
    best_url
}

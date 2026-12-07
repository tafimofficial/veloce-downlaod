use crate::engine::{
    build_request_headers, shared_h2_download_shard, shared_http1_download_client,
    ProgressSnapshot, RateLimiter, TaskControl,
};
use crate::models::SegmentSnapshot;
use crate::muxer::remux_hls_segments;
use anyhow::{anyhow, Result};
use futures_util::stream::{self, StreamExt};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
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
    force_http1: bool,
    control: Arc<TaskControl>,
    global_limiter: Arc<RateLimiter>,
    on_progress: F,
) -> Result<()>
where
    F: Fn(ProgressSnapshot) + Send + Sync + 'static,
{
    let req_headers = build_request_headers(headers);
    let playlist_client = shared_h2_download_shard(0)?;
    let text = playlist_client
        .get(playlist_url)
        .headers(req_headers.clone())
        .send()
        .await?
        .text()
        .await?;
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
        playlist_client
            .get(&media_playlist_url)
            .headers(req_headers.clone())
            .send()
            .await?
            .text()
            .await?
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
        Some(
            playlist_client
                .get(&iu)
                .headers(req_headers.clone())
                .send()
                .await?
                .bytes()
                .await?
                .to_vec(),
        )
    } else {
        None
    };

    let total_segs = seg_urls.len();
    let done_count = Arc::new(AtomicUsize::new(0));
    let downloaded_bytes = Arc::new(AtomicU64::new(0));
    let on_progress = Arc::new(on_progress);
    let conns = (max_connections as usize).clamp(1, 64).min(total_segs).max(1);
    let active_in_flight = Arc::new(AtomicUsize::new(0));
    let prefer_http2 = Arc::new(AtomicBool::new(!force_http1));
    let http1_client = shared_http1_download_client()?;

    // Live 200ms rolling 1s throughput ticker for HLS segments
    let ticker_done = Arc::new(AtomicBool::new(false));
    let ticker_flag = ticker_done.clone();
    let dl_t = downloaded_bytes.clone();
    let done_t = done_count.clone();
    let act_t = active_in_flight.clone();
    let cb_t = on_progress.clone();
    let ctrl_t = control.clone();
    let ticker_handle = tokio::spawn(async move {
        let mut last_dl = 0u64;
        let mut last_tick = Instant::now();
        let mut ring: [(u64, f64); 5] = [(0, 0.2); 5];
        let mut r_idx = 0usize;
        let mut r_len = 0usize;
        let mut stop_rx = ctrl_t.subscribe_stop();

        while !ticker_flag.load(Ordering::Relaxed) && !ctrl_t.is_stopped() {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(200)) => {},
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() { break; }
                }
            }
            if ticker_flag.load(Ordering::Relaxed) || ctrl_t.is_stopped() {
                break;
            }
            let now = Instant::now();
            let dt = now.duration_since(last_tick).as_secs_f64().max(0.05);
            last_tick = now;

            let dl = dl_t.load(Ordering::Relaxed);
            let delta = dl.saturating_sub(last_dl);
            last_dl = dl;
            ring[r_idx] = (delta, dt);
            r_idx = (r_idx + 1) % ring.len();
            r_len = (r_len + 1).min(ring.len());
            let (wb, wt) = ring[..r_len]
                .iter()
                .fold((0u64, 0.0f64), |acc, &(b, t)| (acc.0 + b, acc.1 + t));
            let speed_bps = (wb as f64 / wt.max(0.05)) as u64;

            let d = done_t.load(Ordering::Relaxed);
            let est_total = if d > 0 {
                ((dl as f64 / d as f64) * total_segs as f64) as u64
            } else {
                dl
            };
            cb_t(ProgressSnapshot {
                downloaded_bytes: dl,
                total_bytes: Some(est_total.max(dl)),
                speed_bps,
                active_connections: act_t.load(Ordering::Relaxed).min(255) as u8,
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
        }
    });

    let indexed: Vec<(usize, String)> = seg_urls.into_iter().enumerate().collect();
    let results: Vec<Result<(usize, std::path::PathBuf)>> = stream::iter(indexed)
        .map(|(idx, seg_url)| {
            let seg_dir = seg_dir.clone();
            let control = control.clone();
            let global_limiter = global_limiter.clone();
            let done_count = done_count.clone();
            let downloaded_bytes = downloaded_bytes.clone();
            let init_data = init_data.clone();
            let req_headers = req_headers.clone();
            let http1_client = http1_client.clone();
            let prefer_http2 = prefer_http2.clone();
            let active_in_flight = active_in_flight.clone();
            async move {
                if control.is_stopped() {
                    return Err(anyhow!("Paused"));
                }
                let seg_file = seg_dir.join(format!("seg_{:06}.ts", idx));
                if !seg_file.exists() {
                    active_in_flight.fetch_add(1, Ordering::Relaxed);
                    let mut last_err: Option<anyhow::Error> = None;
                    let mut fetched: Option<bytes::Bytes> = None;

                    for attempt in 0..8usize {
                        if control.is_stopped() {
                            active_in_flight.fetch_sub(1, Ordering::Relaxed);
                            return Err(anyhow!("Paused"));
                        }
                        let client = if prefer_http2.load(Ordering::Relaxed) {
                            shared_h2_download_shard(idx + attempt)?
                        } else {
                            http1_client.clone()
                        };
                        let res = tokio::select! {
                            r = async {
                                let resp = client.get(&seg_url).headers(req_headers.clone()).send().await?;
                                let status = resp.status();
                                if !status.is_success() {
                                    let code = status.as_u16();
                                    if matches!(code, 400 | 421 | 426 | 505) {
                                        prefer_http2.store(true, Ordering::Relaxed);
                                    }
                                    return Err(anyhow!("HTTP {} on HLS segment {}", code, idx));
                                }
                                Ok(resp.bytes().await?)
                            } => r,
                            _ = tokio::time::sleep(Duration::from_secs(12)) => {
                                Err(anyhow!("HLS segment {} timed out", idx))
                            }
                            _ = control.wait_stop() => {
                                active_in_flight.fetch_sub(1, Ordering::Relaxed);
                                return Err(anyhow!("Paused"));
                            }
                        };

                        match res {
                            Ok(b) => {
                                fetched = Some(b);
                                break;
                            }
                            Err(e) => {
                                if !prefer_http2.load(Ordering::Relaxed) && attempt == 0 {
                                    prefer_http2.store(true, Ordering::Relaxed);
                                }
                                last_err = Some(e);
                                tokio::select! {
                                    _ = tokio::time::sleep(Duration::from_millis((150 * (attempt as u64 + 1)).min(1500))) => {},
                                    _ = control.wait_stop() => {
                                        active_in_flight.fetch_sub(1, Ordering::Relaxed);
                                        return Err(anyhow!("Paused"));
                                    }
                                }
                            }
                        }
                    }

                    active_in_flight.fetch_sub(1, Ordering::Relaxed);
                    let bytes = fetched.ok_or_else(|| {
                        last_err.unwrap_or_else(|| anyhow!("Failed HLS segment {}", idx))
                    })?;

                    if control.task_limiter.is_enabled() {
                        control.task_limiter.acquire(bytes.len(), &control).await;
                    }
                    if global_limiter.is_enabled() {
                        global_limiter.acquire(bytes.len(), &control).await;
                    }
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
                done_count.fetch_add(1, Ordering::Relaxed);
                Ok((idx, seg_file))
            }
        })
        .buffer_unordered(conns)
        .collect()
        .await;

    ticker_done.store(true, Ordering::Relaxed);
    let _ = ticker_handle.await;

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

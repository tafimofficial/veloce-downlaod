use crate::engine::{
    compute_sha256, download_file_segmented, download_file_segmented_tuned, RateLimiter, TaskControl,
};
use crate::extractors::{gdrive, github, youtube};
use crate::models::{merge_ranges, missing_ranges, sanitize_filename, Category};
use crate::muxer::find_ffmpeg;
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::net::TcpListener;

#[test]
fn test_range_math() {
    let mut r = vec![(100, 200), (0, 50), (50, 100), (150, 250), (300, 300)];
    merge_ranges(&mut r);
    assert_eq!(r, vec![(0, 250)]);

    let gaps = missing_ranges(500, &r);
    assert_eq!(gaps, vec![(250, 500)]);

    let gaps2 = missing_ranges(500, &[(100, 200), (300, 400)]);
    assert_eq!(gaps2, vec![(0, 100), (200, 300), (400, 500)]);
}

#[test]
fn test_filename_and_category() {
    assert_eq!(sanitize_filename("a<b>c:d/e\\f|g?h*.mp4"), "a_b_c_d_e_f_g_h_.mp4");
    assert_eq!(Category::from_filename("movie.mkv"), Category::Video);
    assert_eq!(Category::from_filename("archive.7z"), Category::Compressed);
    assert_eq!(Category::from_filename("setup.exe"), Category::Programs);
    assert_eq!(Category::from_filename("song.mp3"), Category::Music);
    assert_eq!(Category::from_filename("paper.pdf"), Category::Documents);
}

#[test]
fn test_url_id_parsers() {
    assert_eq!(
        youtube::extract_video_id("https://www.youtube.com/watch?v=jNQXAC9IVRw&t=10s").as_deref(),
        Some("jNQXAC9IVRw")
    );
    assert_eq!(
        youtube::extract_video_id("https://youtu.be/aqz-KE-bpKQ").as_deref(),
        Some("aqz-KE-bpKQ")
    );
    assert_eq!(
        youtube::extract_video_id("https://www.youtube.com/shorts/abcdefghijk").as_deref(),
        Some("abcdefghijk")
    );
    assert_eq!(
        gdrive::extract_file_id("https://drive.google.com/file/d/1AbCdEfGhIjKlMnOpQrStUvWxYz/view?usp=sharing").as_deref(),
        Some("1AbCdEfGhIjKlMnOpQrStUvWxYz")
    );
}

#[tokio::test]
async fn test_github_blob_rewrite() {
    let res = github::resolve_github(
        "https://github.com/rust-lang/rust/blob/master/README.md",
        &HashMap::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        res.direct_url,
        "https://raw.githubusercontent.com/rust-lang/rust/master/README.md"
    );
    assert_eq!(res.filename, "README.md");
}

#[tokio::test]
async fn test_aggressive_segmented_download_pause_resume_integrity() {
    // 5 MB deterministic payload
    let total_len = 5 * 1024 * 1024;
    let payload: Vec<u8> = (0..total_len)
        .map(|i| ((i * 31 + (i >> 8)) & 0xff) as u8)
        .collect();
    let payload = Arc::new(payload);

    let app = Router::new()
        .route(
            "/big.bin",
            get(|State(data): State<Arc<Vec<u8>>>, headers: HeaderMap| async move {
                let len = data.len();
                if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                    if let Some(spec) = range_val.strip_prefix("bytes=") {
                        let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                        let s: usize = s_str.parse().unwrap_or(0);
                        let e: usize = if e_str.is_empty() {
                            len - 1
                        } else {
                            e_str.parse::<usize>().unwrap_or(len - 1).min(len - 1)
                        };
                        let slice = data[s..=e].to_vec();
                        return Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::ACCEPT_RANGES, "bytes")
                            .header(header::CONTENT_LENGTH, slice.len())
                            .header(header::CONTENT_RANGE, format!("bytes {}-{}/{}", s, e, len))
                            .body(Body::from(slice))
                            .unwrap();
                    }
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, len)
                    .body(Body::from((*data).clone()))
                    .unwrap()
            }),
        )
        .with_state(payload.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp_dir = std::env::temp_dir().join(format!("velocedm_test_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let part_file = tmp_dir.join("big.bin.velocepart");
    let url = format!("http://127.0.0.1:{}/big.bin", port);

    // Phase 1: Start with 16 aggressive connections, cancel after >= 1MB downloaded to simulate Pause!
    let ctrl1 = Arc::new(TaskControl::new(None));
    let ctrl1_clone = ctrl1.clone();
    let global_lim = Arc::new(RateLimiter::new(None));

    let (ranges_after_pause, tot1, res1) = download_file_segmented(
        url.clone(),
        &part_file,
        HashMap::new(),
        None,
        true,
        Vec::new(),
        16,
        true,
        "main",
        ctrl1.clone(),
        global_lim.clone(),
        move |snap| {
            if snap.downloaded_bytes >= 1_000_000 {
                ctrl1_clone.request_stop();
            }
        },
    )
    .await
    .unwrap();

    assert!(res1);
    assert_eq!(tot1, Some(total_len as u64));

    // Phase 2: Resume from saved ranges to completion!
    let ctrl2 = Arc::new(TaskControl::new(None));
    let (final_ranges, tot2, _) = download_file_segmented(
        url,
        &part_file,
        HashMap::new(),
        tot1,
        true,
        ranges_after_pause,
        16,
        true,
        "main",
        ctrl2,
        global_lim,
        |_| {},
    )
    .await
    .unwrap();

    assert_eq!(tot2, Some(total_len as u64));
    assert_eq!(final_ranges, vec![(0, total_len as u64)]);

    // Verify exact byte-for-byte SHA-256 match!
    use sha2::{Digest, Sha256};
    let expected_sha = hex::encode(Sha256::digest(&*payload));
    let actual_sha = compute_sha256(&part_file).unwrap();
    assert_eq!(actual_sha, expected_sha);

    let _ = std::fs::remove_dir_all(&tmp_dir);
    server.abort();
}

#[tokio::test]
async fn test_resilient_recovery_on_transient_errors_and_eof() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let total_len = 2 * 1024 * 1024;
    let payload: Vec<u8> = (0..total_len).map(|i| ((i * 73 + 11) & 0xff) as u8).collect();
    let payload = Arc::new(payload);
    let req_counter = Arc::new(AtomicUsize::new(0));

    let app = Router::new()
        .route(
            "/flaky.bin",
            get(|State((data, cnt)): State<(Arc<Vec<u8>>, Arc<AtomicUsize>)>, headers: HeaderMap| async move {
                let n = cnt.fetch_add(1, Ordering::Relaxed);
                let len = data.len();
                if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                    if let Some(spec) = range_val.strip_prefix("bytes=") {
                        let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                        let s: usize = s_str.parse().unwrap_or(0);
                        let e: usize = if e_str.is_empty() {
                            len - 1
                        } else {
                            e_str.parse::<usize>().unwrap_or(len - 1).min(len - 1)
                        };
                        // Simulate transient 503 outage on early range calls and truncated premature EOF on others!
                        if s > 0 && (n == 2 || n == 3 || n == 5) {
                            return Response::builder()
                                .status(StatusCode::SERVICE_UNAVAILABLE)
                                .body(Body::empty())
                                .unwrap();
                        }
                        if s > 0 && n == 4 && e > s + 4096 {
                            let partial = bytes::Bytes::from(data[s..s + 4096].to_vec());
                            let err_stream = futures_util::stream::iter(vec![
                                Ok::<bytes::Bytes, std::io::Error>(partial),
                                Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "simulated tcp drop")),
                            ]);
                            return Response::builder()
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header(header::ACCEPT_RANGES, "bytes")
                                .header(header::CONTENT_LENGTH, e - s + 1)
                                .header(header::CONTENT_RANGE, format!("bytes {}-{}/{}", s, e, len))
                                .body(Body::from_stream(err_stream))
                                .unwrap();
                        }
                        let slice = data[s..=e].to_vec();
                        return Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::ACCEPT_RANGES, "bytes")
                            .header(header::CONTENT_LENGTH, slice.len())
                            .header(header::CONTENT_RANGE, format!("bytes {}-{}/{}", s, e, len))
                            .body(Body::from(slice))
                            .unwrap();
                    }
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, len)
                    .body(Body::from((*data).clone()))
                    .unwrap()
            }),
        )
        .with_state((payload.clone(), req_counter));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp_dir = std::env::temp_dir().join(format!("velocedm_flaky_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let part_file = tmp_dir.join("flaky.bin.velocepart");
    let ctrl = Arc::new(TaskControl::new(None));
    let lim = Arc::new(RateLimiter::new(None));

    let (ranges, tot, _) = download_file_segmented(
        format!("http://127.0.0.1:{}/flaky.bin", port),
        &part_file,
        HashMap::new(),
        None,
        true,
        Vec::new(),
        8,
        true,
        "main",
        ctrl,
        lim,
        |_| {},
    )
    .await
    .expect("Flaky server should recover cleanly");

    assert_eq!(tot, Some(total_len as u64));
    assert_eq!(ranges, vec![(0, total_len as u64)]);

    use sha2::{Digest, Sha256};
    assert_eq!(
        compute_sha256(&part_file).unwrap(),
        hex::encode(Sha256::digest(&*payload))
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
    server.abort();
}

#[test]
fn test_ffmpeg_detected_on_system() {
    let ff = find_ffmpeg(None);
    assert!(ff.is_some(), "FFmpeg should be detected on this system");
}

#[cfg(windows)]
#[test]
fn test_sparse_allocation_saves_disk_space() {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::FileExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCompressedFileSizeW(lp_file_name: *const u16, lp_file_size_high: *mut u32) -> u32;
    }

    let tmp = std::env::temp_dir().join(format!("velocedm_sparse_{}.bin", uuid::Uuid::new_v4()));
    let f = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&tmp)
        .unwrap();
    crate::engine::set_ntfs_sparse(&f, true);
    f.set_len(20 * 1024 * 1024).unwrap(); // 20 MB logical size
    let data: Vec<u8> = (0..65536).map(|i| ((i * 17) & 0xff) as u8).collect();
    f.seek_write(&data, 10 * 1024 * 1024).unwrap(); // write 64 KB at 10 MB offset
    f.sync_all().unwrap();
    drop(f);

    let wide: Vec<u16> = tmp.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut hi: u32 = 0;
    let lo = unsafe { GetCompressedFileSizeW(wide.as_ptr(), &mut hi) };
    let actual_disk_bytes = ((hi as u64) << 32) | (lo as u64);
    assert!(
        actual_disk_bytes < 512 * 1024,
        "Sparse 20MB file with 64KB written should use < 512KB on disk, used {}",
        actual_disk_bytes
    );
    let _ = std::fs::remove_file(&tmp);
}

#[tokio::test]
async fn test_live_youtube_resolution() {
    let yt = youtube::resolve_youtube("https://www.youtube.com/watch?v=aqz-KE-bpKQ", &HashMap::new())
        .await
        .expect("Live YouTube Innertube resolution should succeed");
    assert!(!yt.options.is_empty());
    let has_hd_merge = yt.options.iter().any(|o| o.needs_merge && o.audio_url.is_some());
    assert!(has_hd_merge, "Expected adaptive HD video + audio merge options");

    let yt2 = youtube::resolve_youtube("https://www.youtube.com/watch?v=Xi1An_lNw_M", &HashMap::new())
        .await
        .expect("Xi1An_lNw_M should resolve cleanly");
    assert!(!yt2.options.is_empty());
    assert!(!yt2.options[0].video_url.starts_with("resolve:"));
}

#[tokio::test]
async fn test_live_youtube_video_audio_download_and_merge() {
    let yt = youtube::resolve_youtube("https://www.youtube.com/watch?v=jNQXAC9IVRw", &HashMap::new())
        .await
        .expect("Resolve Me at the zoo");
    let opt = yt
        .options
        .iter()
        .find(|o| o.needs_merge && o.audio_url.is_some() && o.ext == "mp4")
        .or_else(|| yt.options.iter().find(|o| o.needs_merge && o.audio_url.is_some()))
        .expect("Should find separate video+audio merge option");

    let tmp_dir = std::env::temp_dir().join(format!("velocedm_yt_test_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let v_part = tmp_dir.join("vid.mp4");
    let a_part = tmp_dir.join("aud.m4a");
    let merged_out = tmp_dir.join("final_merged.mp4");

    let ctrl = Arc::new(TaskControl::new(None));
    let lim = Arc::new(RateLimiter::new(None));

    let (rv, tv, _) = download_file_segmented(
        opt.video_url.clone(),
        &v_part,
        opt.headers.clone(),
        opt.video_bytes,
        true,
        Vec::new(),
        8,
        true,
        "video",
        ctrl.clone(),
        lim.clone(),
        |_| {},
    )
    .await
    .expect("Video stream download");

    let (ra, ta, _) = download_file_segmented(
        opt.audio_url.clone().unwrap(),
        &a_part,
        opt.headers.clone(),
        opt.audio_bytes,
        true,
        Vec::new(),
        4,
        true,
        "audio",
        ctrl,
        lim,
        |_| {},
    )
    .await
    .expect("Audio stream download");

    assert!(!rv.is_empty() && tv.unwrap_or(0) > 0);
    assert!(!ra.is_empty() && ta.unwrap_or(0) > 0);

    let out_path = crate::muxer::merge_video_audio(None, &v_part, &a_part, &merged_out)
        .await
        .expect("FFmpeg video+audio merge should succeed");
    assert!(out_path.exists());
    let size = std::fs::metadata(&out_path).unwrap().len();
    assert!(size > 50_000, "Merged output MP4 should be non-trivial ({} bytes)", size);
    println!("Merged YouTube MP4 successfully: {} bytes at {:?}", size, out_path);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn test_32_connection_async_disk_pipeline_integrity() {
    // 16 MB payload downloaded over 32 parallel HTTP/1.1 connections using the dedicated async disk writer
    let total_len = 16 * 1024 * 1024;
    let payload: Vec<u8> = (0..total_len)
        .map(|i| ((i * 19 + (i >> 9)) & 0xff) as u8)
        .collect();
    let payload = Arc::new(payload);

    let app = Router::new()
        .route(
            "/maxbw.bin",
            get(|State(data): State<Arc<Vec<u8>>>, headers: HeaderMap| async move {
                let len = data.len();
                if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                    if let Some(spec) = range_val.strip_prefix("bytes=") {
                        let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                        let s: usize = s_str.parse().unwrap_or(0);
                        let e: usize = if e_str.is_empty() {
                            len - 1
                        } else {
                            e_str.parse::<usize>().unwrap_or(len - 1).min(len - 1)
                        };
                        let slice = data[s..=e].to_vec();
                        return Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::ACCEPT_RANGES, "bytes")
                            .header(header::CONTENT_LENGTH, slice.len())
                            .header(header::CONTENT_RANGE, format!("bytes {}-{}/{}", s, e, len))
                            .body(Body::from(slice))
                            .unwrap();
                    }
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, len)
                    .body(Body::from((*data).clone()))
                    .unwrap()
            }),
        )
        .with_state(payload.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp_dir = std::env::temp_dir().join(format!("velocedm_32c_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let part_file = tmp_dir.join("maxbw.bin.velocepart");
    let ctrl = Arc::new(TaskControl::new(None));
    let lim = Arc::new(RateLimiter::new(None));

    let (ranges, tot, resumable) = download_file_segmented(
        format!("http://127.0.0.1:{}/maxbw.bin", port),
        &part_file,
        HashMap::new(),
        None,
        true,
        Vec::new(),
        32,
        true,
        "main",
        ctrl,
        lim,
        |_| {},
    )
    .await
    .expect("32-connection download should succeed");

    assert!(resumable);
    assert_eq!(tot, Some(total_len as u64));
    assert_eq!(ranges, vec![(0, total_len as u64)]);

    use sha2::{Digest, Sha256};
    let expected = hex::encode(Sha256::digest(&*payload));
    let actual = compute_sha256(&part_file).unwrap();
    assert_eq!(actual, expected);

    let _ = std::fs::remove_dir_all(&tmp_dir);
    server.abort();
}

#[test]
fn test_settings_v2_migration_defaults_to_32_connections() {
    let legacy_json = serde_json::json!({
        "default_download_dir": "C:\\Users\\T\\Downloads\\VeloceDM",
        "category_dirs": {},
        "default_connections": 16,
        "max_concurrent_downloads": 4,
        "global_speed_limit_kbps": null,
        "start_with_windows": true,
        "auto_start_downloads": true,
        "show_progress_window_on_start": true,
        "show_complete_popup": true,
        "play_complete_sound": true,
        "monitor_clipboard": false,
        "intercept_browser_downloads": true,
        "auto_categorize": true,
        "aggressive_http1_sockets": true,
        "prevent_sleep_while_downloading": true,
        "theme": "dark",
        "bridge_port": 47890,
        "ffmpeg_path": null,
        "scheduler_enabled": false,
        "scheduler_start_time": null,
        "scheduler_stop_time": null,
        "recent_dirs": []
    });

    let mut s: crate::models::AppSettings = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(s.settings_version, 0);
    assert!(s.max_bandwidth_priority);

    assert!(crate::storage::upgrade_settings_schema(&mut s));
    assert_eq!(s.default_connections, 32);
    assert_eq!(s.settings_version, 2);
    assert!(!crate::storage::upgrade_settings_schema(&mut s));

    // User manual choice stays preserved once upgraded
    s.default_connections = 48;
    assert!(!crate::storage::upgrade_settings_schema(&mut s));
    assert_eq!(s.default_connections, 48);

    let def = crate::models::AppSettings::default();
    assert_eq!(def.default_connections, 32);
    assert!(def.max_bandwidth_priority);
}

#[test]
fn test_browser_extensions_manifests_and_sync() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let cr_dir = root.join("extension");
    let ff_dir = root.join("extension-firefox");

    let cr_manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(cr_dir.join("manifest.json")).unwrap(),
    )
    .expect("Chromium manifest.json must be valid JSON");
    assert_eq!(cr_manifest["manifest_version"], 3);
    assert!(cr_manifest["background"]["service_worker"].is_string());
    assert!(cr_manifest["action"].is_object());

    let ff_manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(ff_dir.join("manifest.json")).unwrap(),
    )
    .expect("Firefox manifest.json must be valid JSON");
    assert_eq!(ff_manifest["manifest_version"], 2);
    assert!(ff_manifest["browser_specific_settings"]["gecko"]["id"].is_string());
    assert!(ff_manifest["background"]["scripts"].is_array());
    assert!(ff_manifest["browser_action"].is_object());
    let perms = ff_manifest["permissions"].as_array().unwrap();
    assert!(perms.iter().any(|p| p == "<all_urls>"));
    assert_eq!(
        ff_manifest["content_scripts"][0]["world"],
        serde_json::json!("MAIN")
    );

    // Ensure shared scripts, HTML, and icons remain byte-identical across Chromium and Firefox extensions
    for rel in [
        "background.js",
        "content-main.js",
        "content-ui.js",
        "popup.html",
        "popup.js",
        "icons/icon16.png",
        "icons/icon48.png",
        "icons/icon128.png",
    ] {
        let a = std::fs::read(cr_dir.join(rel)).unwrap();
        let b = std::fs::read(ff_dir.join(rel)).unwrap();
        assert_eq!(a, b, "Shared extension file '{}' drifted between Chromium and Firefox", rel);
    }
}

#[tokio::test]
async fn test_slow_tail_hedged_racing_and_stalled_socket_recovery() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let total_len = 4 * 1024 * 1024;
    let payload: Vec<u8> = (0..total_len).map(|i| ((i * 53 + 7) & 0xff) as u8).collect();
    let payload = Arc::new(payload);
    let stall_once = Arc::new(AtomicUsize::new(0));

    let app = Router::new()
        .route(
            "/tailstall.bin",
            get(|State((data, cnt)): State<(Arc<Vec<u8>>, Arc<AtomicUsize>)>, headers: HeaderMap| async move {
                let len = data.len();
                if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                    if let Some(spec) = range_val.strip_prefix("bytes=") {
                        let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                        let s: usize = s_str.parse().unwrap_or(0);
                        let e: usize = if e_str.is_empty() {
                            len - 1
                        } else {
                            e_str.parse::<usize>().unwrap_or(len - 1).min(len - 1)
                        };
                        // Stall the very last segment on its first fetch to force slow/tail recovery & hedging!
                        if s >= len - 512 * 1024 && cnt.fetch_add(1, Ordering::Relaxed) == 0 {
                            let first_chunk = bytes::Bytes::from(data[s..s + 4096].to_vec());
                            let stalled_stream = futures_util::stream::unfold(0u8, move |stage| {
                                let fc = first_chunk.clone();
                                async move {
                                    if stage == 0 {
                                        Some((Ok::<bytes::Bytes, std::io::Error>(fc), 1))
                                    } else {
                                        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                                        None
                                    }
                                }
                            });
                            return Response::builder()
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header(header::ACCEPT_RANGES, "bytes")
                                .header(header::CONTENT_LENGTH, e - s + 1)
                                .header(header::CONTENT_RANGE, format!("bytes {}-{}/{}", s, e, len))
                                .body(Body::from_stream(stalled_stream))
                                .unwrap();
                        }
                        let slice = data[s..=e].to_vec();
                        return Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::ACCEPT_RANGES, "bytes")
                            .header(header::CONTENT_LENGTH, slice.len())
                            .header(header::CONTENT_RANGE, format!("bytes {}-{}/{}", s, e, len))
                            .body(Body::from(slice))
                            .unwrap();
                    }
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, len)
                    .body(Body::from((*data).clone()))
                    .unwrap()
            }),
        )
        .with_state((payload.clone(), stall_once));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp_dir = std::env::temp_dir().join(format!("velocedm_hedge_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let part_file = tmp_dir.join("tailstall.bin.velocepart");
    let ctrl = Arc::new(TaskControl::new(None));
    let lim = Arc::new(RateLimiter::new(None));

    let started = std::time::Instant::now();
    let (ranges, tot, _) = download_file_segmented_tuned(
        format!("http://127.0.0.1:{}/tailstall.bin", port),
        &part_file,
        HashMap::new(),
        None,
        true,
        Vec::new(),
        16,
        true,
        true,
        "main",
        ctrl,
        lim,
        |_| {},
    )
    .await
    .expect("Hedged tail recovery should succeed quickly");
    let elapsed = started.elapsed();

    assert_eq!(tot, Some(total_len as u64));
    assert_eq!(ranges, vec![(0, total_len as u64)]);
    assert!(
        elapsed.as_secs_f64() < 4.5,
        "Tail hedging/recovery took too long: {:?}",
        elapsed
    );

    use sha2::{Digest, Sha256};
    assert_eq!(
        compute_sha256(&part_file).unwrap(),
        hex::encode(Sha256::digest(&*payload))
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
    server.abort();
}

#[tokio::test]
async fn test_single_stream_async_disk_writer_integrity() {
    let total_len = 3 * 1024 * 1024 + 12345;
    let payload: Vec<u8> = (0..total_len).map(|i| ((i * 29 + 3) & 0xff) as u8).collect();
    let payload = Arc::new(payload);

    let app = Router::new()
        .route(
            "/single.bin",
            get(|State(data): State<Arc<Vec<u8>>>| async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_LENGTH, data.len())
                    .body(Body::from((*data).clone()))
                    .unwrap()
            }),
        )
        .with_state(payload.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp_dir = std::env::temp_dir().join(format!("velocedm_single_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let part_file = tmp_dir.join("single.bin.velocepart");
    let ctrl = Arc::new(TaskControl::new(None));
    let lim = Arc::new(RateLimiter::new(None));

    let (ranges, tot, resumable) = download_file_segmented_tuned(
        format!("http://127.0.0.1:{}/single.bin", port),
        &part_file,
        HashMap::new(),
        None,
        false,
        Vec::new(),
        32,
        true,
        true,
        "main",
        ctrl,
        lim,
        |_| {},
    )
    .await
    .expect("Single stream async disk download should succeed");

    assert!(!resumable);
    assert_eq!(tot, Some(total_len as u64));
    assert_eq!(ranges, vec![(0, total_len as u64)]);

    use sha2::{Digest, Sha256};
    assert_eq!(
        compute_sha256(&part_file).unwrap(),
        hex::encode(Sha256::digest(&*payload))
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
    server.abort();
}

#[tokio::test]
async fn test_adaptive_scaling_with_per_connection_throttle() {
    let total_len = 16 * 1024 * 1024;
    let payload: Vec<u8> = (0..total_len).map(|i| ((i * 41 + 13) & 0xff) as u8).collect();
    let payload = Arc::new(payload);

    let app = Router::new()
        .route(
            "/shaped.bin",
            get(|State(data): State<Arc<Vec<u8>>>, headers: HeaderMap| async move {
                let len = data.len();
                let (s, e) = if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                    if let Some(spec) = range_val.strip_prefix("bytes=") {
                        let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                        let s: usize = s_str.parse().unwrap_or(0);
                        let e: usize = if e_str.is_empty() {
                            len - 1
                        } else {
                            e_str.parse::<usize>().unwrap_or(len - 1).min(len - 1)
                        };
                        (s, e)
                    } else {
                        (0, len - 1)
                    }
                } else {
                    (0, len - 1)
                };

                let slice = data[s..=e].to_vec();
                let stream = futures_util::stream::unfold((slice, 0usize), |(buf, pos)| async move {
                    if pos >= buf.len() {
                        return None;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    let next_end = (pos + 16 * 1024).min(buf.len());
                    let chunk = bytes::Bytes::copy_from_slice(&buf[pos..next_end]);
                    Some((Ok::<bytes::Bytes, std::io::Error>(chunk), (buf, next_end)))
                });
                Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, e - s + 1)
                    .header(header::CONTENT_RANGE, format!("bytes {}-{}/{}", s, e, len))
                    .body(Body::from_stream(stream))
                    .unwrap()
            }),
        )
        .with_state(payload.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp_dir = std::env::temp_dir().join(format!("velocedm_adapt_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let part_file = tmp_dir.join("shaped.bin.velocepart");
    let ctrl = Arc::new(TaskControl::new(None));
    let lim = Arc::new(RateLimiter::new(None));
    let peak_conns = Arc::new(std::sync::atomic::AtomicU8::new(0));
    let peak_clone = peak_conns.clone();

    let (ranges, tot, resumable) = download_file_segmented_tuned(
        format!("http://127.0.0.1:{}/shaped.bin", port),
        &part_file,
        HashMap::new(),
        None,
        true,
        Vec::new(),
        16,
        true,
        true,
        "main",
        ctrl,
        lim,
        move |snap| {
            let cur = snap.active_connections;
            peak_clone.fetch_max(cur, std::sync::atomic::Ordering::Relaxed);
        },
    )
    .await
    .expect("Adaptive scaling download should succeed");

    assert!(resumable);
    assert_eq!(tot, Some(total_len as u64));
    assert_eq!(ranges, vec![(0, total_len as u64)]);
    let peak = peak_conns.load(std::sync::atomic::Ordering::Relaxed);
    println!("Adaptive scaling peak active connections: {}", peak);
    assert!(peak > 16, "Expected adaptive scaling above 16 connections, saw {}", peak);

    use sha2::{Digest, Sha256};
    assert_eq!(
        compute_sha256(&part_file).unwrap(),
        hex::encode(Sha256::digest(&*payload))
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
    server.abort();
}

use crate::extractors::analyze_url;
use crate::manager::DownloadManager;
use crate::models::{
    sanitize_filename, Category, ExtensionSniffedMedia, MediaOption, PendingPrompt,
    StartDownloadRequest,
};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::Emitter;
use tokio::time::Duration;

#[derive(Deserialize)]
pub struct InterceptPayload {
    pub url: String,
    pub filename: Option<String>,
    pub page_url: Option<String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub cookies: Option<String>,
    pub file_size: Option<u64>,
    pub silent_start: Option<bool>,
    pub force_prompt: Option<bool>,
}

#[derive(Deserialize)]
pub struct MediaResolvePayload {
    pub page_url: String,
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
}

#[derive(Deserialize)]
pub struct MediaDownloadPayload {
    pub page_url: String,
    pub title: String,
    pub platform: Option<String>,
    pub thumbnail_url: Option<String>,
    pub option: MediaOption,
    pub all_options: Option<Vec<MediaOption>>,
    pub selected_idx: Option<usize>,
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub instant_start: Option<bool>,
    pub force_prompt: Option<bool>,
}

#[derive(Serialize)]
struct HealthResponse {
    ok: bool,
    app: &'static str,
    version: &'static str,
    active_count: usize,
    total_count: usize,
    total_speed_bps: u64,
    intercept_enabled: bool,
    auto_start: bool,
}

pub fn spawn_bridge_server(mgr: Arc<DownloadManager>, port: u16) {
    tauri::async_runtime::spawn(async move {
        let app = Router::new()
            .route("/health", get(handle_health))
            .route("/api/intercept", post(handle_intercept))
            .route("/api/media/sniff", post(handle_sniff))
            .route("/api/media/resolve", post(handle_media_resolve))
            .route("/api/media/download", post(handle_media_download))
            .route("/api/open-main", post(handle_open_main))
            .route("/api/open-batch", post(handle_open_batch))
            .route("/ws", get(handle_ws))
            .layer(axum::middleware::from_fn(cors_middleware))
            .with_state(mgr);

        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        if let Ok(listener) = tokio::net::TcpListener::bind(addr).await {
            let _ = axum::serve(listener, app).await;
        } else if let Ok(listener) = tokio::net::TcpListener::bind("127.0.0.1:47891").await {
            let _ = axum::serve(listener, app).await;
        }
    });
}

async fn cors_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        add_cors_headers(resp.headers_mut());
        return resp;
    }
    let mut resp = next.run(req).await;
    add_cors_headers(resp.headers_mut());
    resp
}

fn add_cors_headers(headers: &mut axum::http::HeaderMap) {
    headers.insert("Access-Control-Allow-Origin", HeaderValue::from_static("*"));
    headers.insert(
        "Access-Control-Allow-Methods",
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    headers.insert(
        "Access-Control-Allow-Headers",
        HeaderValue::from_static("Content-Type, Authorization"),
    );
    headers.insert(
        "Access-Control-Allow-Private-Network",
        HeaderValue::from_static("true"),
    );
}

async fn handle_health(State(mgr): State<Arc<DownloadManager>>) -> Json<HealthResponse> {
    let tasks = mgr.tasks.read();
    let active_count = tasks
        .iter()
        .filter(|t| {
            matches!(
                t.status,
                crate::models::DownloadStatus::Downloading
                    | crate::models::DownloadStatus::Probing
                    | crate::models::DownloadStatus::Merging
            )
        })
        .count();
    let total_speed_bps: u64 = tasks.iter().map(|t| t.speed_bps).sum();
    let (intercept_enabled, auto_start) = {
        let s = mgr.settings.read();
        (s.intercept_browser_downloads, s.auto_start_downloads)
    };

    Json(HealthResponse {
        ok: true,
        app: "VeloceDM",
        version: "1.1.0",
        active_count,
        total_count: tasks.len(),
        total_speed_bps,
        intercept_enabled,
        auto_start,
    })
}

async fn handle_intercept(
    State(mgr): State<Arc<DownloadManager>>,
    Json(payload): Json<InterceptPayload>,
) -> impl IntoResponse {
    let mut headers = HashMap::new();
    if let Some(ua) = payload.user_agent {
        headers.insert("User-Agent".into(), ua);
    }
    if let Some(refe) = payload.referer.or(payload.page_url.clone()) {
        headers.insert("Referer".into(), refe);
    }
    if let Some(ck) = payload.cookies {
        if !ck.is_empty() {
            headers.insert("Cookie".into(), ck);
        }
    }

    let settings = mgr.settings.read().clone();
    let prompt = match analyze_url(&payload.url, headers.clone(), &settings, payload.filename.clone()).await {
        Ok(mut p) => {
            if let Some(fnm) = payload.filename {
                if !fnm.trim().is_empty() {
                    p.filename = sanitize_filename(&fnm);
                }
            }
            if p.total_bytes.is_none() {
                p.total_bytes = payload.file_size;
            }
            p
        }
        Err(_) => {
            let fname = sanitize_filename(
                payload
                    .filename
                    .as_deref()
                    .unwrap_or("download.bin"),
            );
            let cat = Category::from_filename(&fname);
            PendingPrompt {
                prompt_id: uuid::Uuid::new_v4().to_string(),
                url: payload.url.clone(),
                page_url: payload.page_url,
                title: Some(fname.clone()),
                filename: fname,
                save_dir: crate::extractors::pick_save_dir(cat, &settings),
                category: cat,
                total_bytes: payload.file_size,
                resumable: true,
                headers,
                source_platform: "Browser".into(),
                media_options: Vec::new(),
                selected_option_idx: 0,
                thumbnail_url: None,
                duration_text: None,
                resolved_direct_url: Some(payload.url),
                etag: None,
                last_modified: None,
            }
        }
    };

    let auto_start = (settings.auto_start_downloads || payload.silent_start.unwrap_or(false))
        && !payload.force_prompt.unwrap_or(false);

    if auto_start {
        let first_opt = prompt.media_options.first().cloned();
        let req = StartDownloadRequest {
            prompt_id: None,
            url: prompt.url.clone(),
            resolved_url: first_opt
                .as_ref()
                .map(|o| o.video_url.clone())
                .or_else(|| prompt.resolved_direct_url.clone()),
            audio_url: first_opt.as_ref().and_then(|o| o.audio_url.clone()),
            hls_url: first_opt.as_ref().and_then(|o| o.hls_url.clone()),
            filename: prompt.filename.clone(),
            save_dir: prompt.save_dir.clone(),
            category: Some(prompt.category),
            connections: None,
            start_immediately: true,
            completion_action: None,
            speed_limit_kbps: None,
            headers: Some(
                first_opt
                    .as_ref()
                    .map(|o| o.headers.clone())
                    .unwrap_or_else(|| prompt.headers.clone()),
            ),
            source_platform: Some(prompt.source_platform.clone()),
            media_label: first_opt.map(|o| o.label),
            transcode_mp3: Some(false),
            total_bytes: prompt.total_bytes,
            video_bytes: None,
            audio_bytes: None,
            resumable: Some(prompt.resumable),
            etag: prompt.etag.clone(),
            last_modified: prompt.last_modified.clone(),
            queue_name: None,
        };
        if let Ok(task) = mgr.create_and_maybe_start_download(req) {
            return Json(serde_json::json!({ "ok": true, "started": true, "task_id": task.id }));
        }
    }

    let pid = prompt.prompt_id.clone();
    mgr.register_prompt(prompt);
    let _ = mgr.open_new_download_window(&pid);

    Json(serde_json::json!({ "ok": true, "prompt_id": pid }))
}

async fn handle_sniff(
    State(mgr): State<Arc<DownloadManager>>,
    Json(payload): Json<ExtensionSniffedMedia>,
) -> Json<serde_json::Value> {
    mgr.record_sniffed_media(payload);
    Json(serde_json::json!({ "ok": true }))
}

async fn handle_media_resolve(
    State(mgr): State<Arc<DownloadManager>>,
    Json(payload): Json<MediaResolvePayload>,
) -> Json<serde_json::Value> {
    let settings = mgr.settings.read().clone();
    let mut headers = HashMap::new();
    if let Some(ua) = payload.user_agent {
        headers.insert("User-Agent".into(), ua);
    }
    if let Some(ck) = payload.cookies {
        if !ck.is_empty() {
            headers.insert("Cookie".into(), ck);
        }
    }

    match analyze_url(&payload.page_url, headers, &settings, None).await {
        Ok(p) => Json(serde_json::json!({
            "ok": true,
            "title": p.title.unwrap_or(p.filename),
            "platform": p.source_platform,
            "thumbnail_url": p.thumbnail_url,
            "options": p.media_options
        })),
        Err(e) => Json(serde_json::json!({
            "ok": false,
            "error": e.to_string(),
            "options": []
        })),
    }
}

async fn handle_media_download(
    State(mgr): State<Arc<DownloadManager>>,
    Json(payload): Json<MediaDownloadPayload>,
) -> Json<serde_json::Value> {
    let settings = mgr.settings.read().clone();
    let mut headers = payload.option.headers.clone();
    if let Some(ua) = payload.user_agent {
        headers.entry("User-Agent".into()).or_insert(ua);
    }
    if let Some(ck) = payload.cookies {
        if !ck.is_empty() {
            headers.entry("Cookie".into()).or_insert(ck);
        }
    }
    if let Some(rf) = payload.referer {
        headers.entry("Referer".into()).or_insert(rf);
    }

    let mut opt = payload.option.clone();
    let is_native_mobile_client = |hdrs: &HashMap<String, String>| -> bool {
        hdrs.get("User-Agent")
            .or_else(|| hdrs.get("user-agent"))
            .map(|ua| {
                ua.contains("com.google.ios.youtube")
                    || ua.contains("vr.oculus")
                    || ua.contains("com.google.android.youtube")
            })
            .unwrap_or(false)
    };

    if !is_native_mobile_client(&opt.headers) {
        for (k, v) in &headers {
            opt.headers.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }

    let mut all_opts = payload.all_options.unwrap_or_else(|| vec![opt.clone()]);
    for o in &mut all_opts {
        if !is_native_mobile_client(&o.headers) {
            for (k, v) in &headers {
                o.headers.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }

    let mut selected_idx = payload.selected_idx.unwrap_or(0).min(all_opts.len().saturating_sub(1));
    let mut resolved_title = payload.title.clone();

    if opt.video_url.is_empty() || opt.video_url.starts_with("resolve:") {
        match analyze_url(&payload.page_url, headers.clone(), &settings, None).await {
            Ok(analyzed) if !analyzed.media_options.is_empty() => {
                all_opts = analyzed.media_options;
                selected_idx = 0;
                if let Some(t) = analyzed.title {
                    resolved_title = t;
                }
            }
            Ok(analyzed) => {
                if let Some(direct) = analyzed.resolved_direct_url {
                    all_opts[0].video_url = direct;
                    selected_idx = 0;
                }
            }
            Err(e) => {
                return Json(serde_json::json!({ "ok": false, "error": e.to_string() }));
            }
        }
    }

    let chosen = all_opts.get(selected_idx).cloned().unwrap_or(opt);
    if chosen.video_url.is_empty() || chosen.video_url.starts_with("resolve:") {
        return Json(serde_json::json!({
            "ok": false,
            "error": "Could not resolve a direct playable media stream URL"
        }));
    }

    let ext = if chosen.ext.is_empty() { "mp4" } else { &chosen.ext };
    let fname = sanitize_filename(&format!("{}.{}", resolved_title, ext));
    let cat = if chosen.transcode_mp3 || ext == "m4a" || ext == "mp3" || ext == "opus" {
        Category::Music
    } else {
        Category::Video
    };
    let save_dir = crate::extractors::pick_save_dir(cat, &settings);

    let auto_start = (settings.auto_start_downloads || payload.instant_start.unwrap_or(false))
        && !payload.force_prompt.unwrap_or(false);

    if auto_start {
        let req = StartDownloadRequest {
            prompt_id: None,
            url: payload.page_url,
            resolved_url: Some(chosen.video_url),
            audio_url: chosen.audio_url,
            hls_url: chosen.hls_url,
            filename: fname,
            save_dir,
            category: Some(cat),
            connections: None,
            start_immediately: true,
            completion_action: None,
            speed_limit_kbps: None,
            headers: Some(chosen.headers),
            source_platform: payload.platform.or(Some("Media".into())),
            media_label: Some(chosen.label),
            transcode_mp3: Some(chosen.transcode_mp3),
            total_bytes: chosen.total_bytes,
            video_bytes: chosen.video_bytes,
            audio_bytes: chosen.audio_bytes,
            resumable: Some(true),
            etag: None,
            last_modified: None,
            queue_name: None,
        };
        return match mgr.create_and_maybe_start_download(req) {
            Ok(t) => Json(serde_json::json!({ "ok": true, "started": true, "task_id": t.id })),
            Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        };
    }

    let prompt = PendingPrompt {
        prompt_id: uuid::Uuid::new_v4().to_string(),
        url: payload.page_url.clone(),
        page_url: Some(payload.page_url),
        title: Some(resolved_title),
        filename: fname,
        save_dir,
        category: cat,
        total_bytes: chosen.total_bytes,
        resumable: true,
        headers: chosen.headers.clone(),
        source_platform: payload.platform.unwrap_or_else(|| "Media".into()),
        media_options: all_opts,
        selected_option_idx: selected_idx,
        thumbnail_url: payload.thumbnail_url,
        duration_text: None,
        resolved_direct_url: Some(chosen.video_url),
        etag: None,
        last_modified: None,
    };

    let pid = prompt.prompt_id.clone();
    mgr.register_prompt(prompt);
    let _ = mgr.open_new_download_window(&pid);

    Json(serde_json::json!({ "ok": true, "prompt_id": pid }))
}

async fn handle_open_main(State(mgr): State<Arc<DownloadManager>>) -> Json<serde_json::Value> {
    let _ = mgr.open_main_window();
    Json(serde_json::json!({ "ok": true }))
}

async fn handle_open_batch(State(mgr): State<Arc<DownloadManager>>) -> Json<serde_json::Value> {
    let _ = mgr.open_batch_window();
    Json(serde_json::json!({ "ok": true }))
}

async fn handle_ws(
    ws: WebSocketUpgrade,
    State(mgr): State<Arc<DownloadManager>>,
) -> impl IntoResponse {
    ws.on_upgrade(|socket| ws_session(socket, mgr))
}

async fn ws_session(mut socket: WebSocket, mgr: Arc<DownloadManager>) {
    mgr.extension_clients.fetch_add(1, Ordering::Relaxed);
    let _ = mgr.app.emit(
        "extension-status",
        mgr.extension_clients.load(Ordering::Relaxed) > 0,
    );

    loop {
        let payload = {
            let tasks = mgr.tasks.read();
            let active: Vec<_> = tasks
                .iter()
                .filter(|t| {
                    matches!(
                        t.status,
                        crate::models::DownloadStatus::Downloading
                            | crate::models::DownloadStatus::Merging
                    )
                })
                .map(|t| {
                    serde_json::json!({
                        "id": t.id,
                        "filename": t.filename,
                        "downloaded": t.downloaded_bytes,
                        "total": t.total_bytes,
                        "speed_bps": t.speed_bps,
                        "status": t.status,
                    })
                })
                .collect();
            let total_speed: u64 = tasks.iter().map(|t| t.speed_bps).sum();
            serde_json::json!({
                "type": "status",
                "active": active,
                "total_speed_bps": total_speed,
                "total_tasks": tasks.len(),
                "intercept": mgr.settings.read().intercept_browser_downloads,
            })
        };

        if socket
            .send(Message::Text(payload.to_string().into()))
            .await
            .is_err()
        {
            break;
        }

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(800)) => {},
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }

    mgr.extension_clients.fetch_sub(1, Ordering::Relaxed);
    let _ = mgr.app.emit(
        "extension-status",
        mgr.extension_clients.load(Ordering::Relaxed) > 0,
    );
}

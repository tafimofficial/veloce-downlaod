use crate::extractors::youtube::extract_playlist_video_urls;
use crate::manager::DownloadManager;
use crate::models::{
    AppSettings, Category, CompletionAction, DownloadTask, PendingPrompt, StartDownloadRequest,
};
use crate::muxer::find_ffmpeg;
use crate::startup;
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};

#[derive(Serialize)]
pub struct SystemStatusInfo {
    pub ffmpeg_found: bool,
    pub ffmpeg_path: Option<String>,
    pub extension_connected: bool,
    pub bridge_port: u16,
    pub disk_free_bytes: Option<u64>,
    pub default_ext_dir: String,
    pub firefox_ext_dir: String,
    pub autostart_enabled: bool,
}

#[tauri::command]
pub fn get_tasks(mgr: State<'_, Arc<DownloadManager>>) -> Vec<DownloadTask> {
    mgr.get_tasks()
}

#[tauri::command]
pub fn get_task(mgr: State<'_, Arc<DownloadManager>>, id: String) -> Option<DownloadTask> {
    mgr.get_task(&id)
}

#[tauri::command]
pub fn get_settings(mgr: State<'_, Arc<DownloadManager>>) -> AppSettings {
    mgr.settings.read().clone()
}

#[tauri::command]
pub fn save_settings(
    mgr: State<'_, Arc<DownloadManager>>,
    settings: AppSettings,
) -> Result<(), String> {
    mgr.update_settings(settings).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_system_status(
    mgr: State<'_, Arc<DownloadManager>>,
    check_dir: Option<String>,
) -> SystemStatusInfo {
    let s = mgr.settings.read().clone();
    let ff = find_ffmpeg(s.ffmpeg_path.as_deref());
    let dir = check_dir.unwrap_or_else(|| s.default_download_dir.clone());
    let free = startup::get_disk_free_bytes(&PathBuf::from(&dir));
    let ext_dir = startup::default_extension_export_dir();
    let _ = startup::export_extension_to_dir(&ext_dir);
    let ff_ext_dir = startup::default_firefox_extension_export_dir();
    let _ = startup::export_firefox_extension_to_dir(&ff_ext_dir);

    SystemStatusInfo {
        ffmpeg_found: ff.is_some(),
        ffmpeg_path: ff.map(|p| p.to_string_lossy().to_string()),
        extension_connected: mgr.extension_clients.load(Ordering::Relaxed) > 0,
        bridge_port: s.bridge_port,
        disk_free_bytes: free,
        default_ext_dir: ext_dir.to_string_lossy().to_string(),
        firefox_ext_dir: ff_ext_dir.to_string_lossy().to_string(),
        autostart_enabled: startup::is_windows_autostart_enabled(),
    }
}

#[tauri::command]
pub fn get_disk_free(path: String) -> Option<u64> {
    startup::get_disk_free_bytes(&PathBuf::from(path))
}

#[tauri::command]
pub async fn open_new_download_dialog(
    mgr: State<'_, Arc<DownloadManager>>,
    initial_url: Option<String>,
) -> Result<String, String> {
    let prompt = mgr.create_empty_prompt(initial_url);
    let pid = prompt.prompt_id.clone();
    mgr.open_new_download_window(&pid)
        .map_err(|e| e.to_string())?;
    Ok(pid)
}

#[tauri::command]
pub async fn quick_start_url(
    mgr: State<'_, Arc<DownloadManager>>,
    url: String,
    choose_options: bool,
) -> Result<String, String> {
    mgr.quick_download_url(&url, choose_options)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_pending_prompt(
    mgr: State<'_, Arc<DownloadManager>>,
    prompt_id: String,
) -> Option<PendingPrompt> {
    mgr.get_prompt(&prompt_id)
}

#[tauri::command]
pub async fn analyze_download_url(
    mgr: State<'_, Arc<DownloadManager>>,
    prompt_id: String,
    url: String,
) -> Result<PendingPrompt, String> {
    let headers = mgr
        .get_prompt(&prompt_id)
        .map(|p| p.headers)
        .unwrap_or_default();
    mgr.analyze_and_update_prompt(&prompt_id, &url, headers, None)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn start_download(
    mgr: State<'_, Arc<DownloadManager>>,
    req: StartDownloadRequest,
) -> Result<DownloadTask, String> {
    mgr.create_and_maybe_start_download(req)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn pause_download(mgr: State<'_, Arc<DownloadManager>>, id: String) -> Result<(), String> {
    mgr.pause_task(&id).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn resume_download(mgr: State<'_, Arc<DownloadManager>>, id: String) -> Result<(), String> {
    mgr.resume_task(&id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn pause_all_downloads(mgr: State<'_, Arc<DownloadManager>>) {
    mgr.pause_all_internal();
}

#[tauri::command]
pub fn resume_all_downloads(mgr: State<'_, Arc<DownloadManager>>) {
    mgr.resume_all();
}

#[tauri::command]
pub async fn delete_downloads(
    mgr: State<'_, Arc<DownloadManager>>,
    ids: Vec<String>,
    permanent_from_disk: bool,
) -> Result<usize, String> {
    mgr.delete_tasks(&ids, permanent_from_disk)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn delete_completed_downloads(
    mgr: State<'_, Arc<DownloadManager>>,
    permanent_from_disk: bool,
) -> Result<usize, String> {
    mgr.delete_completed(permanent_from_disk)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn change_download_path(
    mgr: State<'_, Arc<DownloadManager>>,
    id: String,
    new_dir: String,
    new_filename: Option<String>,
) -> Result<DownloadTask, String> {
    mgr.change_task_path(&id, &new_dir, new_filename)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn set_task_speed_limit(
    mgr: State<'_, Arc<DownloadManager>>,
    id: String,
    kbps: Option<u64>,
) {
    mgr.set_task_speed_limit(&id, kbps);
}

#[tauri::command]
pub fn set_task_completion_action(
    mgr: State<'_, Arc<DownloadManager>>,
    id: String,
    action: CompletionAction,
) {
    mgr.set_task_completion_action(&id, action);
}

#[tauri::command]
pub async fn open_progress_window(
    mgr: State<'_, Arc<DownloadManager>>,
    id: String,
) -> Result<(), String> {
    mgr.open_progress_window(&id).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn open_settings_window(
    mgr: State<'_, Arc<DownloadManager>>,
    tab: Option<String>,
) -> Result<(), String> {
    mgr.open_settings_window(tab.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn open_batch_window(mgr: State<'_, Arc<DownloadManager>>) -> Result<(), String> {
    mgr.open_batch_window().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_downloaded_file(path: String) -> Result<(), String> {
    startup::open_file(&PathBuf::from(path)).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_downloaded_folder(path: String) -> Result<(), String> {
    startup::open_folder_select(&PathBuf::from(path)).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_with_file(path: String) -> Result<(), String> {
    startup::open_with_dialog(&PathBuf::from(path)).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_directory(dir: String) -> Result<(), String> {
    startup::open_folder(&PathBuf::from(dir)).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn export_browser_extension(dir: Option<String>, browser: Option<String>) -> Result<String, String> {
    let is_ff = browser
        .as_deref()
        .map(|b| b.eq_ignore_ascii_case("firefox"))
        .unwrap_or(false);
    let target = dir.map(PathBuf::from).unwrap_or_else(|| {
        if is_ff {
            startup::default_firefox_extension_export_dir()
        } else {
            startup::default_extension_export_dir()
        }
    });
    if is_ff {
        startup::export_firefox_extension_to_dir(&target).map_err(|e| e.to_string())?;
    } else {
        startup::export_extension_to_dir(&target).map_err(|e| e.to_string())?;
    }
    let _ = startup::open_folder(&target);
    Ok(target.to_string_lossy().to_string())
}

#[tauri::command]
pub fn close_current_window(app: AppHandle, label: String) {
    if let Some(w) = app.get_webview_window(&label) {
        let _ = w.close();
    }
}

#[tauri::command]
pub fn hide_current_window(app: AppHandle, label: String) {
    if let Some(w) = app.get_webview_window(&label) {
        let _ = w.hide();
    }
}

#[derive(Serialize)]
pub struct BatchItemPreview {
    pub url: String,
    pub title: String,
    pub filename: String,
}

#[tauri::command]
pub async fn expand_batch_urls(input: String) -> Result<Vec<BatchItemPreview>, String> {
    let trimmed = input.trim();
    // 1. YouTube playlist expansion
    if trimmed.contains("youtube.com") && trimmed.contains("list=") && !trimmed.contains('\n') {
        if let Ok(list) = extract_playlist_video_urls(trimmed).await {
            if !list.is_empty() {
                return Ok(list
                    .into_iter()
                    .map(|(u, t)| {
                        let safe = crate::models::sanitize_filename(&format!("{}.mp4", t));
                        BatchItemPreview {
                            url: u,
                            title: t,
                            filename: safe,
                        }
                    })
                    .collect());
            }
        }
    }

    // 2. Wildcard [01-20] or [1-50] expansion + multi-line URLs
    let mut results = Vec::new();
    let wildcard_re = regex::Regex::new(r"\[(\d+)-(\d+)\]").map_err(|e| e.to_string())?;

    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() || (!l.starts_with("http://") && !l.starts_with("https://")) {
            continue;
        }
        if let Some(cap) = wildcard_re.captures(l) {
            let start_s = &cap[1];
            let end_s = &cap[2];
            let width = start_s.len();
            let start_n: usize = start_s.parse().unwrap_or(1);
            let end_n: usize = end_s.parse().unwrap_or(start_n);
            let max_n = end_n.min(start_n + 200);
            for i in start_n..=max_n {
                let num = format!("{:0width$}", i, width = width);
                let u = wildcard_re.replace(l, num.as_str()).to_string();
                let fname = crate::extractors::guess_filename_from_url(&u)
                    .unwrap_or_else(|| format!("item_{}.bin", i));
                results.push(BatchItemPreview {
                    url: u,
                    title: fname.clone(),
                    filename: fname,
                });
            }
        } else {
            let fname = crate::extractors::guess_filename_from_url(l)
                .unwrap_or_else(|| "download.bin".to_string());
            results.push(BatchItemPreview {
                url: l.to_string(),
                title: fname.clone(),
                filename: fname,
            });
        }
    }
    Ok(results)
}

#[tauri::command]
pub async fn enqueue_batch_downloads(
    mgr: State<'_, Arc<DownloadManager>>,
    urls: Vec<String>,
    save_dir: String,
    start_immediately: bool,
) -> Result<usize, String> {
    let settings = mgr.settings.read().clone();
    let mut count = 0usize;
    for u in urls {
        let analyzed = crate::extractors::analyze_url(&u, HashMap::new(), &settings, None).await;
        let req = match analyzed {
            Ok(p) => {
                let first_opt = p.media_options.first().cloned();
                StartDownloadRequest {
                    prompt_id: None,
                    url: p.url,
                    resolved_url: first_opt
                        .as_ref()
                        .map(|o| o.video_url.clone())
                        .or(p.resolved_direct_url),
                    audio_url: first_opt.as_ref().and_then(|o| o.audio_url.clone()),
                    hls_url: first_opt.as_ref().and_then(|o| o.hls_url.clone()),
                    filename: p.filename,
                    save_dir: save_dir.clone(),
                    category: Some(p.category),
                    connections: None,
                    start_immediately,
                    completion_action: None,
                    speed_limit_kbps: None,
                    headers: Some(
                        first_opt
                            .as_ref()
                            .map(|o| o.headers.clone())
                            .unwrap_or(p.headers),
                    ),
                    source_platform: Some(p.source_platform),
                    media_label: first_opt.map(|o| o.label),
                    transcode_mp3: Some(false),
                    total_bytes: p.total_bytes,
                    video_bytes: None,
                    audio_bytes: None,
                    resumable: Some(p.resumable),
                    etag: p.etag,
                    last_modified: p.last_modified,
                    queue_name: Some("Batch".into()),
                }
            }
            Err(_) => {
                let fname = crate::extractors::guess_filename_from_url(&u)
                    .unwrap_or_else(|| "download.bin".into());
                StartDownloadRequest {
                    prompt_id: None,
                    url: u.clone(),
                    resolved_url: Some(u),
                    audio_url: None,
                    hls_url: None,
                    filename: fname.clone(),
                    save_dir: save_dir.clone(),
                    category: Some(Category::from_filename(&fname)),
                    connections: None,
                    start_immediately,
                    completion_action: None,
                    speed_limit_kbps: None,
                    headers: None,
                    source_platform: Some("Batch".into()),
                    media_label: None,
                    transcode_mp3: None,
                    total_bytes: None,
                    video_bytes: None,
                    audio_bytes: None,
                    resumable: Some(true),
                    etag: None,
                    last_modified: None,
                    queue_name: Some("Batch".into()),
                }
            }
        };
        if mgr.create_and_maybe_start_download(req).is_ok() {
            count += 1;
        }
    }
    Ok(count)
}

use crate::engine::{
    compute_sha256, download_file_segmented_tuned, ProgressSnapshot, RateLimiter, TaskControl,
};
use crate::extractors::analyze_url;
use crate::extractors::hls_dash::download_hls_stream;
use crate::models::{
    audio_part_path, part_path, sanitize_filename, unique_filepath, video_part_path,
    AppSettings, Category, CompletionAction, DownloadStatus, DownloadTask,
    ExtensionSniffedMedia, PendingPrompt, SegmentSnapshot, StartDownloadRequest,
};
use crate::muxer::{merge_video_audio, transcode_to_mp3};
use crate::startup;
use crate::storage::AppStorage;
use anyhow::{anyhow, Result};
use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

pub struct DownloadManager {
    pub app: AppHandle,
    pub storage: AppStorage,
    pub settings: RwLock<AppSettings>,
    pub tasks: RwLock<Vec<DownloadTask>>,
    pub controls: Mutex<HashMap<String, Arc<TaskControl>>>,
    pub prompts: Mutex<HashMap<String, PendingPrompt>>,
    pub sniffed_media: Mutex<HashMap<String, ExtensionSniffedMedia>>,
    pub global_limiter: Arc<RateLimiter>,
    pub extension_clients: AtomicUsize,
    pub queue_running: AtomicBool,
}

impl DownloadManager {
    pub fn new(app: AppHandle) -> Arc<Self> {
        let storage = AppStorage::new();
        let settings = storage.load_settings();
        let tasks = storage.load_tasks();
        let global_limiter = Arc::new(RateLimiter::new(settings.global_speed_limit_kbps));

        // Sync Windows Startup registry entry on first run / load
        let _ = startup::sync_windows_autostart(settings.start_with_windows);

        let mgr = Arc::new(Self {
            app,
            storage,
            settings: RwLock::new(settings),
            tasks: RwLock::new(tasks),
            controls: Mutex::new(HashMap::new()),
            prompts: Mutex::new(HashMap::new()),
            sniffed_media: Mutex::new(HashMap::new()),
            global_limiter,
            extension_clients: AtomicUsize::new(0),
            queue_running: AtomicBool::new(true),
        });

        mgr.spawn_background_scheduler();
        mgr
    }

    fn spawn_background_scheduler(self: &Arc<Self>) {
        let mgr = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let mut tick_count = 0u64;
            loop {
                tokio::time::sleep(Duration::from_millis(600)).await;
                tick_count += 1;

                // Check scheduler window if enabled
                let (sched_on, start_str, stop_str, max_conc, prevent_sleep, max_bw_prio) = {
                    let s = mgr.settings.read();
                    (
                        s.scheduler_enabled,
                        s.scheduler_start_time.clone(),
                        s.scheduler_stop_time.clone(),
                        s.max_concurrent_downloads.max(1),
                        s.prevent_sleep_while_downloading,
                        s.max_bandwidth_priority,
                    )
                };

                let now_hhmm = chrono::Local::now().format("%H:%M").to_string();
                if sched_on {
                    if let Some(ref st) = start_str {
                        if &now_hhmm == st {
                            mgr.queue_running.store(true, Ordering::Relaxed);
                        }
                    }
                    if let Some(ref sp) = stop_str {
                        if &now_hhmm == sp && mgr.queue_running.swap(false, Ordering::Relaxed) {
                            mgr.pause_all_internal();
                        }
                    }
                }

                // Count active downloads
                let (active_cnt, next_queued_id) = {
                    let tasks = mgr.tasks.read();
                    let active = tasks
                        .iter()
                        .filter(|t| {
                            matches!(
                                t.status,
                                DownloadStatus::Downloading
                                    | DownloadStatus::Probing
                                    | DownloadStatus::Merging
                            )
                        })
                        .count();
                    let next_q = if mgr.queue_running.load(Ordering::Relaxed) && active < max_conc
                    {
                        tasks
                            .iter()
                            .find(|t| t.status == DownloadStatus::Queued)
                            .map(|t| t.id.clone())
                    } else {
                        None
                    };
                    (active, next_q)
                };

                if prevent_sleep {
                    startup::set_prevent_sleep(active_cnt > 0);
                }
                startup::set_download_priority_boost(active_cnt > 0 && max_bw_prio);

                if let Some(id) = next_queued_id {
                    let _ = mgr.start_task_execution(&id);
                }

                // Periodic persistence every ~3 seconds
                if tick_count % 5 == 0 && active_cnt > 0 {
                    let snap = mgr.tasks.read().clone();
                    mgr.storage.save_tasks(&snap);
                }
            }
        });
    }

    pub fn emit_tasks_snapshot(&self) {
        let tasks = self.tasks.read().clone();
        let _ = self.app.emit("tasks-snapshot", &tasks);
    }

    pub fn emit_task_update(&self, task: &DownloadTask) {
        let _ = self.app.emit("task-updated", task);
    }

    pub fn save_now(&self) {
        let snap = self.tasks.read().clone();
        self.storage.save_tasks(&snap);
    }

    pub fn get_tasks(&self) -> Vec<DownloadTask> {
        self.tasks.read().clone()
    }

    pub fn get_task(&self, id: &str) -> Option<DownloadTask> {
        self.tasks.read().iter().find(|t| t.id == id).cloned()
    }

    pub fn get_prompt(&self, prompt_id: &str) -> Option<PendingPrompt> {
        self.prompts.lock().get(prompt_id).cloned()
    }

    pub fn create_empty_prompt(&self, initial_url: Option<String>) -> PendingPrompt {
        let settings = self.settings.read().clone();
        let prompt = PendingPrompt {
            prompt_id: uuid::Uuid::new_v4().to_string(),
            url: initial_url.unwrap_or_default(),
            page_url: None,
            title: None,
            filename: String::new(),
            save_dir: settings.default_download_dir.clone(),
            category: Category::General,
            total_bytes: None,
            resumable: false,
            headers: HashMap::new(),
            source_platform: "Direct".into(),
            media_options: Vec::new(),
            selected_option_idx: 0,
            thumbnail_url: None,
            duration_text: None,
            resolved_direct_url: None,
            etag: None,
            last_modified: None,
        };
        self.prompts
            .lock()
            .insert(prompt.prompt_id.clone(), prompt.clone());
        prompt
    }

    pub async fn analyze_and_update_prompt(
        &self,
        prompt_id: &str,
        url: &str,
        headers: HashMap<String, String>,
        filename_hint: Option<String>,
    ) -> Result<PendingPrompt> {
        let settings = self.settings.read().clone();
        let mut analyzed = analyze_url(url, headers, &settings, filename_hint).await?;
        analyzed.prompt_id = prompt_id.to_string();
        self.prompts
            .lock()
            .insert(prompt_id.to_string(), analyzed.clone());
        Ok(analyzed)
    }

    pub fn register_prompt(&self, prompt: PendingPrompt) {
        self.prompts
            .lock()
            .insert(prompt.prompt_id.clone(), prompt);
    }

    fn with_app_icon<'a, R: tauri::Runtime, M: tauri::Manager<R>>(
        &self,
        builder: WebviewWindowBuilder<'a, R, M>,
    ) -> tauri::Result<WebviewWindowBuilder<'a, R, M>> {
        if let Ok(icon) = tauri::image::Image::from_bytes(include_bytes!("../icons/icon.png")) {
            builder.icon(icon)
        } else {
            Ok(builder)
        }
    }

    pub fn open_main_window(&self) -> Result<()> {
        if let Some(w) = self.app.get_webview_window("main") {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
            return Ok(());
        }
        let win = self
            .with_app_icon(WebviewWindowBuilder::new(
                &self.app,
                "main",
                WebviewUrl::App("index.html".into()),
            ))?
            .title("VeloceDM - High-Speed Download Manager")
            .inner_size(1120.0, 680.0)
            .min_inner_size(820.0, 500.0)
            .center()
            .build()?;

        let win_clone = win.clone();
        win.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = win_clone.hide();
                api.prevent_close();
            }
        });
        Ok(())
    }

    pub fn open_new_download_window(&self, prompt_id: &str) -> Result<()> {
        let label = format!("newdl-{}", prompt_id);
        if let Some(w) = self.app.get_webview_window(&label) {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
            return Ok(());
        }
        let url = format!("new-download.html?prompt={}", urlencoding::encode(prompt_id));
        let win = self
            .with_app_icon(WebviewWindowBuilder::new(&self.app, label, WebviewUrl::App(url.into())))?
            .title("Download Options - VeloceDM")
            .inner_size(600.0, 480.0)
            .min_inner_size(520.0, 400.0)
            .resizable(true)
            .center()
            .always_on_top(true)
            .build()?;
        let _ = win.set_focus();
        Ok(())
    }

    pub fn open_progress_window(&self, task_id: &str) -> Result<()> {
        let label = format!("prog-{}", task_id);
        if let Some(w) = self.app.get_webview_window(&label) {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
            return Ok(());
        }
        let title = self
            .get_task(task_id)
            .map(|t| format!("{} - VeloceDM", t.filename))
            .unwrap_or_else(|| "Downloading - VeloceDM".to_string());
        let url = format!("progress.html?id={}", urlencoding::encode(task_id));
        let win = self
            .with_app_icon(WebviewWindowBuilder::new(&self.app, label, WebviewUrl::App(url.into())))?
            .title(title)
            .inner_size(540.0, 365.0)
            .min_inner_size(480.0, 310.0)
            .center()
            .build()?;
        let _ = win.set_focus();
        Ok(())
    }

    pub fn open_complete_popup(&self, task_id: &str) -> Result<()> {
        let label = format!("done-{}", task_id);
        if let Some(w) = self.app.get_webview_window(&label) {
            let _ = w.show();
            let _ = w.set_focus();
            return Ok(());
        }
        let url = format!("complete.html?id={}", urlencoding::encode(task_id));
        let win = self
            .with_app_icon(WebviewWindowBuilder::new(&self.app, label, WebviewUrl::App(url.into())))?
            .title("Download Complete - VeloceDM")
            .inner_size(460.0, 250.0)
            .resizable(false)
            .always_on_top(true)
            .center()
            .build()?;
        let _ = win.set_focus();
        Ok(())
    }

    pub fn open_settings_window(&self, tab: Option<&str>) -> Result<()> {
        if let Some(w) = self.app.get_webview_window("settings") {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
            return Ok(());
        }
        let url = match tab {
            Some(t) => format!("settings.html?tab={}", urlencoding::encode(t)),
            None => "settings.html".to_string(),
        };
        let win = self
            .with_app_icon(WebviewWindowBuilder::new(&self.app, "settings", WebviewUrl::App(url.into())))?
            .title("Settings - VeloceDM")
            .inner_size(740.0, 560.0)
            .min_inner_size(620.0, 460.0)
            .center()
            .build()?;
        let _ = win.set_focus();
        Ok(())
    }

    pub fn open_batch_window(&self) -> Result<()> {
        if let Some(w) = self.app.get_webview_window("batch") {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
            return Ok(());
        }
        let win = self
            .with_app_icon(WebviewWindowBuilder::new(&self.app, "batch", WebviewUrl::App("batch.html".into())))?
            .title("Batch & Playlist Grabber - VeloceDM")
            .inner_size(720.0, 540.0)
            .min_inner_size(600.0, 440.0)
            .center()
            .build()?;
        let _ = win.set_focus();
        Ok(())
    }

    /// Analyze a URL and either immediately start downloading (single popup) or open the options dialog
    pub async fn quick_download_url(
        self: &Arc<Self>,
        url: &str,
        choose_options: bool,
    ) -> Result<String> {
        let settings = self.settings.read().clone();
        let prompt = analyze_url(url, HashMap::new(), &settings, None).await?;

        if choose_options || !settings.auto_start_downloads {
            let pid = prompt.prompt_id.clone();
            self.register_prompt(prompt);
            let _ = self.open_new_download_window(&pid);
            return Ok(pid);
        }

        let first_opt = prompt.media_options.first().cloned();
        let resolved_url = first_opt
            .as_ref()
            .map(|o| o.video_url.clone())
            .or(prompt.resolved_direct_url)
            .unwrap_or_else(|| url.to_string());

        let req = StartDownloadRequest {
            prompt_id: None,
            url: prompt.url,
            resolved_url: Some(resolved_url),
            audio_url: first_opt.as_ref().and_then(|o| o.audio_url.clone()),
            hls_url: first_opt.as_ref().and_then(|o| o.hls_url.clone()),
            filename: prompt.filename,
            save_dir: prompt.save_dir,
            category: Some(prompt.category),
            connections: None,
            start_immediately: true,
            completion_action: None,
            speed_limit_kbps: None,
            headers: Some(
                first_opt
                    .as_ref()
                    .map(|o| o.headers.clone())
                    .unwrap_or(prompt.headers),
            ),
            source_platform: Some(prompt.source_platform),
            media_label: first_opt.map(|o| o.label),
            transcode_mp3: Some(false),
            total_bytes: prompt.total_bytes,
            video_bytes: None,
            audio_bytes: None,
            resumable: Some(prompt.resumable),
            etag: prompt.etag,
            last_modified: prompt.last_modified,
            queue_name: Some("Main".into()),
        };

        let task = self.create_and_maybe_start_download(req)?;
        Ok(task.id)
    }

    pub fn create_and_maybe_start_download(
        self: &Arc<Self>,
        req: StartDownloadRequest,
    ) -> Result<DownloadTask> {
        if let Some(ref pid) = req.prompt_id {
            self.prompts.lock().remove(pid);
        }

        let settings = self.settings.read().clone();
        let save_dir_path = PathBuf::from(&req.save_dir);
        std::fs::create_dir_all(&save_dir_path)?;

        // Record recent directory
        {
            let mut s = self.settings.write();
            if !s.recent_dirs.iter().any(|d| d.eq_ignore_ascii_case(&req.save_dir)) {
                s.recent_dirs.insert(0, req.save_dir.clone());
                s.recent_dirs.truncate(12);
                self.storage.save_settings(&s);
            }
        }

        let safe_name = sanitize_filename(&req.filename);
        let final_path = unique_filepath(&save_dir_path, &safe_name);
        let final_filename = final_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&safe_name)
            .to_string();

        let category = req
            .category
            .unwrap_or_else(|| Category::from_filename(&final_filename));

        let conns = req.connections.unwrap_or(settings.default_connections).clamp(1, 64);
        let resolved_url = req
            .resolved_url
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| req.url.clone());

        let total_bytes = req.total_bytes.or_else(|| match (req.video_bytes, req.audio_bytes) {
            (Some(v), Some(a)) => Some(v + a),
            (Some(v), None) => Some(v),
            _ => None,
        });

        let task = DownloadTask {
            id: uuid::Uuid::new_v4().to_string(),
            url: req.url,
            resolved_url,
            audio_url: req.audio_url,
            hls_url: req.hls_url,
            filename: final_filename,
            save_dir: req.save_dir,
            full_path: final_path.to_string_lossy().to_string(),
            category,
            status: if req.start_immediately {
                DownloadStatus::Queued
            } else {
                DownloadStatus::Paused
            },
            error_message: None,
            total_bytes,
            downloaded_bytes: 0,
            video_bytes: req.video_bytes,
            audio_bytes: req.audio_bytes,
            video_downloaded: 0,
            audio_downloaded: 0,
            speed_bps: 0,
            eta_seconds: None,
            resumable: req.resumable.unwrap_or(true),
            max_connections: conns,
            active_connections: 0,
            speed_limit_kbps: req.speed_limit_kbps,
            completion_action: req.completion_action.unwrap_or(CompletionAction::None),
            source_platform: req.source_platform.unwrap_or_else(|| "Direct".into()),
            media_label: req.media_label,
            transcode_mp3: req.transcode_mp3.unwrap_or(false),
            headers: req.headers.unwrap_or_default(),
            etag: req.etag,
            last_modified: req.last_modified,
            completed_ranges: Vec::new(),
            audio_completed_ranges: Vec::new(),
            segments: Vec::new(),
            queue_name: req.queue_name.unwrap_or_else(|| "Main".into()),
            added_at: Utc::now().to_rfc3339(),
            completed_at: None,
            avg_speed_bps: 0,
            elapsed_ms: 0,
            sha256: None,
        };

        let task_id = task.id.clone();
        {
            let mut list = self.tasks.write();
            list.insert(0, task.clone());
        }
        self.save_now();
        self.emit_tasks_snapshot();

        if req.start_immediately {
            self.start_task_execution(&task_id)?;
            if settings.show_progress_window_on_start {
                let _ = self.open_progress_window(&task_id);
            }
        }

        Ok(task)
    }

    pub fn start_task_execution(self: &Arc<Self>, task_id: &str) -> Result<()> {
        {
            let controls = self.controls.lock();
            if controls.contains_key(task_id) {
                return Ok(()); // Already running
            }
        }

        let task = self
            .get_task(task_id)
            .ok_or_else(|| anyhow!("Download task not found"))?;
        if task.status == DownloadStatus::Completed {
            return Ok(());
        }

        let control = Arc::new(TaskControl::new(task.speed_limit_kbps));
        self.controls
            .lock()
            .insert(task_id.to_string(), control.clone());

        {
            let mut tasks = self.tasks.write();
            if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
                t.status = DownloadStatus::Downloading;
                t.error_message = None;
                self.emit_task_update(t);
            }
        }

        let mgr = Arc::clone(self);
        let tid = task_id.to_string();

        tauri::async_runtime::spawn(async move {
            let start_instant = Instant::now();
            let res = mgr.execute_task_pipeline(&tid, control.clone()).await;

            mgr.controls.lock().remove(&tid);
            let stopped_by_user = control.is_stopped();

            match res {
                Ok(final_saved_path) => {
                    if stopped_by_user {
                        let mut tasks = mgr.tasks.write();
                        if let Some(t) = tasks.iter_mut().find(|x| x.id == tid) {
                            t.status = DownloadStatus::Paused;
                            t.speed_bps = 0;
                            t.active_connections = 0;
                            t.eta_seconds = None;
                            mgr.emit_task_update(t);
                        }
                    } else {
                        let elapsed = start_instant.elapsed().as_millis() as u64;
                        let actual_size = std::fs::metadata(&final_saved_path)
                            .map(|m| m.len())
                            .ok();
                        // Never block completion on 100-200 GB files hashing synchronously; compute inline only if <= 4 GB!
                        let sha = if actual_size.unwrap_or(0) <= 4u64 * 1024 * 1024 * 1024 {
                            compute_sha256(&final_saved_path).ok()
                        } else {
                            None
                        };
                        let completion_action;
                        {
                            let mut tasks = mgr.tasks.write();
                            if let Some(t) = tasks.iter_mut().find(|x| x.id == tid) {
                                t.status = DownloadStatus::Completed;
                                t.full_path = final_saved_path.to_string_lossy().to_string();
                                if let Some(fnm) = final_saved_path.file_name().and_then(|n| n.to_str()) {
                                    t.filename = fnm.to_string();
                                }
                                if let Some(sz) = actual_size {
                                    t.total_bytes = Some(sz);
                                    t.downloaded_bytes = sz;
                                }
                                t.speed_bps = 0;
                                t.active_connections = 0;
                                t.eta_seconds = Some(0);
                                t.segments.clear();
                                t.completed_at = Some(Utc::now().to_rfc3339());
                                t.elapsed_ms = t.elapsed_ms.saturating_add(elapsed);
                                let secs = (t.elapsed_ms as f64 / 1000.0).max(0.1);
                                t.avg_speed_bps = (t.downloaded_bytes as f64 / secs) as u64;
                                t.sha256 = sha;
                                completion_action = t.completion_action;
                                mgr.emit_task_update(t);
                            } else {
                                completion_action = CompletionAction::None;
                            }
                        }

                        mgr.save_now();
                        mgr.emit_tasks_snapshot();

                        let (show_popup, play_sound) = {
                            let s = mgr.settings.read();
                            (s.show_complete_popup, s.play_complete_sound)
                        };
                        if play_sound {
                            startup::play_complete_chime();
                        }
                        // Only spawn separate Complete popup if the progress popup isn't already open showing the completed state!
                        let prog_open = mgr
                            .app
                            .get_webview_window(&format!("prog-{}", tid))
                            .is_some();
                        if show_popup && !prog_open {
                            let _ = mgr.open_complete_popup(&tid);
                        }

                        match completion_action {
                            CompletionAction::OpenFile => {
                                let _ = startup::open_file(&final_saved_path);
                            }
                            CompletionAction::OpenFolder => {
                                let _ = startup::open_folder_select(&final_saved_path);
                            }
                            CompletionAction::SleepPc => {
                                let _ = startup::sleep_pc();
                            }
                            CompletionAction::ShutdownPc => {
                                let _ = startup::shutdown_pc();
                            }
                            CompletionAction::ExitApp => {
                                mgr.app.exit(0);
                            }
                            CompletionAction::None => {}
                        }
                    }
                }
                Err(err) => {
                    let mut tasks = mgr.tasks.write();
                    if let Some(t) = tasks.iter_mut().find(|x| x.id == tid) {
                        if stopped_by_user {
                            t.status = DownloadStatus::Paused;
                        } else {
                            t.status = DownloadStatus::Error;
                            t.error_message = Some(err.to_string());
                        }
                        t.speed_bps = 0;
                        t.active_connections = 0;
                        t.eta_seconds = None;
                        mgr.emit_task_update(t);
                    }
                }
            }

            mgr.save_now();
            mgr.emit_tasks_snapshot();
        });

        Ok(())
    }

    async fn execute_task_pipeline(
        self: &Arc<Self>,
        task_id: &str,
        control: Arc<TaskControl>,
    ) -> Result<PathBuf> {
        let mut task = self
            .get_task(task_id)
            .ok_or_else(|| anyhow!("Task missing"))?;

        // Safety net: if a platform page URL was queued directly or holds a "resolve:" placeholder, resolve now
        if (task.resolved_url.is_empty()
            || task.resolved_url.starts_with("resolve:")
            || task.resolved_url == task.url)
            && task.audio_url.is_none()
            && task.hls_url.is_none()
            && (crate::extractors::youtube::is_youtube_url(&task.url)
                || crate::extractors::facebook::is_facebook_url(&task.url)
                || crate::extractors::gdrive::is_gdrive_url(&task.url)
                || crate::extractors::github::is_github_url(&task.url))
        {
            let settings_snap = self.settings.read().clone();
            let analyzed = analyze_url(
                &task.url,
                task.headers.clone(),
                &settings_snap,
                Some(task.filename.clone()),
            )
            .await?;
            if let Some(opt) = analyzed.media_options.first() {
                task.resolved_url = opt.video_url.clone();
                task.audio_url = opt.audio_url.clone();
                task.hls_url = opt.hls_url.clone();
                task.headers = opt.headers.clone();
                task.total_bytes = opt.total_bytes.or(task.total_bytes);
                task.video_bytes = opt.video_bytes;
                task.audio_bytes = opt.audio_bytes;
            } else if let Some(direct) = analyzed.resolved_direct_url {
                task.resolved_url = direct;
                task.headers = analyzed.headers;
                task.total_bytes = analyzed.total_bytes.or(task.total_bytes);
            }
            if task.resolved_url.starts_with("resolve:") {
                return Err(anyhow!("Could not resolve stream URL for {}", task.url));
            }
            let mut tasks_w = self.tasks.write();
            if let Some(t) = tasks_w.iter_mut().find(|x| x.id == task_id) {
                *t = task.clone();
            }
        }

        let (force_http1, max_bw_prio, ffmpeg_custom) = {
            let s = self.settings.read();
            (
                s.aggressive_http1_sockets,
                s.max_bandwidth_priority,
                s.ffmpeg_path.clone(),
            )
        };

        let final_path = PathBuf::from(&task.full_path);
        if let Some(p) = final_path.parent() {
            std::fs::create_dir_all(p)?;
        }

        // Case 1: HLS Stream (.m3u8)
        if let Some(ref hls_url) = task.hls_url {
            let mgr = Arc::clone(self);
            let tid = task_id.to_string();
            download_hls_stream(
                hls_url,
                &final_path,
                ffmpeg_custom.as_deref(),
                &task.headers,
                task.max_connections,
                force_http1,
                control.clone(),
                self.global_limiter.clone(),
                move |snap| {
                    mgr.apply_single_progress(&tid, snap);
                },
            )
            .await?;
            return Ok(final_path);
        }

        // Case 2: Dual-Stream Video + Audio (YouTube / Facebook DASH)
        if let Some(mut audio_url) = task.audio_url.clone() {
            let v_part = video_part_path(&final_path);
            let a_part = audio_part_path(&final_path);

            let a_conns = (task.max_connections / 6)
                .clamp(2, 8)
                .min(task.max_connections.max(1));
            let v_conns = task
                .max_connections
                .saturating_sub(a_conns)
                .max(task.max_connections.min(8));

            let mut cur_video_url = task.resolved_url.clone();
            let mut cur_headers = task.headers.clone();
            let mut cur_v_ranges = task.completed_ranges.clone();
            let mut cur_a_ranges = task.audio_completed_ranges.clone();
            let mut cur_v_total = task.video_bytes;
            let mut cur_a_total = task.audio_bytes;

            for attempt in 0..2 {
                let shared_state = Arc::new(Mutex::new(DualProgressState {
                    v_done: cur_v_ranges.iter().map(|(s, e)| e - s).sum(),
                    v_total: cur_v_total,
                    v_speed: 0,
                    v_conns: 0,
                    v_segs: Vec::new(),
                    v_ranges: cur_v_ranges.clone(),
                    a_done: cur_a_ranges.iter().map(|(s, e)| e - s).sum(),
                    a_total: cur_a_total,
                    a_speed: 0,
                    a_conns: 0,
                    a_segs: Vec::new(),
                    a_ranges: cur_a_ranges.clone(),
                }));

                let mgr_v = Arc::clone(self);
                let st_v = shared_state.clone();
                let tid_v = task_id.to_string();

                let mgr_a = Arc::clone(self);
                let st_a = shared_state.clone();
                let tid_a = task_id.to_string();

                let fut_v = download_file_segmented_tuned(
                    cur_video_url.clone(),
                    &v_part,
                    cur_headers.clone(),
                    cur_v_total,
                    true,
                    cur_v_ranges.clone(),
                    v_conns,
                    force_http1,
                    max_bw_prio,
                    "video",
                    control.clone(),
                    self.global_limiter.clone(),
                    move |snap| {
                        let mut st = st_v.lock();
                        st.v_done = snap.downloaded_bytes;
                        st.v_total = snap.total_bytes.or(st.v_total);
                        st.v_speed = snap.speed_bps;
                        st.v_conns = snap.active_connections;
                        st.v_segs = snap.segments;
                        st.v_ranges = snap.completed_ranges;
                        mgr_v.apply_dual_progress(&tid_v, &st);
                    },
                );

                let fut_a = download_file_segmented_tuned(
                    audio_url.clone(),
                    &a_part,
                    cur_headers.clone(),
                    cur_a_total,
                    true,
                    cur_a_ranges.clone(),
                    a_conns,
                    force_http1,
                    false,
                    "audio",
                    control.clone(),
                    self.global_limiter.clone(),
                    move |snap| {
                        let mut st = st_a.lock();
                        st.a_done = snap.downloaded_bytes;
                        st.a_total = snap.total_bytes.or(st.a_total);
                        st.a_speed = snap.speed_bps;
                        st.a_conns = snap.active_connections;
                        st.a_segs = snap.segments;
                        st.a_ranges = snap.completed_ranges;
                        mgr_a.apply_dual_progress(&tid_a, &st);
                    },
                );

                let (res_v, res_a) = tokio::join!(fut_v, fut_a);

                let mut need_refresh = false;
                let mut err_to_return: Option<anyhow::Error> = None;

                match (&res_v, &res_a) {
                    (Ok((vr, vt, _)), Ok((ar, at, _))) => {
                        cur_v_ranges = vr.clone();
                        cur_a_ranges = ar.clone();
                        cur_v_total = *vt;
                        cur_a_total = *at;
                    }
                    _ => {
                        // Save partial ranges from whichever track succeeded/progressed before failing
                        if let Ok((vr, vt, _)) = &res_v {
                            cur_v_ranges = vr.clone();
                            cur_v_total = *vt;
                        }
                        if let Ok((ar, at, _)) = &res_a {
                            cur_a_ranges = ar.clone();
                            cur_a_total = *at;
                        }
                        let msg = res_v
                            .as_ref()
                            .err()
                            .or_else(|| res_a.as_ref().err())
                            .map(|e| e.to_string())
                            .unwrap_or_default();
                        if attempt == 0
                            && !control.is_stopped()
                            && (msg.contains("403") || msg.contains("410") || msg.contains("401"))
                            && (task.source_platform == "YouTube" || task.source_platform == "Facebook")
                        {
                            need_refresh = true;
                        } else if let Err(e) = res_v {
                            err_to_return = Some(e);
                        } else if let Err(e) = res_a {
                            err_to_return = Some(e);
                        }
                    }
                }

                if need_refresh {
                    if let Ok((new_v, new_a, new_h)) =
                        refresh_media_urls(&task.url, &task.source_platform, task.media_label.as_deref(), &task.headers).await
                    {
                        cur_video_url = new_v;
                        if let Some(na) = new_a {
                            audio_url = na;
                        }
                        cur_headers = new_h;
                        let mut tasks = self.tasks.write();
                        if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
                            t.resolved_url = cur_video_url.clone();
                            t.audio_url = Some(audio_url.clone());
                            t.headers = cur_headers.clone();
                            t.completed_ranges = cur_v_ranges.clone();
                            t.audio_completed_ranges = cur_a_ranges.clone();
                        }
                        continue;
                    }
                }

                if let Some(e) = err_to_return {
                    let mut tasks = self.tasks.write();
                    if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
                        t.completed_ranges = cur_v_ranges;
                        t.audio_completed_ranges = cur_a_ranges;
                    }
                    return Err(e);
                }
                break;
            }

            {
                let mut tasks = self.tasks.write();
                if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
                    t.completed_ranges = cur_v_ranges;
                    t.audio_completed_ranges = cur_a_ranges;
                    t.video_bytes = cur_v_total;
                    t.audio_bytes = cur_a_total;
                }
            }

            if control.is_stopped() {
                return Ok(final_path);
            }

            {
                let mut tasks = self.tasks.write();
                if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
                    t.status = DownloadStatus::Merging;
                    t.speed_bps = 0;
                    t.active_connections = 0;
                    self.emit_task_update(t);
                }
            }

            let merged_path = merge_video_audio(
                ffmpeg_custom.as_deref(),
                &v_part,
                &a_part,
                &final_path,
            )
            .await?;

            let _ = std::fs::remove_file(&v_part);
            let _ = std::fs::remove_file(&a_part);
            crate::engine::clear_sparse_flag(&merged_path);
            return Ok(merged_path);
        }

        // Case 3: Standard Single-File Aggressive Multi-Segment Download (with 403/410 stream auto-refresh for YT/FB)
        let part = part_path(&final_path);
        let mut cur_url = task.resolved_url.clone();
        let mut cur_headers = task.headers.clone();
        let mut cur_ranges = task.completed_ranges.clone();
        let mut cur_total = task.total_bytes;
        let mut cur_resumable = task.resumable;

        for attempt in 0..2 {
            let mgr = Arc::clone(self);
            let tid = task_id.to_string();
            let res = download_file_segmented_tuned(
                cur_url.clone(),
                &part,
                cur_headers.clone(),
                cur_total,
                cur_resumable,
                cur_ranges.clone(),
                task.max_connections,
                force_http1,
                max_bw_prio,
                "main",
                control.clone(),
                self.global_limiter.clone(),
                move |snap| {
                    mgr.apply_single_progress(&tid, snap);
                },
            )
            .await;

            match res {
                Ok((ranges, total_bytes, resumable)) => {
                    cur_ranges = ranges;
                    cur_total = total_bytes;
                    cur_resumable = resumable;
                    break;
                }
                Err(e) => {
                    let msg = e.to_string();
                    if attempt == 0
                        && !control.is_stopped()
                        && (msg.contains("403") || msg.contains("410") || msg.contains("401"))
                        && (task.source_platform == "YouTube" || task.source_platform == "Facebook")
                    {
                        if let Ok((new_v, _new_a, new_h)) = refresh_media_urls(
                            &task.url,
                            &task.source_platform,
                            task.media_label.as_deref(),
                            &task.headers,
                        )
                        .await
                        {
                            cur_url = new_v;
                            cur_headers = new_h;
                            continue;
                        }
                    }
                    return Err(e);
                }
            }
        }

        let (ranges, total_bytes, resumable) = (cur_ranges, cur_total, cur_resumable);

        {
            let mut tasks = self.tasks.write();
            if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
                t.completed_ranges = ranges.clone();
                t.total_bytes = total_bytes;
                t.resumable = resumable;
            }
        }

        if control.is_stopped() {
            return Ok(final_path);
        }

        let done_sum: u64 = ranges.iter().map(|(s, e)| e - s).sum();
        if let Some(tb) = total_bytes {
            if done_sum < tb {
                return Err(anyhow!("Download incomplete ({}/{} bytes)", done_sum, tb));
            }
        }

        if task.transcode_mp3 {
            {
                let mut tasks = self.tasks.write();
                if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
                    t.status = DownloadStatus::Merging;
                    self.emit_task_update(t);
                }
            }
            let mp3_out = final_path.with_extension("mp3");
            let converted = transcode_to_mp3(ffmpeg_custom.as_deref(), &part, &mp3_out).await?;
            let _ = std::fs::remove_file(&part);
            return Ok(converted);
        }

        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        std::fs::rename(&part, &final_path)?;
        crate::engine::clear_sparse_flag(&final_path);
        Ok(final_path)
    }

    fn apply_single_progress(&self, task_id: &str, snap: ProgressSnapshot) {
        let mut tasks = self.tasks.write();
        if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
            if t.status != DownloadStatus::Downloading {
                return;
            }
            t.downloaded_bytes = snap.downloaded_bytes;
            if snap.total_bytes.is_some() {
                t.total_bytes = snap.total_bytes;
            }
            t.speed_bps = snap.speed_bps;
            t.active_connections = snap.active_connections;
            t.completed_ranges = snap.completed_ranges;
            t.segments = snap.segments;
            t.eta_seconds = match (t.total_bytes, snap.speed_bps) {
                (Some(tot), spd) if spd > 0 && tot >= snap.downloaded_bytes => {
                    Some((tot - snap.downloaded_bytes) / spd)
                }
                _ => None,
            };
            self.emit_task_update(t);
        }
    }

    fn apply_dual_progress(&self, task_id: &str, st: &DualProgressState) {
        let mut tasks = self.tasks.write();
        if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
            if t.status != DownloadStatus::Downloading {
                return;
            }
            t.video_downloaded = st.v_done;
            t.audio_downloaded = st.a_done;
            t.video_bytes = st.v_total;
            t.audio_bytes = st.a_total;
            t.downloaded_bytes = st.v_done + st.a_done;
            t.total_bytes = match (st.v_total, st.a_total) {
                (Some(v), Some(a)) => Some(v + a),
                (Some(v), None) => Some(v),
                _ => t.total_bytes,
            };
            t.speed_bps = st.v_speed + st.a_speed;
            t.active_connections = st.v_conns + st.a_conns;
            t.completed_ranges = st.v_ranges.clone();
            t.audio_completed_ranges = st.a_ranges.clone();
            let mut segs: Vec<SegmentSnapshot> = Vec::with_capacity(st.v_segs.len() + st.a_segs.len());
            segs.extend(st.v_segs.iter().cloned());
            for mut a in st.a_segs.iter().cloned() {
                a.id += 100;
                segs.push(a);
            }
            t.segments = segs;
            t.eta_seconds = match (t.total_bytes, t.speed_bps) {
                (Some(tot), spd) if spd > 0 && tot >= t.downloaded_bytes => {
                    Some((tot - t.downloaded_bytes) / spd)
                }
                _ => None,
            };
            self.emit_task_update(t);
        }
    }

    pub fn pause_task(&self, task_id: &str) -> Result<()> {
        if let Some(ctrl) = self.controls.lock().get(task_id).cloned() {
            ctrl.request_stop();
        }
        {
            let mut tasks = self.tasks.write();
            if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
                if matches!(
                    t.status,
                    DownloadStatus::Downloading | DownloadStatus::Queued | DownloadStatus::Probing
                ) {
                    t.status = DownloadStatus::Paused;
                    t.speed_bps = 0;
                    t.active_connections = 0;
                    t.eta_seconds = None;
                    self.emit_task_update(t);
                }
            }
        }
        self.save_now();
        self.emit_tasks_snapshot();
        Ok(())
    }

    pub fn resume_task(self: &Arc<Self>, task_id: &str) -> Result<()> {
        let show_prog = self.settings.read().show_progress_window_on_start;
        {
            let mut tasks = self.tasks.write();
            if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
                if t.status == DownloadStatus::Completed {
                    return Ok(());
                }
                t.status = DownloadStatus::Queued;
                t.error_message = None;
                self.emit_task_update(t);
            }
        }
        self.start_task_execution(task_id)?;
        if show_prog {
            let _ = self.open_progress_window(task_id);
        }
        Ok(())
    }

    pub fn pause_all_internal(&self) {
        let active_ids: Vec<String> = {
            let tasks = self.tasks.read();
            tasks
                .iter()
                .filter(|t| {
                    matches!(
                        t.status,
                        DownloadStatus::Downloading
                            | DownloadStatus::Queued
                            | DownloadStatus::Probing
                    )
                })
                .map(|t| t.id.clone())
                .collect()
        };
        for id in active_ids {
            let _ = self.pause_task(&id);
        }
    }

    pub fn resume_all(self: &Arc<Self>) {
        self.queue_running.store(true, Ordering::Relaxed);
        let ids: Vec<String> = {
            let mut tasks = self.tasks.write();
            let mut out = Vec::new();
            for t in tasks.iter_mut() {
                if matches!(t.status, DownloadStatus::Paused | DownloadStatus::Error) {
                    t.status = DownloadStatus::Queued;
                    t.error_message = None;
                    out.push(t.id.clone());
                }
            }
            out
        };
        self.save_now();
        self.emit_tasks_snapshot();
        let max_c = self.settings.read().max_concurrent_downloads.max(1);
        for id in ids.into_iter().take(max_c) {
            let _ = self.start_task_execution(&id);
        }
    }

    pub fn set_task_speed_limit(&self, task_id: &str, kbps: Option<u64>) {
        if let Some(ctrl) = self.controls.lock().get(task_id) {
            ctrl.task_limiter.set_limit_kbps(kbps);
        }
        let mut tasks = self.tasks.write();
        if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
            t.speed_limit_kbps = kbps;
            self.emit_task_update(t);
        }
        drop(tasks);
        self.save_now();
    }

    pub fn set_task_completion_action(&self, task_id: &str, action: CompletionAction) {
        let mut tasks = self.tasks.write();
        if let Some(t) = tasks.iter_mut().find(|x| x.id == task_id) {
            t.completion_action = action;
            self.emit_task_update(t);
        }
        drop(tasks);
        self.save_now();
    }

    pub async fn change_task_path(
        &self,
        task_id: &str,
        new_dir: &str,
        new_filename: Option<String>,
    ) -> Result<DownloadTask> {
        let was_active = self.controls.lock().contains_key(task_id);
        if was_active {
            let _ = self.pause_task(task_id);
            for _ in 0..40 {
                if !self.controls.lock().contains_key(task_id) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }
        let dir_path = PathBuf::from(new_dir);
        std::fs::create_dir_all(&dir_path)?;

        let mut tasks = self.tasks.write();
        let task = tasks
            .iter_mut()
            .find(|t| t.id == task_id)
            .ok_or_else(|| anyhow!("Task not found"))?;

        let old_final = PathBuf::from(&task.full_path);
        let target_name = sanitize_filename(new_filename.as_deref().unwrap_or(&task.filename));
        let new_final = dir_path.join(&target_name);

        if old_final != new_final {
            move_file_if_exists(&old_final, &new_final)?;
            move_file_if_exists(&part_path(&old_final), &part_path(&new_final))?;
            move_file_if_exists(&video_part_path(&old_final), &video_part_path(&new_final))?;
            move_file_if_exists(&audio_part_path(&old_final), &audio_part_path(&new_final))?;
        }

        task.save_dir = new_dir.to_string();
        task.filename = target_name;
        task.full_path = new_final.to_string_lossy().to_string();
        let updated = task.clone();
        self.emit_task_update(&updated);
        drop(tasks);
        self.save_now();
        self.emit_tasks_snapshot();
        Ok(updated)
    }

    pub async fn delete_tasks(&self, ids: &[String], permanent_from_disk: bool) -> Result<usize> {
        for id in ids {
            if let Some(ctrl) = self.controls.lock().get(id).cloned() {
                ctrl.request_stop();
            }
        }

        // Wait briefly for stopped worker tasks to release Windows file handles before removing temp/final files
        for _ in 0..40 {
            let any_running = {
                let ctrls = self.controls.lock();
                ids.iter().any(|id| ctrls.contains_key(id))
            };
            if !any_running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        let mut removed_count = 0usize;
        let to_delete_files: Vec<PathBuf>;
        {
            let mut tasks = self.tasks.write();
            let id_set: std::collections::HashSet<&String> = ids.iter().collect();
            let mut paths = Vec::new();
            tasks.retain(|t| {
                if id_set.contains(&t.id) {
                    removed_count += 1;
                    paths.push(PathBuf::from(&t.full_path));
                    false
                } else {
                    true
                }
            });
            to_delete_files = paths;
        }

        for p in to_delete_files {
            let _ = std::fs::remove_file(part_path(&p));
            let _ = std::fs::remove_file(video_part_path(&p));
            let _ = std::fs::remove_file(audio_part_path(&p));
            if permanent_from_disk {
                let _ = std::fs::remove_file(&p);
            }
        }

        self.save_now();
        self.emit_tasks_snapshot();
        Ok(removed_count)
    }

    pub async fn delete_completed(&self, permanent_from_disk: bool) -> Result<usize> {
        let ids: Vec<String> = self
            .tasks
            .read()
            .iter()
            .filter(|t| t.status == DownloadStatus::Completed)
            .map(|t| t.id.clone())
            .collect();
        self.delete_tasks(&ids, permanent_from_disk).await
    }

    pub fn update_settings(&self, new_settings: AppSettings) -> Result<()> {
        self.global_limiter
            .set_limit_kbps(new_settings.global_speed_limit_kbps);
        let _ = startup::sync_windows_autostart(new_settings.start_with_windows);
        {
            let mut s = self.settings.write();
            *s = new_settings.clone();
        }
        self.storage.save_settings(&new_settings);
        let _ = self.app.emit("settings-updated", &new_settings);
        Ok(())
    }

    pub fn record_sniffed_media(&self, mut media: ExtensionSniffedMedia) {
        media.updated_at = Utc::now().timestamp();
        let key = media.page_url.clone();
        self.sniffed_media.lock().insert(key, media.clone());
        let _ = self.app.emit("media-sniffed", &media);
    }
}

struct DualProgressState {
    v_done: u64,
    v_total: Option<u64>,
    v_speed: u64,
    v_conns: u8,
    v_segs: Vec<SegmentSnapshot>,
    v_ranges: Vec<(u64, u64)>,
    a_done: u64,
    a_total: Option<u64>,
    a_speed: u64,
    a_conns: u8,
    a_segs: Vec<SegmentSnapshot>,
    a_ranges: Vec<(u64, u64)>,
}

fn move_file_if_exists(src: &Path, dst: &Path) -> Result<()> {
    if !src.exists() {
        return Ok(());
    }
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    std::fs::copy(src, dst)?;
    std::fs::remove_file(src)?;
    Ok(())
}

async fn refresh_media_urls(
    page_url: &str,
    platform: &str,
    media_label: Option<&str>,
    headers: &HashMap<String, String>,
) -> Result<(String, Option<String>, HashMap<String, String>)> {
    if platform == "YouTube" {
        let yt = crate::extractors::youtube::resolve_youtube_with_mode(page_url, headers, true).await?;
        let chosen = media_label
            .and_then(|lbl| {
                let prefix = lbl.split_whitespace().next().unwrap_or("");
                yt.options.iter().find(|o| !prefix.is_empty() && o.label.starts_with(prefix))
            })
            .or_else(|| yt.options.first())
            .ok_or_else(|| anyhow!("No fresh YouTube options found"))?;
        return Ok((chosen.video_url.clone(), chosen.audio_url.clone(), chosen.headers.clone()));
    }
    if platform == "Facebook" {
        let fb = crate::extractors::facebook::resolve_facebook(page_url, headers).await?;
        let chosen = fb
            .options
            .first()
            .ok_or_else(|| anyhow!("No fresh Facebook options found"))?;
        return Ok((chosen.video_url.clone(), chosen.audio_url.clone(), chosen.headers.clone()));
    }
    Err(anyhow!("Unsupported platform refresh"))
}

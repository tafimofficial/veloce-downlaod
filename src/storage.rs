use crate::models::{AppSettings, DownloadStatus, DownloadTask};
use std::path::PathBuf;

#[allow(dead_code)]
pub struct AppStorage {
    pub data_dir: PathBuf,
    pub tasks_file: PathBuf,
    pub settings_file: PathBuf,
}

impl AppStorage {
    pub fn new() -> Self {
        let base = dirs::data_local_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("VeloceDM");
        let _ = std::fs::create_dir_all(&base);
        let _ = std::fs::create_dir_all(base.join("bin"));
        Self {
            tasks_file: base.join("tasks.json"),
            settings_file: base.join("settings.json"),
            data_dir: base,
        }
    }

    pub fn load_settings(&self) -> AppSettings {
        if let Ok(raw) = std::fs::read_to_string(&self.settings_file) {
            if let Ok(settings) = serde_json::from_str::<AppSettings>(&raw) {
                return settings;
            }
        }
        let defaults = AppSettings::default();
        self.save_settings(&defaults);
        defaults
    }

    pub fn save_settings(&self, settings: &AppSettings) {
        if let Ok(json) = serde_json::to_string_pretty(settings) {
            let tmp = self.settings_file.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &self.settings_file);
            }
        }
    }

    pub fn load_tasks(&self) -> Vec<DownloadTask> {
        if let Ok(raw) = std::fs::read_to_string(&self.tasks_file) {
            if let Ok(mut tasks) = serde_json::from_str::<Vec<DownloadTask>>(&raw) {
                // Any download that was active when app exited becomes Paused for clean resume
                for t in &mut tasks {
                    match t.status {
                        DownloadStatus::Downloading
                        | DownloadStatus::Probing
                        | DownloadStatus::Merging => {
                            t.status = DownloadStatus::Paused;
                            t.speed_bps = 0;
                            t.active_connections = 0;
                            t.eta_seconds = None;
                            t.segments.clear();
                        }
                        _ => {}
                    }
                }
                return tasks;
            }
        }
        Vec::new()
    }

    pub fn save_tasks(&self, tasks: &[DownloadTask]) {
        // Strip transient live segment snapshots when persisting to keep JSON compact & fast
        let compact: Vec<DownloadTask> = tasks
            .iter()
            .map(|t| {
                let mut c = t.clone();
                c.segments.clear();
                c
            })
            .collect();
        if let Ok(json) = serde_json::to_string_pretty(&compact) {
            let tmp = self.tasks_file.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &self.tasks_file);
            }
        }
    }
}

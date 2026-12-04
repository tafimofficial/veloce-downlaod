use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadStatus {
    Queued,
    Probing,
    Downloading,
    Merging,
    Paused,
    Completed,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub enum Category {
    All,
    General,
    Compressed,
    Documents,
    Music,
    Programs,
    Video,
}

impl Category {
    pub fn as_str(&self) -> &'static str {
        match self {
            Category::All => "All",
            Category::General => "General",
            Category::Compressed => "Compressed",
            Category::Documents => "Documents",
            Category::Music => "Music",
            Category::Programs => "Programs",
            Category::Video => "Video",
        }
    }

    pub fn from_filename(filename: &str) -> Self {
        let ext = Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "zst" | "iso" | "cab" => {
                Category::Compressed
            }
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "csv"
            | "epub" => Category::Documents,
            "mp3" | "m4a" | "aac" | "flac" | "wav" | "ogg" | "opus" | "wma" => Category::Music,
            "exe" | "msi" | "msix" | "bat" | "cmd" | "appx" | "apk" | "dmg" | "deb" | "rpm" => {
                Category::Programs
            }
            "mp4" | "mkv" | "webm" | "avi" | "mov" | "flv" | "wmv" | "m4v" | "ts" => {
                Category::Video
            }
            _ => Category::General,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompletionAction {
    None,
    OpenFile,
    OpenFolder,
    ExitApp,
    SleepPc,
    ShutdownPc,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentSnapshot {
    pub id: usize,
    pub start: u64,
    pub current: u64,
    pub end: u64,
    pub speed_bps: u64,
    pub state: String,
    pub track: String, // "main" | "video" | "audio"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaOption {
    pub id: String,
    pub label: String,
    pub video_url: String,
    pub audio_url: Option<String>,
    pub hls_url: Option<String>,
    pub ext: String,
    pub total_bytes: Option<u64>,
    pub video_bytes: Option<u64>,
    pub audio_bytes: Option<u64>,
    pub needs_merge: bool,
    pub transcode_mp3: bool,
    pub headers: HashMap<String, String>,
    pub quality_rank: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadTask {
    pub id: String,
    pub url: String,
    pub resolved_url: String,
    pub audio_url: Option<String>,
    pub hls_url: Option<String>,
    pub filename: String,
    pub save_dir: String,
    pub full_path: String,
    pub category: Category,
    pub status: DownloadStatus,
    pub error_message: Option<String>,
    pub total_bytes: Option<u64>,
    pub downloaded_bytes: u64,
    pub video_bytes: Option<u64>,
    pub audio_bytes: Option<u64>,
    pub video_downloaded: u64,
    pub audio_downloaded: u64,
    pub speed_bps: u64,
    pub eta_seconds: Option<u64>,
    pub resumable: bool,
    pub max_connections: u8,
    pub active_connections: u8,
    pub speed_limit_kbps: Option<u64>,
    pub completion_action: CompletionAction,
    pub source_platform: String,
    pub media_label: Option<String>,
    pub transcode_mp3: bool,
    pub headers: HashMap<String, String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// Merged completed byte intervals [start, end) for primary/video file
    pub completed_ranges: Vec<(u64, u64)>,
    /// Merged completed byte intervals [start, end) for audio track (when dual-stream)
    pub audio_completed_ranges: Vec<(u64, u64)>,
    #[serde(default)]
    pub segments: Vec<SegmentSnapshot>,
    pub queue_name: String,
    pub added_at: String,
    pub completed_at: Option<String>,
    pub avg_speed_bps: u64,
    pub elapsed_ms: u64,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPrompt {
    pub prompt_id: String,
    pub url: String,
    pub page_url: Option<String>,
    pub title: Option<String>,
    pub filename: String,
    pub save_dir: String,
    pub category: Category,
    pub total_bytes: Option<u64>,
    pub resumable: bool,
    pub headers: HashMap<String, String>,
    pub source_platform: String,
    pub media_options: Vec<MediaOption>,
    pub selected_option_idx: usize,
    pub thumbnail_url: Option<String>,
    pub duration_text: Option<String>,
    pub resolved_direct_url: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub default_download_dir: String,
    pub category_dirs: HashMap<String, String>,
    pub default_connections: u8,
    pub max_concurrent_downloads: usize,
    pub global_speed_limit_kbps: Option<u64>,
    pub start_with_windows: bool,
    #[serde(default = "default_true")]
    pub auto_start_downloads: bool,
    pub show_progress_window_on_start: bool,
    pub show_complete_popup: bool,
    pub play_complete_sound: bool,
    pub monitor_clipboard: bool,
    pub intercept_browser_downloads: bool,
    pub auto_categorize: bool,
    pub aggressive_http1_sockets: bool,
    #[serde(default = "default_true")]
    pub max_bandwidth_priority: bool,
    #[serde(default)]
    pub settings_version: u32,
    pub prevent_sleep_while_downloading: bool,
    pub theme: String,
    pub bridge_port: u16,
    pub ffmpeg_path: Option<String>,
    pub scheduler_enabled: bool,
    pub scheduler_start_time: Option<String>,
    pub scheduler_stop_time: Option<String>,
    pub recent_dirs: Vec<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        let base_dl = dirs::download_dir()
            .unwrap_or_else(|| {
                dirs::home_dir()
                    .unwrap_or_else(|| std::path::PathBuf::from("C:\\Users\\Public"))
                    .join("Downloads")
            })
            .join("VeloceDM");

        let mut category_dirs = HashMap::new();
        category_dirs.insert(
            "Compressed".into(),
            base_dl.join("Compressed").to_string_lossy().to_string(),
        );
        category_dirs.insert(
            "Documents".into(),
            base_dl.join("Documents").to_string_lossy().to_string(),
        );
        category_dirs.insert(
            "Music".into(),
            base_dl.join("Music").to_string_lossy().to_string(),
        );
        category_dirs.insert(
            "Programs".into(),
            base_dl.join("Programs").to_string_lossy().to_string(),
        );
        category_dirs.insert(
            "Video".into(),
            base_dl.join("Video").to_string_lossy().to_string(),
        );
        category_dirs.insert(
            "General".into(),
            base_dl.to_string_lossy().to_string(),
        );

        let base_str = base_dl.to_string_lossy().to_string();
        Self {
            default_download_dir: base_str.clone(),
            category_dirs,
            default_connections: 32,
            max_concurrent_downloads: 4,
            global_speed_limit_kbps: None,
            start_with_windows: true,
            auto_start_downloads: true,
            show_progress_window_on_start: true,
            show_complete_popup: true,
            play_complete_sound: true,
            monitor_clipboard: false,
            intercept_browser_downloads: true,
            auto_categorize: true,
            aggressive_http1_sockets: true,
            max_bandwidth_priority: true,
            settings_version: 2,
            prevent_sleep_while_downloading: true,
            theme: "dark".to_string(),
            bridge_port: 47890,
            ffmpeg_path: None,
            scheduler_enabled: false,
            scheduler_start_time: None,
            scheduler_stop_time: None,
            recent_dirs: vec![base_str],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionSniffedMedia {
    pub tab_id: Option<i64>,
    pub page_url: String,
    pub title: String,
    pub platform: String,
    pub media_options: Vec<MediaOption>,
    pub thumbnail_url: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartDownloadRequest {
    pub prompt_id: Option<String>,
    pub url: String,
    pub resolved_url: Option<String>,
    pub audio_url: Option<String>,
    pub hls_url: Option<String>,
    pub filename: String,
    pub save_dir: String,
    pub category: Option<Category>,
    pub connections: Option<u8>,
    pub start_immediately: bool,
    pub completion_action: Option<CompletionAction>,
    pub speed_limit_kbps: Option<u64>,
    pub headers: Option<HashMap<String, String>>,
    pub source_platform: Option<String>,
    pub media_label: Option<String>,
    pub transcode_mp3: Option<bool>,
    pub total_bytes: Option<u64>,
    pub video_bytes: Option<u64>,
    pub audio_bytes: Option<u64>,
    pub resumable: Option<bool>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub queue_name: Option<String>,
}

/// Normalize and merge overlapping/adjacent byte intervals `[start, end)`
pub fn merge_ranges(ranges: &mut Vec<(u64, u64)>) {
    ranges.retain(|(s, e)| s < e);
    if ranges.is_empty() {
        return;
    }
    ranges.sort_unstable_by_key(|r| (r.0, r.1));
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges.drain(..) {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                if e > last.1 {
                    last.1 = e;
                }
                continue;
            }
        }
        merged.push((s, e));
    }
    *ranges = merged;
}

/// Given total_size and completed merged intervals, return the missing gaps `[start, end)`.
pub fn missing_ranges(total_size: u64, completed: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut c = completed.to_vec();
    merge_ranges(&mut c);
    let mut gaps = Vec::new();
    let mut cursor = 0u64;
    for (s, e) in c {
        if s > cursor {
            gaps.push((cursor, s.min(total_size)));
        }
        cursor = cursor.max(e);
        if cursor >= total_size {
            break;
        }
    }
    if cursor < total_size {
        gaps.push((cursor, total_size));
    }
    gaps
}

pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() {
        "download.bin".to_string()
    } else if trimmed.len() > 200 {
        let path = Path::new(&trimmed);
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
        let max_stem = 185usize.saturating_sub(ext.len());
        let short_stem: String = stem.chars().take(max_stem).collect();
        if ext.is_empty() {
            short_stem
        } else {
            format!("{}.{}", short_stem, ext)
        }
    } else {
        trimmed
    }
}

pub fn unique_filepath(dir: &Path, filename: &str) -> std::path::PathBuf {
    let safe_name = sanitize_filename(filename);
    let candidate = dir.join(&safe_name);
    if !candidate.exists() && !part_path(&candidate).exists() {
        return candidate;
    }
    let path = Path::new(&safe_name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ext = path.extension().and_then(|e| e.to_str());
    for i in 1..10000 {
        let numbered = match ext {
            Some(e) if !e.is_empty() => format!("{} ({}).{}", stem, i, e),
            _ => format!("{} ({})", stem, i),
        };
        let p = dir.join(numbered);
        if !p.exists() && !part_path(&p).exists() {
            return p;
        }
    }
    dir.join(format!("{}_{}", uuid::Uuid::new_v4(), safe_name))
}

pub fn part_path(final_path: &Path) -> std::path::PathBuf {
    let mut os = final_path.as_os_str().to_os_string();
    os.push(".velocepart");
    std::path::PathBuf::from(os)
}

pub fn audio_part_path(final_path: &Path) -> std::path::PathBuf {
    let mut os = final_path.as_os_str().to_os_string();
    os.push(".veloceaudio");
    std::path::PathBuf::from(os)
}

pub fn video_part_path(final_path: &Path) -> std::path::PathBuf {
    let mut os = final_path.as_os_str().to_os_string();
    os.push(".velocevideo");
    std::path::PathBuf::from(os)
}

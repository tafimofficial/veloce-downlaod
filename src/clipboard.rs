use crate::manager::DownloadManager;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub fn spawn_clipboard_monitor(mgr: Arc<DownloadManager>) {
    tauri::async_runtime::spawn(async move {
        let mut last_seen = String::new();
        // Initialize with current clipboard so we don't pop on startup
        if let Ok(mut cb) = arboard::Clipboard::new() {
            if let Ok(txt) = cb.get_text() {
                last_seen = txt.trim().to_string();
            }
        }

        loop {
            tokio::time::sleep(Duration::from_millis(900)).await;
            let enabled = mgr.settings.read().monitor_clipboard;
            if !enabled {
                continue;
            }

            let text_opt = tokio::task::spawn_blocking(|| {
                let mut cb = arboard::Clipboard::new().ok()?;
                cb.get_text().ok()
            })
            .await
            .ok()
            .flatten();

            let Some(raw) = text_opt else {
                continue;
            };
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() || trimmed == last_seen || trimmed.len() > 2048 || trimmed.contains('\n') {
                continue;
            }
            last_seen = trimmed.clone();

            if !looks_like_downloadable_url(&trimmed) {
                continue;
            }

            let prompt = mgr.create_empty_prompt(Some(trimmed.clone()));
            let pid = prompt.prompt_id.clone();
            if let Ok(analyzed) = mgr
                .analyze_and_update_prompt(&pid, &trimmed, HashMap::new(), None)
                .await
            {
                mgr.register_prompt(analyzed);
            }
            let _ = mgr.open_new_download_window(&pid);
        }
    });
}

fn looks_like_downloadable_url(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    if !low.starts_with("http://") && !low.starts_with("https://") {
        return false;
    }
    if low.contains("youtube.com/watch")
        || low.contains("youtu.be/")
        || low.contains("youtube.com/shorts/")
        || low.contains("facebook.com/watch")
        || low.contains("facebook.com/reel")
        || low.contains("fb.watch/")
        || low.contains("drive.google.com/file/")
        || low.contains("drive.google.com/uc")
        || low.contains("github.com/") && (low.contains("/releases") || low.contains("/archive/") || low.contains("/blob/"))
    {
        return true;
    }
    let clean = low.split('?').next().unwrap_or(&low);
    for ext in [
        ".zip", ".rar", ".7z", ".tar", ".gz", ".xz", ".iso", ".exe", ".msi", ".msix",
        ".apk", ".dmg", ".deb", ".pdf", ".mp4", ".mkv", ".webm", ".mp3", ".m4a", ".flac",
        ".m3u8",
    ] {
        if clean.ends_with(ext) {
            return true;
        }
    }
    false
}

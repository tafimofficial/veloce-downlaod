#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;
mod clipboard;
mod commands;
mod engine;
mod extractors;
mod manager;
mod models;
mod muxer;
mod startup;
mod storage;
#[cfg(test)]
mod tests;

use manager::DownloadManager;
use std::sync::Arc;
use tauri::{
    menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager, RunEvent,
};

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let log_dir = dirs::data_local_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("VeloceDM");
        let _ = std::fs::create_dir_all(&log_dir);
        let msg = format!("[{}] PANIC: {}\n", chrono::Utc::now().to_rfc3339(), info);
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_dir.join("crash.log"))
            .and_then(|mut f| std::io::Write::write_all(&mut f, msg.as_bytes()));
    }));
}

fn main() {
    install_panic_hook();

    let args: Vec<String> = std::env::args().collect();
    let start_in_tray = args.iter().any(|a| a == "--tray" || a == "--minimized");

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if let Some(mgr) = app.try_state::<Arc<DownloadManager>>() {
                let mgr = mgr.inner().clone();
                let url_arg = argv
                    .iter()
                    .find(|a| a.starts_with("http://") || a.starts_with("https://"))
                    .cloned();
                tauri::async_runtime::spawn(async move {
                    if let Some(u) = url_arg {
                        let _ = mgr.quick_download_url(&u, false).await;
                    } else {
                        let _ = mgr.open_main_window();
                    }
                });
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            let mgr = DownloadManager::new(app.handle().clone());
            app.manage(mgr.clone());

            let _ = startup::export_extension_to_dir(&startup::default_extension_export_dir());
            let _ = startup::export_firefox_extension_to_dir(&startup::default_firefox_extension_export_dir());

            let port = mgr.settings.read().bridge_port;
            bridge::spawn_bridge_server(mgr.clone(), port);
            clipboard::spawn_clipboard_monitor(mgr.clone());

            let open_item = MenuItemBuilder::with_id("open", "Open VeloceDM").build(app)?;
            let add_item = MenuItemBuilder::with_id("add", "Add New Download...").build(app)?;
            let resume_all_item = MenuItemBuilder::with_id("resume_all", "Resume All").build(app)?;
            let pause_all_item = MenuItemBuilder::with_id("pause_all", "Pause All").build(app)?;
            let batch_item = MenuItemBuilder::with_id("batch", "Batch / Playlist Grabber...").build(app)?;
            let settings_item = MenuItemBuilder::with_id("settings", "Options & Settings...").build(app)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let quit_item = MenuItemBuilder::with_id("quit", "Exit VeloceDM").build(app)?;

            let tray_menu = MenuBuilder::new(app)
                .items(&[
                    &open_item,
                    &add_item,
                    &sep1,
                    &resume_all_item,
                    &pause_all_item,
                    &batch_item,
                    &settings_item,
                    &sep2,
                    &quit_item,
                ])
                .build()?;

            let mgr_menu = mgr.clone();
            let _tray = TrayIconBuilder::with_id("velocedm-tray")
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("VeloceDM - High-Speed Download Manager")
                .menu(&tray_menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app_handle, event| {
                    let mgr_c = mgr_menu.clone();
                    match event.id().as_ref() {
                        "open" => {
                            tauri::async_runtime::spawn(async move {
                                let _ = mgr_c.open_main_window();
                            });
                        }
                        "add" => {
                            tauri::async_runtime::spawn(async move {
                                let prompt = mgr_c.create_empty_prompt(None);
                                let _ = mgr_c.open_new_download_window(&prompt.prompt_id);
                            });
                        }
                        "resume_all" => {
                            mgr_c.resume_all();
                        }
                        "pause_all" => {
                            mgr_c.pause_all_internal();
                        }
                        "batch" => {
                            tauri::async_runtime::spawn(async move {
                                let _ = mgr_c.open_batch_window();
                            });
                        }
                        "settings" => {
                            tauri::async_runtime::spawn(async move {
                                let _ = mgr_c.open_settings_window(None);
                            });
                        }
                        "quit" => {
                            mgr_c.pause_all_internal();
                            mgr_c.save_now();
                            app_handle.exit(0);
                        }
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(mgr) = app.try_state::<Arc<DownloadManager>>() {
                            let mgr_c = mgr.inner().clone();
                            tauri::async_runtime::spawn(async move {
                                let _ = mgr_c.open_main_window();
                            });
                        }
                    }
                })
                .build(app)?;

            if !start_in_tray {
                let mgr_init = mgr.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = mgr_init.open_main_window();
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_tasks,
            commands::get_task,
            commands::get_settings,
            commands::save_settings,
            commands::get_system_status,
            commands::get_disk_free,
            commands::open_new_download_dialog,
            commands::quick_start_url,
            commands::get_pending_prompt,
            commands::analyze_download_url,
            commands::start_download,
            commands::pause_download,
            commands::resume_download,
            commands::pause_all_downloads,
            commands::resume_all_downloads,
            commands::delete_downloads,
            commands::delete_completed_downloads,
            commands::change_download_path,
            commands::set_task_speed_limit,
            commands::set_task_completion_action,
            commands::open_progress_window,
            commands::open_settings_window,
            commands::open_batch_window,
            commands::open_downloaded_file,
            commands::open_downloaded_folder,
            commands::open_with_file,
            commands::open_directory,
            commands::export_browser_extension,
            commands::close_current_window,
            commands::hide_current_window,
            commands::expand_batch_urls,
            commands::enqueue_batch_downloads,
        ])
        .build(tauri::generate_context!())
        .expect("error while building VeloceDM");

    app.run(|_app_handle, event| {
        if let RunEvent::ExitRequested { api, code, .. } = event {
            if code.is_none() {
                api.prevent_exit();
            }
        }
    });
}

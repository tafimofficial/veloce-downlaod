use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

const EXT_MANIFEST: &str = include_str!("../extension/manifest.json");
const EXT_BACKGROUND: &str = include_str!("../extension/background.js");
const EXT_CONTENT_MAIN: &str = include_str!("../extension/content-main.js");
const EXT_CONTENT_UI: &str = include_str!("../extension/content-ui.js");
const EXT_POPUP_HTML: &str = include_str!("../extension/popup.html");
const EXT_POPUP_JS: &str = include_str!("../extension/popup.js");
const EXT_ICON16: &[u8] = include_bytes!("../extension/icons/icon16.png");
const EXT_ICON48: &[u8] = include_bytes!("../extension/icons/icon48.png");
const EXT_ICON128: &[u8] = include_bytes!("../extension/icons/icon128.png");

pub fn default_extension_export_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("VeloceDM")
        .join("extension")
}

pub fn export_extension_to_dir(target_dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(target_dir.join("icons"))?;
    std::fs::write(target_dir.join("manifest.json"), EXT_MANIFEST)?;
    std::fs::write(target_dir.join("background.js"), EXT_BACKGROUND)?;
    std::fs::write(target_dir.join("content-main.js"), EXT_CONTENT_MAIN)?;
    std::fs::write(target_dir.join("content-ui.js"), EXT_CONTENT_UI)?;
    std::fs::write(target_dir.join("popup.html"), EXT_POPUP_HTML)?;
    std::fs::write(target_dir.join("popup.js"), EXT_POPUP_JS)?;
    std::fs::write(target_dir.join("icons").join("icon16.png"), EXT_ICON16)?;
    std::fs::write(target_dir.join("icons").join("icon48.png"), EXT_ICON48)?;
    std::fs::write(target_dir.join("icons").join("icon128.png"), EXT_ICON128)?;
    Ok(target_dir.to_path_buf())
}

#[cfg(windows)]
pub fn sync_windows_autostart(enabled: bool) -> Result<()> {
    use winreg::enums::*;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu.create_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run")?;
    if enabled {
        let exe = std::env::current_exe()?;
        let cmd = format!("\"{}\" --tray", exe.to_string_lossy());
        key.set_value("VeloceDM", &cmd)?;
    } else {
        let _ = key.delete_value("VeloceDM");
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn sync_windows_autostart(_enabled: bool) -> Result<()> {
    Ok(())
}

#[cfg(windows)]
pub fn is_windows_autostart_enabled() -> bool {
    use winreg::enums::*;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(key) = hkcu.open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run") {
        let val: Result<String, _> = key.get_value("VeloceDM");
        return val.is_ok();
    }
    false
}

#[cfg(not(windows))]
pub fn is_windows_autostart_enabled() -> bool {
    false
}

pub fn open_file(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        Command::new("cmd")
            .args(["/C", "start", "", &path.to_string_lossy()])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
    Ok(())
}

pub fn open_folder_select(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        if path.exists() {
            Command::new("explorer")
                .arg(format!("/select,{}", path.to_string_lossy()))
                .spawn()?;
        } else if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
            Command::new("explorer").arg(parent).spawn()?;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
    Ok(())
}

pub fn open_folder(dir: &Path) -> Result<()> {
    let _ = std::fs::create_dir_all(dir);
    #[cfg(windows)]
    {
        Command::new("explorer").arg(dir).spawn()?;
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
    }
    Ok(())
}

pub fn open_with_dialog(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        Command::new("rundll32.exe")
            .args(["shell32.dll,OpenAs_RunDLL", &path.to_string_lossy()])
            .spawn()?;
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
    Ok(())
}

#[cfg(windows)]
pub fn get_disk_free_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut check = path.to_path_buf();
    while !check.exists() {
        if let Some(p) = check.parent() {
            check = p.to_path_buf();
        } else {
            break;
        }
    }
    let wide: Vec<u16> = check
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_avail: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_avail, &mut total, &mut total_free)
    };
    if ok != 0 {
        Some(free_avail)
    } else {
        None
    }
}

#[cfg(not(windows))]
pub fn get_disk_free_bytes(_path: &Path) -> Option<u64> {
    None
}

#[cfg(windows)]
pub fn set_prevent_sleep(prevent: bool) {
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
    };
    unsafe {
        if prevent {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        } else {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

#[cfg(not(windows))]
pub fn set_prevent_sleep(_prevent: bool) {}

pub fn sleep_pc() -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        Command::new("rundll32.exe")
            .args(["powrprof.dll,SetSuspendState", "0,1,0"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
    }
    Ok(())
}

pub fn shutdown_pc() -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        Command::new("shutdown")
            .args(["/s", "/t", "15", "/c", "VeloceDM completed all downloads"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
    }
    Ok(())
}

pub fn play_complete_chime() {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn MessageBeep(u_type: u32) -> i32;
        }
        unsafe {
            MessageBeep(0x00000040);
        }
    }
}

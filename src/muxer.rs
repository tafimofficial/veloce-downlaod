use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

pub fn find_ffmpeg(custom_path: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = custom_path {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }

    // 1. Next to current executable
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = dir.join("ffmpeg.exe");
            if local.is_file() {
                return Some(local);
            }
        }
    }

    // 2. VeloceDM AppData bin
    if let Some(local_data) = dirs::data_local_dir() {
        let app_ff = local_data.join("VeloceDM").join("bin").join("ffmpeg.exe");
        if app_ff.is_file() {
            return Some(app_ff);
        }
        // Check WinGet Gyan.FFmpeg packages folder if not yet on current process PATH
        let winget_pkgs = local_data.join("Microsoft").join("WinGet").join("Packages");
        if winget_pkgs.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&winget_pkgs) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.to_ascii_lowercase().contains("ffmpeg") {
                        if let Some(found) = walk_find_exe(&entry.path(), "ffmpeg.exe", 3) {
                            return Some(found);
                        }
                    }
                }
            }
        }
    }

    // 3. PATH lookup
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("ffmpeg.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
            let candidate_unix = dir.join("ffmpeg");
            if candidate_unix.is_file() {
                return Some(candidate_unix);
            }
        }
    }

    // 4. Common Windows locations
    for p in &[
        "C:\\ffmpeg\\bin\\ffmpeg.exe",
        "C:\\Program Files\\ffmpeg\\bin\\ffmpeg.exe",
    ] {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }

    None
}

pub fn find_ytdlp() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = dir.join("yt-dlp.exe");
            if local.is_file() {
                return Some(local);
            }
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let c = dir.join("yt-dlp.exe");
            if c.is_file() {
                return Some(c);
            }
        }
    }
    None
}

fn walk_find_exe(dir: &Path, target: &str, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case(target))
                .unwrap_or(false)
        {
            return Some(p);
        } else if p.is_dir() {
            if let Some(found) = walk_find_exe(&p, target, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn make_hidden_cmd(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Losslessly merge separate video + audio streams into `output_path`.
/// Falls back cleanly if container/codec requires MKV or audio transcode.
pub async fn merge_video_audio(
    ffmpeg_custom: Option<&str>,
    video_path: &Path,
    audio_path: &Path,
    output_path: &Path,
) -> Result<PathBuf> {
    let ffmpeg = find_ffmpeg(ffmpeg_custom).ok_or_else(|| {
        anyhow!("FFmpeg not found. Install FFmpeg or set its path in Settings to merge video + audio.")
    })?;

    let tmp_out = output_path.with_extension("merging.mp4");
    let ext = output_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4")
        .to_ascii_lowercase();

    let mut cmd = make_hidden_cmd(&ffmpeg);
    cmd.arg("-y")
        .arg("-i")
        .arg(video_path)
        .arg("-i")
        .arg(audio_path)
        .arg("-c")
        .arg("copy")
        .arg("-map")
        .arg("0:v:0")
        .arg("-map")
        .arg("1:a:0");
    if ext == "mp4" || ext == "m4v" {
        cmd.arg("-movflags").arg("+faststart");
    }
    cmd.arg(&tmp_out);

    let out = cmd.output().await?;
    if out.status.success() && tmp_out.exists() && std::fs::metadata(&tmp_out)?.len() > 0 {
        let _ = std::fs::rename(&tmp_out, output_path);
        return Ok(output_path.to_path_buf());
    }

    // If MP4 container rejected VP9/Opus stream copy, retry as MKV lossless copy (or transcode audio to AAC for MP4)
    let _ = std::fs::remove_file(&tmp_out);

    let mut cmd_aac = make_hidden_cmd(&ffmpeg);
    cmd_aac
        .arg("-y")
        .arg("-i")
        .arg(video_path)
        .arg("-i")
        .arg(audio_path)
        .arg("-c:v")
        .arg("copy")
        .arg("-c:a")
        .arg("aac")
        .arg("-b:a")
        .arg("192k")
        .arg("-movflags")
        .arg("+faststart")
        .arg(&tmp_out);
    let out2 = cmd_aac.output().await?;
    if out2.status.success() && tmp_out.exists() && std::fs::metadata(&tmp_out)?.len() > 0 {
        let _ = std::fs::rename(&tmp_out, output_path);
        return Ok(output_path.to_path_buf());
    }
    let _ = std::fs::remove_file(&tmp_out);

    // Final fallback: MKV lossless container
    let mkv_out = output_path.with_extension("mkv");
    let mut cmd_mkv = make_hidden_cmd(&ffmpeg);
    cmd_mkv
        .arg("-y")
        .arg("-i")
        .arg(video_path)
        .arg("-i")
        .arg(audio_path)
        .arg("-c")
        .arg("copy")
        .arg(&mkv_out);
    let out3 = cmd_mkv.output().await?;
    if out3.status.success() && mkv_out.exists() && std::fs::metadata(&mkv_out)?.len() > 0 {
        return Ok(mkv_out);
    }

    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(anyhow!("FFmpeg merge failed: {}", stderr))
}

pub async fn transcode_to_mp3(
    ffmpeg_custom: Option<&str>,
    input_path: &Path,
    output_path: &Path,
) -> Result<PathBuf> {
    let ffmpeg = find_ffmpeg(ffmpeg_custom)
        .ok_or_else(|| anyhow!("FFmpeg not found. Needed to convert audio to MP3."))?;
    let tmp_out = output_path.with_extension("converting.mp3");
    let mut cmd = make_hidden_cmd(&ffmpeg);
    cmd.arg("-y")
        .arg("-i")
        .arg(input_path)
        .arg("-vn")
        .arg("-c:a")
        .arg("libmp3lame")
        .arg("-b:a")
        .arg("320k")
        .arg(&tmp_out);
    let out = cmd.output().await?;
    if out.status.success() && tmp_out.exists() {
        let _ = std::fs::rename(&tmp_out, output_path);
        return Ok(output_path.to_path_buf());
    }
    let _ = std::fs::remove_file(&tmp_out);
    Err(anyhow!(
        "FFmpeg MP3 conversion failed: {}",
        String::from_utf8_lossy(&out.stderr)
    ))
}

pub async fn remux_hls_segments(
    ffmpeg_custom: Option<&str>,
    concat_file: &Path,
    output_path: &Path,
) -> Result<PathBuf> {
    let ffmpeg = find_ffmpeg(ffmpeg_custom)
        .ok_or_else(|| anyhow!("FFmpeg not found. Needed to mux HLS stream."))?;
    let tmp_out = output_path.with_extension("hls_mux.mp4");
    let mut cmd = make_hidden_cmd(&ffmpeg);
    cmd.arg("-y")
        .arg("-f")
        .arg("concat")
        .arg("-safe")
        .arg("0")
        .arg("-i")
        .arg(concat_file)
        .arg("-c")
        .arg("copy")
        .arg("-bsf:a")
        .arg("aac_adtstoasc")
        .arg("-movflags")
        .arg("+faststart")
        .arg(&tmp_out);
    let out = cmd.output().await?;
    if out.status.success() && tmp_out.exists() && std::fs::metadata(&tmp_out)?.len() > 0 {
        let _ = std::fs::rename(&tmp_out, output_path);
        return Ok(output_path.to_path_buf());
    }
    // Retry without bsf filter
    let _ = std::fs::remove_file(&tmp_out);
    let mut cmd2 = make_hidden_cmd(&ffmpeg);
    cmd2.arg("-y")
        .arg("-f")
        .arg("concat")
        .arg("-safe")
        .arg("0")
        .arg("-i")
        .arg(concat_file)
        .arg("-c")
        .arg("copy")
        .arg(&tmp_out);
    let out2 = cmd2.output().await?;
    if out2.status.success() && tmp_out.exists() && std::fs::metadata(&tmp_out)?.len() > 0 {
        let _ = std::fs::rename(&tmp_out, output_path);
        return Ok(output_path.to_path_buf());
    }
    Err(anyhow!(
        "HLS remux failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    ))
}

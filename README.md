# VeloceDM — High-Speed Download Manager

A fast, IDM-inspired Windows download manager built in **Rust** (`tokio`, `reqwest`, `axum`, `tauri` v2) with a companion Chromium **Manifest V3** browser extension.

## Key Features

- **Max-Bandwidth Multi-Segment Engine:** Non-blocking async OS disk-writer pipeline + dynamic in-half work-stealing HTTP Range segmentation (default `32` threads, configurable up to `48`/`64`) with independent HTTP/1.1 TCP sockets (`http1_only`), sharded HTTP/2 fallback, 1-RTT shared TLS session cache, 6s anti-stall rotation, Windows EcoQoS/Priority Boost, and instant `watch`-based Pause/Resume.
- **NTFS Sparse File Allocation:** Uses Windows `FSCTL_SET_SPARSE` during download so storage is allocated gradually as data arrives instead of locking the full file size upfront.
- **Platform Extractors & Lossless Muxing:**
  - **YouTube:** Native Innertube extraction (up to 4K/60fps) + automatic `403`/expiry recovery + concurrent separate Video & Audio download merged via FFmpeg (`-c copy`), plus MP3 320k conversion and playlist batch support.
  - **Facebook:** Extracts Watch/Reels/Feed videos (targeting only the currently watched video in the viewport) with HD/SD and DASH audio+video merging.
  - **Google Drive & GitHub:** Bypasses Google Drive large-file virus-scan confirmation forms; resolves GitHub `blob` -> `raw`, releases assets, and archives.
  - **HLS (`.m3u8`) & Direct HTTP/HTTPS:** Concurrent segment downloading and FFmpeg remuxing.
- **Desktop UX & System Integration:**
  - Starts automatically with Windows (`--tray`) in the System Tray.
  - Auto-starts intercepted downloads into a single clean Downloading Popup (with live segment visualizer, inline `Change Folder`, speed limit, completion actions, and seamless Complete view).
  - Main Window with Quick URL bar, categories, rubber-band drag-to-select, `Ctrl+A`, Remove from List vs Permanent Delete, `Cancel`, Batch/Wildcard/Playlist Grabber, and Clipboard URL monitor.
- **Chromium Extension (`extension/`):** Intercepts browser downloads with cookies/headers and injects an in-page floating video download panel on YouTube, Facebook, and HTML5 video players.

## Releases & Installation

Download the latest assets from [Releases](https://github.com/tafimofficial/veloce-downlaod/releases):

1. **`VeloceDM_1.1.0_Setup.exe`** — Native Windows Installer (recommended). Installs `VeloceDM.exe`, Desktop/Start Menu shortcuts, Windows Startup, and `extension/`.
2. **`VeloceDM.exe`** — Standalone portable executable.
3. **`VeloceDM-Extension.zip`** — Browser Extension for Chrome, Edge, Brave, and Opera.

### Loading the Browser Extension
1. Extract `VeloceDM-Extension.zip` (or use `C:\Program Files\VeloceDM\extension`).
2. Open `chrome://extensions` or `edge://extensions` and enable **Developer mode**.
3. Click **Load unpacked** and select the extracted folder.

## Building from Source

Prerequisites: Rust (`x86_64-pc-windows-msvc`), WebView2 Runtime (built into Windows 10/11), FFmpeg on `PATH` (for video+audio merging), and NSIS (optional, for building the installer).

```powershell
cargo test -- --nocapture
cargo build --release
makensis installer.nsi
```

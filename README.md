# VeloceDM — High-Speed Download Manager

A fast, IDM-inspired Windows download manager built in **Rust** (`tokio`, `reqwest`, `axum`, `tauri` v2) with a companion Chromium **Manifest V3** browser extension.

## Key Features

- **Max-Bandwidth 99% Saturation Engine:** Recycled non-blocking async OS disk-writer pipeline (96 x 1 MB zero-VirtualAlloc pool) + longest-ETA work-stealing + adaptive 32→64 TCP scaling with 429/503 throttle backoff + speculative hedged tail racing + cached round-robin CDN DNS + shared warm TLS/HTTP1 & 32-shard HTTP/2 pools (fixed 8MB/32MB flow windows) + 2.5s anti-stall rotation + Windows EcoQoS/Priority Boost.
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
- **Cross-Browser Extensions (`extension/` & `extension-firefox/`):** Intercepts browser downloads with cookies/headers and injects an in-page floating video download panel on YouTube, Facebook, and HTML5 video players across **Chrome, Microsoft Edge, Brave, Opera, and Mozilla Firefox**.

## Releases & Installation

Download the latest assets from [Releases](https://github.com/tafimofficial/veloce-downlaod/releases):

1. **`VeloceDM_1.2.0_Setup.exe`** — Native Windows Installer (recommended). Installs `VeloceDM.exe`, Desktop/Start Menu shortcuts, Windows Startup, `extension/` (Chromium), and `extension-firefox/` (Firefox).
2. **`VeloceDM.exe`** — Standalone portable executable.
3. **`VeloceDM-Extension-Chromium.zip`** — Browser Extension for **Google Chrome, Microsoft Edge, Brave, and Opera**.
4. **`VeloceDM-Extension-Firefox.zip` & `VeloceDM-Extension-Firefox.xpi`** — Browser Extension for **Mozilla Firefox (128+)**.

### Loading the Browser Extensions
- **Chrome / Microsoft Edge / Brave / Opera:**
  1. Extract `VeloceDM-Extension-Chromium.zip` (or use `C:\Program Files\VeloceDM\extension`).
  2. Open `chrome://extensions`, `edge://extensions`, `brave://extensions`, or `opera://extensions` and enable **Developer mode**.
  3. Click **Load unpacked** and select the extracted folder.
- **Mozilla Firefox (128+):**
  1. Open `about:debugging#/runtime/this-firefox`.
  2. Click **Load Temporary Add-on...** and choose `VeloceDM-Extension-Firefox.xpi` (or extract `VeloceDM-Extension-Firefox.zip` / open `C:\Program Files\VeloceDM\extension-firefox` and select `manifest.json`).

## Building from Source

Prerequisites: Rust (`x86_64-pc-windows-msvc`), WebView2 Runtime (built into Windows 10/11), FFmpeg on `PATH` (for video+audio merging), and NSIS (optional, for building the installer).

```powershell
cargo test -- --nocapture
cargo build --release
makensis installer.nsi
```

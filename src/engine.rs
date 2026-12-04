use crate::models::{merge_ranges, missing_ranges, SegmentSnapshot};
use anyhow::{anyhow, Result};
use futures_util::StreamExt;
use parking_lot::Mutex;
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_LENGTH,
    CONTENT_RANGE, ETAG, LAST_MODIFIED, RANGE, USER_AGENT,
};
use reqwest::Client;
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;

#[cfg(windows)]
use std::os::windows::fs::FileExt;

const MIN_SPLIT_BYTES: u64 = 512 * 1024;
const MIN_CHUNK_BYTES: u64 = 256 * 1024;
/// Contiguous 1 MB write buffer per worker handed off asynchronously to dedicated Disk Writer OS thread
const WRITE_BUFFER_BYTES: usize = 1024 * 1024;
/// Bounded async write pipeline depth (64 x 1 MB = 64 MB max RAM in-flight) so socket reads never block on disk flush
const DISK_WRITER_QUEUE_CAP: usize = 64;
/// Resilient retry budget per segment (resets whenever >= 64 KB healthy data arrives!)
const MAX_RETRIES_PER_SEG: usize = 50;
/// Seconds with zero bytes received on a segment before dropping stalled socket & reconnecting
const STALL_TIMEOUT_SECS: u64 = 6;
/// Distinct HTTP/2 TCP connection shards so HTTP/2 CDNs still get parallel TCP sockets instead of single-socket multiplexing
const HTTP2_CLIENT_SHARDS: usize = 8;
const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

pub struct RateLimiter {
    limit_bps: AtomicU64,
    tokens: Mutex<(Instant, f64)>,
}

impl RateLimiter {
    pub fn new(limit_kbps: Option<u64>) -> Self {
        let bps = limit_kbps.unwrap_or(0).saturating_mul(1024);
        Self {
            limit_bps: AtomicU64::new(bps),
            tokens: Mutex::new((Instant::now(), bps as f64)),
        }
    }

    pub fn set_limit_kbps(&self, limit_kbps: Option<u64>) {
        let bps = limit_kbps.unwrap_or(0).saturating_mul(1024);
        self.limit_bps.store(bps, Ordering::Relaxed);
    }

    pub async fn acquire(&self, bytes: usize, control: &TaskControl) {
        loop {
            if control.is_stopped() {
                return;
            }
            let bps = self.limit_bps.load(Ordering::Relaxed);
            if bps == 0 {
                return;
            }
            let wait_dur = {
                let mut state = self.tokens.lock();
                let now = Instant::now();
                let dt = now.duration_since(state.0).as_secs_f64();
                state.0 = now;
                let cap = (bps as f64).max(65536.0);
                state.1 = (state.1 + dt * (bps as f64)).min(cap);
                if state.1 >= bytes as f64 {
                    state.1 -= bytes as f64;
                    None
                } else {
                    let deficit = (bytes as f64) - state.1;
                    let secs = (deficit / (bps as f64)).clamp(0.005, 0.25);
                    Some(Duration::from_secs_f64(secs))
                }
            };
            if let Some(d) = wait_dur {
                tokio::select! {
                    _ = tokio::time::sleep(d) => {},
                    _ = control.wait_stop() => return,
                }
            } else {
                return;
            }
        }
    }
}

pub struct TaskControl {
    pub cancel: AtomicBool,
    stop_tx: watch::Sender<bool>,
    stop_rx: watch::Receiver<bool>,
    pub task_limiter: Arc<RateLimiter>,
}

impl TaskControl {
    pub fn new(task_limit_kbps: Option<u64>) -> Self {
        let (stop_tx, stop_rx) = watch::channel(false);
        Self {
            cancel: AtomicBool::new(false),
            stop_tx,
            stop_rx,
            task_limiter: Arc::new(RateLimiter::new(task_limit_kbps)),
        }
    }

    pub fn request_stop(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.stop_tx.send(true);
    }

    pub fn is_stopped(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Level-triggered async cancellation wait: returns immediately if stop was already requested.
    pub async fn wait_stop(&self) {
        let mut rx = self.stop_rx.clone();
        if *rx.borrow() {
            return;
        }
        let _ = rx.wait_for(|v| *v).await;
    }
}

struct ActiveSegment {
    id: usize,
    start: u64,
    bounds: Mutex<(u64, u64)>,
    written_cursor: AtomicU64,
    bytes_in_window: AtomicU64,
    speed_bps: AtomicU64,
    state: Mutex<String>,
    done: AtomicBool,
    track: String,
}

impl ActiveSegment {
    fn snapshot(&self) -> SegmentSnapshot {
        let (cur, end) = *self.bounds.lock();
        let written = self.written_cursor.load(Ordering::Relaxed);
        SegmentSnapshot {
            id: self.id,
            start: self.start,
            current: written.min(cur).min(end),
            end,
            speed_bps: self.speed_bps.load(Ordering::Relaxed),
            state: self.state.lock().clone(),
            track: self.track.clone(),
        }
    }
}

pub struct ProbeInfo {
    pub final_url: String,
    pub total_bytes: Option<u64>,
    pub resumable: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub filename_hint: Option<String>,
}

pub fn build_client(headers_map: &HashMap<String, String>, force_http1: bool) -> Result<Client> {
    let mut headers = HeaderMap::new();
    let mut has_ua = false;
    for (k, v) in headers_map {
        if k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("content-length") {
            continue;
        }
        if k.eq_ignore_ascii_case("user-agent") {
            has_ua = true;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.insert(name, val);
        }
    }
    if !has_ua {
        headers.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_UA));
    }
    headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));

    let mut builder = Client::builder()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(12))
        .pool_max_idle_per_host(128)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(15))
        .http2_adaptive_window(true)
        .http2_initial_stream_window_size(Some(4 * 1024 * 1024))
        .http2_initial_connection_window_size(Some(16 * 1024 * 1024))
        .http2_keep_alive_interval(Some(Duration::from_secs(10)))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::limited(12));

    if force_http1 {
        builder = builder.http1_only();
    }

    Ok(builder.build()?)
}

pub async fn probe_url(url: &str, headers: &HashMap<String, String>) -> Result<ProbeInfo> {
    let client = build_client(headers, false)?;

    let resp = client
        .get(url)
        .header(RANGE, "bytes=0-0")
        .send()
        .await;

    let resp = match resp {
        Ok(r) if r.status().is_success() => r,
        Ok(r) if r.status().as_u16() == 416 => client.get(url).send().await?,
        Ok(r) => {
            let status = r.status();
            if status.as_u16() == 400 || status.as_u16() == 405 || status.as_u16() == 501 {
                client.get(url).send().await?
            } else {
                return Err(anyhow!("HTTP {} while probing {}", status, url));
            }
        }
        Err(_) => client.get(url).send().await?,
    };

    if !resp.status().is_success() {
        return Err(anyhow!("HTTP {} from server", resp.status()));
    }

    let final_url = resp.url().to_string();
    let status = resp.status().as_u16();
    let hdrs = resp.headers();

    let filename_hint = hdrs
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_disposition_filename);

    let etag = hdrs
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let last_modified = hdrs
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let accept_ranges_bytes = hdrs
        .get(ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_ascii_lowercase().contains("bytes"))
        .unwrap_or(false);

    let mut total_bytes = None;
    let resumable;

    if status == 206 {
        resumable = true;
        if let Some(cr) = hdrs.get(CONTENT_RANGE).and_then(|v| v.to_str().ok()) {
            if let Some((_, total_str)) = cr.rsplit_once('/') {
                if total_str != "*" {
                    if let Ok(len) = total_str.trim().parse::<u64>() {
                        total_bytes = Some(len);
                    }
                }
            }
        }
        if total_bytes.is_none() {
            total_bytes = hdrs
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
        }
    } else {
        resumable = accept_ranges_bytes;
        total_bytes = hdrs
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
    }

    drop(resp);

    Ok(ProbeInfo {
        final_url,
        total_bytes,
        resumable,
        etag,
        last_modified,
        filename_hint,
    })
}

pub fn parse_content_disposition_filename(header: &str) -> Option<String> {
    for part in header.split(';') {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("filename*=") {
            let val = rest.trim_matches('"');
            let encoded = val.split("''").nth(1).unwrap_or(val);
            if let Ok(decoded) = percent_encoding::percent_decode_str(encoded).decode_utf8() {
                let s = decoded.trim().to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    for part in header.split(';') {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("filename=") {
            let val = rest.trim().trim_matches('"').trim_matches('\'').trim();
            if !val.is_empty() {
                if let Ok(decoded) = percent_encoding::percent_decode_str(val).decode_utf8() {
                    return Some(decoded.to_string());
                }
                return Some(val.to_string());
            }
        }
    }
    None
}

#[derive(Clone)]
pub struct ProgressSnapshot {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
    pub active_connections: u8,
    pub completed_ranges: Vec<(u64, u64)>,
    pub segments: Vec<SegmentSnapshot>,
}

/// Marks a file as sparse on Windows NTFS so setting logical size does NOT allocate full disk space upfront.
#[cfg(windows)]
pub fn set_ntfs_sparse(file: &File, enable: bool) {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct FileSetSparseBuffer {
        set_sparse: u8,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            h_device: *mut core::ffi::c_void,
            dw_io_control_code: u32,
            lp_in_buffer: *const core::ffi::c_void,
            n_in_buffer_size: u32,
            lp_out_buffer: *mut core::ffi::c_void,
            n_out_buffer_size: u32,
            lp_bytes_returned: *mut u32,
            lp_overlapped: *mut core::ffi::c_void,
        ) -> i32;
    }
    const FSCTL_SET_SPARSE: u32 = 0x000900C4;
    let buf = FileSetSparseBuffer {
        set_sparse: if enable { 1 } else { 0 },
    };
    let mut returned: u32 = 0;
    unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            &buf as *const FileSetSparseBuffer as *const core::ffi::c_void,
            std::mem::size_of::<FileSetSparseBuffer>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        );
    }
}

#[cfg(not(windows))]
pub fn set_ntfs_sparse(_file: &File, _enable: bool) {}

pub fn clear_sparse_flag(path: &Path) {
    if let Ok(f) = OpenOptions::new().read(true).write(true).open(path) {
        set_ntfs_sparse(&f, false);
    }
}

pub async fn download_file_segmented<F>(
    url: String,
    dest_part_path: &Path,
    headers: HashMap<String, String>,
    known_total: Option<u64>,
    known_resumable: bool,
    existing_ranges: Vec<(u64, u64)>,
    max_connections: u8,
    force_http1: bool,
    track_label: &str,
    control: Arc<TaskControl>,
    global_limiter: Arc<RateLimiter>,
    on_progress: F,
) -> Result<(Vec<(u64, u64)>, Option<u64>, bool)>
where
    F: Fn(ProgressSnapshot) + Send + Sync + 'static,
{
    if control.is_stopped() {
        return Ok((existing_ranges, known_total, known_resumable));
    }

    let probe = tokio::select! {
        p = probe_url(&url, &headers) => p,
        _ = control.wait_stop() => {
            return Ok((existing_ranges, known_total, known_resumable));
        }
    };

    let probe = match probe {
        Ok(p) => p,
        Err(e) => {
            let err_s = e.to_string();
            if err_s.contains("403")
                || err_s.contains("401")
                || err_s.contains("410")
                || err_s.contains("404")
            {
                return Err(e);
            }
            if let Some(total) = known_total {
                ProbeInfo {
                    final_url: url.clone(),
                    total_bytes: Some(total),
                    resumable: known_resumable,
                    etag: None,
                    last_modified: None,
                    filename_hint: None,
                }
            } else {
                return Err(e);
            }
        }
    };

    let target_url = probe.final_url;
    let total_bytes = probe.total_bytes.or(known_total);
    let resumable = probe.resumable;

    if let Some(parent) = dest_part_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    if !resumable || total_bytes.is_none() || total_bytes == Some(0) || max_connections <= 1 {
        return download_single_stream(
            target_url,
            dest_part_path,
            headers,
            total_bytes,
            resumable,
            existing_ranges,
            track_label,
            control,
            global_limiter,
            on_progress,
        )
        .await;
    }

    let total_size = total_bytes.unwrap();
    let mut completed = existing_ranges;
    merge_ranges(&mut completed);

    let already_done: u64 = completed.iter().map(|(s, e)| e - s).sum();
    if already_done >= total_size && dest_part_path.exists() {
        return Ok((vec![(0, total_size)], Some(total_size), true));
    }

    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(dest_part_path)?;
    set_ntfs_sparse(&file, true);
    if file.metadata()?.len() != total_size {
        file.set_len(total_size)?;
    }
    let file = Arc::new(file);

    let gaps = missing_ranges(total_size, &completed);
    if gaps.is_empty() {
        return Ok((vec![(0, total_size)], Some(total_size), true));
    }

    let conns = (max_connections as usize).clamp(1, 64);
    let initial_segments = split_initial_gaps(gaps, conns);

    struct Coordinator {
        pending: VecDeque<(u64, u64)>,
        active: Vec<Arc<ActiveSegment>>,
        completed_ranges: Vec<(u64, u64)>,
        next_seg_id: usize,
        fatal_error: Option<String>,
    }

    enum WriteOp {
        Write {
            seg: Arc<ActiveSegment>,
            offset: u64,
            data: Vec<u8>,
        },
        Fence(tokio::sync::oneshot::Sender<()>),
    }

    let initial_done_bytes: u64 = completed.iter().map(|(s, e)| e - s).sum();
    let coord = Arc::new(Mutex::new(Coordinator {
        pending: VecDeque::from(initial_segments),
        active: Vec::new(),
        completed_ranges: completed,
        next_seg_id: 1,
        fatal_error: None,
    }));

    let worker_count = conns.min((total_size / MIN_CHUNK_BYTES).max(1) as usize);
    let active_workers = Arc::new(AtomicUsize::new(0));
    let total_downloaded_atomic = Arc::new(AtomicU64::new(initial_done_bytes));
    let avg_worker_speed = Arc::new(AtomicU64::new(0));
    let on_progress = Arc::new(on_progress);

    // Pre-build shared HTTP/1.1 client (opens parallel TCP sockets + shares DNS & 1-RTT TLS session cache)
    // and multi-TCP HTTP/2 fallback shards (prevents collapsing 32 workers onto 1 HTTP/2 TCP socket).
    let shared_http1_client = Arc::new(build_client(&headers, true)?);
    let h2_shard_count = worker_count.clamp(1, HTTP2_CLIENT_SHARDS);
    let mut h2_shards = Vec::with_capacity(h2_shard_count);
    for _ in 0..h2_shard_count {
        h2_shards.push(Arc::new(build_client(&headers, false)?));
    }
    let h2_shards = Arc::new(h2_shards);

    // Dedicated OS Disk Writer thread: socket readers NEVER block on NTFS seek_write syscalls!
    let (writer_tx, mut writer_rx) = tokio::sync::mpsc::channel::<WriteOp>(DISK_WRITER_QUEUE_CAP);
    let writer_failed = Arc::new(AtomicBool::new(false));
    let writer_failed_bg = writer_failed.clone();
    let file_writer = file.clone();
    let coord_writer = coord.clone();
    let writer_handle = std::thread::Builder::new()
        .name("velocedm-disk-writer".to_string())
        .spawn(move || {
            crate::startup::boost_current_thread_io();
            while let Some(op) = writer_rx.blocking_recv() {
                match op {
                    WriteOp::Write { seg, offset, data } => {
                        if writer_failed_bg.load(Ordering::Relaxed) {
                            continue;
                        }
                        match write_at_offset(&file_writer, &data, offset) {
                            Ok(()) => {
                                seg.written_cursor
                                    .store(offset + data.len() as u64, Ordering::Release);
                            }
                            Err(e) => {
                                writer_failed_bg.store(true, Ordering::Release);
                                coord_writer.lock().fatal_error =
                                    Some(format!("Disk write error: {}", e));
                            }
                        }
                    }
                    WriteOp::Fence(tx) => {
                        let _ = tx.send(());
                    }
                }
            }
        })
        .map_err(|e| anyhow!("Failed to spawn disk writer thread: {}", e))?;

    let ticker_done = Arc::new(AtomicBool::new(false));
    let ticker_flag = ticker_done.clone();
    let coord_t = coord.clone();
    let total_dl_t = total_downloaded_atomic.clone();
    let active_w_t = active_workers.clone();
    let avg_w_t = avg_worker_speed.clone();
    let cb_t = on_progress.clone();
    let ctrl_t = control.clone();

    let ticker_handle = tokio::spawn(async move {
        let mut last_total = total_dl_t.load(Ordering::Relaxed);
        let mut last_tick = Instant::now();
        // 5 x 200ms rolling 1.0s window eliminates jitter & shows rock-steady sustained wire throughput
        let mut ring: [(u64, f64); 5] = [(0, 0.2); 5];
        let mut ring_idx = 0usize;
        let mut ring_len = 0usize;

        while !ticker_flag.load(Ordering::Relaxed) && !ctrl_t.is_stopped() {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(200)) => {},
                _ = ctrl_t.wait_stop() => break,
            }
            if ticker_flag.load(Ordering::Relaxed) || ctrl_t.is_stopped() {
                break;
            }
            let now = Instant::now();
            let dt = now.duration_since(last_tick).as_secs_f64().max(0.05);
            last_tick = now;

            let cur_total = total_dl_t.load(Ordering::Relaxed);
            let delta = cur_total.saturating_sub(last_total);
            last_total = cur_total;

            ring[ring_idx] = (delta, dt);
            ring_idx = (ring_idx + 1) % ring.len();
            ring_len = (ring_len + 1).min(ring.len());
            let (win_bytes, win_dt): (u64, f64) = ring[..ring_len]
                .iter()
                .fold((0u64, 0.0f64), |acc, &(b, t)| (acc.0 + b, acc.1 + t));
            let rolling_speed = (win_bytes as f64 / win_dt.max(0.05)) as u64;

            let aw = active_w_t.load(Ordering::Relaxed).max(1) as u64;
            avg_w_t.store(rolling_speed / aw, Ordering::Relaxed);

            let (segments, ranges_snap) = {
                let c = coord_t.lock();
                let segs: Vec<SegmentSnapshot> = c
                    .active
                    .iter()
                    .map(|s| {
                        let b = s.bytes_in_window.swap(0, Ordering::Relaxed);
                        let inst = ((b as f64) / dt) as u64;
                        let prev = s.speed_bps.load(Ordering::Relaxed);
                        let smooth = if prev == 0 { inst } else { (prev + inst) / 2 };
                        s.speed_bps.store(smooth, Ordering::Relaxed);
                        s.snapshot()
                    })
                    .collect();
                let mut r = c.completed_ranges.clone();
                for s in &c.active {
                    let written = s.written_cursor.load(Ordering::Acquire);
                    if written > s.start {
                        r.push((s.start, written));
                    }
                }
                merge_ranges(&mut r);
                (segs, r)
            };

            cb_t(ProgressSnapshot {
                downloaded_bytes: cur_total.min(total_size),
                total_bytes: Some(total_size),
                speed_bps: rolling_speed,
                active_connections: active_w_t.load(Ordering::Relaxed) as u8,
                completed_ranges: ranges_snap,
                segments,
            });
        }
    });

    async fn flush_and_fence(
        writer_tx: &tokio::sync::mpsc::Sender<WriteOp>,
        seg: &Arc<ActiveSegment>,
        write_buf: &mut Vec<u8>,
        offset: u64,
        writer_failed: &AtomicBool,
    ) -> bool {
        if !write_buf.is_empty() {
            let chunk = std::mem::replace(write_buf, Vec::with_capacity(WRITE_BUFFER_BYTES));
            if writer_tx
                .send(WriteOp::Write {
                    seg: seg.clone(),
                    offset,
                    data: chunk,
                })
                .await
                .is_err()
            {
                return false;
            }
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        if writer_tx.send(WriteOp::Fence(tx)).await.is_err() {
            return false;
        }
        let _ = rx.await;
        !writer_failed.load(Ordering::Acquire)
    }

    let mut handles = Vec::with_capacity(worker_count);
    for w_idx in 0..worker_count {
        let target_url = target_url.clone();
        let coord = coord.clone();
        let control = control.clone();
        let global_limiter = global_limiter.clone();
        let total_dl = total_downloaded_atomic.clone();
        let active_w = active_workers.clone();
        let avg_w_spd = avg_worker_speed.clone();
        let track_str = track_label.to_string();
        let writer_tx_w = writer_tx.clone();
        let writer_failed_w = writer_failed.clone();
        let http1_c = shared_http1_client.clone();
        let h2_c = h2_shards[w_idx % h2_shards.len()].clone();

        let h = tokio::spawn(async move {
            let mut use_http1 = force_http1;
            let mut client = if use_http1 { http1_c.clone() } else { h2_c.clone() };

            'outer: loop {
                if control.is_stopped() {
                    break;
                }

                let seg_opt: Option<Arc<ActiveSegment>> = {
                    let mut c = coord.lock();
                    if c.fatal_error.is_some() {
                        None
                    } else if let Some((s, e)) = c.pending.pop_front() {
                        let id = c.next_seg_id;
                        c.next_seg_id += 1;
                        let seg = Arc::new(ActiveSegment {
                            id,
                            start: s,
                            bounds: Mutex::new((s, e)),
                            written_cursor: AtomicU64::new(s),
                            bytes_in_window: AtomicU64::new(0),
                            speed_bps: AtomicU64::new(0),
                            state: Mutex::new("Connecting...".to_string()),
                            done: AtomicBool::new(false),
                            track: track_str.clone(),
                        });
                        c.active.push(seg.clone());
                        Some(seg)
                    } else {
                        let mut best_idx: Option<usize> = None;
                        let mut best_rem: u64 = 0;
                        for (idx, existing) in c.active.iter().enumerate() {
                            if existing.done.load(Ordering::Relaxed) {
                                continue;
                            }
                            let (cur, end) = *existing.bounds.lock();
                            let rem = end.saturating_sub(cur);
                            if rem > best_rem {
                                best_rem = rem;
                                best_idx = Some(idx);
                            }
                        }
                        if let Some(idx) = best_idx {
                            if best_rem >= MIN_SPLIT_BYTES {
                                let target_seg = c.active[idx].clone();
                                let new_range = {
                                    let mut b = target_seg.bounds.lock();
                                    let (cur, end) = *b;
                                    let rem = end.saturating_sub(cur);
                                    if rem >= MIN_SPLIT_BYTES {
                                        let half = (rem / 2) & !4095u64;
                                        let mid = cur + half.max(MIN_CHUNK_BYTES);
                                        if mid < end {
                                            let old_end = end;
                                            b.1 = mid;
                                            Some((mid, old_end))
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    }
                                };
                                if let Some((ns, ne)) = new_range {
                                    let id = c.next_seg_id;
                                    c.next_seg_id += 1;
                                    let seg = Arc::new(ActiveSegment {
                                        id,
                                        start: ns,
                                        bounds: Mutex::new((ns, ne)),
                                        written_cursor: AtomicU64::new(ns),
                                        bytes_in_window: AtomicU64::new(0),
                                        speed_bps: AtomicU64::new(0),
                                        state: Mutex::new("Splitting segment...".to_string()),
                                        done: AtomicBool::new(false),
                                        track: track_str.clone(),
                                    });
                                    c.active.push(seg.clone());
                                    Some(seg)
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                };

                let seg = match seg_opt {
                    Some(s) => s,
                    None => break 'outer,
                };

                active_w.fetch_add(1, Ordering::Relaxed);
                let mut retries = 0usize;

                loop {
                    if control.is_stopped() {
                        *seg.state.lock() = "Paused".to_string();
                        break;
                    }

                    // Always start from written_cursor on each attempt so buffered unflushed data is never lost
                    let req_start = {
                        let written = seg.written_cursor.load(Ordering::Acquire);
                        let mut b = seg.bounds.lock();
                        b.0 = written;
                        written
                    };
                    let req_end = seg.bounds.lock().1;

                    if req_start >= req_end {
                        *seg.state.lock() = "Finished".to_string();
                        break;
                    }

                    *seg.state.lock() = if retries == 0 {
                        "Sending GET...".to_string()
                    } else {
                        format!("Reconnecting ({}/{})...", retries, MAX_RETRIES_PER_SEG)
                    };

                    let range_hdr = format!("bytes={}-{}", req_start, req_end - 1);
                    let resp_res = tokio::select! {
                        r = client.get(&target_url).header(RANGE, range_hdr).send() => Some(r),
                        _ = control.wait_stop() => None,
                    };

                    let resp = match resp_res {
                        None => {
                            *seg.state.lock() = "Paused".to_string();
                            break;
                        }
                        Some(Ok(r)) if r.status().as_u16() == 206 => r,
                        Some(Ok(r)) if r.status().as_u16() == 200 && req_start == 0 => r,
                        Some(Ok(r)) if r.status().as_u16() == 200 && req_start > 0 => {
                            *seg.state.lock() = "Server ignored Range".to_string();
                            coord.lock().fatal_error = Some(
                                "Server returned 200 OK instead of 206 Partial Content".to_string(),
                            );
                            break;
                        }
                        Some(Ok(r)) => {
                            let code = r.status().as_u16();
                            retries += 1;
                            // Hard permanent client errors (401/403/404/410) fail fast; transient (408/429/5xx) retry resiliently
                            let is_hard_client_err =
                                (400..500).contains(&code) && code != 429 && code != 408;
                            if is_hard_client_err || retries > MAX_RETRIES_PER_SEG {
                                *seg.state.lock() = format!("HTTP {}", code);
                                coord.lock().fatal_error =
                                    Some(format!("HTTP {} from server", code));
                                break;
                            }
                            let jitter_ms = ((w_idx % 8) as u64) * 120;
                            let backoff_ms = ((1u64 << (retries.min(4) - 1)) * 600).min(12_000) + jitter_ms;
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {},
                                _ = control.wait_stop() => break,
                            }
                            continue;
                        }
                        Some(Err(e)) => {
                            retries += 1;
                            // If HTTP/1.1 forced mode failed on ALPN/connect, switch this worker to sharded HTTP/2 client
                            if use_http1 && retries >= 2 {
                                use_http1 = false;
                                client = h2_c.clone();
                            }
                            if retries > MAX_RETRIES_PER_SEG {
                                *seg.state.lock() = "Network Error".to_string();
                                coord.lock().fatal_error =
                                    Some(format!("Connection failed: {}", e));
                                break;
                            }
                            let jitter_ms = ((w_idx % 8) as u64) * 100;
                            let backoff_ms = ((1u64 << (retries.min(4) - 1)) * 500).min(10_000) + jitter_ms;
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {},
                                _ = control.wait_stop() => break,
                            }
                            continue;
                        }
                    };

                    *seg.state.lock() = "Receiving data...".to_string();
                    let mut stream = resp.bytes_stream();
                    let mut seg_completed_cleanly = false;
                    let mut stream_err: Option<String> = None;

                    // 1 MB contiguous double-buffered write queue to saturate network & eliminate NTFS stalls
                    let mut write_buf = Vec::with_capacity(WRITE_BUFFER_BYTES);
                    let mut buf_start_offset = req_start;
                    let mut bytes_since_connect = 0u64;
                    let mut last_slow_check = Instant::now();
                    let mut slow_checks = 0u8;

                    loop {
                        if control.is_stopped() {
                            *seg.state.lock() = "Paused".to_string();
                            break;
                        }
                        {
                            let (cur, end) = *seg.bounds.lock();
                            if cur >= end {
                                seg_completed_cleanly = true;
                                break;
                            }
                        }

                        let next_item = tokio::select! {
                            item = stream.next() => Some(item),
                            _ = tokio::time::sleep(Duration::from_secs(STALL_TIMEOUT_SECS)) => None,
                            _ = control.wait_stop() => {
                                *seg.state.lock() = "Paused".to_string();
                                break;
                            }
                        };

                        let chunk_opt = match next_item {
                            None => {
                                // Anti-stall watchdog triggered (no chunk for 12s) -> drop dead socket & reconnect immediately!
                                stream_err = Some("Stalled socket watchdog reset".to_string());
                                break;
                            }
                            Some(item) => item,
                        };

                        match chunk_opt {
                            Some(Ok(chunk)) => {
                                if chunk.is_empty() {
                                    continue;
                                }
                                bytes_since_connect += chunk.len() as u64;
                                if bytes_since_connect >= 64 * 1024 {
                                    // Healthy data flowing -> reset transient retry counter for multi-hour 200GB resilience!
                                    retries = 0;
                                }

                                let (write_offset, to_write, finished_now) = {
                                    let mut b = seg.bounds.lock();
                                    let (cur, end) = *b;
                                    if cur >= end {
                                        (cur, 0usize, true)
                                    } else {
                                        let len = chunk.len().min((end - cur) as usize);
                                        b.0 = cur + len as u64;
                                        (cur, len, b.0 >= end)
                                    }
                                };

                                if to_write == 0 {
                                    seg_completed_cleanly = true;
                                    break;
                                }

                                control.task_limiter.acquire(to_write, &control).await;
                                global_limiter.acquire(to_write, &control).await;
                                if control.is_stopped() {
                                    let mut b = seg.bounds.lock();
                                    b.0 = write_offset;
                                    *seg.state.lock() = "Paused".to_string();
                                    break;
                                }

                                if write_buf.is_empty() {
                                    buf_start_offset = write_offset;
                                }
                                // Handle offset jump safely by flushing existing contiguous buffer asynchronously
                                if buf_start_offset + (write_buf.len() as u64) != write_offset {
                                    let chunk = std::mem::replace(
                                        &mut write_buf,
                                        Vec::with_capacity(WRITE_BUFFER_BYTES),
                                    );
                                    let off = buf_start_offset;
                                    buf_start_offset = write_offset;
                                    if writer_tx_w
                                        .send(WriteOp::Write {
                                            seg: seg.clone(),
                                            offset: off,
                                            data: chunk,
                                        })
                                        .await
                                        .is_err()
                                        || writer_failed_w.load(Ordering::Acquire)
                                    {
                                        break;
                                    }
                                }

                                write_buf.extend_from_slice(&chunk[..to_write]);
                                seg.bytes_in_window
                                    .fetch_add(to_write as u64, Ordering::Relaxed);
                                total_dl.fetch_add(to_write as u64, Ordering::Relaxed);

                                if write_buf.len() >= WRITE_BUFFER_BYTES {
                                    let chunk = std::mem::replace(
                                        &mut write_buf,
                                        Vec::with_capacity(WRITE_BUFFER_BYTES),
                                    );
                                    let off = buf_start_offset;
                                    buf_start_offset += chunk.len() as u64;
                                    // Async handoff: returns immediately so TCP socket drains at full speed!
                                    if writer_tx_w
                                        .send(WriteOp::Write {
                                            seg: seg.clone(),
                                            offset: off,
                                            data: chunk,
                                        })
                                        .await
                                        .is_err()
                                        || writer_failed_w.load(Ordering::Acquire)
                                    {
                                        break;
                                    }
                                }

                                if finished_now {
                                    seg_completed_cleanly = true;
                                    break;
                                }

                                // Aggressive slow-socket detector: rotate any worker running <25% of peer avg for 4s
                                if last_slow_check.elapsed() >= Duration::from_secs(1) && bytes_since_connect > 512 * 1024 {
                                    last_slow_check = Instant::now();
                                    let my_spd = seg.speed_bps.load(Ordering::Relaxed);
                                    let avg_spd = avg_w_spd.load(Ordering::Relaxed);
                                    let rem = {
                                        let (c, e) = *seg.bounds.lock();
                                        e.saturating_sub(c)
                                    };
                                    if avg_spd > 48 * 1024 && my_spd > 0 && my_spd < avg_spd / 4 && rem > 1024 * 1024 {
                                        slow_checks += 1;
                                        if slow_checks >= 4 {
                                            stream_err = Some("Rotating slow socket for full bandwidth".to_string());
                                            break;
                                        }
                                    } else {
                                        slow_checks = 0;
                                    }
                                }
                            }
                            Some(Err(e)) => {
                                stream_err = Some(e.to_string());
                                break;
                            }
                            None => {
                                let (cur, end) = *seg.bounds.lock();
                                if cur >= end {
                                    seg_completed_cleanly = true;
                                } else {
                                    stream_err = Some("Premature EOF".to_string());
                                }
                                break;
                            }
                        }
                    }

                    // Drop stream explicitly before syncing queued buffers so incomplete HTTP/1.1 sockets close cleanly
                    drop(stream);

                    // Flush remaining buffer & wait for dedicated writer fence before inspecting written_cursor
                    if !flush_and_fence(
                        &writer_tx_w,
                        &seg,
                        &mut write_buf,
                        buf_start_offset,
                        &writer_failed_w,
                    )
                    .await
                    {
                        break;
                    }

                    if seg_completed_cleanly {
                        *seg.state.lock() = "Finished".to_string();
                        break;
                    }
                    if control.is_stopped() || coord.lock().fatal_error.is_some() {
                        break;
                    }
                    if let Some(err) = stream_err {
                        retries += 1;
                        if retries > MAX_RETRIES_PER_SEG {
                            coord.lock().fatal_error = Some(format!("Stream error: {}", err));
                            break;
                        }
                        let written = seg.written_cursor.load(Ordering::Acquire);
                        {
                            let mut b = seg.bounds.lock();
                            b.0 = written;
                        }
                        let wait_ms = if err.contains("watchdog") || err.contains("slow socket") {
                            50
                        } else {
                            (200 * retries as u64).min(6_000)
                        };
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {},
                            _ = control.wait_stop() => break,
                        }
                    }
                }

                seg.done.store(true, Ordering::Release);
                let written_end = seg.written_cursor.load(Ordering::Acquire);
                {
                    let mut c = coord.lock();
                    if written_end > seg.start {
                        c.completed_ranges.push((seg.start, written_end));
                        merge_ranges(&mut c.completed_ranges);
                    }
                    c.active.retain(|a| a.id != seg.id);
                }
                active_w.fetch_sub(1, Ordering::Relaxed);
            }
        });
        handles.push(h);
    }

    for h in handles {
        let _ = h.await;
    }

    drop(writer_tx);
    let file_for_sync = file.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = writer_handle.join();
        let _ = file_for_sync.sync_data();
    })
    .await;

    ticker_done.store(true, Ordering::Relaxed);
    let _ = ticker_handle.await;

    let (final_ranges, err_opt) = {
        let mut c = coord.lock();
        merge_ranges(&mut c.completed_ranges);
        (c.completed_ranges.clone(), c.fatal_error.clone())
    };

    let done_bytes: u64 = final_ranges.iter().map(|(s, e)| e - s).sum();
    on_progress(ProgressSnapshot {
        downloaded_bytes: done_bytes.min(total_size),
        total_bytes: Some(total_size),
        speed_bps: 0,
        active_connections: 0,
        completed_ranges: final_ranges.clone(),
        segments: Vec::new(),
    });

    if let Some(err) = err_opt {
        if !control.is_stopped() {
            return Err(anyhow!(err));
        }
    }

    Ok((final_ranges, Some(total_size), true))
}

fn split_initial_gaps(gaps: Vec<(u64, u64)>, target_parts: usize) -> Vec<(u64, u64)> {
    let total_missing: u64 = gaps.iter().map(|(s, e)| e - s).sum();
    if total_missing == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let min_chunk = MIN_CHUNK_BYTES.max(total_missing / (target_parts as u64 * 2).max(1));
    for (gs, ge) in gaps {
        let len = ge - gs;
        let parts_here =
            ((len as f64 / total_missing as f64) * target_parts as f64).round() as usize;
        let parts_here = parts_here.max(1).min((len / min_chunk).max(1) as usize);
        let step = len / parts_here as u64;
        let mut cur = gs;
        for i in 0..parts_here {
            let end = if i + 1 == parts_here { ge } else { cur + step };
            if cur < end {
                out.push((cur, end));
            }
            cur = end;
        }
    }
    out
}

async fn download_single_stream<F>(
    url: String,
    dest_part_path: &Path,
    headers: HashMap<String, String>,
    known_total: Option<u64>,
    resumable: bool,
    existing_ranges: Vec<(u64, u64)>,
    track_label: &str,
    control: Arc<TaskControl>,
    global_limiter: Arc<RateLimiter>,
    on_progress: F,
) -> Result<(Vec<(u64, u64)>, Option<u64>, bool)>
where
    F: Fn(ProgressSnapshot) + Send + Sync + 'static,
{
    let mut downloaded = if resumable {
        existing_ranges
            .iter()
            .filter(|(s, _)| *s == 0)
            .map(|(_, e)| *e)
            .max()
            .unwrap_or(0)
    } else {
        0
    };

    let mut resp_len = known_total;
    let mut retries = 0usize;
    let single_client = build_client(&headers, false)?;

    loop {
        if control.is_stopped() {
            break;
        }
        let mut req = single_client.get(&url);
        if resumable && downloaded > 0 {
            req = req.header(RANGE, format!("bytes={}-", downloaded));
        }

        let resp = tokio::select! {
            r = req.send() => r,
            _ = control.wait_stop() => break,
        };

        let resp = match resp {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                let code = r.status().as_u16();
                retries += 1;
                let hard = (400..500).contains(&code) && code != 429 && code != 408;
                if hard || retries > MAX_RETRIES_PER_SEG {
                    return Err(anyhow!("HTTP {} while downloading", r.status()));
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(400)) => {},
                    _ = control.wait_stop() => break,
                }
                continue;
            }
            Err(e) => {
                retries += 1;
                if retries > MAX_RETRIES_PER_SEG {
                    return Err(anyhow!("Connection failed: {}", e));
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(350)) => {},
                    _ = control.wait_stop() => break,
                }
                continue;
            }
        };

        if resp.status().as_u16() == 200 {
            downloaded = 0;
        }
        resp_len = resp
            .content_length()
            .map(|cl| cl + downloaded)
            .or(resp_len);

        let mut file = if downloaded > 0 {
            use std::io::Seek;
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .open(dest_part_path)?;
            f.seek(std::io::SeekFrom::Start(downloaded))?;
            f
        } else {
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(dest_part_path)?
        };

        let mut stream = resp.bytes_stream();
        let mut last_tick = Instant::now();
        let mut last_bytes = downloaded;
        let mut write_buf = Vec::with_capacity(WRITE_BUFFER_BYTES);
        let mut interrupted = false;

        loop {
            if control.is_stopped() {
                break;
            }
            let next_item = tokio::select! {
                item = stream.next() => Some(item),
                _ = tokio::time::sleep(Duration::from_secs(STALL_TIMEOUT_SECS)) => None,
                _ = control.wait_stop() => break,
            };
            let item = match next_item {
                None => {
                    interrupted = true;
                    break;
                }
                Some(i) => i,
            };
            match item {
                Some(Ok(chunk)) => {
                    control.task_limiter.acquire(chunk.len(), &control).await;
                    global_limiter.acquire(chunk.len(), &control).await;
                    if control.is_stopped() {
                        break;
                    }
                    write_buf.extend_from_slice(&chunk);
                    if write_buf.len() >= WRITE_BUFFER_BYTES {
                        file.write_all(&write_buf)?;
                        write_buf.clear();
                    }
                    downloaded += chunk.len() as u64;
                    retries = 0;

                    let now = Instant::now();
                    let dt = now.duration_since(last_tick).as_secs_f64();
                    if dt >= 0.2 {
                        let speed = ((downloaded - last_bytes) as f64 / dt) as u64;
                        last_bytes = downloaded;
                        last_tick = now;
                        on_progress(ProgressSnapshot {
                            downloaded_bytes: downloaded,
                            total_bytes: resp_len,
                            speed_bps: speed,
                            active_connections: 1,
                            completed_ranges: vec![(0, downloaded)],
                            segments: vec![SegmentSnapshot {
                                id: 1,
                                start: 0,
                                current: downloaded,
                                end: resp_len.unwrap_or(downloaded),
                                speed_bps: speed,
                                state: "Receiving data...".to_string(),
                                track: track_label.to_string(),
                            }],
                        });
                    }
                }
                Some(Err(_)) => {
                    interrupted = true;
                    break;
                }
                None => break,
            }
        }

        if !write_buf.is_empty() {
            file.write_all(&write_buf)?;
        }
        file.flush()?;

        if control.is_stopped() || !interrupted || !resumable {
            if interrupted && !resumable && !control.is_stopped() {
                return Err(anyhow!("Stream interrupted (server does not support resume)"));
            }
            break;
        }
        retries += 1;
        if retries > MAX_RETRIES_PER_SEG {
            return Err(anyhow!("Stream interrupted repeatedly"));
        }
    }

    let final_total = resp_len.or_else(|| {
        if !control.is_stopped() {
            Some(downloaded)
        } else {
            None
        }
    });
    let ranges = if downloaded > 0 {
        vec![(0, downloaded)]
    } else {
        Vec::new()
    };

    on_progress(ProgressSnapshot {
        downloaded_bytes: downloaded,
        total_bytes: final_total,
        speed_bps: 0,
        active_connections: 0,
        completed_ranges: ranges.clone(),
        segments: Vec::new(),
    });

    Ok((ranges, final_total, resumable))
}

#[cfg(windows)]
fn write_at_offset(file: &File, data: &[u8], mut offset: u64) -> std::io::Result<()> {
    let mut written = 0usize;
    while written < data.len() {
        let n = file.seek_write(&data[written..], offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "seek_write wrote 0 bytes",
            ));
        }
        written += n;
        offset += n as u64;
    }
    Ok(())
}

#[cfg(not(windows))]
fn write_at_offset(file: &File, data: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    let mut written = 0usize;
    while written < data.len() {
        let n = file.write_at(&data[written..], offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "write_at wrote 0 bytes",
            ));
        }
        written += n;
        offset += n as u64;
    }
    Ok(())
}

pub fn compute_sha256(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 512 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

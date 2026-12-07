use crate::models::{merge_ranges, missing_ranges, SegmentSnapshot};
use anyhow::{anyhow, Result};
use futures_util::StreamExt;
use parking_lot::Mutex;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_LENGTH,
    CONTENT_RANGE, ETAG, LAST_MODIFIED, RANGE, USER_AGENT,
};
use reqwest::Client;
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Notify};

#[cfg(windows)]
use std::os::windows::fs::FileExt;

const MIN_SPLIT_BYTES: u64 = 128 * 1024;
const MIN_CHUNK_BYTES: u64 = 64 * 1024;
/// Contiguous 1 MB write buffer per worker handed off asynchronously to dedicated Disk Writer OS thread
const WRITE_BUFFER_BYTES: usize = 1024 * 1024;
/// Bounded async write pipeline depth (96 x 1 MB = 96 MB max RAM in-flight) so socket reads never block on disk flush
const DISK_WRITER_QUEUE_CAP: usize = 96;
/// Resilient retry budget per segment (resets whenever >= 64 KB healthy data arrives!)
const MAX_RETRIES_PER_SEG: usize = 50;
/// Adaptive stall timeout: fast drop when peers are streaming, gentler when server is globally slow
const FAST_STALL_TIMEOUT_MS: u64 = 2_500;
const SOLO_STALL_TIMEOUT_MS: u64 = 6_000;
const TTFB_STALL_TIMEOUT_MS: u64 = 6_000;
/// Maximum remaining tail size eligible for speculative hedged racing
const MAX_HEDGE_TAIL_BYTES: u64 = 512 * 1024;
/// Distinct HTTP/2 TCP connection shards so HTTP/2 CDNs still get parallel TCP sockets instead of single-socket multiplexing
const HTTP2_CLIENT_SHARDS: usize = 32;
/// Maximum adaptive worker ceiling when max-bandwidth priority scaling is enabled
const MAX_ADAPTIVE_WORKERS: usize = 64;
const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

// ============================================================================
// Rate Limiting & Cancellation Control
// ============================================================================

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

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.limit_bps.load(Ordering::Relaxed) != 0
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

    #[inline]
    pub fn is_stopped(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub fn subscribe_stop(&self) -> watch::Receiver<bool> {
        self.stop_rx.clone()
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

// ============================================================================
// Cached Round-Robin DNS & Shared Global TLS/TCP Client Pools
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum FamilyPref {
    OsOrder,
    PreferV4,
    PreferV6,
}

struct CachedDnsEntry {
    v4: Vec<SocketAddr>,
    v6: Vec<SocketAddr>,
    v6_first_default: bool,
    pref: FamilyPref,
    cursor: usize,
    expires_at: Instant,
}

impl CachedDnsEntry {
    fn next_addrs(&mut self) -> Vec<SocketAddr> {
        let rot = self.cursor;
        self.cursor = self.cursor.wrapping_add(1);

        let mut v4_rot = self.v4.clone();
        if v4_rot.len() > 1 {
            let k = rot % v4_rot.len();
            v4_rot.rotate_left(k);
        }
        let mut v6_rot = self.v6.clone();
        if v6_rot.len() > 1 {
            let k = rot % v6_rot.len();
            v6_rot.rotate_left(k);
        }

        let put_v6_first = match self.pref {
            FamilyPref::PreferV4 => false,
            FamilyPref::PreferV6 => true,
            FamilyPref::OsOrder => self.v6_first_default,
        };

        let mut out = Vec::with_capacity(v4_rot.len() + v6_rot.len());
        if put_v6_first {
            out.extend(v6_rot);
            out.extend(v4_rot);
        } else {
            out.extend(v4_rot);
            out.extend(v6_rot);
        }
        out
    }
}

/// Caches DNS lookups (90s TTL) and round-robins across CDN edge IPs while honoring probed IPv4/IPv6 reachability
/// so worker sockets avoid repeated `getaddrinfo` blocking and 300ms Happy Eyeballs stalls.
pub struct CachedRoundRobinDnsResolver {
    cache: Mutex<HashMap<String, CachedDnsEntry>>,
}

impl CachedRoundRobinDnsResolver {
    fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn record_connected_addr(&self, host: &str, addr: SocketAddr) {
        let key = host.to_ascii_lowercase();
        let mut map = self.cache.lock();
        if let Some(entry) = map.get_mut(&key) {
            if addr.is_ipv4() && !entry.v4.is_empty() {
                entry.pref = FamilyPref::PreferV4;
            } else if addr.is_ipv6() && !entry.v6.is_empty() {
                entry.pref = FamilyPref::PreferV6;
            }
        }
    }
}

impl Resolve for CachedRoundRobinDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        if let Ok(ip) = host.parse::<IpAddr>() {
            let addrs: Addrs = Box::new(std::iter::once(SocketAddr::new(ip, 0)));
            return Box::pin(std::future::ready(Ok(addrs)));
        }

        let key = host.to_ascii_lowercase();
        {
            let mut map = self.cache.lock();
            if let Some(entry) = map.get_mut(&key) {
                if Instant::now() < entry.expires_at {
                    let list = entry.next_addrs();
                    if !list.is_empty() {
                        let addrs: Addrs = Box::new(list.into_iter());
                        return Box::pin(std::future::ready(Ok(addrs)));
                    }
                }
            }
        }

        Box::pin(async move {
            let resolved = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let mut v4 = Vec::new();
            let mut v6 = Vec::new();
            let mut v6_first_default = false;
            let mut saw_first = false;
            for addr in resolved {
                if !saw_first {
                    v6_first_default = addr.is_ipv6();
                    saw_first = true;
                }
                if addr.is_ipv4() {
                    if !v4.contains(&addr) {
                        v4.push(addr);
                    }
                } else if !v6.contains(&addr) {
                    v6.push(addr);
                }
            }

            let resolver = shared_dns_resolver();
            let out = {
                let mut map = resolver.cache.lock();
                if map.len() > 512 {
                    let now = Instant::now();
                    map.retain(|_, v| v.expires_at > now);
                    if map.len() > 512 {
                        map.clear();
                    }
                }
                let prev_pref = map
                    .get(&key)
                    .map(|e| e.pref)
                    .unwrap_or(FamilyPref::OsOrder);
                let mut entry = CachedDnsEntry {
                    v4,
                    v6,
                    v6_first_default,
                    pref: prev_pref,
                    cursor: 0,
                    expires_at: Instant::now() + Duration::from_secs(90),
                };
                let list = entry.next_addrs();
                if !list.is_empty() {
                    map.insert(key, entry);
                }
                list
            };

            let addrs: Addrs = Box::new(out.into_iter());
            Ok(addrs)
        })
    }
}

fn shared_dns_resolver() -> Arc<CachedRoundRobinDnsResolver> {
    static DNS: OnceLock<Arc<CachedRoundRobinDnsResolver>> = OnceLock::new();
    DNS.get_or_init(|| Arc::new(CachedRoundRobinDnsResolver::new()))
        .clone()
}

/// Builds a reusable `HeaderMap` for per-request overrides on shared download clients.
pub fn build_request_headers(headers_map: &HashMap<String, String>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let mut has_ua = false;
    for (k, v) in headers_map {
        if k.eq_ignore_ascii_case("host")
            || k.eq_ignore_ascii_case("content-length")
            || k.eq_ignore_ascii_case("range")
        {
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
    headers
}

fn build_raw_download_client(force_http1: bool) -> Result<Client> {
    let mut builder = Client::builder()
        .dns_resolver(shared_dns_resolver())
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(256)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(15))
        .tcp_keepalive_interval(Duration::from_secs(5))
        .tcp_keepalive_retries(3)
        // Must stay false so hyper honors the large 8 MB / 32 MB initial flow-control windows immediately on RTT 1
        .http2_adaptive_window(false)
        .http2_initial_stream_window_size(Some(8 * 1024 * 1024))
        .http2_initial_connection_window_size(Some(32 * 1024 * 1024))
        .http2_max_frame_size(Some(1024 * 1024))
        .http2_keep_alive_interval(Some(Duration::from_secs(10)))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .redirect(reqwest::redirect::Policy::limited(12));

    if force_http1 {
        builder = builder.http1_only();
    }

    Ok(builder.build()?)
}

/// Shared global HTTP/1.1 multi-socket client (keeps TLS session cache & keep-alive sockets warm across probes/downloads)
pub fn shared_http1_download_client() -> Result<Client> {
    static HTTP1: OnceLock<Client> = OnceLock::new();
    if let Some(c) = HTTP1.get() {
        return Ok(c.clone());
    }
    let built = build_raw_download_client(true)?;
    Ok(HTTP1.get_or_init(|| built).clone())
}

/// Shared global HTTP/2 shard client (up to 32 independent TCP connections on HTTP/2-only servers)
pub fn shared_h2_download_shard(idx: usize) -> Result<Client> {
    static H2_SHARDS: OnceLock<Vec<OnceLock<Client>>> = OnceLock::new();
    let slots = H2_SHARDS.get_or_init(|| {
        (0..HTTP2_CLIENT_SHARDS)
            .map(|_| OnceLock::new())
            .collect()
    });
    let slot = &slots[idx % slots.len()];
    if let Some(c) = slot.get() {
        return Ok(c.clone());
    }
    let built = build_raw_download_client(false)?;
    Ok(slot.get_or_init(|| built).clone())
}

/// Builds a configured HTTP client (used by extractors that may fetch compressed HTML/JSON pages).
pub fn build_client(headers_map: &HashMap<String, String>, force_http1: bool) -> Result<Client> {
    let headers = build_request_headers(headers_map);
    let mut builder = Client::builder()
        .default_headers(headers)
        .dns_resolver(shared_dns_resolver())
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(128)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(15))
        .tcp_keepalive_interval(Duration::from_secs(5))
        .tcp_keepalive_retries(3)
        .http2_adaptive_window(false)
        .http2_initial_stream_window_size(Some(8 * 1024 * 1024))
        .http2_initial_connection_window_size(Some(32 * 1024 * 1024))
        .http2_max_frame_size(Some(1024 * 1024))
        .http2_keep_alive_interval(Some(Duration::from_secs(10)))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::limited(12));

    if force_http1 {
        builder = builder.http1_only();
    }

    Ok(builder.build()?)
}

// ============================================================================
// URL Probing & Content-Disposition Parsing
// ============================================================================

pub struct ProbeInfo {
    pub final_url: String,
    pub total_bytes: Option<u64>,
    pub resumable: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub filename_hint: Option<String>,
}

pub async fn probe_url(url: &str, headers: &HashMap<String, String>) -> Result<ProbeInfo> {
    let (info, _) = probe_url_internal(url, headers, false).await?;
    Ok(info)
}

async fn probe_url_internal(
    url: &str,
    headers: &HashMap<String, String>,
    try_http1_first: bool,
) -> Result<(ProbeInfo, bool)> {
    let req_headers = build_request_headers(headers);
    let mut used_http2 = !try_http1_first;
    let client = if try_http1_first {
        shared_http1_download_client()?
    } else {
        shared_h2_download_shard(0)?
    };

    let mut resp_res = client
        .get(url)
        .headers(req_headers.clone())
        .header(RANGE, "bytes=0-0")
        .send()
        .await;

    // Instant fallback from HTTP/1.1 to HTTP/2 if server rejects HTTP/1.1 at TLS/HTTP layer
    let should_retry_h2 = match &resp_res {
        Err(_) => try_http1_first,
        Ok(r) => {
            let code = r.status().as_u16();
            try_http1_first && matches!(code, 400 | 421 | 426 | 505)
        }
    };
    if should_retry_h2 {
        used_http2 = true;
        let h2_client = shared_h2_download_shard(0)?;
        resp_res = h2_client
            .get(url)
            .headers(req_headers.clone())
            .header(RANGE, "bytes=0-0")
            .send()
            .await;
    }

    let active_client = if used_http2 {
        shared_h2_download_shard(0)?
    } else {
        client
    };

    let resp = match resp_res {
        Ok(r) if r.status().is_success() => r,
        Ok(r) if r.status().as_u16() == 416 => {
            active_client.get(url).headers(req_headers.clone()).send().await?
        }
        Ok(r) => {
            let status = r.status();
            if status.as_u16() == 400 || status.as_u16() == 405 || status.as_u16() == 501 {
                active_client.get(url).headers(req_headers.clone()).send().await?
            } else {
                return Err(anyhow!("HTTP {} while probing {}", status, url));
            }
        }
        Err(_) => active_client.get(url).headers(req_headers.clone()).send().await?,
    };

    if !resp.status().is_success() {
        return Err(anyhow!("HTTP {} from server", resp.status()));
    }

    if let (Some(host), Some(remote)) = (resp.url().host_str(), resp.remote_addr()) {
        shared_dns_resolver().record_connected_addr(host, remote);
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

    // Drain tiny 1-byte 206 probe payload so the warmed TCP+TLS socket returns cleanly to the keep-alive pool
    let cl_small = resp.content_length().map(|n| n <= 4096).unwrap_or(false);
    if status == 206 && cl_small {
        let _ = resp.bytes().await;
    } else {
        drop(resp);
    }

    Ok((
        ProbeInfo {
            final_url,
            total_bytes,
            resumable,
            etag,
            last_modified,
            filename_hint,
        },
        used_http2,
    ))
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

// ============================================================================
// Progress Snapshots, NTFS Sparse Allocation, & Recycled Async Disk Writer
// ============================================================================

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

type BufferPool = Arc<Mutex<Vec<Vec<u8>>>>;

fn acquire_write_buf(pool: &BufferPool) -> Vec<u8> {
    if let Some(mut buf) = pool.lock().pop() {
        buf.clear();
        buf
    } else {
        Vec::with_capacity(WRITE_BUFFER_BYTES)
    }
}

fn release_write_buf(pool: &BufferPool, mut buf: Vec<u8>) {
    if buf.capacity() >= WRITE_BUFFER_BYTES {
        buf.clear();
        let mut guard = pool.lock();
        if guard.len() < DISK_WRITER_QUEUE_CAP + 32 {
            guard.push(buf);
        }
    }
}

enum WriteOp {
    Write {
        written_cursor: Arc<AtomicU64>,
        offset: u64,
        data: Vec<u8>,
    },
    Fence(tokio::sync::oneshot::Sender<()>),
}

struct DiskWriterHandle {
    tx: tokio::sync::mpsc::Sender<WriteOp>,
    failed: Arc<AtomicBool>,
    fatal_error: Arc<Mutex<Option<String>>>,
    buf_pool: BufferPool,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl DiskWriterHandle {
    fn spawn(file: Arc<File>) -> Result<Self> {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<WriteOp>(DISK_WRITER_QUEUE_CAP);
        let failed = Arc::new(AtomicBool::new(false));
        let fatal_error = Arc::new(Mutex::new(None));
        let buf_pool: BufferPool = Arc::new(Mutex::new(Vec::with_capacity(DISK_WRITER_QUEUE_CAP)));

        let failed_bg = failed.clone();
        let err_bg = fatal_error.clone();
        let pool_bg = buf_pool.clone();

        let join_handle = std::thread::Builder::new()
            .name("velocedm-disk-writer".to_string())
            .spawn(move || {
                crate::startup::boost_current_thread_io();
                while let Some(op) = rx.blocking_recv() {
                    match op {
                        WriteOp::Write {
                            written_cursor,
                            offset,
                            data,
                        } => {
                            if !failed_bg.load(Ordering::Relaxed) {
                                match write_at_offset(&file, &data, offset) {
                                    Ok(()) => {
                                        written_cursor.store(
                                            offset + data.len() as u64,
                                            Ordering::Release,
                                        );
                                    }
                                    Err(e) => {
                                        failed_bg.store(true, Ordering::Release);
                                        *err_bg.lock() = Some(format!("Disk write error: {}", e));
                                    }
                                }
                            }
                            release_write_buf(&pool_bg, data);
                        }
                        WriteOp::Fence(tx) => {
                            let _ = tx.send(());
                        }
                    }
                }
            })
            .map_err(|e| anyhow!("Failed to spawn disk writer thread: {}", e))?;

        Ok(Self {
            tx,
            failed,
            fatal_error,
            buf_pool,
            join_handle: Some(join_handle),
        })
    }
}

async fn flush_and_fence(
    writer_tx: &tokio::sync::mpsc::Sender<WriteOp>,
    written_cursor: &Arc<AtomicU64>,
    buf_pool: &BufferPool,
    write_buf: &mut Vec<u8>,
    offset: u64,
    writer_failed: &AtomicBool,
) -> bool {
    if !write_buf.is_empty() {
        let fresh = acquire_write_buf(buf_pool);
        let chunk = std::mem::replace(write_buf, fresh);
        if writer_tx
            .send(WriteOp::Write {
                written_cursor: written_cursor.clone(),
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

// ============================================================================
// Multi-Segment Adaptive Max-Bandwidth Engine
// ============================================================================

struct ActiveSegment {
    id: usize,
    start: u64,
    bounds: Mutex<(u64, u64)>,
    written_cursor: Arc<AtomicU64>,
    bytes_in_window: AtomicU64,
    speed_bps: AtomicU64,
    last_rx_ms: AtomicU64,
    hedged: AtomicBool,
    superseded: AtomicBool,
    cancel_notify: Notify,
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

struct Coordinator {
    pending: VecDeque<(u64, u64)>,
    active: Vec<Arc<ActiveSegment>>,
    completed_ranges: Vec<(u64, u64)>,
    next_seg_id: usize,
    fatal_error: Option<String>,
    all_finished: bool,
}

enum WorkItem {
    Segment(Arc<ActiveSegment>),
    Hedge {
        target: Arc<ActiveSegment>,
        start: u64,
        end: u64,
    },
}

struct WorkerEnv {
    target_url: String,
    req_headers: HeaderMap,
    coord: Arc<Mutex<Coordinator>>,
    control: Arc<TaskControl>,
    global_limiter: Arc<RateLimiter>,
    total_dl: Arc<AtomicU64>,
    active_w: Arc<AtomicUsize>,
    healthy_peer_spd: Arc<AtomicU64>,
    healthy_peer_ts_ms: Arc<AtomicU64>,
    target_worker_cap: Arc<AtomicUsize>,
    throttle_strikes: Arc<AtomicUsize>,
    tail_watchers: Arc<AtomicUsize>,
    tail_notify: Arc<Notify>,
    track_str: String,
    writer_tx: tokio::sync::mpsc::Sender<WriteOp>,
    writer_failed: Arc<AtomicBool>,
    buf_pool: BufferPool,
    http1_client: Client,
    default_use_http1: bool,
    start_instant: Instant,
}

impl WorkerEnv {
    #[inline]
    fn elapsed_ms(&self) -> u64 {
        self.start_instant.elapsed().as_millis() as u64
    }

    #[inline]
    fn current_healthy_peer_speed(&self) -> u64 {
        let spd = self.healthy_peer_spd.load(Ordering::Relaxed);
        if spd == 0 {
            return 0;
        }
        let ts = self.healthy_peer_ts_ms.load(Ordering::Relaxed);
        if self.elapsed_ms().saturating_sub(ts) <= 4_500 {
            spd
        } else {
            0
        }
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
    download_file_segmented_tuned(
        url,
        dest_part_path,
        headers,
        known_total,
        known_resumable,
        existing_ranges,
        max_connections,
        force_http1,
        true,
        track_label,
        control,
        global_limiter,
        on_progress,
    )
    .await
}

pub async fn download_file_segmented_tuned<F>(
    url: String,
    dest_part_path: &Path,
    headers: HashMap<String, String>,
    known_total: Option<u64>,
    known_resumable: bool,
    existing_ranges: Vec<(u64, u64)>,
    max_connections: u8,
    force_http1: bool,
    max_bandwidth_priority: bool,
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

    let probe_res = tokio::select! {
        p = probe_url_internal(&url, &headers, force_http1) => p,
        _ = control.wait_stop() => {
            return Ok((existing_ranges, known_total, known_resumable));
        }
    };

    let (probe, prefer_http2) = match probe_res {
        Ok(pair) => pair,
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
                (
                    ProbeInfo {
                        final_url: url.clone(),
                        total_bytes: Some(total),
                        resumable: known_resumable,
                        etag: None,
                        last_modified: None,
                        filename_hint: None,
                    },
                    !force_http1,
                )
            } else {
                return Err(e);
            }
        }
    };

    let target_url = probe.final_url;
    let total_bytes = probe.total_bytes.or(known_total);
    let resumable = probe.resumable;
    let default_use_http1 = force_http1 && !prefer_http2;

    if let Some(parent) = dest_part_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    if !resumable
        || total_bytes.is_none()
        || total_bytes == Some(0)
        || max_connections <= 1
    {
        return download_single_stream(
            target_url,
            dest_part_path,
            headers,
            total_bytes,
            resumable,
            existing_ranges,
            default_use_http1,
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

    let requested_conns = (max_connections as usize).clamp(1, MAX_ADAPTIVE_WORKERS);
    let max_useful_conns = ((total_size + MIN_CHUNK_BYTES - 1) / MIN_CHUNK_BYTES).max(1) as usize;
    let initial_worker_count = requested_conns.min(max_useful_conns).max(1);
    let adaptive_ceiling = if max_bandwidth_priority
        && requested_conns >= 16
        && total_size >= 2 * 1024 * 1024
    {
        MAX_ADAPTIVE_WORKERS.min(max_useful_conns).max(initial_worker_count)
    } else {
        initial_worker_count
    };

    let initial_segments = split_initial_gaps(gaps, initial_worker_count);
    let initial_done_bytes: u64 = completed.iter().map(|(s, e)| e - s).sum();

    let coord = Arc::new(Mutex::new(Coordinator {
        pending: VecDeque::from(initial_segments),
        active: Vec::new(),
        completed_ranges: completed,
        next_seg_id: 1,
        fatal_error: None,
        all_finished: false,
    }));

    let disk_writer = DiskWriterHandle::spawn(file.clone())?;
    let http1_client = shared_http1_download_client()?;
    let req_headers = build_request_headers(&headers);

    let env = Arc::new(WorkerEnv {
        target_url,
        req_headers,
        coord: coord.clone(),
        control: control.clone(),
        global_limiter,
        total_dl: Arc::new(AtomicU64::new(initial_done_bytes)),
        active_w: Arc::new(AtomicUsize::new(0)),
        healthy_peer_spd: Arc::new(AtomicU64::new(0)),
        healthy_peer_ts_ms: Arc::new(AtomicU64::new(0)),
        target_worker_cap: Arc::new(AtomicUsize::new(initial_worker_count)),
        throttle_strikes: Arc::new(AtomicUsize::new(0)),
        tail_watchers: Arc::new(AtomicUsize::new(0)),
        tail_notify: Arc::new(Notify::new()),
        track_str: track_label.to_string(),
        writer_tx: disk_writer.tx.clone(),
        writer_failed: disk_writer.failed.clone(),
        buf_pool: disk_writer.buf_pool.clone(),
        http1_client,
        default_use_http1,
        start_instant: Instant::now(),
    });

    let handles = Arc::new(Mutex::new(Vec::with_capacity(adaptive_ceiling)));
    let next_worker_idx = Arc::new(AtomicUsize::new(0));
    {
        let mut h_guard = handles.lock();
        for _ in 0..initial_worker_count {
            let idx = next_worker_idx.fetch_add(1, Ordering::Relaxed);
            h_guard.push(spawn_worker(env.clone(), idx));
        }
    }

    let on_progress = Arc::new(on_progress);
    let ticker_done = Arc::new(AtomicBool::new(false));
    let ticker_flag = ticker_done.clone();
    let env_t = env.clone();
    let cb_t = on_progress.clone();
    let handles_t = handles.clone();
    let next_idx_t = next_worker_idx.clone();

    let ticker_handle = tokio::spawn(async move {
        let mut last_total = env_t.total_dl.load(Ordering::Relaxed);
        let mut last_tick = Instant::now();
        // 5 x 200ms rolling 1.0s window eliminates jitter & shows rock-steady sustained wire throughput
        let mut ring: [(u64, f64); 5] = [(0, 0.2); 5];
        let mut ring_idx = 0usize;
        let mut ring_len = 0usize;

        // Adaptive bandwidth saturation controller state
        let mut last_scale_check = Instant::now();
        let mut speed_before_step: u64 = 0;
        let mut probing_step = false;
        let mut saturation_reached = false;
        let mut last_strikes = 0usize;
        let mut stop_rx = env_t.control.subscribe_stop();

        while !ticker_flag.load(Ordering::Relaxed) && !env_t.control.is_stopped() {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(200)) => {},
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
            }
            if ticker_flag.load(Ordering::Relaxed) || env_t.control.is_stopped() {
                break;
            }
            let now = Instant::now();
            let dt = now.duration_since(last_tick).as_secs_f64().max(0.05);
            last_tick = now;

            let cur_total = env_t.total_dl.load(Ordering::Relaxed);
            let delta = cur_total.saturating_sub(last_total);
            last_total = cur_total;

            ring[ring_idx] = (delta, dt);
            ring_idx = (ring_idx + 1) % ring.len();
            ring_len = (ring_len + 1).min(ring.len());
            let (win_bytes, win_dt): (u64, f64) = ring[..ring_len]
                .iter()
                .fold((0u64, 0.0f64), |acc, &(b, t)| (acc.0 + b, acc.1 + t));
            let rolling_speed = (win_bytes as f64 / win_dt.max(0.05)) as u64;

            let mut active_speeds = Vec::with_capacity(64);
            let (segments, ranges_snap, has_splittable_work, all_done) = {
                let c = env_t.coord.lock();
                let mut splittable = !c.pending.is_empty();
                let segs: Vec<SegmentSnapshot> = c
                    .active
                    .iter()
                    .map(|s| {
                        let b = s.bytes_in_window.swap(0, Ordering::Relaxed);
                        let inst = ((b as f64) / dt) as u64;
                        let prev = s.speed_bps.load(Ordering::Relaxed);
                        let smooth = if prev == 0 { inst } else { (prev + inst) / 2 };
                        s.speed_bps.store(smooth, Ordering::Relaxed);
                        if !s.done.load(Ordering::Relaxed) {
                            let (sc, se) = *s.bounds.lock();
                            if se.saturating_sub(sc) >= MIN_SPLIT_BYTES {
                                splittable = true;
                            }
                            if smooth > 0 {
                                active_speeds.push(smooth);
                            }
                        }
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
                (segs, r, splittable, c.all_finished)
            };

            if all_done {
                break;
            }

            // Compute top-quartile (p75) healthy peer speed so trailing slow sockets don't lower the bar
            if active_speeds.len() >= 3 {
                active_speeds.sort_unstable_by(|a, b| b.cmp(a));
                let p75_idx = active_speeds.len() / 4;
                let p75 = active_speeds[p75_idx];
                if p75 > 0 {
                    env_t.healthy_peer_spd.store(p75, Ordering::Relaxed);
                    env_t
                        .healthy_peer_ts_ms
                        .store(env_t.elapsed_ms(), Ordering::Relaxed);
                }
            }

            // Adaptive Bandwidth Saturation & Throttle Control (runs every 450ms)
            if last_scale_check.elapsed() >= Duration::from_millis(450) {
                last_scale_check = Instant::now();
                let strikes = env_t.throttle_strikes.load(Ordering::Relaxed);
                if strikes > last_strikes {
                    // Server pushed back with 429/503: step concurrency down smoothly
                    last_strikes = strikes;
                    saturation_reached = true;
                    probing_step = false;
                    let cur_cap = env_t.target_worker_cap.load(Ordering::Relaxed);
                    let reduced = ((cur_cap * 3) / 4).max(4);
                    env_t.target_worker_cap.store(reduced, Ordering::Relaxed);
                } else if !saturation_reached && has_splittable_work && rolling_speed > 0 {
                    let cur_cap = env_t.target_worker_cap.load(Ordering::Relaxed);
                    let remaining_bytes = total_size.saturating_sub(cur_total);
                    if cur_cap < adaptive_ceiling && remaining_bytes >= 2 * 1024 * 1024 {
                        let should_scale = if !probing_step {
                            true
                        } else {
                            // Keep scaling only if adding workers yielded >= 5% real bandwidth gain
                            rolling_speed >= (speed_before_step.saturating_mul(105)) / 100
                        };

                        if should_scale {
                            speed_before_step = rolling_speed;
                            probing_step = true;
                            let step = if cur_cap >= 32 { 16 } else { 8 };
                            let new_cap = (cur_cap + step).min(adaptive_ceiling);
                            if new_cap > cur_cap {
                                env_t.target_worker_cap.store(new_cap, Ordering::Relaxed);
                                let to_spawn = new_cap - cur_cap;
                                let c = env_t.coord.lock();
                                if !c.all_finished && !c.active.is_empty() && c.fatal_error.is_none()
                                {
                                    let mut h_guard = handles_t.lock();
                                    for _ in 0..to_spawn {
                                        let idx = next_idx_t.fetch_add(1, Ordering::Relaxed);
                                        h_guard.push(spawn_worker(env_t.clone(), idx));
                                    }
                                }
                            } else {
                                saturation_reached = true;
                            }
                        } else {
                            // Speed plateaued or dropped -> link saturated! Trim back slight overshoot if it regressed
                            saturation_reached = true;
                            if rolling_speed < (speed_before_step.saturating_mul(92)) / 100 {
                                let trimmed = cur_cap.saturating_sub(4).max(initial_worker_count);
                                env_t.target_worker_cap.store(trimmed, Ordering::Relaxed);
                            }
                        }
                    }
                }
            }

            cb_t(ProgressSnapshot {
                downloaded_bytes: cur_total.min(total_size),
                total_bytes: Some(total_size),
                speed_bps: rolling_speed,
                active_connections: env_t.active_w.load(Ordering::Relaxed) as u8,
                completed_ranges: ranges_snap,
                segments,
            });
        }
    });

    // Await all initial and dynamically spawned workers
    loop {
        let next_h = handles.lock().pop();
        match next_h {
            Some(h) => {
                let _ = h.await;
            }
            None => break,
        }
    }

    ticker_done.store(true, Ordering::Relaxed);
    let _ = ticker_handle.await;

    drop(env);
    let DiskWriterHandle {
        tx,
        failed: _,
        fatal_error: writer_err,
        buf_pool: _,
        mut join_handle,
    } = disk_writer;
    drop(tx);
    let join_h = join_handle.take();
    let file_for_sync = file.clone();
    let _ = tokio::task::spawn_blocking(move || {
        if let Some(jh) = join_h {
            let _ = jh.join();
        }
        let _ = file_for_sync.sync_data();
    })
    .await;

    let (final_ranges, err_opt) = {
        let mut c = coord.lock();
        merge_ranges(&mut c.completed_ranges);
        let err = c
            .fatal_error
            .clone()
            .or_else(|| writer_err.lock().clone());
        (c.completed_ranges.clone(), err)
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

fn spawn_worker(env: Arc<WorkerEnv>, w_idx: usize) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        run_worker_loop(env, w_idx).await;
    })
}

async fn run_worker_loop(env: Arc<WorkerEnv>, w_idx: usize) {
    let mut use_http1 = env.default_use_http1;
    let mut client = if use_http1 {
        env.http1_client.clone()
    } else {
        shared_h2_download_shard(w_idx).unwrap_or_else(|_| env.http1_client.clone())
    };
    let mut stop_rx = env.control.subscribe_stop();

    'outer: loop {
        if env.control.is_stopped() {
            break;
        }
        if env.active_w.load(Ordering::Relaxed) >= env.target_worker_cap.load(Ordering::Relaxed) {
            break;
        }

        let work_opt: Option<WorkItem> = {
            let now_ms = env.elapsed_ms();
            let mut c = env.coord.lock();
            if c.fatal_error.is_some() {
                None
            } else if let Some((s, e)) = c.pending.pop_front() {
                let id = c.next_seg_id;
                c.next_seg_id += 1;
                let seg = Arc::new(ActiveSegment {
                    id,
                    start: s,
                    bounds: Mutex::new((s, e)),
                    written_cursor: Arc::new(AtomicU64::new(s)),
                    bytes_in_window: AtomicU64::new(0),
                    speed_bps: AtomicU64::new(0),
                    last_rx_ms: AtomicU64::new(now_ms),
                    hedged: AtomicBool::new(false),
                    superseded: AtomicBool::new(false),
                    cancel_notify: Notify::new(),
                    state: Mutex::new("Connecting...".to_string()),
                    done: AtomicBool::new(false),
                    track: env.track_str.clone(),
                });
                c.active.push(seg.clone());
                Some(WorkItem::Segment(seg))
            } else {
                // Longest-ETA work stealing: prioritize slow/stalled active segments first!
                let mut best_idx: Option<usize> = None;
                let mut best_score: u64 = 0;
                for (idx, existing) in c.active.iter().enumerate() {
                    if existing.done.load(Ordering::Relaxed) {
                        continue;
                    }
                    let (cur, end) = *existing.bounds.lock();
                    let rem = end.saturating_sub(cur);
                    if rem < MIN_SPLIT_BYTES {
                        continue;
                    }
                    let spd = existing.speed_bps.load(Ordering::Relaxed);
                    let idle_ms = now_ms.saturating_sub(existing.last_rx_ms.load(Ordering::Relaxed));
                    let eff_spd = if idle_ms > 900 { 4_096 } else { spd.max(8_192) };
                    let score = (rem.saturating_mul(1000) / eff_spd).saturating_add(idle_ms * 2);
                    if score > best_score {
                        best_score = score;
                        best_idx = Some(idx);
                    }
                }

                if let Some(idx) = best_idx {
                    let target_seg = c.active[idx].clone();
                    let new_range = {
                        let mut b = target_seg.bounds.lock();
                        let (cur, end) = *b;
                        let rem = end.saturating_sub(cur);
                        if rem >= MIN_SPLIT_BYTES {
                            let half = (rem / 2) & !4095u64;
                            let mid = cur + half.max(MIN_CHUNK_BYTES);
                            if mid < end && end - mid >= MIN_CHUNK_BYTES {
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
                            written_cursor: Arc::new(AtomicU64::new(ns)),
                            bytes_in_window: AtomicU64::new(0),
                            speed_bps: AtomicU64::new(0),
                            last_rx_ms: AtomicU64::new(now_ms),
                            hedged: AtomicBool::new(false),
                            superseded: AtomicBool::new(false),
                            cancel_notify: Notify::new(),
                            state: Mutex::new("Splitting segment...".to_string()),
                            done: AtomicBool::new(false),
                            track: env.track_str.clone(),
                        });
                        c.active.push(seg.clone());
                        Some(WorkItem::Segment(seg))
                    } else {
                        None
                    }
                } else {
                    // No splittable chunks remain -> check for lagging small tail eligible for hedged racing
                    let mut hedge_candidate = None;
                    for existing in &c.active {
                        if existing.done.load(Ordering::Relaxed)
                            || existing.hedged.load(Ordering::Relaxed)
                        {
                            continue;
                        }
                        let (cur, end) = *existing.bounds.lock();
                        let rem = end.saturating_sub(cur);
                        if rem == 0 || rem > MAX_HEDGE_TAIL_BYTES {
                            continue;
                        }
                        let idle_ms =
                            now_ms.saturating_sub(existing.last_rx_ms.load(Ordering::Relaxed));
                        let spd = existing.speed_bps.load(Ordering::Relaxed);
                        let est_ms = (rem * 1000) / spd.max(4_096);
                        if (idle_ms >= 350 || est_ms >= 350)
                            && !existing.hedged.swap(true, Ordering::SeqCst)
                        {
                            hedge_candidate = Some(WorkItem::Hedge {
                                target: existing.clone(),
                                start: cur,
                                end,
                            });
                            break;
                        }
                    }
                    hedge_candidate
                }
            }
        };

        let seg = match work_opt {
            Some(WorkItem::Segment(s)) => s,
            Some(WorkItem::Hedge { target, start, end }) => {
                run_hedged_tail(&env, &client, w_idx, target, start, end).await;
                continue 'outer;
            }
            None => {
                // Keep up to 4 warm tail-watcher workers briefly while final segments finish in case one stalls
                let has_live_active = {
                    let mut c = env.coord.lock();
                    let live = c.active.iter().any(|s| !s.done.load(Ordering::Relaxed));
                    if !live && c.pending.is_empty() {
                        c.all_finished = true;
                    }
                    live
                };
                if has_live_active && env.tail_watchers.load(Ordering::Relaxed) < 4 {
                    if env.tail_watchers.fetch_add(1, Ordering::Relaxed) < 4 {
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(200)) => {},
                            _ = env.tail_notify.notified() => {},
                            _ = stop_rx.changed() => {},
                        }
                        env.tail_watchers.fetch_sub(1, Ordering::Relaxed);
                        continue 'outer;
                    }
                    env.tail_watchers.fetch_sub(1, Ordering::Relaxed);
                }
                break 'outer;
            }
        };

        env.active_w.fetch_add(1, Ordering::Relaxed);
        let mut retries = 0usize;
        let mut slow_rotations = 0usize;

        loop {
            if env.control.is_stopped() || seg.superseded.load(Ordering::Acquire) {
                *seg.state.lock() = if seg.superseded.load(Ordering::Acquire) {
                    "Finished".to_string()
                } else {
                    "Paused".to_string()
                };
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

            *seg.state.lock() = if retries == 0 && slow_rotations == 0 {
                "Sending GET...".to_string()
            } else {
                format!("Reconnecting ({}/{})...", retries, MAX_RETRIES_PER_SEG)
            };

            let range_hdr = format!("bytes={}-{}", req_start, req_end - 1);
            let resp_res = tokio::select! {
                r = client
                    .get(&env.target_url)
                    .headers(env.req_headers.clone())
                    .header(RANGE, range_hdr)
                    .send() => Some(r),
                _ = seg.cancel_notify.notified() => None,
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() { None } else { continue; }
                }
            };

            if seg.superseded.load(Ordering::Acquire) || env.control.is_stopped() {
                break;
            }

            let resp = match resp_res {
                None => {
                    if env.control.is_stopped() {
                        *seg.state.lock() = "Paused".to_string();
                    }
                    break;
                }
                Some(Ok(r)) if r.status().as_u16() == 206 => r,
                Some(Ok(r)) if r.status().as_u16() == 200 && req_start == 0 => r,
                Some(Ok(r)) if r.status().as_u16() == 200 && req_start > 0 => {
                    *seg.state.lock() = "Server ignored Range".to_string();
                    env.coord.lock().fatal_error =
                        Some("Server returned 200 OK instead of 206 Partial Content".to_string());
                    break;
                }
                Some(Ok(r)) => {
                    let code = r.status().as_u16();
                    // Instant HTTP/1.1 -> HTTP/2 fallback when server rejects HTTP/1.1
                    if use_http1 && matches!(code, 400 | 421 | 426 | 505) {
                        use_http1 = false;
                        if let Ok(h2c) = shared_h2_download_shard(w_idx) {
                            client = h2c;
                        }
                        continue;
                    }
                    if code == 429 || code == 503 {
                        env.throttle_strikes.fetch_add(1, Ordering::Relaxed);
                    }
                    retries += 1;
                    // Hard permanent client errors (401/403/404/410) fail fast; transient (408/429/5xx) retry resiliently
                    let is_hard_client_err =
                        (400..500).contains(&code) && code != 429 && code != 408;
                    if is_hard_client_err || retries > MAX_RETRIES_PER_SEG {
                        *seg.state.lock() = format!("HTTP {}", code);
                        env.coord.lock().fatal_error = Some(format!("HTTP {} from server", code));
                        break;
                    }
                    let jitter_ms = ((w_idx % 8) as u64) * 100;
                    let backoff_ms =
                        ((1u64 << (retries.min(4) - 1)) * 500).min(10_000) + jitter_ms;
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {},
                        _ = env.control.wait_stop() => break,
                    }
                    continue;
                }
                Some(Err(e)) => {
                    // Instant switch from HTTP/1.1 to sharded HTTP/2 on connection/ALPN failure
                    if use_http1 {
                        use_http1 = false;
                        if let Ok(h2c) = shared_h2_download_shard(w_idx) {
                            client = h2c;
                        }
                        if retries == 0 {
                            retries += 1;
                            continue;
                        }
                    }
                    retries += 1;
                    if retries > MAX_RETRIES_PER_SEG {
                        *seg.state.lock() = "Network Error".to_string();
                        env.coord.lock().fatal_error = Some(format!("Connection failed: {}", e));
                        break;
                    }
                    let jitter_ms = ((w_idx % 8) as u64) * 80;
                    let backoff_ms =
                        ((1u64 << (retries.min(4) - 1)) * 400).min(8_000) + jitter_ms;
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {},
                        _ = env.control.wait_stop() => break,
                    }
                    continue;
                }
            };

            *seg.state.lock() = "Receiving data...".to_string();
            let mut stream = resp.bytes_stream();
            let mut seg_completed_cleanly = false;
            let mut stream_err: Option<String> = None;
            let mut is_slow_rotation = false;

            let mut write_buf = acquire_write_buf(&env.buf_pool);
            let mut buf_start_offset = req_start;
            let mut bytes_since_connect = 0u64;
            let connect_started = Instant::now();
            let mut last_slow_check = Instant::now();
            let mut slow_checks = 0u8;
            let mut got_first_byte = false;

            // Zero-allocation pinned stall timer (re-armed at most once per 250ms!)
            let stall_sleep = tokio::time::sleep(Duration::from_millis(TTFB_STALL_TIMEOUT_MS));
            tokio::pin!(stall_sleep);
            let mut last_timer_reset = Instant::now();

            loop {
                if env.control.is_stopped() {
                    *seg.state.lock() = "Paused".to_string();
                    break;
                }
                if seg.superseded.load(Ordering::Acquire) {
                    seg_completed_cleanly = true;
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
                    biased;
                    item = stream.next() => Some(item),
                    _ = seg.cancel_notify.notified() => {
                        if seg.superseded.load(Ordering::Acquire) {
                            seg_completed_cleanly = true;
                        }
                        break;
                    }
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            *seg.state.lock() = "Paused".to_string();
                            break;
                        }
                        continue;
                    }
                    _ = &mut stall_sleep => None,
                };

                let chunk_opt = match next_item {
                    None => {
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
                        if !got_first_byte || last_timer_reset.elapsed() >= Duration::from_millis(250)
                        {
                            got_first_byte = true;
                            let timeout_ms = if env.current_healthy_peer_speed() > 64 * 1024 {
                                FAST_STALL_TIMEOUT_MS
                            } else {
                                SOLO_STALL_TIMEOUT_MS
                            };
                            stall_sleep
                                .as_mut()
                                .reset(tokio::time::Instant::now() + Duration::from_millis(timeout_ms));
                            last_timer_reset = Instant::now();
                        }

                        seg.last_rx_ms.store(env.elapsed_ms(), Ordering::Relaxed);
                        bytes_since_connect += chunk.len() as u64;
                        if bytes_since_connect >= 64 * 1024 {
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

                        if env.control.task_limiter.is_enabled() {
                            env.control.task_limiter.acquire(to_write, &env.control).await;
                        }
                        if env.global_limiter.is_enabled() {
                            env.global_limiter.acquire(to_write, &env.control).await;
                        }
                        if env.control.is_stopped() {
                            let mut b = seg.bounds.lock();
                            if b.0 == write_offset + to_write as u64 {
                                b.0 = write_offset;
                            }
                            *seg.state.lock() = "Paused".to_string();
                            break;
                        }

                        if write_buf.is_empty() {
                            buf_start_offset = write_offset;
                        }
                        if buf_start_offset + (write_buf.len() as u64) != write_offset {
                            let fresh = acquire_write_buf(&env.buf_pool);
                            let flush_chunk = std::mem::replace(&mut write_buf, fresh);
                            let off = buf_start_offset;
                            buf_start_offset = write_offset;
                            if env
                                .writer_tx
                                .send(WriteOp::Write {
                                    written_cursor: seg.written_cursor.clone(),
                                    offset: off,
                                    data: flush_chunk,
                                })
                                .await
                                .is_err()
                                || env.writer_failed.load(Ordering::Acquire)
                            {
                                break;
                            }
                        }

                        write_buf.extend_from_slice(&chunk[..to_write]);
                        seg.bytes_in_window
                            .fetch_add(to_write as u64, Ordering::Relaxed);
                        env.total_dl.fetch_add(to_write as u64, Ordering::Relaxed);

                        if write_buf.len() >= WRITE_BUFFER_BYTES {
                            let fresh = acquire_write_buf(&env.buf_pool);
                            let flush_chunk = std::mem::replace(&mut write_buf, fresh);
                            let off = buf_start_offset;
                            buf_start_offset += flush_chunk.len() as u64;
                            if env
                                .writer_tx
                                .send(WriteOp::Write {
                                    written_cursor: seg.written_cursor.clone(),
                                    offset: off,
                                    data: flush_chunk,
                                })
                                .await
                                .is_err()
                                || env.writer_failed.load(Ordering::Acquire)
                            {
                                break;
                            }
                        }

                        if finished_now {
                            seg_completed_cleanly = true;
                            break;
                        }

                        // Aggressive slow-socket rotation: check every 500ms after 1.2s connect warmup (no 512KB/1MB blind spot!)
                        if last_slow_check.elapsed() >= Duration::from_millis(500)
                            && connect_started.elapsed() >= Duration::from_millis(1200)
                            && slow_rotations < 6
                        {
                            last_slow_check = Instant::now();
                            let my_spd = seg.speed_bps.load(Ordering::Relaxed);
                            let peer_spd = env.current_healthy_peer_speed();
                            let rem = {
                                let (c, e) = *seg.bounds.lock();
                                e.saturating_sub(c)
                            };
                            if peer_spd > 64 * 1024
                                && my_spd < peer_spd / 3
                                && rem > 64 * 1024
                            {
                                slow_checks += 1;
                                if slow_checks >= 3 {
                                    is_slow_rotation = true;
                                    slow_rotations += 1;
                                    stream_err =
                                        Some("Rotating slow socket for full bandwidth".to_string());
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

            // Drop stream explicitly before flushing so incomplete sockets close cleanly
            drop(stream);

            let fenced_ok = flush_and_fence(
                &env.writer_tx,
                &seg.written_cursor,
                &env.buf_pool,
                &mut write_buf,
                buf_start_offset,
                &env.writer_failed,
            )
            .await;
            release_write_buf(&env.buf_pool, write_buf);

            if !fenced_ok {
                break;
            }

            if seg_completed_cleanly || seg.superseded.load(Ordering::Acquire) {
                *seg.state.lock() = "Finished".to_string();
                break;
            }
            if env.control.is_stopped() || env.coord.lock().fatal_error.is_some() {
                break;
            }
            if let Some(err) = stream_err {
                let is_watchdog = err.contains("watchdog");
                if !is_slow_rotation {
                    retries += 1;
                    if retries > MAX_RETRIES_PER_SEG {
                        env.coord.lock().fatal_error = Some(format!("Stream error: {}", err));
                        break;
                    }
                }
                let written = seg.written_cursor.load(Ordering::Acquire);
                {
                    let mut b = seg.bounds.lock();
                    b.0 = written;
                }
                let wait_ms = if is_watchdog || is_slow_rotation {
                    20
                } else {
                    (200 * retries as u64).min(6_000)
                };
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {},
                    _ = env.control.wait_stop() => break,
                }
            }
        }

        seg.done.store(true, Ordering::Release);
        let written_end = seg.written_cursor.load(Ordering::Acquire);
        {
            let mut c = env.coord.lock();
            if written_end > seg.start {
                c.completed_ranges.push((seg.start, written_end));
                merge_ranges(&mut c.completed_ranges);
            }
            c.active.retain(|a| a.id != seg.id);
        }
        env.active_w.fetch_sub(1, Ordering::Relaxed);
        env.tail_notify.notify_waiters();
    }
}

/// Races a lagging tail segment (<= 512 KB) in memory without touching the original segment's `written_cursor`;
/// commits atomically by shrinking the original segment's end bound `b.1 = cur` and writing `[cur, take_end)`.
async fn run_hedged_tail(
    env: &Arc<WorkerEnv>,
    client: &Client,
    w_idx: usize,
    target: Arc<ActiveSegment>,
    start: u64,
    end: u64,
) {
    if end <= start
        || (end - start) > MAX_HEDGE_TAIL_BYTES
        || target.done.load(Ordering::Acquire)
        || env.control.is_stopped()
    {
        return;
    }

    let expected_len = (end - start) as usize;
    let range_hdr = format!("bytes={}-{}", start, end - 1);
    let resp = tokio::select! {
        r = client
            .get(&env.target_url)
            .headers(env.req_headers.clone())
            .header(RANGE, range_hdr)
            .send() => r,
        _ = env.control.wait_stop() => {
            target.hedged.store(false, Ordering::Release);
            return;
        }
        _ = tokio::time::sleep(Duration::from_millis(2_500)) => {
            target.hedged.store(false, Ordering::Release);
            return;
        }
    };

    let resp = match resp {
        Ok(r) if r.status().as_u16() == 206 || (r.status().as_u16() == 200 && start == 0) => r,
        _ => {
            target.hedged.store(false, Ordering::Release);
            return;
        }
    };

    let mut stream = resp.bytes_stream();
    let mut hedge_buf = Vec::with_capacity(expected_len);
    let mut stop_rx = env.control.subscribe_stop();

    loop {
        if target.done.load(Ordering::Acquire) || env.control.is_stopped() {
            return;
        }
        {
            let (cur, cur_end) = *target.bounds.lock();
            if cur >= cur_end {
                return;
            }
        }
        let item = tokio::select! {
            it = stream.next() => it,
            _ = tokio::time::sleep(Duration::from_millis(2_000)) => {
                target.hedged.store(false, Ordering::Release);
                return;
            }
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() { return; }
                continue;
            }
        };
        match item {
            Some(Ok(chunk)) => {
                let rem_cap = expected_len.saturating_sub(hedge_buf.len());
                if rem_cap == 0 {
                    break;
                }
                let take = chunk.len().min(rem_cap);
                hedge_buf.extend_from_slice(&chunk[..take]);
                if hedge_buf.len() >= expected_len {
                    break;
                }
            }
            Some(Err(_)) => {
                target.hedged.store(false, Ordering::Release);
                return;
            }
            None => break,
        }
    }
    drop(stream);

    if hedge_buf.is_empty() || env.control.is_stopped() {
        return;
    }

    let commit_range: Option<(u64, u64)> = {
        let mut b = target.bounds.lock();
        let (cur, cur_end) = *b;
        if cur >= cur_end || target.done.load(Ordering::Acquire) {
            None
        } else {
            let hedge_end = start + hedge_buf.len() as u64;
            let take_end = cur_end.min(hedge_end);
            if cur >= start && cur < take_end {
                // Shrink original segment end so original stops cleanly at `cur` without overlap
                b.1 = cur;
                target.superseded.store(true, Ordering::Release);
                target.cancel_notify.notify_waiters();
                Some((cur, take_end))
            } else {
                None
            }
        }
    };

    let Some((write_start, write_end)) = commit_range else {
        return;
    };

    let slice_start = (write_start - start) as usize;
    let slice_end = (write_end - start) as usize;
    let data_len = slice_end - slice_start;
    if data_len == 0 {
        return;
    }

    if env.control.task_limiter.is_enabled() {
        env.control.task_limiter.acquire(data_len, &env.control).await;
    }
    if env.global_limiter.is_enabled() {
        env.global_limiter.acquire(data_len, &env.control).await;
    }
    if env.control.is_stopped() {
        return;
    }

    let mut out_buf = acquire_write_buf(&env.buf_pool);
    out_buf.extend_from_slice(&hedge_buf[slice_start..slice_end]);
    env.total_dl.fetch_add(data_len as u64, Ordering::Relaxed);

    let dummy_cursor = Arc::new(AtomicU64::new(write_start));
    if !flush_and_fence(
        &env.writer_tx,
        &dummy_cursor,
        &env.buf_pool,
        &mut out_buf,
        write_start,
        &env.writer_failed,
    )
    .await
    {
        release_write_buf(&env.buf_pool, out_buf);
        return;
    }
    release_write_buf(&env.buf_pool, out_buf);

    let written = dummy_cursor.load(Ordering::Acquire);
    if written > write_start {
        let mut c = env.coord.lock();
        c.completed_ranges.push((write_start, written));
        merge_ranges(&mut c.completed_ranges);
    }
    let _ = w_idx;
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

// ============================================================================
// Non-Blocking Async Single-Stream Engine (for non-Range servers)
// ============================================================================

async fn download_single_stream<F>(
    url: String,
    dest_part_path: &Path,
    headers: HashMap<String, String>,
    known_total: Option<u64>,
    resumable: bool,
    existing_ranges: Vec<(u64, u64)>,
    prefer_http1: bool,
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
    let mut use_http1 = prefer_http1;
    let mut client = if use_http1 {
        shared_http1_download_client()?
    } else {
        shared_h2_download_shard(0)?
    };
    let req_headers = build_request_headers(&headers);
    let mut stop_rx = control.subscribe_stop();

    loop {
        if control.is_stopped() {
            break;
        }
        let mut req = client.get(&url).headers(req_headers.clone());
        if resumable && downloaded > 0 {
            req = req.header(RANGE, format!("bytes={}-", downloaded));
        }

        let resp = tokio::select! {
            r = req.send() => r,
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() { break; }
                continue;
            }
        };

        let resp = match resp {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                let code = r.status().as_u16();
                if use_http1 && matches!(code, 400 | 421 | 426 | 505) {
                    use_http1 = false;
                    client = shared_h2_download_shard(0)?;
                    continue;
                }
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
                if use_http1 {
                    use_http1 = false;
                    client = shared_h2_download_shard(0)?;
                    if retries == 0 {
                        retries += 1;
                        continue;
                    }
                }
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

        let file = if downloaded > 0 {
            OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open(dest_part_path)?
        } else {
            OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(true)
                .open(dest_part_path)?
        };
        let file = Arc::new(file);
        let disk_writer = DiskWriterHandle::spawn(file.clone())?;
        let written_cursor = Arc::new(AtomicU64::new(downloaded));

        let mut stream = resp.bytes_stream();
        let mut last_tick = Instant::now();
        let mut last_bytes = downloaded;
        let mut ring: [(u64, f64); 5] = [(0, 0.2); 5];
        let mut ring_idx = 0usize;
        let mut ring_len = 0usize;
        let mut write_buf = acquire_write_buf(&disk_writer.buf_pool);
        let mut buf_start_offset = downloaded;
        let mut interrupted = false;

        let stall_sleep = tokio::time::sleep(Duration::from_millis(SOLO_STALL_TIMEOUT_MS));
        tokio::pin!(stall_sleep);
        let mut last_timer_reset = Instant::now();

        loop {
            if control.is_stopped() {
                break;
            }
            let next_item = tokio::select! {
                biased;
                item = stream.next() => Some(item),
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() { break; }
                    continue;
                }
                _ = &mut stall_sleep => None,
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
                    if chunk.is_empty() {
                        continue;
                    }
                    if last_timer_reset.elapsed() >= Duration::from_millis(250) {
                        stall_sleep.as_mut().reset(
                            tokio::time::Instant::now()
                                + Duration::from_millis(SOLO_STALL_TIMEOUT_MS),
                        );
                        last_timer_reset = Instant::now();
                    }

                    if control.task_limiter.is_enabled() {
                        control.task_limiter.acquire(chunk.len(), &control).await;
                    }
                    if global_limiter.is_enabled() {
                        global_limiter.acquire(chunk.len(), &control).await;
                    }
                    if control.is_stopped() {
                        break;
                    }

                    if write_buf.is_empty() {
                        buf_start_offset = downloaded;
                    }
                    write_buf.extend_from_slice(&chunk);
                    if write_buf.len() >= WRITE_BUFFER_BYTES {
                        let fresh = acquire_write_buf(&disk_writer.buf_pool);
                        let flush_chunk = std::mem::replace(&mut write_buf, fresh);
                        let off = buf_start_offset;
                        buf_start_offset += flush_chunk.len() as u64;
                        if disk_writer
                            .tx
                            .send(WriteOp::Write {
                                written_cursor: written_cursor.clone(),
                                offset: off,
                                data: flush_chunk,
                            })
                            .await
                            .is_err()
                            || disk_writer.failed.load(Ordering::Acquire)
                        {
                            break;
                        }
                    }
                    downloaded += chunk.len() as u64;
                    retries = 0;

                    let now = Instant::now();
                    let dt = now.duration_since(last_tick).as_secs_f64();
                    if dt >= 0.2 {
                        let delta = downloaded.saturating_sub(last_bytes);
                        last_bytes = downloaded;
                        last_tick = now;
                        ring[ring_idx] = (delta, dt);
                        ring_idx = (ring_idx + 1) % ring.len();
                        ring_len = (ring_len + 1).min(ring.len());
                        let (wb, wt) = ring[..ring_len]
                            .iter()
                            .fold((0u64, 0.0f64), |acc, &(b, t)| (acc.0 + b, acc.1 + t));
                        let speed = (wb as f64 / wt.max(0.05)) as u64;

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

        drop(stream);
        let fenced_ok = flush_and_fence(
            &disk_writer.tx,
            &written_cursor,
            &disk_writer.buf_pool,
            &mut write_buf,
            buf_start_offset,
            &disk_writer.failed,
        )
        .await;
        release_write_buf(&disk_writer.buf_pool, write_buf);

        let DiskWriterHandle {
            tx,
            failed: _,
            fatal_error: w_err,
            buf_pool: _,
            mut join_handle,
        } = disk_writer;
        drop(tx);
        let jh = join_handle.take();
        let file_sync = file.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(h) = jh {
                let _ = h.join();
            }
            let _ = file_sync.sync_data();
        })
        .await;

        downloaded = written_cursor.load(Ordering::Acquire);
        if !fenced_ok {
            if let Some(err) = w_err.lock().clone() {
                return Err(anyhow!(err));
            }
        }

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

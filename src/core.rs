use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc};

pub const DEFAULT_HTTP_PORT: u16 = 8080;
pub const DEFAULT_TCP_PORT: u16 = 8081;
pub const DEFAULT_DISCOVER_PORT: u16 = 8082;
pub const DEFAULT_UDP_AUDIO_PORT: u16 = 8083;
pub const DEFAULT_MIC_PORT: u16 = 8084;
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_REPO: &str = "Hermon803/lan-toolbox";

pub const CHUNK_FRAMES: usize = 128; // 48kHz 下约 2.67ms/帧，降低采集端延迟
pub const MAX_WS_QUEUE: usize = 12;
pub const MAX_TCP_QUEUE: usize = 12; // ~32ms 有界队列，满则丢旧帧防堆积
pub const MAX_CLIPBOARD_HISTORY: usize = 30;
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 20 * 1024 * 1024; // 剪贴板截图上限 20MB
pub const MAX_CLIPBOARD_IMAGE_HISTORY: usize = 8; // 内存最多缓存 8 张截图
pub const DISK_RESERVE_BYTES: u64 = 200 * 1024 * 1024; // 预留 200MB 安全空间
pub const UPLOAD_IO_BUF: usize = 1024 * 1024; // 1MB 分块异步写盘缓冲
pub const DOWNLOAD_IO_BUF: usize = 1024 * 1024; // 1MB 流式发送缓冲

pub const MAGIC: &[u8; 4] = b"LAUD";
pub const UDP_AUDIO_MAGIC: &[u8; 4] = b"LAU2";
pub const MIC_MAGIC: &[u8; 4] = b"LMIC";
pub const DISCOVER_REQ: &[u8] = b"LAUD_DISCOVER";
pub const UDP_SUB_F32: &[u8] = b"LAUD_SUB:32F";
pub const UDP_SUB_I16: &[u8] = b"LAUD_SUB:16I";
pub const UDP_UNSUB: &[u8] = b"LAUD_UNSUB";
pub const MIC_STOP: &[u8] = b"LMIC_STOP";
pub const ENC_PCM_INT16: u16 = 1;
pub const ENC_PCM_FLOAT32: u16 = 3;
pub const UDP_MAX_PCM_BYTES: usize = 1024; // 保证 UDP 整包 ≤ 1040B，远低于 1500 MTU 杜绝分片
pub const UDP_SUB_TTL: Duration = Duration::from_secs(5);

pub fn now_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn get_app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn get_shared_dir(app_dir: &Path) -> PathBuf {
    let dir = app_dir.join("SharedFiles");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn get_hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "LAN-PC".to_string())
}

pub fn ip_priority(ip: &str) -> (u8, String) {
    if ip.starts_with("192.168.") {
        return (0, ip.to_string());
    }
    if ip.starts_with("10.") {
        return (1, ip.to_string());
    }
    if let Some(rest) = ip.strip_prefix("172.")
        && let Some(second) = rest.split('.').next()
        && let Ok(n) = second.parse::<u8>()
        && (16..=31).contains(&n)
    {
        return (2, ip.to_string());
    }
    if ip.starts_with("198.18.") || ip.starts_with("198.19.") || ip.starts_with("2.0.") {
        return (9, ip.to_string());
    }
    (5, ip.to_string())
}

pub fn get_all_ipv4() -> Vec<String> {
    let mut ips = HashSet::new();
    if let Ok(ifaces) = local_ip_address::list_afinet_netifas() {
        for (_, ip) in ifaces {
            if let std::net::IpAddr::V4(v4) = ip {
                let s = v4.to_string();
                if !v4.is_loopback() && !s.starts_with("169.254.") && !v4.is_unspecified() {
                    ips.insert(s);
                }
            }
        }
    }
    if let Ok(std::net::IpAddr::V4(v4)) = local_ip_address::local_ip() {
        let s = v4.to_string();
        if !v4.is_loopback() && !s.starts_with("169.254.") && !v4.is_unspecified() {
            ips.insert(s);
        }
    }
    let mut list: Vec<String> = ips.into_iter().collect();
    list.sort_by_key(|ip| ip_priority(ip));
    list
}

pub fn get_primary_ip() -> String {
    get_all_ipv4()
        .into_iter()
        .next()
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

pub fn sanitize_filename(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("file");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                || (c as u32) < 0x20
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == ' ' || c == '.');
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn unique_dest_path(dir: &Path, orig_name: &str) -> (String, PathBuf) {
    let mut stored_name = orig_name.to_string();
    let mut dest = dir.join(&stored_name);
    let path_obj = Path::new(orig_name);
    let stem = path_obj
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(orig_name)
        .to_string();
    let suffix = path_obj
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| format!(".{s}"))
        .unwrap_or_default();

    let mut counter = 1u32;
    while dest.exists() {
        stored_name = format!("{stem}_{counter}{suffix}");
        dest = dir.join(&stored_name);
        counter += 1;
    }
    (stored_name, dest)
}

pub fn encode_content_disposition(filename: &str) -> String {
    use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
    const RFC5987: &AsciiSet = &CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'%')
        .add(b'\'')
        .add(b'(')
        .add(b')')
        .add(b'*')
        .add(b',')
        .add(b'/')
        .add(b':')
        .add(b';')
        .add(b'<')
        .add(b'=')
        .add(b'>')
        .add(b'?')
        .add(b'@')
        .add(b'[')
        .add(b'\\')
        .add(b']')
        .add(b'{')
        .add(b'}');
    let encoded = utf8_percent_encode(filename, RFC5987).to_string();
    format!("attachment; filename*=UTF-8''{encoded}")
}

pub fn parse_version(tag: &str) -> [u32; 4] {
    let mut out = [0u32; 4];
    let mut idx = 0usize;
    let mut cur = String::new();
    for ch in tag.chars() {
        if ch.is_ascii_digit() {
            cur.push(ch);
        } else if !cur.is_empty() {
            if idx < 4 {
                out[idx] = cur.parse::<u32>().unwrap_or(0);
                idx += 1;
            }
            cur.clear();
        }
    }
    if !cur.is_empty() && idx < 4 {
        out[idx] = cur.parse::<u32>().unwrap_or(0);
    }
    out
}

pub fn find_free_port(preferred: u16, max_tries: u16) -> Result<u16, String> {
    let end = preferred.saturating_add(max_tries);
    for port in preferred..end {
        if TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)).is_ok() {
            return Ok(port);
        }
    }
    Err(format!(
        "无法在 {preferred}-{} 范围内找到可用端口",
        end.saturating_sub(1)
    ))
}

pub fn normalize_clipboard_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in hash {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn sha256_text_hex(text: &str) -> String {
    let norm = normalize_clipboard_text(text);
    sha256_hex(norm.as_bytes())
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn make_secure_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

pub fn generate_pairing_code() -> String {
    // Rejection sampling avoids modulo bias over u32 -> 0..1_000_000
    const LIMIT: u32 = (u32::MAX / 1_000_000) * 1_000_000;
    loop {
        let u = uuid::Uuid::new_v4();
        let b = u.as_bytes();
        let val = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if val < LIMIT {
            return format!("{:06}", val % 1_000_000);
        }
    }
}

pub fn is_safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn is_allowed_update_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://github.com/")
        || trimmed.starts_with("https://objects.githubusercontent.com/")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UdpAudioEncoding {
    Float32,
    Int16,
}

impl UdpAudioEncoding {
    pub fn code(self) -> u16 {
        match self {
            Self::Int16 => ENC_PCM_INT16,
            Self::Float32 => ENC_PCM_FLOAT32,
        }
    }

    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::Int16 => 2,
            Self::Float32 => 4,
        }
    }
}

/// 将交错 PCM 载荷按采样帧边界切分为 ≤ `UDP_MAX_PCM_BYTES` 的 `LAU2` 数据报。
/// 16 字节头（小端序）：magic(4) + seq(u32) + sampleRate(u32) + channels(u16) + encoding(u16)。
pub fn build_udp_audio_packets(
    seq_start: u32,
    sample_rate: u32,
    channels: u16,
    encoding: UdpAudioEncoding,
    payload: &[u8],
) -> (Vec<Vec<u8>>, u32) {
    let ch = channels.max(1) as usize;
    let frame_bytes = (ch * encoding.bytes_per_sample()).max(1);
    let max_frames = (UDP_MAX_PCM_BYTES / frame_bytes).max(1);
    let chunk_size = max_frames * frame_bytes;
    let enc_code = encoding.code();

    let mut out = Vec::with_capacity(payload.len().div_ceil(chunk_size));
    let mut seq = seq_start;
    for chunk in payload.chunks(chunk_size) {
        if chunk.is_empty() {
            continue;
        }
        let mut pkt = Vec::with_capacity(16 + chunk.len());
        pkt.extend_from_slice(UDP_AUDIO_MAGIC);
        pkt.extend_from_slice(&seq.to_le_bytes());
        pkt.extend_from_slice(&sample_rate.to_le_bytes());
        pkt.extend_from_slice(&channels.max(1).to_le_bytes());
        pkt.extend_from_slice(&enc_code.to_le_bytes());
        pkt.extend_from_slice(chunk);
        out.push(pkt);
        seq = seq.wrapping_add(1);
    }
    (out, seq)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedMicPacket<'a> {
    pub seq: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub pcm_i16_le: &'a [u8],
}

/// 解析手机麦克风上行 UDP 数据报（12 字节头：magic="LMIC" + seq(u32) + sampleRate(u16) + channels(u16)）。
pub fn parse_mic_packet(data: &[u8]) -> Option<ParsedMicPacket<'_>> {
    if data.len() < 12 || &data[0..4] != MIC_MAGIC {
        return None;
    }
    let seq = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let sample_rate = u16::from_le_bytes([data[8], data[9]]) as u32;
    let channels = u16::from_le_bytes([data[10], data[11]]);
    if sample_rate < 8000 || sample_rate > 48000 || !(channels == 1 || channels == 2) {
        return None;
    }
    let payload = &data[12..];
    let frame_bytes = (channels as usize) * 2;
    if payload.is_empty() || payload.len() % frame_bytes != 0 || payload.len() > 8192 {
        return None;
    }
    Some(ParsedMicPacket {
        seq,
        sample_rate,
        channels,
        pcm_i16_le: payload,
    })
}

pub fn float32_to_int16_le(raw: &[u8]) -> Vec<u8> {
    let sample_count = raw.len() / 4;
    let mut out = Vec::with_capacity(sample_count * 2);
    for chunk in raw.chunks_exact(4) {
        let s = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let clamped = s.clamp(-1.0, 1.0);
        let q = (clamped * 32767.0).round() as i16;
        out.extend_from_slice(&q.to_le_bytes());
    }
    out
}

#[cfg(test)]
pub fn compute_peak_f32_le(raw: &[u8]) -> f32 {
    let sample_count = raw.len() / 4;
    if sample_count == 0 {
        return 0.0;
    }
    let step = (sample_count / 32).max(1);
    let mut peak = 0.0f32;
    let mut i = 0;
    while i < sample_count {
        let off = i * 4;
        let s = f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]).abs();
        if s > peak {
            peak = s;
        }
        i += step;
    }
    peak.min(1.0)
}

#[cfg(windows)]
pub fn get_disk_free_bytes(path: &Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let mut free_avail = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_avail),
            None,
            None,
        )
    };
    if ok.is_ok() { free_avail } else { 0 }
}

#[cfg(not(windows))]
pub fn get_disk_free_bytes(path: &Path) -> u64 {
    fs2::available_space(path).unwrap_or(0)
}

#[cfg(windows)]
pub fn open_folder_in_explorer(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;

    let mut wide_path: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide_path.push(0);
    let op: Vec<u16> = "open\0".encode_utf16().collect();
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(wide_path.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(not(windows))]
pub fn open_folder_in_explorer(_path: &Path) {}

pub fn make_qr_svg(url: &str) -> String {
    use qrcode::render::svg;
    use qrcode::QrCode;

    let Ok(code) = QrCode::new(url.as_bytes()) else {
        return String::new();
    };
    code.render::<svg::Color>()
        .min_dimensions(200, 200)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .quiet_zone(true)
        .build()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedFile {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing)]
    pub stored_name: String,
    pub size: u64,
    pub source: String,
    pub created_at: f64,
    #[serde(rename = "isDir", default)]
    pub is_dir: bool,
    #[serde(rename = "fileCount", default)]
    pub file_count: u64,
    #[serde(rename = "totalBytes", default)]
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardItem {
    pub id: String,
    pub text: String,
    pub source: String,
    pub created_at: f64,
    pub kind: String, // "text" | "image"
    pub mime: String, // "text/plain;charset=utf-8" | "image/png"
    #[serde(rename = "contentHash")]
    pub content_hash: String,
    #[serde(rename = "originDeviceId")]
    pub origin_device_id: String,
    #[serde(rename = "imageId", skip_serializing_if = "Option::is_none")]
    pub image_id: Option<String>,
    #[serde(rename = "imageSize", skip_serializing_if = "Option::is_none")]
    pub image_size: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceInfo {
    pub index: usize,
    pub name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioStatus {
    pub enabled: bool,
    pub running: bool,
    pub device_index: Option<usize>,
    pub device_name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub peak: f32,
    pub app_clients: usize,
    pub udp_clients: usize,
    pub web_audio_clients: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MicOutputDeviceInfo {
    pub index: usize,
    pub name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub is_default: bool,
    pub is_virtual_cable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MicStatus {
    pub enabled: bool,
    pub running: bool,
    pub receiving: bool,
    pub device_index: Option<usize>,
    pub device_name: String,
    pub is_virtual_cable: bool,
    pub sample_rate: u32,
    pub channels: u16,
    pub peak: f32,
    pub source_ip: Option<String>,
    pub packets_received: u64,
    pub packets_lost: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveTransferView {
    pub id: String,
    pub name: String,
    pub direction: String, // "upload" | "download"
    pub transferred: u64,
    pub total: u64,
    pub bps: u64,
}

#[derive(Debug)]
pub struct TransferHandle {
    pub id: String,
    pub name: String,
    pub direction: &'static str,
    pub total: u64,
    pub transferred: AtomicU64,
    pub last_bytes: AtomicU64,
    pub bps: AtomicU64,
}

#[derive(Clone, Copy)]
struct UdpAudioSub {
    encoding: UdpAudioEncoding,
    last_seen: Instant,
}

#[derive(Clone)]
pub struct AudioClientHub {
    pub tcp_clients: Arc<RwLock<HashMap<u64, mpsc::Sender<Vec<u8>>>>>,
    pub ws_clients: Arc<RwLock<HashMap<u64, mpsc::Sender<Vec<u8>>>>>,
    udp_subs: Arc<RwLock<HashMap<SocketAddr, UdpAudioSub>>>,
    udp_sock: Arc<RwLock<Option<Arc<UdpSocket>>>>,
    udp_seq_f32: Arc<AtomicU32>,
    udp_seq_i16: Arc<AtomicU32>,
    stream_meta: Arc<RwLock<(u32, u16)>>,
    next_id: Arc<AtomicU64>,
}

impl Default for AudioClientHub {
    fn default() -> Self {
        Self {
            tcp_clients: Arc::new(RwLock::new(HashMap::new())),
            ws_clients: Arc::new(RwLock::new(HashMap::new())),
            udp_subs: Arc::new(RwLock::new(HashMap::new())),
            udp_sock: Arc::new(RwLock::new(None)),
            udp_seq_f32: Arc::new(AtomicU32::new(1)),
            udp_seq_i16: Arc::new(AtomicU32::new(1)),
            stream_meta: Arc::new(RwLock::new((48000, 2))),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl AudioClientHub {
    pub fn set_udp_socket(&self, sock: Arc<UdpSocket>) {
        if let Ok(mut guard) = self.udp_sock.write() {
            *guard = Some(sock);
        }
    }

    pub fn set_stream_meta(&self, sample_rate: u32, channels: u16) {
        if let Ok(mut guard) = self.stream_meta.write() {
            *guard = (sample_rate, channels.max(1));
        }
    }

    pub fn upsert_udp_sub(&self, addr: SocketAddr, encoding: UdpAudioEncoding) {
        if let Ok(mut guard) = self.udp_subs.write() {
            guard.insert(
                addr,
                UdpAudioSub {
                    encoding,
                    last_seen: Instant::now(),
                },
            );
        }
    }

    pub fn remove_udp_sub(&self, addr: &SocketAddr) {
        if let Ok(mut guard) = self.udp_subs.write() {
            guard.remove(addr);
        }
    }

    pub fn prune_expired_udp_subs(&self) {
        let now = Instant::now();
        if let Ok(mut guard) = self.udp_subs.write() {
            guard.retain(|_, sub| now.duration_since(sub.last_seen) < UDP_SUB_TTL);
        }
    }

    pub fn add_tcp(&self) -> (u64, mpsc::Receiver<Vec<u8>>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(MAX_TCP_QUEUE);
        if let Ok(mut guard) = self.tcp_clients.write() {
            guard.insert(id, tx);
        }
        (id, rx)
    }

    pub fn remove_tcp(&self, id: u64) {
        if let Ok(mut guard) = self.tcp_clients.write() {
            guard.remove(&id);
        }
    }

    pub fn add_ws(&self) -> (u64, mpsc::Receiver<Vec<u8>>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(MAX_WS_QUEUE);
        if let Ok(mut guard) = self.ws_clients.write() {
            guard.insert(id, tx);
        }
        (id, rx)
    }

    pub fn remove_ws(&self, id: u64) {
        if let Ok(mut guard) = self.ws_clients.write() {
            guard.remove(&id);
        }
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let t = self.tcp_clients.read().map(|m| m.len()).unwrap_or(0);
        let u = self.udp_subs.read().map(|m| m.len()).unwrap_or(0);
        let w = self.ws_clients.read().map(|m| m.len()).unwrap_or(0);
        (t, u, w)
    }

    /// 推送原始 Float32 PCM 给 TCP/UDP 原生端，按需转 Int16 PCM 给 UDP-16i 和网页 WS 端。
    /// UDP 端直接从回调线程发送（无异步排队、MTU 安全切包、无队头阻塞）；TCP/WS 有界队列满则丢弃。
    pub fn fanout_f32(&self, raw_f32: &[u8]) {
        let has_tcp = self.tcp_clients.read().map(|m| !m.is_empty()).unwrap_or(false);
        let has_ws = self.ws_clients.read().map(|m| !m.is_empty()).unwrap_or(false);

        let now = Instant::now();
        let mut udp_f32_targets = Vec::new();
        let mut udp_i16_targets = Vec::new();
        if let Ok(guard) = self.udp_subs.read() {
            for (&addr, sub) in guard.iter() {
                if now.duration_since(sub.last_seen) < UDP_SUB_TTL {
                    match sub.encoding {
                        UdpAudioEncoding::Float32 => udp_f32_targets.push(addr),
                        UdpAudioEncoding::Int16 => udp_i16_targets.push(addr),
                    }
                }
            }
        }

        if has_tcp {
            let pkt = raw_f32.to_vec();
            if let Ok(guard) = self.tcp_clients.read() {
                for tx in guard.values() {
                    let _ = tx.try_send(pkt.clone());
                }
            }
        }

        let need_i16 = has_ws || !udp_i16_targets.is_empty();
        let pcm16 = if need_i16 {
            Some(float32_to_int16_le(raw_f32))
        } else {
            None
        };

        if let Some(ref i16_bytes) = pcm16
            && has_ws
            && let Ok(guard) = self.ws_clients.read()
        {
            for tx in guard.values() {
                let _ = tx.try_send(i16_bytes.clone());
            }
        }

        if !udp_f32_targets.is_empty() || !udp_i16_targets.is_empty() {
            let sock_opt = self.udp_sock.read().ok().and_then(|g| g.clone());
            if let Some(sock) = sock_opt {
                let (sr, ch) = self.stream_meta.read().map(|g| *g).unwrap_or((48000, 2));
                if !udp_f32_targets.is_empty() {
                    let seq_start = self.udp_seq_f32.load(Ordering::Relaxed);
                    let (pkts, next_seq) =
                        build_udp_audio_packets(seq_start, sr, ch, UdpAudioEncoding::Float32, raw_f32);
                    self.udp_seq_f32.store(next_seq, Ordering::Relaxed);
                    for pkt in &pkts {
                        for addr in &udp_f32_targets {
                            let _ = sock.send_to(pkt, addr);
                        }
                    }
                }
                if !udp_i16_targets.is_empty()
                    && let Some(ref i16_bytes) = pcm16
                {
                    let seq_start = self.udp_seq_i16.load(Ordering::Relaxed);
                    let (pkts, next_seq) =
                        build_udp_audio_packets(seq_start, sr, ch, UdpAudioEncoding::Int16, i16_bytes);
                    self.udp_seq_i16.store(next_seq, Ordering::Relaxed);
                    for pkt in &pkts {
                        for addr in &udp_i16_targets {
                            let _ = sock.send_to(pkt, addr);
                        }
                    }
                }
            }
        }
    }
}

pub fn make_short_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..10].to_string()
}

pub fn event_channel() -> broadcast::Sender<String> {
    let (tx, _) = broadcast::channel(128);
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_filename() {
        assert_eq!(sanitize_filename("normal_file.txt"), "normal_file.txt");
        assert_eq!(sanitize_filename("测试文档.pdf"), "测试文档.pdf");
        assert_eq!(sanitize_filename("../../evil:name?.exe"), "evil_name_.exe");
        assert_eq!(sanitize_filename("C:\\Users\\a\\b*c|.zip"), "b_c_.zip");
        assert_eq!(sanitize_filename("   ...  "), "file");
    }

    #[test]
    fn test_parse_version() {
        assert!(parse_version("v1.0.1") > parse_version("1.0.0"));
        assert!(parse_version("v2.0.0") > parse_version("v1.9.9"));
        assert_eq!(parse_version("v2.0"), parse_version("2.0.0"));
    }

    #[test]
    fn test_ip_priority() {
        let mut ips = vec![
            "198.18.0.1",
            "2.0.0.1",
            "172.23.64.1",
            "10.168.3.110",
            "192.168.1.20",
        ];
        ips.sort_by_key(|ip| ip_priority(ip));
        assert_eq!(ips[0], "192.168.1.20");
        assert_eq!(ips[1], "10.168.3.110");
        assert_eq!(ips[2], "172.23.64.1");
        assert_eq!(ips[4], "2.0.0.1");
    }

    #[test]
    fn test_allowed_update_url() {
        assert!(is_allowed_update_url("https://github.com/Hermon803/lan-toolbox/releases/download/v2.0.0/LanToolbox.exe"));
        assert!(is_allowed_update_url("https://objects.githubusercontent.com/abc/LanToolbox.exe"));
        assert!(!is_allowed_update_url("http://github.com/foo/bar.exe"));
        assert!(!is_allowed_update_url("https://evil.example.com/github.com/bar.exe"));
    }

    #[test]
    fn test_float32_to_int16_le() {
        let mut bytes = Vec::new();
        for s in [0.0f32, 1.0, -1.0, 2.5, -2.5] {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let pcm16 = float32_to_int16_le(&bytes);
        let vals: Vec<i16> = pcm16
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(vals, vec![0, 32767, -32767, 32767, -32767]);
    }

    #[test]
    fn test_normalize_clipboard_text() {
        assert_eq!(normalize_clipboard_text("a\r\nb\rc\nd"), "a\nb\nc\nd");
    }

    #[test]
    fn test_qr_svg() {
        let svg = make_qr_svg("http://192.168.1.10:8080");
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
    }

    #[test]
    fn test_find_free_port() {
        let port = find_free_port(38180, 20).expect("should find free port");
        assert!(port >= 38180);
    }

    #[test]
    fn test_content_disposition() {
        let hdr = encode_content_disposition("测试 视频 4K.mp4");
        let encoded = hdr
            .strip_prefix("attachment; filename*=UTF-8''")
            .expect("RFC 5987 prefix");
        assert!(encoded.contains(".mp4"));
        assert!(!encoded.contains(' '));
        assert!(encoded.contains("%20"));
    }

    #[test]
    fn test_sha256_and_helpers() {
        assert_eq!(
            sha256_hex(b"hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(sha256_text_hex("a\r\nb\rc"), sha256_text_hex("a\nb\nc"));
        assert!(constant_time_eq("123456", "123456"));
        assert!(!constant_time_eq("123456", "123457"));
        assert!(!constant_time_eq("12345", "123456"));

        let code = generate_pairing_code();
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));

        let tok = make_secure_token();
        assert_eq!(tok.len(), 64);
        assert!(is_safe_id(&tok));
        assert!(!is_safe_id("../evil"));
        assert!(!is_safe_id(""));

        assert_eq!(base64_encode(b"Man"), "TWFu");
        assert_eq!(base64_encode(b"Ma"), "TWE=");
        assert_eq!(base64_encode(b"M"), "TQ==");
    }

    #[test]
    fn test_udp_audio_packet_chunking_mtu_safe() {
        // 256 stereo f32 frames = 2048 bytes -> should split into 2 MTU-safe datagrams (1024B payload each)
        let raw = vec![0u8; 256 * 2 * 4];
        let (pkts, next_seq) =
            build_udp_audio_packets(10, 48000, 2, UdpAudioEncoding::Float32, &raw);
        assert_eq!(pkts.len(), 2);
        assert_eq!(next_seq, 12);
        for (i, p) in pkts.iter().enumerate() {
            assert_eq!(&p[0..4], UDP_AUDIO_MAGIC);
            let seq = u32::from_le_bytes([p[4], p[5], p[6], p[7]]);
            assert_eq!(seq, 10 + i as u32);
            assert_eq!(u32::from_le_bytes([p[8], p[9], p[10], p[11]]), 48000);
            assert_eq!(u16::from_le_bytes([p[12], p[13]]), 2);
            assert_eq!(u16::from_le_bytes([p[14], p[15]]), ENC_PCM_FLOAT32);
            assert!(p.len() <= 16 + UDP_MAX_PCM_BYTES);
            assert_eq!((p.len() - 16) % 8, 0);
        }

        // 256 stereo i16 frames = 1024 bytes -> fits in a single datagram
        let raw16 = vec![0u8; 256 * 2 * 2];
        let (pkts16, next16) =
            build_udp_audio_packets(1, 48000, 2, UdpAudioEncoding::Int16, &raw16);
        assert_eq!(pkts16.len(), 1);
        assert_eq!(next16, 2);
        assert_eq!(pkts16[0].len(), 16 + 1024);
        assert_eq!(u16::from_le_bytes([pkts16[0][14], pkts16[0][15]]), ENC_PCM_INT16);
    }

    #[test]
    fn test_parse_mic_packet() {
        let mut pkt = Vec::new();
        pkt.extend_from_slice(MIC_MAGIC);
        pkt.extend_from_slice(&42u32.to_le_bytes());
        pkt.extend_from_slice(&48000u16.to_le_bytes());
        pkt.extend_from_slice(&1u16.to_le_bytes());
        pkt.extend_from_slice(&[0u8; 512]);
        let parsed = parse_mic_packet(&pkt).expect("valid mic packet");
        assert_eq!(parsed.seq, 42);
        assert_eq!(parsed.sample_rate, 48000);
        assert_eq!(parsed.channels, 1);
        assert_eq!(parsed.pcm_i16_le.len(), 512);

        // Wrong magic or unaligned payload rejected
        assert!(parse_mic_packet(b"BAD!1234567890").is_none());
        let mut bad = pkt.clone();
        bad.push(0);
        assert!(parse_mic_packet(&bad).is_none());
    }
}

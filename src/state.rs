use crate::audio::AudioEngine;
use crate::core::{
    ActiveTransferView, AudioClientHub, ClipboardItem, MAX_CLIPBOARD_HISTORY,
    MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_IMAGE_HISTORY, SharedFile, TransferHandle,
    event_channel, make_qr_svg, make_short_id, normalize_clipboard_text, now_unix_secs,
    sha256_hex, sha256_text_hex,
};
use crate::mic::MicReceiverEngine;
use crate::peers::PeerManager;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

const CLIP_ECHO_TTL: Duration = Duration::from_secs(5);

pub struct AppState {
    pub data_dir: PathBuf,
    pub device_id: String,
    pub hostname: String,
    pub http_port: u16,
    pub tcp_port: u16,
    pub discover_port: u16,
    pub udp_audio_port: u16,
    pub mic_port: u16,
    pub shared_dir: PathBuf,

    pub events_tx: broadcast::Sender<String>,
    pub audio_hub: AudioClientHub,
    pub audio: Arc<AudioEngine>,
    pub mic: Arc<MicReceiverEngine>,
    pub peers: Arc<PeerManager>,

    pub files: RwLock<HashMap<String, SharedFile>>,
    pub clipboard: Mutex<Vec<ClipboardItem>>,
    pub clip_images: Mutex<HashMap<String, Vec<u8>>>,
    pub clip_image_order: Mutex<VecDeque<String>>,
    pub last_clip: Mutex<String>,
    pub recent_clip_hashes: Mutex<HashMap<String, Instant>>,

    // 缓存二维码避免 /api/info 重复生成
    pub qr_cache: Mutex<HashMap<String, String>>,

    // 实时传输速率统计
    pub upload_bytes_accum: AtomicU64,
    pub download_bytes_accum: AtomicU64,
    pub active_transfers: RwLock<HashMap<String, Arc<TransferHandle>>>,

    pub stop_flag: AtomicBool,
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        data_dir: PathBuf,
        hostname: String,
        http_port: u16,
        tcp_port: u16,
        discover_port: u16,
        udp_audio_port: u16,
        mic_port: u16,
        shared_dir: PathBuf,
        audio_hub: AudioClientHub,
        audio: Arc<AudioEngine>,
        mic: Arc<MicReceiverEngine>,
    ) -> Arc<Self> {
        let events_tx = event_channel();
        let peers = PeerManager::load_or_init(
            &data_dir,
            hostname.clone(),
            http_port,
            tcp_port,
            events_tx.clone(),
        );
        let device_id = peers.device_id.clone();

        let state = Arc::new(Self {
            data_dir,
            device_id,
            hostname,
            http_port,
            tcp_port,
            discover_port,
            udp_audio_port,
            mic_port,
            shared_dir,
            events_tx,
            audio_hub,
            audio,
            mic,
            peers,
            files: RwLock::new(HashMap::new()),
            clipboard: Mutex::new(Vec::new()),
            clip_images: Mutex::new(HashMap::new()),
            clip_image_order: Mutex::new(VecDeque::new()),
            last_clip: Mutex::new(String::new()),
            recent_clip_hashes: Mutex::new(HashMap::new()),
            qr_cache: Mutex::new(HashMap::new()),
            upload_bytes_accum: AtomicU64::new(0),
            download_bytes_accum: AtomicU64::new(0),
            active_transfers: RwLock::new(HashMap::new()),
            stop_flag: AtomicBool::new(false),
        });
        state.load_existing_files();
        state
    }

    pub fn load_existing_files(&self) {
        let Ok(entries) = std::fs::read_dir(&self.shared_dir) else {
            return;
        };
        let mut loaded = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // 忽略未完成的临时上传文件与目录
            if name.ends_with(".part") || name.ends_with(".part_dir") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let created_at = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or_else(now_unix_secs);

            if meta.is_file() {
                let len = meta.len();
                loaded.push(SharedFile {
                    id: make_short_id(),
                    name: name.to_string(),
                    stored_name: name.to_string(),
                    size: len,
                    source: "pc".to_string(),
                    created_at,
                    is_dir: false,
                    file_count: 1,
                    total_bytes: len,
                });
            } else if meta.is_dir() {
                let stats = crate::folder_stream::scan_folder_stats(&path);
                loaded.push(SharedFile {
                    id: make_short_id(),
                    name: name.to_string(),
                    stored_name: name.to_string(),
                    size: stats.total_bytes,
                    source: "pc".to_string(),
                    created_at,
                    is_dir: true,
                    file_count: stats.file_count,
                    total_bytes: stats.total_bytes,
                });
            }
        }
        if let Ok(mut map) = self.files.write() {
            for f in loaded {
                map.insert(f.id.clone(), f);
            }
        }
    }

    pub fn broadcast(&self, payload: &Value) {
        if self.events_tx.receiver_count() == 0 {
            return;
        }
        if let Ok(text) = serde_json::to_string(payload) {
            let _ = self.events_tx.send(text);
        }
    }

    pub fn get_qr_svg(&self, url: &str) -> String {
        if let Ok(cache) = self.qr_cache.lock()
            && let Some(svg) = cache.get(url)
        {
            return svg.clone();
        }
        let svg = make_qr_svg(url);
        if let Ok(mut cache) = self.qr_cache.lock() {
            if cache.len() > 16 {
                cache.clear();
            }
            cache.insert(url.to_string(), svg.clone());
        }
        svg
    }

    pub fn mark_recent_clip_hash(&self, hash: &str) {
        if let Ok(mut map) = self.recent_clip_hashes.lock() {
            let now = Instant::now();
            map.retain(|_, t| now.duration_since(*t) < CLIP_ECHO_TTL);
            map.insert(hash.to_string(), now);
        }
    }

    pub fn is_recent_clip_hash(&self, hash: &str) -> bool {
        if let Ok(mut map) = self.recent_clip_hashes.lock() {
            let now = Instant::now();
            map.retain(|_, t| now.duration_since(*t) < CLIP_ECHO_TTL);
            return map.contains_key(hash);
        }
        false
    }

    pub fn add_clipboard_text(
        &self,
        raw_text: &str,
        source: &str,
        origin_device_id: &str,
        write_system: bool,
    ) -> Option<ClipboardItem> {
        let text = normalize_clipboard_text(raw_text);
        if text.is_empty() {
            return None;
        }
        let hash = sha256_text_hex(&text);
        let item = {
            let mut history = self.clipboard.lock().ok()?;
            if history
                .first()
                .is_some_and(|first| first.kind == "text" && first.content_hash == hash)
            {
                return None;
            }
            if let Ok(mut last) = self.last_clip.lock() {
                *last = text.clone();
            }
            let item = ClipboardItem {
                id: make_short_id(),
                text: text.clone(),
                source: source.to_string(),
                created_at: now_unix_secs(),
                kind: "text".to_string(),
                mime: "text/plain;charset=utf-8".to_string(),
                content_hash: hash.clone(),
                origin_device_id: origin_device_id.to_string(),
                image_id: None,
                image_size: None,
            };
            history.insert(0, item.clone());
            self.trim_clipboard_history_locked(&mut history);
            item
        };
        if write_system {
            self.mark_recent_clip_hash(&hash);
            crate::clipboard::write_system_clipboard(&text);
        }
        Some(item)
    }

    pub fn add_clipboard_image(
        &self,
        png_bytes: Vec<u8>,
        source: &str,
        origin_device_id: &str,
        write_system: bool,
    ) -> Option<ClipboardItem> {
        if png_bytes.is_empty() || png_bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
            return None;
        }
        let hash = sha256_hex(&png_bytes);
        let (item, should_write) = {
            let mut history = self.clipboard.lock().ok()?;
            if history
                .first()
                .is_some_and(|first| first.kind == "image" && first.content_hash == hash)
            {
                return None;
            }
            let id = make_short_id();
            let size = png_bytes.len();
            if let (Ok(mut imgs), Ok(mut order)) =
                (self.clip_images.lock(), self.clip_image_order.lock())
            {
                imgs.insert(id.clone(), png_bytes.clone());
                order.push_back(id.clone());
                while order.len() > MAX_CLIPBOARD_IMAGE_HISTORY {
                    if let Some(old_id) = order.pop_front() {
                        imgs.remove(&old_id);
                    }
                }
            }
            let item = ClipboardItem {
                id: id.clone(),
                text: String::new(),
                source: source.to_string(),
                created_at: now_unix_secs(),
                kind: "image".to_string(),
                mime: "image/png".to_string(),
                content_hash: hash.clone(),
                origin_device_id: origin_device_id.to_string(),
                image_id: Some(id),
                image_size: Some(size),
            };
            history.insert(0, item.clone());
            self.trim_clipboard_history_locked(&mut history);
            (item, write_system)
        };
        if should_write {
            self.mark_recent_clip_hash(&hash);
            let _ = crate::clipboard::write_system_clipboard_image(&png_bytes);
        }
        Some(item)
    }

    fn trim_clipboard_history_locked(&self, history: &mut Vec<ClipboardItem>) {
        if history.len() <= MAX_CLIPBOARD_HISTORY {
            return;
        }
        let dropped: Vec<ClipboardItem> = history.drain(MAX_CLIPBOARD_HISTORY..).collect();
        if let (Ok(mut imgs), Ok(mut order)) =
            (self.clip_images.lock(), self.clip_image_order.lock())
        {
            for d in dropped {
                if let Some(img_id) = d.image_id {
                    imgs.remove(&img_id);
                    order.retain(|x| x != &img_id);
                }
            }
        }
    }

    pub fn clear_clipboard(&self) {
        if let Ok(mut v) = self.clipboard.lock() {
            v.clear();
        }
        if let Ok(mut imgs) = self.clip_images.lock() {
            imgs.clear();
        }
        if let Ok(mut order) = self.clip_image_order.lock() {
            order.clear();
        }
    }

    pub fn get_clipboard_image(&self, id: &str) -> Option<Vec<u8>> {
        self.clip_images.lock().ok()?.get(id).cloned()
    }

    pub fn on_local_clipboard_text(&self, raw_text: &str) {
        let norm = normalize_clipboard_text(raw_text);
        if norm.is_empty() {
            return;
        }
        let hash = sha256_text_hex(&norm);
        if self.is_recent_clip_hash(&hash) {
            return;
        }
        if let Some(item) = self.add_clipboard_text(&norm, "pc", &self.device_id, false) {
            self.broadcast(&json!({ "type": "clipboard", "item": item }));
            self.peers.forward_clipboard_spawn(item, None);
        }
    }

    pub fn on_local_clipboard_image(&self, png_bytes: Vec<u8>) {
        if png_bytes.is_empty() || png_bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
            return;
        }
        let hash = sha256_hex(&png_bytes);
        if self.is_recent_clip_hash(&hash) {
            return;
        }
        if let Some(item) =
            self.add_clipboard_image(png_bytes.clone(), "pc", &self.device_id, false)
        {
            self.broadcast(&json!({ "type": "clipboard", "item": item }));
            self.peers.forward_clipboard_spawn(item, Some(png_bytes));
        }
    }

    pub fn start_transfer(
        &self,
        id: String,
        name: String,
        direction: &'static str,
        total: u64,
    ) -> Arc<TransferHandle> {
        let handle = Arc::new(TransferHandle {
            id: id.clone(),
            name,
            direction,
            total,
            transferred: AtomicU64::new(0),
            last_bytes: AtomicU64::new(0),
            bps: AtomicU64::new(0),
        });
        if let Ok(mut map) = self.active_transfers.write() {
            map.insert(id, Arc::clone(&handle));
        }
        handle
    }

    pub fn finish_transfer(&self, id: &str) {
        if let Ok(mut map) = self.active_transfers.write() {
            map.remove(id);
        }
    }

    pub fn record_upload_bytes(&self, handle: &TransferHandle, n: u64) {
        self.upload_bytes_accum.fetch_add(n, Ordering::Relaxed);
        handle.transferred.fetch_add(n, Ordering::Relaxed);
    }

    pub fn record_download_bytes(&self, handle: &TransferHandle, n: u64) {
        self.download_bytes_accum.fetch_add(n, Ordering::Relaxed);
        handle.transferred.fetch_add(n, Ordering::Relaxed);
    }

    pub fn snapshot_transfers(&self, dt_secs: f64) -> (u64, u64, Vec<ActiveTransferView>) {
        let up_bytes = self.upload_bytes_accum.swap(0, Ordering::Relaxed);
        let down_bytes = self.download_bytes_accum.swap(0, Ordering::Relaxed);
        let up_bps = ((up_bytes as f64) / dt_secs).round() as u64;
        let down_bps = ((down_bytes as f64) / dt_secs).round() as u64;

        let mut active = Vec::new();
        if let Ok(map) = self.active_transfers.read() {
            for h in map.values() {
                let cur = h.transferred.load(Ordering::Relaxed);
                let prev = h.last_bytes.swap(cur, Ordering::Relaxed);
                let delta = cur.saturating_sub(prev);
                let inst_bps = ((delta as f64) / dt_secs).round() as u64;
                let old_bps = h.bps.load(Ordering::Relaxed);
                let smooth_bps = if old_bps > 0 && inst_bps > 0 {
                    ((old_bps as f64) * 0.45 + (inst_bps as f64) * 0.55).round() as u64
                } else {
                    inst_bps
                };
                h.bps.store(smooth_bps, Ordering::Relaxed);
                active.push(ActiveTransferView {
                    id: h.id.clone(),
                    name: h.name.clone(),
                    direction: h.direction.to_string(),
                    transferred: cur,
                    total: h.total,
                    bps: smooth_bps,
                });
            }
        }
        (up_bps, down_bps, active)
    }

    pub fn request_stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.audio.stop();
        self.mic.stop();
    }

    pub fn is_stopping(&self) -> bool {
        self.stop_flag.load(Ordering::Relaxed)
    }
}

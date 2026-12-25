use crate::audio::AudioEngine;
use crate::core::{
    ActiveTransferView, AudioClientHub, ClipboardItem, MAX_CLIPBOARD_HISTORY, SharedFile,
    TransferHandle, event_channel, make_qr_svg, make_short_id, normalize_clipboard_text,
    now_unix_secs,
};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::broadcast;

pub struct AppState {
    pub hostname: String,
    pub http_port: u16,
    pub tcp_port: u16,
    pub discover_port: u16,
    pub shared_dir: PathBuf,

    pub events_tx: broadcast::Sender<String>,
    pub audio_hub: AudioClientHub,
    pub audio: Arc<AudioEngine>,

    pub files: RwLock<HashMap<String, SharedFile>>,
    pub clipboard: Mutex<Vec<ClipboardItem>>,
    pub last_clip: Mutex<String>,

    // 缓存二维码避免 /api/info 重复生成
    pub qr_cache: Mutex<HashMap<String, String>>,

    // 实时传输速率统计
    pub upload_bytes_accum: AtomicU64,
    pub download_bytes_accum: AtomicU64,
    pub active_transfers: RwLock<HashMap<String, Arc<TransferHandle>>>,

    pub stop_flag: AtomicBool,
}

impl AppState {
    pub fn new(
        hostname: String,
        http_port: u16,
        tcp_port: u16,
        discover_port: u16,
        shared_dir: PathBuf,
        audio_hub: AudioClientHub,
        audio: Arc<AudioEngine>,
    ) -> Arc<Self> {
        let state = Arc::new(Self {
            hostname,
            http_port,
            tcp_port,
            discover_port,
            shared_dir,
            events_tx: event_channel(),
            audio_hub,
            audio,
            files: RwLock::new(HashMap::new()),
            clipboard: Mutex::new(Vec::new()),
            last_clip: Mutex::new(String::new()),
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
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // 忽略未完成的临时上传文件
            if name.ends_with(".part") {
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
            loaded.push(SharedFile {
                id: make_short_id(),
                name: name.to_string(),
                stored_name: name.to_string(),
                size: meta.len(),
                source: "pc".to_string(),
                created_at,
            });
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

    pub fn add_clipboard_item(
        &self,
        raw_text: &str,
        source: &str,
        write_system: bool,
    ) -> Option<ClipboardItem> {
        let text = normalize_clipboard_text(raw_text);
        if text.is_empty() {
            return None;
        }
        let item = {
            let mut history = self.clipboard.lock().ok()?;
            if history.first().is_some_and(|first| first.text == text) {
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
            };
            history.insert(0, item.clone());
            if history.len() > MAX_CLIPBOARD_HISTORY {
                history.truncate(MAX_CLIPBOARD_HISTORY);
            }
            item
        };
        if write_system {
            crate::clipboard::write_system_clipboard(&text);
        }
        Some(item)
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
    }

    pub fn is_stopping(&self) -> bool {
        self.stop_flag.load(Ordering::Relaxed)
    }
}

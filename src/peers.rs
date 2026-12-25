use crate::core::{
    APP_VERSION, ClipboardItem, base64_encode, constant_time_eq, generate_pairing_code,
    make_short_id, now_unix_secs,
};
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc};

pub const PAIR_TTL_SECS: f64 = 120.0;
pub const MAX_PENDING_PAIRS: usize = 10;
pub const MAX_PAIR_ATTEMPTS: u8 = 5;
pub const PEER_ONLINE_WINDOW_SECS: f64 = 25.0;
const MAX_WS_TEXT_FRAME: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    #[default]
    Bidirectional,
    SendOnly,
    ReceiveOnly,
    Paused,
}

impl SyncMode {
    pub fn can_send_clipboard(self) -> bool {
        matches!(self, SyncMode::Bidirectional | SyncMode::SendOnly)
    }

    pub fn can_recv_clipboard(self) -> bool {
        matches!(self, SyncMode::Bidirectional | SyncMode::ReceiveOnly)
    }

    pub fn can_recv_files(self) -> bool {
        !matches!(self, SyncMode::Paused)
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "bidirectional" => Some(SyncMode::Bidirectional),
            "send_only" => Some(SyncMode::SendOnly),
            "receive_only" => Some(SyncMode::ReceiveOnly),
            "paused" => Some(SyncMode::Paused),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedPeers {
    device_id: String,
    #[serde(default)]
    peers: Vec<PersistedPeer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedPeer {
    peer_id: String,
    name: String,
    host: String,
    port: u16,
    #[serde(default)]
    tcp_port: u16,
    #[serde(default)]
    version: String,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    sync_mode: SyncMode,
    #[serde(default)]
    manual: bool,
}

#[derive(Debug, Clone)]
pub struct PeerEntry {
    pub peer_id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub tcp_port: u16,
    pub version: String,
    pub token: Option<String>,
    pub sync_mode: SyncMode,
    pub discovered: bool,
    pub manual: bool,
    pub last_seen: f64,
}

impl PeerEntry {
    fn to_persisted(&self) -> Option<PersistedPeer> {
        if self.token.is_none() && !self.manual {
            return None;
        }
        Some(PersistedPeer {
            peer_id: self.peer_id.clone(),
            name: self.name.clone(),
            host: self.host.clone(),
            port: self.port,
            tcp_port: self.tcp_port,
            version: self.version.clone(),
            token: self.token.clone(),
            sync_mode: self.sync_mode,
            manual: self.manual,
        })
    }

    pub fn to_view(&self, connected: bool, now: f64) -> PeerView {
        let online = connected || (self.last_seen > 0.0 && (now - self.last_seen) <= PEER_ONLINE_WINDOW_SECS);
        PeerView {
            peer_id: self.peer_id.clone(),
            name: self.name.clone(),
            host: self.host.clone(),
            port: self.port,
            tcp_port: self.tcp_port,
            version: self.version.clone(),
            online,
            paired: self.token.is_some(),
            connected,
            sync_mode: self.sync_mode,
            discovered: self.discovered,
            manual: self.manual,
            last_seen: self.last_seen,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerView {
    pub peer_id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub tcp_port: u16,
    pub version: String,
    pub online: bool,
    pub paired: bool,
    pub connected: bool,
    pub sync_mode: SyncMode,
    pub discovered: bool,
    pub manual: bool,
    pub last_seen: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfDeviceView {
    pub device_id: String,
    pub name: String,
    pub http_port: u16,
    pub tcp_port: u16,
    pub version: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPairView {
    pub session_id: String,
    pub peer_id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub code: String,
    pub direction: String, // "incoming" | "outgoing"
    pub expires_at: f64,
}

#[derive(Debug, Clone)]
pub struct PendingPair {
    pub session_id: String,
    pub peer_id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub tcp_port: u16,
    pub version: String,
    pub code: String,
    pub direction: &'static str,
    pub expires_at: f64,
    pub attempts: u8,
}

impl PendingPair {
    pub fn to_view(&self) -> PendingPairView {
        // Never expose the expected 6-digit PIN for incoming requests (must be verified out-of-band).
        let exposed_code = if self.direction == "outgoing" {
            self.code.clone()
        } else {
            String::new()
        };
        PendingPairView {
            session_id: self.session_id.clone(),
            peer_id: self.peer_id.clone(),
            name: self.name.clone(),
            host: self.host.clone(),
            port: self.port,
            code: exposed_code,
            direction: self.direction.to_string(),
            expires_at: self.expires_at,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PeerTarget {
    pub peer_id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub token: String,
    pub sync_mode: SyncMode,
}

struct ActiveWsHandle {
    conn_id: u64,
    tx: mpsc::Sender<String>,
}

struct PeerStoreInner {
    peers: HashMap<String, PeerEntry>,
    pending: HashMap<String, PendingPair>,
    active_ws: HashMap<String, ActiveWsHandle>,
    dialing: HashSet<String>,
}

pub struct PeerManager {
    pub device_id: String,
    pub hostname: String,
    pub http_port: u16,
    pub tcp_port: u16,
    peers_file: PathBuf,
    events_tx: broadcast::Sender<String>,
    inner: RwLock<PeerStoreInner>,
    next_conn_id: AtomicU64,
    rt_handle: RwLock<Option<tokio::runtime::Handle>>,
    pub http_client: reqwest::Client,
    pub stream_client: reqwest::Client,
}

impl PeerManager {
    pub fn load_or_init(
        data_dir: &Path,
        hostname: String,
        http_port: u16,
        tcp_port: u16,
        events_tx: broadcast::Sender<String>,
    ) -> Arc<Self> {
        let peers_file = data_dir.join("peers.json");
        let (device_id, persisted_peers) = Self::read_persisted(&peers_file);

        let mut peers = HashMap::new();
        for p in persisted_peers {
            if p.peer_id.is_empty() || p.peer_id == device_id {
                continue;
            }
            peers.insert(
                p.peer_id.clone(),
                PeerEntry {
                    peer_id: p.peer_id,
                    name: p.name,
                    host: p.host,
                    port: p.port,
                    tcp_port: p.tcp_port,
                    version: p.version,
                    token: p.token,
                    sync_mode: p.sync_mode,
                    discovered: false,
                    manual: p.manual,
                    last_seen: 0.0,
                },
            );
        }

        let http_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let stream_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(6))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let mgr = Arc::new(Self {
            device_id,
            hostname,
            http_port,
            tcp_port,
            peers_file,
            events_tx,
            inner: RwLock::new(PeerStoreInner {
                peers,
                pending: HashMap::new(),
                active_ws: HashMap::new(),
                dialing: HashSet::new(),
            }),
            next_conn_id: AtomicU64::new(1),
            rt_handle: RwLock::new(None),
            http_client,
            stream_client,
        });
        mgr.save_persisted();
        mgr
    }

    fn read_persisted(path: &Path) -> (String, Vec<PersistedPeer>) {
        if let Ok(raw) = std::fs::read_to_string(path)
            && let Ok(parsed) = serde_json::from_str::<PersistedPeers>(&raw)
            && !parsed.device_id.trim().is_empty()
        {
            return (parsed.device_id, parsed.peers);
        }
        (uuid::Uuid::new_v4().to_string(), Vec::new())
    }

    pub fn save_persisted(&self) {
        let data = {
            let Ok(guard) = self.inner.read() else {
                return;
            };
            let peers: Vec<PersistedPeer> = guard
                .peers
                .values()
                .filter_map(|p| p.to_persisted())
                .collect();
            PersistedPeers {
                device_id: self.device_id.clone(),
                peers,
            }
        };
        let Ok(json_text) = serde_json::to_string_pretty(&data) else {
            return;
        };
        if let Some(parent) = self.peers_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = self.peers_file.with_extension("json.tmp");
        if std::fs::write(&tmp, json_text.as_bytes()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.peers_file);
        }
    }

    fn emit(&self, payload: &Value) {
        if self.events_tx.receiver_count() == 0 {
            return;
        }
        if let Ok(txt) = serde_json::to_string(payload) {
            let _ = self.events_tx.send(txt);
        }
    }

    pub fn set_runtime_handle(&self, handle: tokio::runtime::Handle) {
        if let Ok(mut g) = self.rt_handle.write() {
            *g = Some(handle);
        }
    }

    pub fn self_device_view(&self) -> SelfDeviceView {
        SelfDeviceView {
            device_id: self.device_id.clone(),
            name: self.hostname.clone(),
            http_port: self.http_port,
            tcp_port: self.tcp_port,
            version: APP_VERSION.to_string(),
        }
    }

    pub fn list_snapshot(&self) -> (SelfDeviceView, Vec<PeerView>, Vec<PendingPairView>) {
        let now = now_unix_secs();
        let mut peers = Vec::new();
        let mut pending = Vec::new();
        if let Ok(mut guard) = self.inner.write() {
            guard.pending.retain(|_, p| p.expires_at > now);
            for entry in guard.peers.values() {
                let connected = guard.active_ws.contains_key(&entry.peer_id);
                peers.push(entry.to_view(connected, now));
            }
            for p in guard.pending.values() {
                pending.push(p.to_view());
            }
        }
        peers.sort_by(|a, b| {
            b.paired
                .cmp(&a.paired)
                .then_with(|| b.online.cmp(&a.online))
                .then_with(|| a.name.cmp(&b.name))
        });
        pending.sort_by(|a, b| a.expires_at.total_cmp(&b.expires_at));
        (self.self_device_view(), peers, pending)
    }

    pub fn get_peer_view(&self, peer_id: &str) -> Option<PeerView> {
        let now = now_unix_secs();
        let guard = self.inner.read().ok()?;
        let entry = guard.peers.get(peer_id)?;
        let connected = guard.active_ws.contains_key(peer_id);
        Some(entry.to_view(connected, now))
    }

    pub fn get_peer_target(&self, peer_id: &str) -> Option<PeerTarget> {
        let guard = self.inner.read().ok()?;
        let entry = guard.peers.get(peer_id)?;
        let token = entry.token.clone()?;
        Some(PeerTarget {
            peer_id: entry.peer_id.clone(),
            name: entry.name.clone(),
            host: entry.host.clone(),
            port: entry.port,
            token,
            sync_mode: entry.sync_mode,
        })
    }

    pub fn record_discovered(
        &self,
        peer_id: String,
        name: String,
        host: String,
        http_port: u16,
        tcp_port: u16,
        version: String,
    ) {
        if peer_id.is_empty() || peer_id == self.device_id || http_port == 0 {
            return;
        }
        let now = now_unix_secs();
        let mut changed = false;
        let mut should_save = false;
        if let Ok(mut guard) = self.inner.write() {
            if let Some(entry) = guard.peers.get_mut(&peer_id) {
                let was_offline = (now - entry.last_seen) > PEER_ONLINE_WINDOW_SECS;
                if entry.host != host || entry.port != http_port || entry.name != name {
                    entry.host = host;
                    entry.port = http_port;
                    if !name.is_empty() {
                        entry.name = name;
                    }
                    changed = true;
                    if entry.token.is_some() || entry.manual {
                        should_save = true;
                    }
                }
                if tcp_port > 0 {
                    entry.tcp_port = tcp_port;
                }
                if !version.is_empty() {
                    entry.version = version;
                }
                entry.discovered = true;
                entry.last_seen = now;
                if was_offline {
                    changed = true;
                }
            } else {
                guard.peers.insert(
                    peer_id.clone(),
                    PeerEntry {
                        peer_id,
                        name: if name.is_empty() {
                            format!("{host}:{http_port}")
                        } else {
                            name
                        },
                        host,
                        port: http_port,
                        tcp_port,
                        version,
                        token: None,
                        sync_mode: SyncMode::Bidirectional,
                        discovered: true,
                        manual: false,
                        last_seen: now,
                    },
                );
                changed = true;
            }
        }
        if should_save {
            self.save_persisted();
        }
        if changed {
            self.emit(&json!({ "type": "peers_updated" }));
        }
    }

    pub fn add_or_update_manual(
        &self,
        peer_id: String,
        name: String,
        host: String,
        port: u16,
        tcp_port: u16,
        version: String,
        probed_online: bool,
    ) -> PeerView {
        let now = now_unix_secs();
        let view = {
            let mut guard = self.inner.write().expect("peer lock");
            // Remove older placeholder manual entry pointing to the same host:port if device_id was learned
            let stale_key = guard.peers.iter().find_map(|(k, v)| {
                if *k != peer_id
                    && v.host == host
                    && v.port == port
                    && v.token.is_none()
                    && k.starts_with("manual-")
                {
                    Some(k.clone())
                } else {
                    None
                }
            });
            if let Some(sk) = stale_key {
                guard.peers.remove(&sk);
            }

            let connected = guard.active_ws.contains_key(&peer_id);
            let entry = guard.peers.entry(peer_id.clone()).or_insert_with(|| PeerEntry {
                peer_id: peer_id.clone(),
                name: name.clone(),
                host: host.clone(),
                port,
                tcp_port,
                version: version.clone(),
                token: None,
                sync_mode: SyncMode::Bidirectional,
                discovered: false,
                manual: true,
                last_seen: if probed_online { now } else { 0.0 },
            });
            entry.host = host;
            entry.port = port;
            if !name.is_empty() {
                entry.name = name;
            }
            if tcp_port > 0 {
                entry.tcp_port = tcp_port;
            }
            if !version.is_empty() {
                entry.version = version;
            }
            entry.manual = true;
            if probed_online {
                entry.last_seen = now;
            }
            entry.to_view(connected, now)
        };
        self.save_persisted();
        self.emit(&json!({ "type": "peers_updated" }));
        view
    }

    pub fn authenticate_token(&self, token: &str) -> Option<(String, SyncMode)> {
        if token.is_empty() {
            return None;
        }
        let guard = self.inner.read().ok()?;
        let mut matched: Option<(String, SyncMode)> = None;
        for entry in guard.peers.values() {
            if let Some(ref saved) = entry.token
                && constant_time_eq(saved, token)
            {
                matched = Some((entry.peer_id.clone(), entry.sync_mode));
            }
        }
        matched
    }

    pub fn touch_peer(&self, peer_id: &str) {
        if let Ok(mut guard) = self.inner.write()
            && let Some(entry) = guard.peers.get_mut(peer_id)
        {
            entry.last_seen = now_unix_secs();
        }
    }

    pub fn create_outgoing_pair(
        &self,
        peer_id: String,
        name: String,
        host: String,
        port: u16,
    ) -> PendingPair {
        let now = now_unix_secs();
        let pair = PendingPair {
            session_id: make_short_id(),
            peer_id,
            name,
            host,
            port,
            tcp_port: 0,
            version: String::new(),
            code: generate_pairing_code(),
            direction: "outgoing",
            expires_at: now + PAIR_TTL_SECS,
            attempts: 0,
        };
        if let Ok(mut guard) = self.inner.write() {
            guard.pending.retain(|_, p| p.expires_at > now);
            while guard.pending.len() >= MAX_PENDING_PAIRS {
                if let Some(k) = guard.pending.keys().next().cloned() {
                    guard.pending.remove(&k);
                } else {
                    break;
                }
            }
            guard.pending.insert(pair.session_id.clone(), pair.clone());
        }
        pair
    }

    pub fn remove_pending_pair(&self, session_id: &str) -> Option<PendingPair> {
        self.inner.write().ok()?.pending.remove(session_id)
    }

    pub fn get_pending_pair(&self, session_id: &str) -> Option<PendingPair> {
        let now = now_unix_secs();
        let mut guard = self.inner.write().ok()?;
        guard.pending.retain(|_, p| p.expires_at > now);
        guard.pending.get(session_id).cloned()
    }

    pub fn record_incoming_pair(
        &self,
        session_id: String,
        peer_id: String,
        name: String,
        host: String,
        port: u16,
        tcp_port: u16,
        version: String,
        code: String,
    ) -> Result<PendingPairView, String> {
        if peer_id.is_empty() || peer_id == self.device_id {
            return Err("无效的对端设备标识".to_string());
        }
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err("配对码必须为 6 位数字".to_string());
        }
        if session_id.is_empty() || session_id.len() > 64 || port == 0 {
            return Err("无效的配对请求参数".to_string());
        }
        let now = now_unix_secs();
        let pair = PendingPair {
            session_id: session_id.clone(),
            peer_id,
            name,
            host,
            port,
            tcp_port,
            version,
            code,
            direction: "incoming",
            expires_at: now + PAIR_TTL_SECS,
            attempts: 0,
        };
        let view = pair.to_view();
        if let Ok(mut guard) = self.inner.write() {
            guard.pending.retain(|_, p| p.expires_at > now);
            if guard.pending.len() >= MAX_PENDING_PAIRS {
                return Err("待处理的配对请求过多，请稍后再试".to_string());
            }
            guard.pending.insert(session_id, pair);
        }
        self.emit(&json!({ "type": "pair_request", "pair": view }));
        self.emit(&json!({ "type": "peers_updated" }));
        Ok(view)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_paired_peer(
        &self,
        peer_id: String,
        name: String,
        host: String,
        port: u16,
        tcp_port: u16,
        version: String,
        token: String,
    ) -> PeerView {
        let now = now_unix_secs();
        let view = {
            let mut guard = self.inner.write().expect("peer lock");
            // Remove any manual stub for the same host:port
            let stale_keys: Vec<String> = guard
                .peers
                .iter()
                .filter_map(|(k, v)| {
                    if *k != peer_id && v.host == host && v.port == port && k.starts_with("manual-")
                    {
                        Some(k.clone())
                    } else {
                        None
                    }
                })
                .collect();
            for sk in stale_keys {
                guard.peers.remove(&sk);
            }

            let connected = guard.active_ws.contains_key(&peer_id);
            let entry = guard.peers.entry(peer_id.clone()).or_insert_with(|| PeerEntry {
                peer_id: peer_id.clone(),
                name: name.clone(),
                host: host.clone(),
                port,
                tcp_port,
                version: version.clone(),
                token: None,
                sync_mode: SyncMode::Bidirectional,
                discovered: false,
                manual: false,
                last_seen: now,
            });
            if !name.is_empty() {
                entry.name = name;
            }
            entry.host = host;
            entry.port = port;
            if tcp_port > 0 {
                entry.tcp_port = tcp_port;
            }
            if !version.is_empty() {
                entry.version = version;
            }
            entry.token = Some(token);
            entry.last_seen = now;
            entry.to_view(connected, now)
        };
        self.save_persisted();
        self.emit(&json!({ "type": "peers_updated" }));
        view
    }

    pub fn verify_incoming_pair_code(
        &self,
        session_id: &str,
        supplied: &str,
    ) -> Result<PendingPair, String> {
        let now = now_unix_secs();
        let mut guard = self.inner.write().map_err(|_| "锁异常".to_string())?;
        guard.pending.retain(|_, p| p.expires_at > now);
        let Some(p) = guard.pending.get_mut(session_id) else {
            return Err("配对请求不存在或已过期".to_string());
        };
        if p.direction != "incoming" {
            return Err("仅接收方可以确认或拒绝配对请求".to_string());
        }
        let code_trimmed = supplied.trim();
        let format_ok = code_trimmed.len() == 6 && code_trimmed.bytes().all(|b| b.is_ascii_digit());
        if format_ok && constant_time_eq(&p.code, code_trimmed) {
            return Ok(p.clone());
        }
        p.attempts = p.attempts.saturating_add(1);
        if p.attempts >= MAX_PAIR_ATTEMPTS {
            guard.pending.remove(session_id);
            return Err("配对码错误次数过多，会话已失效".to_string());
        }
        Err("配对码不正确".to_string())
    }

    pub fn complete_outgoing_pair(
        &self,
        session_id: &str,
        peer_id: String,
        name: String,
        host_fallback: String,
        port: u16,
        tcp_port: u16,
        version: String,
        code: &str,
        accept: bool,
        token: Option<String>,
    ) -> Result<bool, String> {
        let now = now_unix_secs();
        let pending = {
            let mut guard = self.inner.write().map_err(|_| "锁异常".to_string())?;
            guard.pending.retain(|_, p| p.expires_at > now);
            let Some(p) = guard.pending.get_mut(session_id) else {
                return Err("配对会话不存在或已过期".to_string());
            };
            if p.direction != "outgoing" {
                return Err("配对方向不匹配".to_string());
            }
            if !constant_time_eq(&p.code, code.trim()) {
                p.attempts = p.attempts.saturating_add(1);
                if p.attempts >= MAX_PAIR_ATTEMPTS {
                    guard.pending.remove(session_id);
                    return Err("配对码错误次数过多，会话已失效".to_string());
                }
                return Err("配对码不匹配".to_string());
            }
            guard.pending.remove(session_id).expect("checked")
        };

        if !accept {
            self.emit(&json!({
                "type": "pair_resolved",
                "sessionId": session_id,
                "peerId": pending.peer_id,
                "accepted": false,
            }));
            self.emit(&json!({ "type": "peers_updated" }));
            return Ok(false);
        }

        let Some(tok) = token.filter(|t| t.len() >= 32) else {
            return Err("缺少有效的配对令牌".to_string());
        };
        let resolved_host = if pending.host.is_empty() {
            host_fallback
        } else {
            pending.host.clone()
        };
        let resolved_port = if port > 0 { port } else { pending.port };
        let resolved_id = if peer_id.is_empty() {
            pending.peer_id.clone()
        } else {
            peer_id
        };
        self.save_paired_peer(
            resolved_id.clone(),
            if name.is_empty() { pending.name } else { name },
            resolved_host,
            resolved_port,
            tcp_port,
            version,
            tok,
        );
        self.emit(&json!({
            "type": "pair_resolved",
            "sessionId": session_id,
            "peerId": resolved_id,
            "accepted": true,
        }));
        Ok(true)
    }

    pub fn set_sync_mode(&self, peer_id: &str, mode: SyncMode) -> Option<PeerView> {
        let now = now_unix_secs();
        let view = {
            let mut guard = self.inner.write().ok()?;
            let connected = guard.active_ws.contains_key(peer_id);
            let entry = guard.peers.get_mut(peer_id)?;
            entry.sync_mode = mode;
            entry.to_view(connected, now)
        };
        self.save_persisted();
        self.emit(&json!({ "type": "peers_updated" }));
        Some(view)
    }

    pub fn unpair_or_remove(&self, peer_id: &str) -> Option<(PeerTarget, bool)> {
        let (target_opt, removed_completely, ws_tx) = {
            let mut guard = self.inner.write().ok()?;
            let ws_tx = guard.active_ws.remove(peer_id).map(|h| h.tx);
            let Some(entry) = guard.peers.get(peer_id).cloned() else {
                return None;
            };
            let target_opt = entry.token.clone().map(|token| PeerTarget {
                peer_id: entry.peer_id.clone(),
                name: entry.name.clone(),
                host: entry.host.clone(),
                port: entry.port,
                token,
                sync_mode: entry.sync_mode,
            });
            let removed = if entry.discovered {
                if let Some(m) = guard.peers.get_mut(peer_id) {
                    m.token = None;
                    m.manual = false;
                }
                false
            } else {
                guard.peers.remove(peer_id);
                true
            };
            (target_opt, removed, ws_tx)
        };
        if let Some(tx) = ws_tx {
            let _ = tx.try_send(
                json!({ "type": "unpair", "deviceId": self.device_id }).to_string(),
            );
        }
        self.save_persisted();
        self.emit(&json!({ "type": "peers_updated" }));
        target_opt.map(|t| (t, removed_completely))
    }

    pub fn handle_remote_unpair(&self, peer_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.active_ws.remove(peer_id);
            if let Some(entry) = guard.peers.get_mut(peer_id) {
                if entry.discovered {
                    entry.token = None;
                } else {
                    guard.peers.remove(peer_id);
                }
            }
        }
        self.save_persisted();
        self.emit(&json!({ "type": "peers_updated" }));
    }

    pub fn register_ws(&self, peer_id: &str, tx: mpsc::Sender<String>) -> u64 {
        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut guard) = self.inner.write() {
            guard.active_ws.insert(peer_id.to_string(), ActiveWsHandle { conn_id, tx });
            if let Some(entry) = guard.peers.get_mut(peer_id) {
                entry.last_seen = now_unix_secs();
            }
        }
        self.emit(&json!({ "type": "peers_updated" }));
        conn_id
    }

    pub fn unregister_ws(&self, peer_id: &str, conn_id: u64) {
        let mut removed = false;
        if let Ok(mut guard) = self.inner.write()
            && guard
                .active_ws
                .get(peer_id)
                .is_some_and(|h| h.conn_id == conn_id)
        {
            guard.active_ws.remove(peer_id);
            removed = true;
        }
        if removed {
            self.emit(&json!({ "type": "peers_updated" }));
        }
    }

    pub fn mark_dialing(&self, peer_id: &str) -> bool {
        if let Ok(mut guard) = self.inner.write() {
            if guard.active_ws.contains_key(peer_id) || guard.dialing.contains(peer_id) {
                return false;
            }
            guard.dialing.insert(peer_id.to_string());
            return true;
        }
        false
    }

    pub fn unmark_dialing(&self, peer_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.dialing.remove(peer_id);
        }
    }

    pub fn disconnected_paired_peers(&self) -> Vec<PeerTarget> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        guard
            .peers
            .values()
            .filter_map(|p| {
                let token = p.token.clone()?;
                if guard.active_ws.contains_key(&p.peer_id) || guard.dialing.contains(&p.peer_id) {
                    return None;
                }
                Some(PeerTarget {
                    peer_id: p.peer_id.clone(),
                    name: p.name.clone(),
                    host: p.host.clone(),
                    port: p.port,
                    token,
                    sync_mode: p.sync_mode,
                })
            })
            .collect()
    }

    pub fn forward_clipboard_spawn(
        self: &Arc<Self>,
        item: ClipboardItem,
        png_bytes: Option<Vec<u8>>,
    ) {
        let targets: Vec<(PeerTarget, Option<mpsc::Sender<String>>)> = {
            let Ok(guard) = self.inner.read() else {
                return;
            };
            guard
                .peers
                .values()
                .filter_map(|p| {
                    let token = p.token.clone()?;
                    if !p.sync_mode.can_send_clipboard() {
                        return None;
                    }
                    // Anti-loop: never echo back to the origin device
                    if p.peer_id == item.origin_device_id {
                        return None;
                    }
                    let ws_tx = guard.active_ws.get(&p.peer_id).map(|h| h.tx.clone());
                    Some((
                        PeerTarget {
                            peer_id: p.peer_id.clone(),
                            name: p.name.clone(),
                            host: p.host.clone(),
                            port: p.port,
                            token,
                            sync_mode: p.sync_mode,
                        },
                        ws_tx,
                    ))
                })
                .collect()
        };

        if targets.is_empty() {
            return;
        }

        // Clipboard watcher runs on a plain Win32 std::thread with no thread-local Tokio reactor.
        let handle = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.rt_handle.read().ok().and_then(|g| g.clone()));
        let Some(handle) = handle else {
            return;
        };

        let client = self.http_client.clone();
        handle.spawn(async move {
            for (target, ws_tx) in targets {
                if item.kind == "image" {
                    let Some(ref bytes) = png_bytes else {
                        continue;
                    };
                    let url = format!("http://{}:{}/api/peers/incoming/clipboard", target.host, target.port);
                    let _ = client
                        .post(url)
                        .bearer_auth(&target.token)
                        .header("Content-Type", "image/png")
                        .header("X-Origin-Device-Id", &item.origin_device_id)
                        .header("X-Content-Hash", &item.content_hash)
                        .body(bytes.clone())
                        .send()
                        .await;
                } else {
                    let payload = json!({
                        "type": "clipboard",
                        "kind": "text",
                        "text": item.text,
                        "mime": item.mime,
                        "contentHash": item.content_hash,
                        "originDeviceId": item.origin_device_id,
                        "createdAt": item.created_at,
                    });
                    if let Some(tx) = ws_tx
                        && tx.try_send(payload.to_string()).is_ok()
                    {
                        continue;
                    }
                    let url = format!("http://{}:{}/api/peers/incoming/clipboard", target.host, target.port);
                    let _ = client
                        .post(url)
                        .bearer_auth(&target.token)
                        .json(&payload)
                        .send()
                        .await;
                }
            }
        });
    }

    pub fn hello_json(&self, sync_mode: SyncMode) -> String {
        let mode_str = match sync_mode {
            SyncMode::Bidirectional => "bidirectional",
            SyncMode::SendOnly => "send_only",
            SyncMode::ReceiveOnly => "receive_only",
            SyncMode::Paused => "paused",
        };
        json!({
            "type": "hello",
            "deviceId": self.device_id,
            "name": self.hostname,
            "httpPort": self.http_port,
            "tcpPort": self.tcp_port,
            "version": APP_VERSION,
            "syncMode": mode_str,
        })
        .to_string()
    }
}

pub fn parse_host_port(address: &str) -> Option<(String, u16)> {
    let trimmed = address
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let trimmed = trimmed.split('/').next().unwrap_or(trimmed).trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((h, p)) = trimmed.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
        && !h.is_empty()
        && port > 0
    {
        return Some((h.trim_matches(['[', ']']).to_string(), port));
    }
    Some((trimmed.to_string(), crate::core::DEFAULT_HTTP_PORT))
}

pub async fn probe_peer_info(client: &reqwest::Client, host: &str, port: u16) -> Option<Value> {
    let url = format!("http://{host}:{port}/api/info");
    let resp = client.get(url).timeout(Duration::from_secs(3)).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

pub async fn run_peer_ws_connector(state: Arc<AppState>) {
    loop {
        if state.is_stopping() {
            break;
        }
        let targets = state.peers.disconnected_paired_peers();
        for target in targets {
            if state.peers.mark_dialing(&target.peer_id) {
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    let _ = connect_outbound_peer_ws(st.clone(), target.clone()).await;
                    st.peers.unmark_dialing(&target.peer_id);
                });
            }
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

async fn connect_outbound_peer_ws(state: Arc<AppState>, target: PeerTarget) -> Result<(), ()> {
    let addr = format!("{}:{}", target.host, target.port);
    let mut stream = tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(&addr))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    let _ = stream.set_nodelay(true);

    let key = base64_encode(uuid::Uuid::new_v4().as_bytes());
    let req = format!(
        "GET /ws/peer HTTP/1.1\r\n\
Host: {addr}\r\n\
Upgrade: websocket\r\n\
Connection: Upgrade\r\n\
Authorization: Bearer {}\r\n\
Sec-WebSocket-Key: {key}\r\n\
Sec-WebSocket-Version: 13\r\n\r\n",
        target.token
    );
    stream.write_all(req.as_bytes()).await.map_err(|_| ())?;

    let mut hdr_buf = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    loop {
        if hdr_buf.len() > 8192 {
            return Err(());
        }
        let n = tokio::time::timeout(Duration::from_secs(4), stream.read(&mut byte))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        if n == 0 {
            return Err(());
        }
        hdr_buf.push(byte[0]);
        if hdr_buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let hdr_str = String::from_utf8_lossy(&hdr_buf);
    let status_line = hdr_str.lines().next().unwrap_or("");
    if !status_line.contains(" 101 ") {
        return Err(());
    }

    let (mut reader, mut writer) = stream.into_split();
    let (tx, mut rx) = mpsc::channel::<String>(64);
    let (pong_tx, mut pong_rx) = mpsc::channel::<Vec<u8>>(16);
    let conn_id = state.peers.register_ws(&target.peer_id, tx.clone());
    let _ = tx.try_send(state.peers.hello_json(target.sync_mode));

    let write_task = tokio::spawn(async move {
        let mut ping_iv = tokio::time::interval(Duration::from_secs(15));
        ping_iv.tick().await;
        loop {
            tokio::select! {
                Some(text) = rx.recv() => {
                    if write_ws_frame(&mut writer, 0x1, text.as_bytes(), true).await.is_err() {
                        break;
                    }
                }
                Some(pong_payload) = pong_rx.recv() => {
                    if write_ws_frame(&mut writer, 0xA, &pong_payload, true).await.is_err() {
                        break;
                    }
                }
                _ = ping_iv.tick() => {
                    if write_ws_frame(&mut writer, 0x1, b"{\"type\":\"ping\"}", true).await.is_err() {
                        break;
                    }
                }
                else => break,
            }
        }
    });

    while !state.is_stopping() {
        let Some((opcode, payload)) = read_ws_frame(&mut reader).await else {
            break;
        };
        match opcode {
            0x1 => {
                if let Ok(txt) = std::str::from_utf8(&payload) {
                    handle_peer_ws_text(&state, &target.peer_id, txt, &tx);
                }
            }
            0x8 => break, // close
            0x9 => {
                // RFC 6455 §5.5.3: reply to Ping (0x9) with Pong (0xA) echoing payload.
                let _ = pong_tx.try_send(payload);
            }
            _ => {}
        }
    }

    write_task.abort();
    state.peers.unregister_ws(&target.peer_id, conn_id);
    Ok(())
}

pub fn handle_peer_ws_text(
    state: &Arc<AppState>,
    peer_id: &str,
    raw_text: &str,
    reply_tx: &mpsc::Sender<String>,
) {
    state.peers.touch_peer(peer_id);
    let Ok(val) = serde_json::from_str::<Value>(raw_text) else {
        return;
    };
    let msg_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match msg_type {
        "ping" => {
            let _ = reply_tx.try_send("{\"type\":\"pong\"}".to_string());
        }
        "pong" | "hello" => {}
        "unpair" => {
            state.peers.handle_remote_unpair(peer_id);
        }
        "clipboard" => {
            let kind = val.get("kind").and_then(|v| v.as_str()).unwrap_or("text");
            if kind != "text" {
                return;
            }
            let Some(peer_view) = state.peers.get_peer_view(peer_id) else {
                return;
            };
            if !peer_view.sync_mode.can_recv_clipboard() {
                return;
            }
            let Some(text) = val.get("text").and_then(|v| v.as_str()) else {
                return;
            };
            let origin = val
                .get("originDeviceId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(peer_id);
            if origin == state.device_id {
                return;
            }
            if let Some(item) = state.add_clipboard_text(text, "peer", origin, true) {
                state.broadcast(&json!({ "type": "clipboard", "item": item }));
            }
        }
        _ => {}
    }
}

async fn write_ws_frame<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    opcode: u8,
    payload: &[u8],
    masked: bool,
) -> std::io::Result<()> {
    let mut header = Vec::with_capacity(14);
    header.push(0x80 | (opcode & 0x0f));
    let mask_bit = if masked { 0x80 } else { 0 };
    let len = payload.len();
    if len <= 125 {
        header.push(mask_bit | (len as u8));
    } else if len <= 65535 {
        header.push(mask_bit | 126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(mask_bit | 127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }

    writer.write_all(&header).await?;
    if masked {
        let mask_u = uuid::Uuid::new_v4();
        let mask = &mask_u.as_bytes()[0..4];
        writer.write_all(mask).await?;
        let mut buf = Vec::with_capacity(payload.len());
        for (i, &b) in payload.iter().enumerate() {
            buf.push(b ^ mask[i & 3]);
        }
        writer.write_all(&buf).await?;
    } else {
        writer.write_all(payload).await?;
    }
    writer.flush().await
}

async fn read_ws_frame<R: AsyncReadExt + Unpin>(reader: &mut R) -> Option<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 2];
    reader.read_exact(&mut hdr).await.ok()?;
    let opcode = hdr[0] & 0x0f;
    let masked = (hdr[1] & 0x80) != 0;
    let len7 = hdr[1] & 0x7f;
    let payload_len: usize = if len7 <= 125 {
        len7 as usize
    } else if len7 == 126 {
        let mut b = [0u8; 2];
        reader.read_exact(&mut b).await.ok()?;
        u16::from_be_bytes(b) as usize
    } else {
        let mut b = [0u8; 8];
        reader.read_exact(&mut b).await.ok()?;
        u64::from_be_bytes(b) as usize
    };
    if payload_len > MAX_WS_TEXT_FRAME {
        return None;
    }
    let mask = if masked {
        let mut m = [0u8; 4];
        reader.read_exact(&mut m).await.ok()?;
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0u8; payload_len];
    if payload_len > 0 {
        reader.read_exact(&mut payload).await.ok()?;
    }
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i & 3];
        }
    }
    Some((opcode, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::make_secure_token;

    #[test]
    fn test_sync_mode_rules() {
        assert!(SyncMode::Bidirectional.can_send_clipboard());
        assert!(SyncMode::Bidirectional.can_recv_clipboard());
        assert!(SyncMode::Bidirectional.can_recv_files());

        assert!(SyncMode::SendOnly.can_send_clipboard());
        assert!(!SyncMode::SendOnly.can_recv_clipboard());
        assert!(SyncMode::SendOnly.can_recv_files());

        assert!(!SyncMode::ReceiveOnly.can_send_clipboard());
        assert!(SyncMode::ReceiveOnly.can_recv_clipboard());
        assert!(SyncMode::ReceiveOnly.can_recv_files());

        assert!(!SyncMode::Paused.can_send_clipboard());
        assert!(!SyncMode::Paused.can_recv_clipboard());
        assert!(!SyncMode::Paused.can_recv_files());
    }

    #[test]
    fn test_parse_host_port() {
        assert_eq!(parse_host_port("192.168.1.20:8080"), Some(("192.168.1.20".into(), 8080)));
        assert_eq!(parse_host_port("http://10.0.0.5:19080/pc"), Some(("10.0.0.5".into(), 19080)));
        assert_eq!(parse_host_port("192.168.1.30"), Some(("192.168.1.30".into(), 8080)));
    }

    #[test]
    fn test_pairing_and_token_auth() {
        let dir = std::env::temp_dir().join(format!("lan_tb_peers_test_{}", make_short_id()));
        let (tx, _) = broadcast::channel(16);
        let mgr = PeerManager::load_or_init(&dir, "PC-A".into(), 8080, 8081, tx);

        let out = mgr.create_outgoing_pair("dev-b".into(), "PC-B".into(), "127.0.0.1".into(), 19080);
        // Wrong code must fail
        let bad = mgr.complete_outgoing_pair(
            &out.session_id,
            "dev-b".into(),
            "PC-B".into(),
            "127.0.0.1".into(),
            19080,
            19081,
            "2.1.0".into(),
            "000000",
            true,
            Some(make_secure_token()),
        );
        if out.code != "000000" {
            assert!(bad.is_err());
        }

        let tok = make_secure_token();
        let ok = mgr.complete_outgoing_pair(
            &out.session_id,
            "dev-b".into(),
            "PC-B".into(),
            "127.0.0.1".into(),
            19080,
            19081,
            "2.1.0".into(),
            &out.code,
            true,
            Some(tok.clone()),
        );
        assert_eq!(ok, Ok(true));
        // Single-use session must fail on replay
        let replay = mgr.complete_outgoing_pair(
            &out.session_id,
            "dev-b".into(),
            "PC-B".into(),
            "127.0.0.1".into(),
            19080,
            19081,
            "2.1.0".into(),
            &out.code,
            true,
            Some(make_secure_token()),
        );
        assert!(replay.is_err());

        // Token auth succeeds only for valid token
        assert!(mgr.authenticate_token("wrong-token").is_none());
        assert_eq!(
            mgr.authenticate_token(&tok),
            Some(("dev-b".to_string(), SyncMode::Bidirectional))
        );

        // Mode change persists
        mgr.set_sync_mode("dev-b", SyncMode::ReceiveOnly);
        assert_eq!(
            mgr.authenticate_token(&tok),
            Some(("dev-b".to_string(), SyncMode::ReceiveOnly))
        );

        // PeerView must never expose token JSON key
        let (_, peers, _) = mgr.list_snapshot();
        let serialized = serde_json::to_string(&peers).unwrap();
        assert!(!serialized.contains(&tok));
        assert!(!serialized.contains("token"));

        // Incoming pair view must redact code & lock out after MAX_PAIR_ATTEMPTS wrong guesses
        let inc = mgr
            .record_incoming_pair(
                "sess-in".into(),
                "dev-c".into(),
                "PC-C".into(),
                "127.0.0.1".into(),
                19082,
                19083,
                "2.1.0".into(),
                "654321".into(),
            )
            .expect("incoming ok");
        assert!(inc.code.is_empty());
        assert_eq!(out.to_view().code, out.code);

        assert!(mgr.verify_incoming_pair_code("sess-in", "").is_err());
        for _ in 0..3 {
            assert!(mgr.verify_incoming_pair_code("sess-in", "111111").is_err());
        }
        // 5th wrong attempt invalidates session even if 6th uses correct code
        assert!(mgr.verify_incoming_pair_code("sess-in", "111111").is_err());
        assert!(mgr.verify_incoming_pair_code("sess-in", "654321").is_err());

        // Outgoing pair also locks out after MAX_PAIR_ATTEMPTS wrong guesses
        let out2 = mgr.create_outgoing_pair("dev-d".into(), "PC-D".into(), "127.0.0.1".into(), 19084);
        let wrong = if out2.code == "000000" { "111111" } else { "000000" };
        for _ in 0..MAX_PAIR_ATTEMPTS {
            assert!(
                mgr.complete_outgoing_pair(
                    &out2.session_id,
                    "dev-d".into(),
                    "PC-D".into(),
                    "127.0.0.1".into(),
                    19084,
                    19085,
                    "2.1.0".into(),
                    wrong,
                    true,
                    Some(make_secure_token()),
                )
                .is_err()
            );
        }
        assert!(
            mgr.complete_outgoing_pair(
                &out2.session_id,
                "dev-d".into(),
                "PC-D".into(),
                "127.0.0.1".into(),
                19084,
                19085,
                "2.1.0".into(),
                &out2.code,
                true,
                Some(make_secure_token()),
            )
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_forward_clipboard_outside_tokio_runtime_no_panic() {
        let dir = std::env::temp_dir().join(format!("lan_tb_peers_rt_test_{}", make_short_id()));
        let (tx, _) = broadcast::channel(16);
        let mgr = PeerManager::load_or_init(&dir, "PC-A".into(), 8080, 8081, tx);
        mgr.save_paired_peer(
            "dev-b".into(),
            "PC-B".into(),
            "127.0.0.1".into(),
            1, // unreachable port; ensures async task executes harmlessly
            0,
            "2.1.0".into(),
            make_secure_token(),
        );
        let item = ClipboardItem {
            id: "c1".into(),
            text: "hello".into(),
            source: "pc".into(),
            created_at: now_unix_secs(),
            kind: "text".into(),
            mime: "text/plain;charset=utf-8".into(),
            content_hash: crate::core::sha256_text_hex("hello"),
            origin_device_id: mgr.device_id.clone(),
            image_id: None,
            image_size: None,
        };
        // No handle & no active reactor: must safely no-op without panicking
        mgr.forward_clipboard_spawn(item.clone(), None);

        // Stored runtime handle from a dedicated runtime: must spawn cleanly from non-runtime thread
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("rt");
        mgr.set_runtime_handle(rt.handle().clone());
        mgr.forward_clipboard_spawn(item, None);
        drop(rt);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

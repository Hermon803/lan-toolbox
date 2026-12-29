use crate::core::{
    APP_VERSION, DISK_RESERVE_BYTES, DOWNLOAD_IO_BUF, GITHUB_REPO, MAX_CLIPBOARD_IMAGE_BYTES,
    SharedFile, TransferHandle, UPLOAD_IO_BUF, encode_content_disposition, get_all_ipv4,
    get_disk_free_bytes, is_allowed_update_url, is_safe_id, make_secure_token, make_short_id,
    now_unix_secs, open_folder_in_explorer, sanitize_filename, sha256_hex, unique_dest_path,
};
use crate::folder_stream::{
    CompressionMode, StreamProgress, extract_tar_stream, scan_folder_stats, should_compress_folder,
    write_folder_tar_stream, write_folder_zip_stream,
};
use crate::peers::{SyncMode, handle_peer_ws_text, parse_host_port, probe_peer_info};
use crate::state::AppState;
use crate::updater::{check_github_release, download_and_schedule_replace, is_release_binary};
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{Read, SeekFrom, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio::sync::mpsc;

// 内嵌静态资源与图标，实现零外部依赖的单文件 LanToolbox.exe
const MOBILE_HTML: &str = include_str!("../ui/index.html");
const PC_HTML: &str = include_str!("../ui/pc.html");
const STYLE_CSS: &str = include_str!("../ui/style.css");
const FAVICON_ICO: &[u8] = include_bytes!("../assets/icon.ico");
const FAVICON_PNG: &[u8] = include_bytes!("../assets/icon_rounded.png");

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(handle_mobile_page))
        .route("/pc", get(handle_pc_page))
        .route("/ui/style.css", get(handle_style_css))
        .route("/favicon.ico", get(handle_favicon_ico))
        .route("/favicon.png", get(handle_favicon_png))
        .route("/api/info", get(handle_info))
        .route("/api/update/check", get(handle_update_check))
        .route("/api/update/apply", post(handle_update_apply))
        .route("/api/files", get(handle_files_list))
        .route(
            "/api/files/upload",
            post(handle_file_upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/files/download/{id}", get(handle_file_download))
        .route(
            "/api/files/download-folder/{id}",
            get(handle_folder_download),
        )
        .route("/api/files/{id}", delete(handle_file_delete))
        .route("/api/files/open-folder", post(handle_open_folder))
        .route("/api/local/pick-folder", post(handle_pick_folder))
        .route(
            "/api/folders/upload",
            post(handle_folder_upload).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/clipboard",
            get(handle_clipboard_list).post(handle_clipboard_push),
        )
        .route("/api/clipboard/clear", post(handle_clipboard_clear))
        .route("/api/clipboard/image/{id}", get(handle_clipboard_image))
        .route("/api/audio/toggle", post(handle_audio_toggle))
        .route("/api/audio/device", post(handle_audio_device))
        .route("/api/mic", get(handle_mic_info))
        .route("/api/mic/toggle", post(handle_mic_toggle))
        .route("/api/mic/device", post(handle_mic_device))
        // 局域网对等电脑 (P2P) 管理与传输接口
        .route("/api/peers", get(handle_peers_list))
        .route("/api/peers/add", post(handle_peers_add))
        .route("/api/peers/pair/request", post(handle_peers_pair_request))
        .route("/api/peers/pair/respond", post(handle_peers_pair_respond))
        .route("/api/peers/pair/incoming", post(handle_peers_pair_incoming))
        .route("/api/peers/pair/complete", post(handle_peers_pair_complete))
        .route("/api/peers/{id}/mode", post(handle_peers_set_mode))
        .route("/api/peers/{id}", delete(handle_peers_delete))
        .route("/api/peers/send-folder", post(handle_peers_send_folder))
        .route("/api/peers/send-file", post(handle_peers_send_file))
        .route(
            "/api/peers/incoming/clipboard",
            post(handle_peers_incoming_clipboard).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/peers/incoming/file",
            post(handle_peers_incoming_file).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/peers/incoming/folder",
            post(handle_peers_incoming_folder).layer(DefaultBodyLimit::disable()),
        )
        .route("/ws", get(handle_ui_ws))
        .route("/ws/audio", get(handle_audio_ws))
        .route("/ws/peer", get(handle_peer_ws))
        .with_state(state)
}

async fn handle_mobile_page() -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Html(MOBILE_HTML)).into_response()
}

async fn handle_pc_page() -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Html(PC_HTML)).into_response()
}

async fn handle_style_css() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        STYLE_CSS,
    )
        .into_response()
}

async fn handle_favicon_ico() -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/x-icon"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        FAVICON_ICO,
    )
        .into_response()
}

async fn handle_favicon_png() -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        FAVICON_PNG,
    )
        .into_response()
}

#[derive(Deserialize)]
struct InfoQuery {
    ip: Option<String>,
}

async fn handle_info(State(state): State<Arc<AppState>>, Query(q): Query<InfoQuery>) -> Response {
    let ips = get_all_ipv4();
    let req_ip = q.ip.unwrap_or_default();
    let primary = if ips.contains(&req_ip) {
        req_ip
    } else {
        ips.first()
            .cloned()
            .unwrap_or_else(|| "127.0.0.1".to_string())
    };
    let mobile_url = format!("http://{primary}:{}", state.http_port);
    let qr_svg = state.get_qr_svg(&mobile_url);
    let disk_free = get_disk_free_bytes(&state.shared_dir);

    Json(json!({
        "version": APP_VERSION,
        "engine": "rust",
        "repo": GITHUB_REPO,
        "deviceId": state.device_id,
        "hostname": state.hostname,
        "ips": ips,
        "primaryIp": primary,
        "httpPort": state.http_port,
        "tcpPort": state.tcp_port,
        "udpAudioPort": state.udp_audio_port,
        "micPort": state.mic_port,
        "discoverPort": state.discover_port,
        "mobileUrl": mobile_url,
        "qrSvg": qr_svg,
        "sharedDir": state.shared_dir.to_string_lossy(),
        "diskFreeBytes": disk_free,
        "audio": state.audio.status(),
        "devices": state.audio.list_devices(),
        "mic": state.mic.status(),
        "micDevices": state.mic.list_devices(),
    }))
    .into_response()
}

async fn handle_update_check() -> Response {
    let info = check_github_release().await;
    Json(info).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateApplyBody {
    download_url: String,
}

async fn handle_update_apply(
    State(state): State<Arc<AppState>>,
    Json(body): Json<UpdateApplyBody>,
) -> Response {
    if !is_release_binary() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "仅正式打包的 LanToolbox.exe 支持原地自更新，开发模式请使用 git pull"
            })),
        )
            .into_response();
    }
    let url = body.download_url.trim().to_string();
    if !is_allowed_update_url(&url) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "非法更新下载地址" })),
        )
            .into_response();
    }
    tokio::spawn(download_and_schedule_replace(url, state));
    Json(json!({
        "ok": true,
        "message": "正在后台下载新版并自动重启..."
    }))
    .into_response()
}

async fn handle_files_list(State(state): State<Arc<AppState>>) -> Response {
    let mut items: Vec<SharedFile> = state
        .files
        .read()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    items.sort_by(|a, b| b.created_at.total_cmp(&a.created_at));
    Json(json!({ "files": items })).into_response()
}

#[derive(Deserialize)]
struct UploadQuery {
    source: Option<String>,
    #[serde(alias = "uploadId")]
    upload_id: Option<String>,
    #[serde(alias = "totalSize")]
    total_size: Option<u64>,
    name: Option<String>,
    compression: Option<String>,
}

struct PartCleanupGuard {
    path: PathBuf,
    committed: bool,
}

impl Drop for PartCleanupGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

struct TransferGuard {
    state: Arc<AppState>,
    id: String,
}

impl Drop for TransferGuard {
    fn drop(&mut self) {
        self.state.finish_transfer(&self.id);
    }
}

struct ChannelReader {
    rx: mpsc::Receiver<Result<Bytes, std::io::Error>>,
    cur: Bytes,
    pos: usize,
}

impl ChannelReader {
    fn new(rx: mpsc::Receiver<Result<Bytes, std::io::Error>>) -> Self {
        Self {
            rx,
            cur: Bytes::new(),
            pos: 0,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.pos < self.cur.len() {
                let n = (self.cur.len() - self.pos).min(buf.len());
                buf[..n].copy_from_slice(&self.cur[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            match self.rx.blocking_recv() {
                Some(Ok(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.cur = chunk;
                    self.pos = 0;
                }
                Some(Err(e)) => return Err(e),
                None => return Ok(0),
            }
        }
    }
}

struct ChannelWriter {
    tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
    buf: Vec<u8>,
    state: Option<Arc<AppState>>,
    handle: Option<Arc<TransferHandle>>,
    is_upload: bool,
}

impl ChannelWriter {
    fn new(
        tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
        buf_cap: usize,
        state: Option<Arc<AppState>>,
        handle: Option<Arc<TransferHandle>>,
        is_upload: bool,
    ) -> Self {
        Self {
            tx,
            buf: Vec::with_capacity(buf_cap),
            state,
            handle,
            is_upload,
        }
    }

    fn flush_buf(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let n = self.buf.len() as u64;
        let bytes = Bytes::copy_from_slice(&self.buf);
        self.buf.clear();
        self.tx
            .blocking_send(Ok(bytes))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "流已断开"))?;
        if let (Some(st), Some(h)) = (&self.state, &self.handle) {
            if self.is_upload {
                st.record_upload_bytes(h, n);
            } else {
                st.record_download_bytes(h, n);
            }
        }
        Ok(())
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let cap = self.buf.capacity().max(64 * 1024);
        let mut offset = 0;
        while offset < data.len() {
            let space = cap - self.buf.len();
            let take = space.min(data.len() - offset);
            self.buf.extend_from_slice(&data[offset..offset + take]);
            offset += take;
            if self.buf.len() >= cap {
                self.flush_buf()?;
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_buf()
    }
}

impl Drop for ChannelWriter {
    fn drop(&mut self) {
        let _ = self.flush_buf();
    }
}

fn check_initial_disk_space(state: &AppState, expected_total: Option<u64>) -> Option<Response> {
    let expected = expected_total?;
    let free = get_disk_free_bytes(&state.shared_dir);
    if free > 0 && expected.saturating_add(DISK_RESERVE_BYTES) > free {
        return Some(
            (
                StatusCode::INSUFFICIENT_STORAGE,
                Json(json!({
                    "error": format!(
                        "磁盘空间不足：可用 {:.2} GB，需预留 200 MB 安全空间",
                        free as f64 / 1073741824.0
                    )
                })),
            )
                .into_response(),
        );
    }
    None
}

fn format_toast_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", bytes as f64 / 1_073_741_824.0)
    } else if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

async fn handle_file_upload(
    State(state): State<Arc<AppState>>,
    Query(q): Query<UploadQuery>,
    multipart: Multipart,
) -> Response {
    let source = match q.source.as_deref() {
        Some("pc") => "pc",
        _ => "phone",
    };
    let notify = source == "phone";
    receive_multipart_files(state, q, source, multipart, notify).await
}

async fn receive_multipart_files(
    state: Arc<AppState>,
    q: UploadQuery,
    source: &str,
    mut multipart: Multipart,
    notify: bool,
) -> Response {
    if let Some(resp) = check_initial_disk_space(&state, q.total_size) {
        return resp;
    }

    let mut uploaded = Vec::new();
    let mut part_idx = 0usize;

    loop {
        let field_opt = match multipart.next_field().await {
            Ok(opt) => opt,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("解析上传流失败: {e}") })),
                )
                    .into_response();
            }
        };
        let Some(mut field) = field_opt else {
            break;
        };
        if field.name() != Some("file") {
            continue;
        }
        let raw_name = field.file_name().unwrap_or("file").to_string();
        let orig_name = sanitize_filename(&raw_name);
        let (stored_name, final_path) = unique_dest_path(&state.shared_dir, &orig_name);
        let part_path = state
            .shared_dir
            .join(format!("{}.{}.part", stored_name, make_short_id()));

        let transfer_id = if part_idx == 0 {
            q.upload_id
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("up-{}", make_short_id()))
        } else {
            format!("up-{}", make_short_id())
        };
        part_idx += 1;

        let expected = q.total_size.unwrap_or(0);
        let handle = state.start_transfer(
            transfer_id.clone(),
            orig_name.clone(),
            "upload",
            expected,
        );
        let _transfer_guard = TransferGuard {
            state: Arc::clone(&state),
            id: transfer_id,
        };
        let mut part_guard = PartCleanupGuard {
            path: part_path.clone(),
            committed: false,
        };

        let file = match tokio::fs::File::create(&part_path).await {
            Ok(f) => f,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("创建临时文件失败: {e}") })),
                )
                    .into_response();
            }
        };
        let mut writer = BufWriter::with_capacity(UPLOAD_IO_BUF, file);
        let mut size: u64 = 0;
        let mut last_space_check: u64 = 0;

        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    let len = chunk.len() as u64;
                    size = size.saturating_add(len);
                    if size.saturating_sub(last_space_check) >= 32 * 1024 * 1024 {
                        last_space_check = size;
                        let free = get_disk_free_bytes(&state.shared_dir);
                        if free > 0 && free < DISK_RESERVE_BYTES {
                            return (
                                StatusCode::INSUFFICIENT_STORAGE,
                                Json(json!({ "error": "磁盘剩余空间不足 200MB，已中止上传" })),
                            )
                                .into_response();
                        }
                    }
                    if let Err(e) = writer.write_all(&chunk).await {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({ "error": format!("写入磁盘失败: {e}") })),
                        )
                            .into_response();
                    }
                    state.record_upload_bytes(&handle, len);
                }
                Ok(None) => break,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": format!("上传中断: {e}") })),
                    )
                        .into_response();
                }
            }
        }

        if let Err(e) = writer.flush().await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("刷盘失败: {e}") })),
            )
                .into_response();
        }
        drop(writer);

        if let Err(e) = tokio::fs::rename(&part_path, &final_path).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("保存文件失败: {e}") })),
            )
                .into_response();
        }
        part_guard.committed = true;

        let fid = make_short_id();
        let sf = SharedFile {
            id: fid.clone(),
            name: orig_name.clone(),
            stored_name,
            size,
            source: source.to_string(),
            created_at: now_unix_secs(),
            is_dir: false,
            file_count: 1,
            total_bytes: size,
        };
        if let Ok(mut map) = state.files.write() {
            map.insert(fid, sf.clone());
        }
        if notify {
            // Open containing folder, never the received file itself (avoids launching .exe/.bat).
            let title = if source == "peer" {
                "收到对端文件"
            } else {
                "收到手机文件"
            };
            crate::dialog::notify_received(
                title,
                &format!("已保存 {orig_name} ({})", format_toast_size(size)),
                Some(&state.shared_dir),
            );
            state.broadcast(&json!({
                "type": "file_received",
                "name": orig_name,
                "size": size,
                "isDir": false,
                "fileCount": 1,
                "source": source,
            }));
        }
        uploaded.push(sf);
    }

    if !uploaded.is_empty() {
        state.broadcast(&json!({ "type": "files_updated" }));
    }
    let first = uploaded.first().cloned();
    Json(json!({ "ok": true, "file": first, "uploaded": uploaded })).into_response()
}

async fn handle_pick_folder(ConnectInfo(addr): ConnectInfo<SocketAddr>) -> Response {
    if let Err(resp) = require_loopback(addr) {
        return resp;
    }
    let picked = tokio::task::spawn_blocking(crate::dialog::pick_folder)
        .await
        .ok()
        .flatten();
    let Some(path) = picked else {
        return Json(json!({ "ok": false, "cancelled": true })).into_response();
    };
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(sanitize_filename)
        .unwrap_or_else(|| "folder".to_string());
    let stats_path = path.clone();
    let stats = tokio::task::spawn_blocking(move || scan_folder_stats(&stats_path))
        .await
        .unwrap_or_default();

    Json(json!({
        "ok": true,
        "path": path.to_string_lossy(),
        "name": name,
        "fileCount": stats.file_count,
        "totalBytes": stats.total_bytes,
    }))
    .into_response()
}

async fn handle_folder_upload(
    State(state): State<Arc<AppState>>,
    Query(q): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let source = match q.source.as_deref() {
        Some("pc") => "pc",
        Some("peer") => "peer",
        _ => "phone",
    };
    let notify = source == "phone" || source == "peer";
    receive_folder_stream(state, q, headers, body, source, notify).await
}

fn detect_zstd_hint(headers: &HeaderMap, _compression: Option<&str>) -> Option<bool> {
    if let Some(enc) = headers.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok())
        && enc.to_ascii_lowercase().contains("zstd")
    {
        return Some(true);
    }
    if let Some(ct) = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
        let lower = ct.to_ascii_lowercase();
        if lower.contains("zstd") {
            return Some(true);
        }
    }
    // Never blindly force zstd from ?compression=on because browser webkitdirectory
    // uploads send uncompressed Store-TAR while passing the user's selected mode.
    // Leaving hint as None lets extract_tar_stream inspect zstd magic (28 B5 2F FD).
    None
}

async fn receive_folder_stream(
    state: Arc<AppState>,
    q: UploadQuery,
    headers: HeaderMap,
    body: Body,
    source: &str,
    notify: bool,
) -> Response {
    if let Some(resp) = check_initial_disk_space(&state, q.total_size) {
        return resp;
    }

    let fallback_name = q
        .name
        .as_deref()
        .map(sanitize_filename)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "folder".to_string());
    let zstd_hint = detect_zstd_hint(&headers, q.compression.as_deref());

    let transfer_id = q
        .upload_id
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("fup-{}", make_short_id()));
    let handle = state.start_transfer(
        transfer_id.clone(),
        format!("{fallback_name}/"),
        "upload",
        q.total_size.unwrap_or(0),
    );
    let _transfer_guard = TransferGuard {
        state: Arc::clone(&state),
        id: transfer_id,
    };

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    let shared_dir = state.shared_dir.clone();
    let progress = Arc::new(StreamProgress::default());
    let prog_worker = Arc::clone(&progress);
    let fallback_clone = fallback_name.clone();

    let extract_task = tokio::task::spawn_blocking(move || {
        let reader = ChannelReader::new(rx);
        extract_tar_stream(
            reader,
            &shared_dir,
            &fallback_clone,
            zstd_hint,
            DISK_RESERVE_BYTES,
            get_disk_free_bytes,
            Some(&prog_worker),
        )
    });

    let mut data_stream = body.into_data_stream();
    let mut stream_err: Option<String> = None;
    while let Some(item) = data_stream.next().await {
        match item {
            Ok(chunk) => {
                if chunk.is_empty() {
                    continue;
                }
                state.record_upload_bytes(&handle, chunk.len() as u64);
                if tx.send(Ok(chunk)).await.is_err() {
                    break;
                }
            }
            Err(e) => {
                let msg = format!("读取文件夹上传流失败: {e}");
                let _ = tx
                    .send(Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        msg.clone(),
                    )))
                    .await;
                stream_err = Some(msg);
                break;
            }
        }
    }
    drop(tx);

    let result = match extract_task.await {
        Ok(res) => res,
        Err(e) => Err(format!("解包线程异常: {e}")),
    };

    match result {
        Ok(info) => {
            if let Some(err) = stream_err {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": err })),
                )
                    .into_response();
            }
            let fid = make_short_id();
            let sf = SharedFile {
                id: fid.clone(),
                name: info.display_name.clone(),
                stored_name: info.stored_name,
                size: info.total_bytes,
                source: source.to_string(),
                created_at: now_unix_secs(),
                is_dir: true,
                file_count: info.file_count,
                total_bytes: info.total_bytes,
            };
            if let Ok(mut map) = state.files.write() {
                map.insert(fid, sf.clone());
            }
            state.broadcast(&json!({ "type": "files_updated" }));
            if notify {
                let title = if source == "peer" {
                    "收到对端文件夹"
                } else {
                    "收到手机文件夹"
                };
                crate::dialog::notify_received(
                    title,
                    &format!(
                        "已保存 {} ({} 个文件，{})",
                        info.display_name,
                        info.file_count,
                        format_toast_size(info.total_bytes)
                    ),
                    Some(&state.shared_dir),
                );
                state.broadcast(&json!({
                    "type": "file_received",
                    "name": info.display_name,
                    "size": info.total_bytes,
                    "isDir": true,
                    "fileCount": info.file_count,
                    "source": source,
                }));
            }
            Json(json!({
                "ok": true,
                "file": sf,
                "uploaded": [sf],
            }))
            .into_response()
        }
        Err(msg) => {
            let status = if msg.contains("空间") {
                StatusCode::INSUFFICIENT_STORAGE
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

fn parse_byte_range(range_header: &str, file_len: u64) -> Option<(u64, u64)> {
    if file_len == 0 {
        return None;
    }
    let spec = range_header.strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix = end_s.parse::<u64>().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = file_len.saturating_sub(suffix);
        return Some((start, file_len - 1));
    }
    let start = start_s.parse::<u64>().ok()?;
    if start >= file_len {
        return None;
    }
    let end = if end_s.is_empty() {
        file_len - 1
    } else {
        end_s.parse::<u64>().ok()?.min(file_len - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

async fn handle_file_download(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let sf = state.files.read().ok().and_then(|m| m.get(&id).cloned());
    let Some(sf) = sf else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "文件不存在" })),
        )
            .into_response();
    };
    if sf.is_dir {
        return stream_folder_zip(state, sf).await;
    }

    let path = state.shared_dir.join(&sf.stored_name);
    let mut file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(_) => {
            if let Ok(mut map) = state.files.write() {
                map.remove(&id);
            }
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "文件已被移除" })),
            )
                .into_response();
        }
    };

    let file_len = match file.metadata().await {
        Ok(m) => m.len(),
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "无法读取文件信息" })),
            )
                .into_response();
        }
    };

    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| parse_byte_range(s, file_len));

    let (status, start, remaining) = if let Some((s, e)) = range {
        if file.seek(SeekFrom::Start(s)).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        (StatusCode::PARTIAL_CONTENT, s, e - s + 1)
    } else {
        (StatusCode::OK, 0, file_len)
    };

    let transfer_id = format!("dl-{}", make_short_id());
    let handle = state.start_transfer(transfer_id.clone(), sf.name.clone(), "download", remaining);
    let guard = Arc::new(TransferGuard {
        state: Arc::clone(&state),
        id: transfer_id,
    });

    let notify_complete = status == StatusCode::OK;
    let dl_name = sf.name.clone();
    let stream_state = (
        file,
        remaining,
        vec![0u8; DOWNLOAD_IO_BUF],
        Arc::clone(&state),
        handle,
        guard,
        notify_complete,
        dl_name,
        file_len,
    );
    let body_stream = stream::unfold(
        stream_state,
        |(mut file, left, mut buf, st, h, g, notify_done, name, total_len)| async move {
            if left == 0 {
                if notify_done {
                    st.broadcast(&json!({
                        "type": "transfer_complete",
                        "direction": "download",
                        "name": name,
                        "size": total_len,
                        "isDir": false,
                    }));
                }
                return None;
            }
            let to_read = (left as usize).min(buf.len());
            match file.read(&mut buf[..to_read]).await {
                Ok(0) | Err(_) => None,
                Ok(n) => {
                    st.record_download_bytes(&h, n as u64);
                    let new_left = left - n as u64;
                    let mut next_notify = notify_done;
                    // Emit immediately on the final chunk because Hyper stops polling
                    // once Content-Length bytes have been sent (left == 0 poll won't run).
                    if new_left == 0 && next_notify {
                        st.broadcast(&json!({
                            "type": "transfer_complete",
                            "direction": "download",
                            "name": name,
                            "size": total_len,
                            "isDir": false,
                        }));
                        next_notify = false;
                    }
                    let out = Bytes::copy_from_slice(&buf[..n]);
                    Some((
                        Ok::<Bytes, std::io::Error>(out),
                        (file, new_left, buf, st, h, g, next_notify, name, total_len),
                    ))
                }
            }
        },
    );

    let mut resp = Response::new(Body::from_stream(body_stream));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    if let Ok(cd) = HeaderValue::from_str(&encode_content_disposition(&sf.name)) {
        h.insert(header::CONTENT_DISPOSITION, cd);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(cl) = HeaderValue::from_str(&remaining.to_string()) {
        h.insert(header::CONTENT_LENGTH, cl);
    }
    if status == StatusCode::PARTIAL_CONTENT {
        let end = start + remaining - 1;
        if let Ok(cr) = HeaderValue::from_str(&format!("bytes {start}-{end}/{file_len}")) {
            h.insert(header::CONTENT_RANGE, cr);
        }
    }
    resp
}

async fn handle_folder_download(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let sf = state.files.read().ok().and_then(|m| m.get(&id).cloned());
    let Some(sf) = sf else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "文件夹不存在" })),
        )
            .into_response();
    };
    if !sf.is_dir {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "该条目不是文件夹" })),
        )
            .into_response();
    }
    stream_folder_zip(state, sf).await
}

async fn stream_folder_zip(state: Arc<AppState>, sf: SharedFile) -> Response {
    let dir_path = state.shared_dir.join(&sf.stored_name);
    if !dir_path.is_dir() {
        if let Ok(mut map) = state.files.write() {
            map.remove(&sf.id);
        }
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "文件夹已被移除" })),
        )
            .into_response();
    }

    let transfer_id = format!("zdl-{}", make_short_id());
    let handle = state.start_transfer(
        transfer_id.clone(),
        format!("{}.zip", sf.name),
        "download",
        sf.total_bytes,
    );
    let guard = Arc::new(TransferGuard {
        state: Arc::clone(&state),
        id: transfer_id,
    });

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    let root_name = sf.name.clone();
    let st_worker = Arc::clone(&state);
    let st_done = Arc::clone(&state);
    let h_worker = Arc::clone(&handle);

    tokio::task::spawn_blocking(move || {
        let mut writer = ChannelWriter::new(
            tx.clone(),
            DOWNLOAD_IO_BUF,
            Some(st_worker),
            Some(h_worker),
            false,
        );
        match write_folder_zip_stream(&dir_path, &root_name, &mut writer, None) {
            Ok(stats) => {
                if writer.flush().is_ok() {
                    st_done.broadcast(&json!({
                        "type": "transfer_complete",
                        "direction": "download",
                        "name": root_name,
                        "size": stats.total_bytes,
                        "isDir": true,
                    }));
                }
            }
            Err(e) => {
                let _ = tx.blocking_send(Err(std::io::Error::other(e)));
            }
        }
    });

    let body_stream = stream::unfold((rx, guard), |(mut rx, g)| async move {
        rx.recv().await.map(|item| (item, (rx, g)))
    });

    let mut resp = Response::new(Body::from_stream(body_stream));
    let h = resp.headers_mut();
    let zip_name = format!("{}.zip", sf.name);
    if let Ok(cd) = HeaderValue::from_str(&encode_content_disposition(&zip_name)) {
        h.insert(header::CONTENT_DISPOSITION, cd);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    resp
}

async fn handle_file_delete(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let removed = state.files.write().ok().and_then(|mut m| m.remove(&id));
    let Some(sf) = removed else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "文件不存在" })),
        )
            .into_response();
    };
    let path = state.shared_dir.join(&sf.stored_name);
    if sf.is_dir {
        let _ = tokio::fs::remove_dir_all(path).await;
    } else {
        let _ = tokio::fs::remove_file(path).await;
    }
    state.broadcast(&json!({ "type": "files_updated" }));
    Json(json!({ "ok": true })).into_response()
}

async fn handle_open_folder(State(state): State<Arc<AppState>>) -> Response {
    open_folder_in_explorer(&state.shared_dir);
    Json(json!({
        "ok": true,
        "path": state.shared_dir.to_string_lossy(),
    }))
    .into_response()
}

async fn handle_clipboard_list(State(state): State<Arc<AppState>>) -> Response {
    let items = state
        .clipboard
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    Json(json!({ "items": items })).into_response()
}

#[derive(Deserialize)]
struct ClipboardPushBody {
    text: String,
    source: Option<String>,
}

async fn handle_clipboard_push(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ClipboardPushBody>,
) -> Response {
    let source = match body.source.as_deref() {
        Some("pc") => "pc",
        _ => "phone",
    };
    if let Some(item) = state.add_clipboard_text(&body.text, source, &state.device_id, true) {
        state.broadcast(&json!({ "type": "clipboard", "item": item }));
        state.peers.forward_clipboard_spawn(item.clone(), None);
        Json(json!({ "ok": true, "item": item })).into_response()
    } else {
        Json(json!({ "ok": true, "duplicate": true })).into_response()
    }
}

async fn handle_clipboard_clear(State(state): State<Arc<AppState>>) -> Response {
    state.clear_clipboard();
    state.broadcast(&json!({ "type": "clipboard_cleared" }));
    Json(json!({ "ok": true })).into_response()
}

async fn handle_clipboard_image(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !is_safe_id(&id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "无效图片 ID" })),
        )
            .into_response();
    }
    let Some(bytes) = state.get_clipboard_image(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "图片不存在或已过期" })),
        )
            .into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "private, max-age=3600"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response()
}

#[derive(Deserialize)]
struct AudioToggleBody {
    enabled: Option<bool>,
}

async fn handle_audio_toggle(
    State(state): State<Arc<AppState>>,
    Json(body): Json<AudioToggleBody>,
) -> Response {
    let cur = state.audio.status();
    let enable = body.enabled.unwrap_or(!cur.enabled);
    if enable {
        state.audio.start(cur.device_index);
    } else {
        state.audio.stop();
    }
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let st = state.audio.status();
    state.broadcast(&json!({ "type": "audio_status", "audio": st }));
    Json(json!({ "audio": st })).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AudioDeviceBody {
    device_index: Option<usize>,
}

async fn handle_audio_device(
    State(state): State<Arc<AppState>>,
    Json(body): Json<AudioDeviceBody>,
) -> Response {
    state.audio.start(body.device_index);
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let st = state.audio.status();
    state.broadcast(&json!({ "type": "audio_status", "audio": st }));
    Json(json!({ "audio": st })).into_response()
}

async fn handle_mic_info(State(state): State<Arc<AppState>>) -> Response {
    Json(json!({
        "mic": state.mic.status(),
        "devices": state.mic.list_devices(),
    }))
    .into_response()
}

async fn handle_mic_toggle(
    State(state): State<Arc<AppState>>,
    Json(body): Json<AudioToggleBody>,
) -> Response {
    let cur = state.mic.status();
    let enable = body.enabled.unwrap_or(!cur.enabled);
    if enable {
        state.mic.start(cur.device_index);
    } else {
        state.mic.stop();
    }
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let st = state.mic.status();
    state.broadcast(&json!({ "type": "mic_status", "mic": st }));
    Json(json!({ "mic": st })).into_response()
}

async fn handle_mic_device(
    State(state): State<Arc<AppState>>,
    Json(body): Json<AudioDeviceBody>,
) -> Response {
    state.mic.start(body.device_index);
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let st = state.mic.status();
    state.broadcast(&json!({ "type": "mic_status", "mic": st }));
    Json(json!({ "mic": st })).into_response()
}

// ============================================================
//  P2P Peers & Pairing & Direct Transfer
// ============================================================

fn extract_bearer_token(headers: &HeaderMap, query_token: Option<&str>) -> Option<String> {
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some(tok) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
    {
        let t = tok.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    query_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn require_peer_auth(state: &AppState, headers: &HeaderMap) -> Result<(String, SyncMode), Response> {
    let Some(tok) = extract_bearer_token(headers, None) else {
        return Err(
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "缺少配对令牌 (Authorization: Bearer)" })),
            )
                .into_response(),
        );
    };
    let Some((peer_id, mode)) = state.peers.authenticate_token(&tok) else {
        return Err(
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "无效或已撤销的配对令牌" })),
            )
                .into_response(),
        );
    };
    state.peers.touch_peer(&peer_id);
    Ok((peer_id, mode))
}

fn ip_to_canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

fn ip_to_string(ip: IpAddr) -> String {
    ip_to_canonical(ip).to_string()
}

fn require_loopback(addr: SocketAddr) -> Result<(), Response> {
    if ip_to_canonical(addr.ip()).is_loopback() {
        return Ok(());
    }
    Err((
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "此操作仅限本机控制台访问" })),
    )
        .into_response())
}

async fn handle_peers_list(State(state): State<Arc<AppState>>) -> Response {
    let (self_dev, peers, pending) = state.peers.list_snapshot();
    Json(json!({
        "selfDevice": self_dev,
        "peers": peers,
        "pendingPairs": pending,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct PeerAddBody {
    address: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    name: Option<String>,
}

async fn handle_peers_add(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PeerAddBody>,
) -> Response {
    let (host, port) = if let Some(addr) = body.address.as_deref() {
        match parse_host_port(addr) {
            Some(hp) => hp,
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "无效的地址格式，示例：192.168.1.20:8080" })),
                )
                    .into_response();
            }
        }
    } else if let Some(h) = body.host.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        (h.to_string(), body.port.unwrap_or(crate::core::DEFAULT_HTTP_PORT))
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "请提供 address 或 host" })),
        )
            .into_response();
    };

    let info = probe_peer_info(&state.peers.http_client, &host, port).await;
    let (peer_id, name, tcp_port, version, online) = if let Some(v) = info {
        let did = v
            .get("deviceId")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("manual-{host}-{port}"));
        if did == state.device_id {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "不能添加本机自身" })),
            )
                .into_response();
        }
        let nm = v
            .get("hostname")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(body.name)
            .unwrap_or_else(|| format!("{host}:{port}"));
        let tp = v
            .get("tcpPort")
            .and_then(|x| x.as_u64())
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(0);
        let ver = v
            .get("version")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        (did, nm, tp, ver, true)
    } else {
        (
            format!("manual-{host}-{port}"),
            body.name.unwrap_or_else(|| format!("{host}:{port}")),
            0,
            String::new(),
            false,
        )
    };

    let peer = state
        .peers
        .add_or_update_manual(peer_id, name, host, port, tcp_port, version, online);
    Json(json!({ "ok": true, "peer": peer })).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairRequestBody {
    peer_id: Option<String>,
    host: Option<String>,
    port: Option<u16>,
}

async fn handle_peers_pair_request(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PairRequestBody>,
) -> Response {
    let (target_id, target_name, host, port) = if let Some(pid) = body.peer_id.as_deref() {
        let Some(view) = state.peers.get_peer_view(pid) else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "未找到目标设备" })),
            )
                .into_response();
        };
        (view.peer_id, view.name, view.host, view.port)
    } else if let Some(h) = body.host.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let p = body.port.unwrap_or(crate::core::DEFAULT_HTTP_PORT);
        (format!("manual-{h}-{p}"), format!("{h}:{p}"), h.to_string(), p)
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "请提供 peerId 或 host/port" })),
        )
            .into_response();
    };

    let pair = state
        .peers
        .create_outgoing_pair(target_id, target_name, host.clone(), port);

    let url = format!("http://{host}:{port}/api/peers/pair/incoming");
    let req_payload = json!({
        "sessionId": pair.session_id,
        "deviceId": state.device_id,
        "name": state.hostname,
        "httpPort": state.http_port,
        "tcpPort": state.tcp_port,
        "version": APP_VERSION,
        "code": pair.code,
    });

    match state
        .peers
        .http_client
        .post(&url)
        .json(&req_payload)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let view = pair.to_view();
            state.broadcast(&json!({ "type": "pair_request", "pair": view }));
            state.broadcast(&json!({ "type": "peers_updated" }));
            Json(json!({ "ok": true, "pair": view })).into_response()
        }
        Ok(resp) => {
            state.peers.remove_pending_pair(&pair.session_id);
            let txt = resp.text().await.unwrap_or_default();
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("对方拒绝配对请求: {txt}") })),
            )
                .into_response()
        }
        Err(e) => {
            state.peers.remove_pending_pair(&pair.session_id);
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("无法连接目标设备: {e}") })),
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairIncomingBody {
    session_id: String,
    device_id: String,
    name: Option<String>,
    http_port: u16,
    tcp_port: Option<u16>,
    version: Option<String>,
    code: String,
}

async fn handle_peers_pair_incoming(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<PairIncomingBody>,
) -> Response {
    let host = ip_to_string(addr.ip());
    let name = body
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("{host}:{}", body.http_port));
    match state.peers.record_incoming_pair(
        body.session_id,
        body.device_id,
        name.clone(),
        host,
        body.http_port,
        body.tcp_port.unwrap_or(0),
        body.version.unwrap_or_default(),
        body.code.clone(),
    ) {
        Ok(view) => {
            crate::dialog::notify_received(
                "收到配对请求",
                &format!("{name} 请求配对，请在电脑控制台输入发起方显示的 6 位配对码"),
                None,
            );
            Json(json!({ "ok": true, "pair": view })).into_response()
        }
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairRespondBody {
    session_id: String,
    accept: bool,
    code: Option<String>,
}

async fn handle_peers_pair_respond(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<PairRespondBody>,
) -> Response {
    if let Err(resp) = require_loopback(addr) {
        return resp;
    }
    let Some(pending) = state.peers.get_pending_pair(&body.session_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "配对请求不存在或已过期" })),
        )
            .into_response();
    };
    if pending.direction != "incoming" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "仅接收方可以确认或拒绝配对请求" })),
        )
            .into_response();
    }

    if body.accept {
        let supplied = body.code.as_deref().unwrap_or("");
        if let Err(msg) = state
            .peers
            .verify_incoming_pair_code(&body.session_id, supplied)
        {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response();
        }
    }

    let url = format!("http://{}:{}/api/peers/pair/complete", pending.host, pending.port);

    if !body.accept {
        state.peers.remove_pending_pair(&body.session_id);
        let client = state.peers.http_client.clone();
        let payload = json!({
            "sessionId": pending.session_id,
            "deviceId": state.device_id,
            "name": state.hostname,
            "httpPort": state.http_port,
            "tcpPort": state.tcp_port,
            "version": APP_VERSION,
            "code": pending.code,
            "accept": false,
        });
        tokio::spawn(async move {
            let _ = client.post(url).json(&payload).send().await;
        });
        state.broadcast(&json!({
            "type": "pair_resolved",
            "sessionId": body.session_id,
            "peerId": pending.peer_id,
            "accepted": false,
        }));
        state.broadcast(&json!({ "type": "peers_updated" }));
        return Json(json!({ "ok": true, "accepted": false })).into_response();
    }

    let token = make_secure_token();
    let payload = json!({
        "sessionId": pending.session_id,
        "deviceId": state.device_id,
        "name": state.hostname,
        "httpPort": state.http_port,
        "tcpPort": state.tcp_port,
        "version": APP_VERSION,
        "code": pending.code,
        "accept": true,
        "token": token,
    });

    match state.peers.http_client.post(&url).json(&payload).send().await {
        Ok(resp) if resp.status().is_success() => {
            state.peers.remove_pending_pair(&body.session_id);
            let peer = state.peers.save_paired_peer(
                pending.peer_id.clone(),
                pending.name,
                pending.host,
                pending.port,
                pending.tcp_port,
                pending.version,
                token,
            );
            state.broadcast(&json!({
                "type": "pair_resolved",
                "sessionId": body.session_id,
                "peerId": pending.peer_id,
                "accepted": true,
            }));
            Json(json!({ "ok": true, "accepted": true, "peer": peer })).into_response()
        }
        Ok(resp) => {
            let txt = resp.text().await.unwrap_or_default();
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("完成配对失败: {txt}") })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": format!("回调发起方失败: {e}") })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairCompleteBody {
    session_id: String,
    device_id: Option<String>,
    name: Option<String>,
    http_port: Option<u16>,
    tcp_port: Option<u16>,
    version: Option<String>,
    code: String,
    accept: bool,
    token: Option<String>,
}

async fn handle_peers_pair_complete(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<PairCompleteBody>,
) -> Response {
    let host_fallback = ip_to_string(addr.ip());
    match state.peers.complete_outgoing_pair(
        &body.session_id,
        body.device_id.unwrap_or_default(),
        body.name.unwrap_or_default(),
        host_fallback,
        body.http_port.unwrap_or(0),
        body.tcp_port.unwrap_or(0),
        body.version.unwrap_or_default(),
        &body.code,
        body.accept,
        body.token,
    ) {
        Ok(accepted) => Json(json!({
            "ok": true,
            "accepted": accepted,
            "deviceId": state.device_id,
            "name": state.hostname,
            "tcpPort": state.tcp_port,
            "version": APP_VERSION,
        }))
        .into_response(),
        Err(err) => (StatusCode::FORBIDDEN, Json(json!({ "error": err }))).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PeerModeBody {
    sync_mode: String,
}

async fn handle_peers_set_mode(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<PeerModeBody>,
) -> Response {
    let Some(mode) = SyncMode::parse(&body.sync_mode) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "syncMode 必须为 bidirectional | send_only | receive_only | paused" })),
        )
            .into_response();
    };
    let Some(peer) = state.peers.set_sync_mode(&id, mode) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "未找到目标设备" })),
        )
            .into_response();
    };
    Json(json!({ "ok": true, "peer": peer })).into_response()
}

async fn handle_peers_delete(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let _ = state.peers.unpair_or_remove(&id);
    Json(json!({ "ok": true })).into_response()
}

async fn handle_peers_incoming_clipboard(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let (peer_id, mode) = match require_peer_auth(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if !mode.can_recv_clipboard() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "当前同步模式禁止接收剪贴板" })),
        )
            .into_response();
    }

    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if ct.starts_with("image/png") {
        let mut buf = Vec::new();
        let mut stream = body.into_data_stream();
        while let Some(chunk_res) = stream.next().await {
            let Ok(chunk) = chunk_res else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "读取图片流失败" })),
                )
                    .into_response();
            };
            if buf.len().saturating_add(chunk.len()) > MAX_CLIPBOARD_IMAGE_BYTES {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(json!({ "error": "截图超过 20MB 上限" })),
                )
                    .into_response();
            }
            buf.extend_from_slice(&chunk);
        }
        if buf.len() < PNG_MAGIC.len() || &buf[..8] != PNG_MAGIC {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "无效的 PNG 图片数据" })),
            )
                .into_response();
        }
        if let Some(expected_hash) = headers
            .get("x-content-hash")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
        {
            let actual = sha256_hex(&buf);
            if !actual.eq_ignore_ascii_case(expected_hash.trim()) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "图片 SHA-256 校验不一致" })),
                )
                    .into_response();
            }
        }
        let origin = headers
            .get("x-origin-device-id")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&peer_id);
        if origin == state.device_id {
            return Json(json!({ "ok": true, "duplicate": true })).into_response();
        }
        if let Some(item) = state.add_clipboard_image(buf, "peer", origin, true) {
            state.broadcast(&json!({ "type": "clipboard", "item": item }));
            crate::dialog::notify_received("收到对端截图", "已写入系统剪贴板", None);
            return Json(json!({ "ok": true, "item": item })).into_response();
        }
        return Json(json!({ "ok": true, "duplicate": true })).into_response();
    }

    // JSON text clipboard
    let Ok(raw) = axum::body::to_bytes(body, 2 * 1024 * 1024).await else {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "文本剪贴板超过 2MB 上限" })),
        )
            .into_response();
    };
    let Ok(val) = serde_json::from_slice::<Value>(&raw) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "无效的 JSON 内容" })),
        )
            .into_response();
    };
    let Some(text) = val.get("text").and_then(|v| v.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "缺少 text 字段" })),
        )
            .into_response();
    };
    let origin = val
        .get("originDeviceId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&peer_id);
    if origin == state.device_id {
        return Json(json!({ "ok": true, "duplicate": true })).into_response();
    }
    if let Some(item) = state.add_clipboard_text(text, "peer", origin, true) {
        state.broadcast(&json!({ "type": "clipboard", "item": item }));
        Json(json!({ "ok": true, "item": item })).into_response()
    } else {
        Json(json!({ "ok": true, "duplicate": true })).into_response()
    }
}

async fn handle_peers_incoming_file(
    State(state): State<Arc<AppState>>,
    Query(q): Query<UploadQuery>,
    headers: HeaderMap,
    request: axum::extract::Request,
) -> Response {
    let (_peer_id, mode) = match require_peer_auth(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if !mode.can_recv_files() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "该设备当前处于暂停同步状态" })),
        )
            .into_response();
    }

    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if ct.starts_with("multipart/form-data") {
        use axum::extract::FromRequest;
        let mp = match Multipart::from_request(request, &state).await {
            Ok(m) => m,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("解析 multipart 失败: {e}") })),
                )
                    .into_response();
            }
        };
        return receive_multipart_files(state, q, "peer", mp, true).await;
    }

    // Raw binary streaming upload
    if let Some(resp) = check_initial_disk_space(&state, q.total_size) {
        return resp;
    }
    let orig_name = q
        .name
        .as_deref()
        .map(sanitize_filename)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string());
    let (stored_name, final_path) = unique_dest_path(&state.shared_dir, &orig_name);
    let part_path = state
        .shared_dir
        .join(format!("{}.{}.part", stored_name, make_short_id()));

    let transfer_id = format!("puf-{}", make_short_id());
    let handle = state.start_transfer(
        transfer_id.clone(),
        orig_name.clone(),
        "upload",
        q.total_size.unwrap_or(0),
    );
    let _transfer_guard = TransferGuard {
        state: Arc::clone(&state),
        id: transfer_id,
    };
    let mut part_guard = PartCleanupGuard {
        path: part_path.clone(),
        committed: false,
    };

    let file = match tokio::fs::File::create(&part_path).await {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("创建临时文件失败: {e}") })),
            )
                .into_response();
        }
    };
    let mut writer = BufWriter::with_capacity(UPLOAD_IO_BUF, file);
    let mut data_stream = request.into_body().into_data_stream();
    let mut size: u64 = 0;
    let mut last_space_check: u64 = 0;

    while let Some(chunk_res) = data_stream.next().await {
        match chunk_res {
            Ok(chunk) => {
                let len = chunk.len() as u64;
                size = size.saturating_add(len);
                if size.saturating_sub(last_space_check) >= 32 * 1024 * 1024 {
                    last_space_check = size;
                    let free = get_disk_free_bytes(&state.shared_dir);
                    if free > 0 && free < DISK_RESERVE_BYTES {
                        return (
                            StatusCode::INSUFFICIENT_STORAGE,
                            Json(json!({ "error": "磁盘剩余空间不足 200MB，已中止接收" })),
                        )
                            .into_response();
                    }
                }
                if let Err(e) = writer.write_all(&chunk).await {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": format!("写入磁盘失败: {e}") })),
                    )
                        .into_response();
                }
                state.record_upload_bytes(&handle, len);
            }
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("接收中断: {e}") })),
                )
                    .into_response();
            }
        }
    }

    if let Err(e) = writer.flush().await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("刷盘失败: {e}") })),
        )
            .into_response();
    }
    drop(writer);

    if let Err(e) = tokio::fs::rename(&part_path, &final_path).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("保存文件失败: {e}") })),
        )
            .into_response();
    }
    part_guard.committed = true;

    let fid = make_short_id();
    let sf = SharedFile {
        id: fid.clone(),
        name: orig_name.clone(),
        stored_name,
        size,
        source: "peer".to_string(),
        created_at: now_unix_secs(),
        is_dir: false,
        file_count: 1,
        total_bytes: size,
    };
    if let Ok(mut map) = state.files.write() {
        map.insert(fid, sf.clone());
    }
    state.broadcast(&json!({ "type": "files_updated" }));
    // Open containing folder, never the received file itself (avoids launching .exe/.bat).
    crate::dialog::notify_received(
        "收到对端文件",
        &format!("已保存 {orig_name} ({})", format_toast_size(size)),
        Some(&state.shared_dir),
    );
    state.broadcast(&json!({
        "type": "file_received",
        "name": orig_name,
        "size": size,
        "isDir": false,
        "fileCount": 1,
        "source": "peer",
    }));
    Json(json!({ "ok": true, "file": sf })).into_response()
}

async fn handle_peers_incoming_folder(
    State(state): State<Arc<AppState>>,
    Query(q): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let (_peer_id, mode) = match require_peer_auth(&state, &headers) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if !mode.can_recv_files() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "该设备当前处于暂停同步状态" })),
        )
            .into_response();
    }
    receive_folder_stream(state, q, headers, body, "peer", true).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendFolderBody {
    peer_id: String,
    path: String,
    compression: Option<String>,
}

async fn handle_peers_send_folder(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<SendFolderBody>,
) -> Response {
    if let Err(resp) = require_loopback(addr) {
        return resp;
    }
    send_folder_to_peer(
        state,
        &body.peer_id,
        PathBuf::from(body.path.trim()),
        body.compression.as_deref().unwrap_or("auto"),
    )
    .await
}

async fn send_folder_to_peer(
    state: Arc<AppState>,
    peer_id: &str,
    dir: PathBuf,
    compression_str: &str,
) -> Response {
    let Some(target) = state.peers.get_peer_target(peer_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "目标设备不存在或尚未配对" })),
        )
            .into_response();
    };
    if !dir.is_dir() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "本地文件夹路径不存在" })),
        )
            .into_response();
    }

    let mode = CompressionMode::from_str_lossy(compression_str);
    let root_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(sanitize_filename)
        .unwrap_or_else(|| "folder".to_string());

    let dir_scan = dir.clone();
    let (stats, use_zstd) = tokio::task::spawn_blocking(move || {
        let s = scan_folder_stats(&dir_scan);
        let z = should_compress_folder(&dir_scan, mode);
        (s, z)
    })
    .await
    .unwrap_or_default();

    let transfer_id = format!("psf-{}", make_short_id());
    let handle = state.start_transfer(
        transfer_id.clone(),
        format!("{root_name}/ -> {}", target.name),
        "upload",
        stats.total_bytes,
    );
    let _guard = TransferGuard {
        state: Arc::clone(&state),
        id: transfer_id,
    };

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    let dir_pack = dir.clone();
    let root_pack = root_name.clone();
    let st_w = Arc::clone(&state);
    let h_w = Arc::clone(&handle);

    let pack_task = tokio::task::spawn_blocking(move || {
        let mut writer =
            ChannelWriter::new(tx.clone(), UPLOAD_IO_BUF, Some(st_w), Some(h_w), true);
        let res = write_folder_tar_stream(&dir_pack, &root_pack, use_zstd, &mut writer, None);
        if let Err(ref e) = res {
            let _ = tx.blocking_send(Err(std::io::Error::other(e.clone())));
        } else {
            let _ = writer.flush();
        }
        res
    });

    let body_stream = stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });

    let comp_flag = if use_zstd { "on" } else { "off" };
    let encoded_name = percent_encoding::utf8_percent_encode(
        &root_name,
        percent_encoding::NON_ALPHANUMERIC,
    )
    .to_string();
    let url = format!(
        "http://{}:{}/api/peers/incoming/folder?name={encoded_name}&totalSize={}&compression={comp_flag}",
        target.host, target.port, stats.total_bytes
    );

    let mut req = state
        .peers
        .stream_client
        .post(&url)
        .bearer_auth(&target.token)
        .header(
            header::CONTENT_TYPE,
            if use_zstd {
                "application/zstd"
            } else {
                "application/x-tar"
            },
        );
    if use_zstd {
        req = req.header(header::CONTENT_ENCODING, "zstd");
    }

    let send_res = req.body(reqwest::Body::wrap_stream(body_stream)).send().await;
    let _pack_res = pack_task.await;

    match send_res {
        Ok(resp) if resp.status().is_success() => {
            let remote = resp.json::<Value>().await.unwrap_or_else(|_| json!({}));
            Json(json!({
                "ok": true,
                "file": remote.get("file").cloned().unwrap_or(Value::Null),
                "stats": {
                    "fileCount": stats.file_count,
                    "totalBytes": stats.total_bytes,
                },
                "compressed": use_zstd,
            }))
            .into_response()
        }
        Ok(resp) => {
            let code = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("对端接收失败 ({code}): {txt}") })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": format!("发送文件夹失败: {e}") })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendFileBody {
    peer_id: String,
    file_id: Option<String>,
    path: Option<String>,
}

async fn handle_peers_send_file(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<SendFileBody>,
) -> Response {
    if let Err(resp) = require_loopback(addr) {
        return resp;
    }
    let Some(target) = state.peers.get_peer_target(&body.peer_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "目标设备不存在或尚未配对" })),
        )
            .into_response();
    };

    let (file_path, display_name) = if let Some(ref fid) = body.file_id {
        let Some(sf) = state.files.read().ok().and_then(|m| m.get(fid).cloned()) else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "共享文件不存在" })),
            )
                .into_response();
        };
        let p = state.shared_dir.join(&sf.stored_name);
        if sf.is_dir {
            return send_folder_to_peer(state, &body.peer_id, p, "auto").await;
        }
        (p, sf.name)
    } else if let Some(ref raw_path) = body.path {
        let p = PathBuf::from(raw_path.trim());
        if p.is_dir() {
            return send_folder_to_peer(state, &body.peer_id, p, "auto").await;
        }
        let nm = p
            .file_name()
            .and_then(|n| n.to_str())
            .map(sanitize_filename)
            .unwrap_or_else(|| "file".to_string());
        (p, nm)
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "请提供 fileId 或 path" })),
        )
            .into_response();
    };

    let file = match tokio::fs::File::open(&file_path).await {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("无法打开文件: {e}") })),
            )
                .into_response();
        }
    };
    let total_size = file.metadata().await.map(|m| m.len()).unwrap_or(0);

    let transfer_id = format!("psf-{}", make_short_id());
    let handle = state.start_transfer(
        transfer_id.clone(),
        format!("{display_name} -> {}", target.name),
        "upload",
        total_size,
    );
    let guard = Arc::new(TransferGuard {
        state: Arc::clone(&state),
        id: transfer_id,
    });

    let stream_state = (file, vec![0u8; UPLOAD_IO_BUF], Arc::clone(&state), handle, guard);
    let body_stream = stream::unfold(stream_state, |(mut f, mut buf, st, h, g)| async move {
        match f.read(&mut buf).await {
            Ok(0) | Err(_) => None,
            Ok(n) => {
                st.record_upload_bytes(&h, n as u64);
                let out = Bytes::copy_from_slice(&buf[..n]);
                Some((Ok::<Bytes, std::io::Error>(out), (f, buf, st, h, g)))
            }
        }
    });

    let encoded_name = percent_encoding::utf8_percent_encode(
        &display_name,
        percent_encoding::NON_ALPHANUMERIC,
    )
    .to_string();
    let url = format!(
        "http://{}:{}/api/peers/incoming/file?name={encoded_name}&totalSize={total_size}",
        target.host, target.port
    );

    match state
        .peers
        .stream_client
        .post(&url)
        .bearer_auth(&target.token)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(reqwest::Body::wrap_stream(body_stream))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let remote = resp.json::<Value>().await.unwrap_or_else(|_| json!({}));
            Json(json!({
                "ok": true,
                "file": remote.get("file").cloned().unwrap_or(Value::Null),
            }))
            .into_response()
        }
        Ok(resp) => {
            let code = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("对端接收失败 ({code}): {txt}") })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": format!("发送文件失败: {e}") })),
        )
            .into_response(),
    }
}

// ============================================================
//  WebSocket Handlers
// ============================================================

#[derive(Deserialize)]
struct UiWsQuery {
    role: Option<String>,
}

fn is_audio_status_event(msg: &str) -> bool {
    msg.contains("\"type\":\"audio_status\"") || msg.contains("\"type\":\"mic_status\"")
}

async fn handle_ui_ws(
    ws: WebSocketUpgrade,
    Query(q): Query<UiWsQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let skip_audio_status = matches!(q.role.as_deref(), Some("mobile") | Some("app") | Some("sync"));
    ws.on_upgrade(move |socket| ui_ws_loop(socket, state, skip_audio_status))
}

async fn ui_ws_loop(socket: WebSocket, state: Arc<AppState>, skip_audio_status: bool) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.events_tx.subscribe();
    let (pong_tx, mut pong_rx) = mpsc::channel::<Message>(8);

    let send_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                Ok(msg) = rx.recv() => {
                    if skip_audio_status && is_audio_status_event(&msg) {
                        continue;
                    }
                    if sender.send(Message::Text(msg.into())).await.is_err() {
                        break;
                    }
                }
                Some(ctrl) = pong_rx.recv() => {
                    if sender.send(ctrl).await.is_err() {
                        break;
                    }
                }
                else => break,
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        match msg {
            Message::Text(txt) if txt.as_str() == "ping" => {
                let _ = pong_tx.try_send(Message::Text("pong".into()));
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    send_task.abort();
}

async fn handle_audio_ws(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> Response {
    ws.on_upgrade(move |socket| audio_ws_loop(socket, state))
}

async fn audio_ws_loop(socket: WebSocket, state: Arc<AppState>) {
    let (mut sender, mut receiver) = socket.split();
    let status = state.audio.status();
    let cfg = json!({
        "type": "config",
        "sampleRate": status.sample_rate,
        "channels": status.channels,
    })
    .to_string();
    if sender.send(Message::Text(cfg.into())).await.is_err() {
        return;
    }

    let (client_id, mut rx) = state.audio_hub.add_ws();
    let send_task = tokio::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            if sender.send(Message::Binary(Bytes::from(chunk))).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        if matches!(msg, Message::Close(_)) {
            break;
        }
    }
    send_task.abort();
    state.audio_hub.remove_ws(client_id);
}

#[derive(Deserialize)]
struct PeerWsQuery {
    token: Option<String>,
}

async fn handle_peer_ws(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PeerWsQuery>,
) -> Response {
    let Some(token) = extract_bearer_token(&headers, q.token.as_deref()) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "缺少配对令牌" })),
        )
            .into_response();
    };
    let Some((peer_id, mode)) = state.peers.authenticate_token(&token) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "无效的配对令牌" })),
        )
            .into_response();
    };
    ws.on_upgrade(move |socket| peer_ws_loop(socket, state, peer_id, mode))
}

async fn peer_ws_loop(socket: WebSocket, state: Arc<AppState>, peer_id: String, mode: SyncMode) {
    let (mut sender, mut receiver) = socket.split();
    let (tx, mut rx) = mpsc::channel::<String>(64);
    let conn_id = state.peers.register_ws(&peer_id, tx.clone());
    let _ = tx.try_send(state.peers.hello_json(mode));

    let send_task = tokio::spawn(async move {
        while let Some(txt) = rx.recv().await {
            if sender.send(Message::Text(txt.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        match msg {
            Message::Text(txt) => {
                handle_peer_ws_text(&state, &peer_id, txt.as_str(), &tx);
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    send_task.abort();
    state.peers.unregister_ws(&peer_id, conn_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_byte_range() {
        assert_eq!(parse_byte_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_byte_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_byte_range("bytes=-200", 1000), Some((800, 999)));
        assert_eq!(parse_byte_range("bytes=1000-", 1000), None);
        assert_eq!(parse_byte_range("bytes=0-5,10-15", 1000), None);
        assert_eq!(parse_byte_range("bytes=50-10", 1000), None);
    }

    #[test]
    fn test_detect_zstd_hint() {
        let mut h = HeaderMap::new();
        assert_eq!(detect_zstd_hint(&h, None), None);
        assert_eq!(detect_zstd_hint(&h, Some("on")), None);
        assert_eq!(detect_zstd_hint(&h, Some("off")), None);
        assert_eq!(detect_zstd_hint(&h, Some("auto")), None);

        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("zstd"));
        assert_eq!(detect_zstd_hint(&h, Some("off")), Some(true));

        let mut h2 = HeaderMap::new();
        h2.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zstd"));
        assert_eq!(detect_zstd_hint(&h2, None), Some(true));
    }

    #[test]
    fn test_require_loopback() {
        let v4_lo: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let v6_lo: SocketAddr = "[::1]:12345".parse().unwrap();
        let v4_mapped_lo: SocketAddr = "[::ffff:127.0.0.1]:12345".parse().unwrap();
        let lan: SocketAddr = "192.168.1.50:12345".parse().unwrap();
        assert!(require_loopback(v4_lo).is_ok());
        assert!(require_loopback(v6_lo).is_ok());
        assert!(require_loopback(v4_mapped_lo).is_ok());
        assert!(require_loopback(lan).is_err());
    }

    #[test]
    fn test_is_audio_status_event() {
        let s = serde_json::json!({ "type": "audio_status", "audio": { "running": true } }).to_string();
        assert!(is_audio_status_event(&s));
        let m = serde_json::json!({ "type": "mic_status", "mic": { "running": true } }).to_string();
        assert!(is_audio_status_event(&m));
        let clip = serde_json::json!({ "type": "clipboard", "item": { "text": "hi" } }).to_string();
        assert!(!is_audio_status_event(&clip));
    }
}

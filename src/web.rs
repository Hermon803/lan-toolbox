use crate::core::{
    APP_VERSION, DISK_RESERVE_BYTES, DOWNLOAD_IO_BUF, GITHUB_REPO, SharedFile, UPLOAD_IO_BUF,
    encode_content_disposition, get_all_ipv4, get_disk_free_bytes, is_allowed_update_url,
    make_short_id, now_unix_secs, open_folder_in_explorer, sanitize_filename, unique_dest_path,
};
use crate::state::AppState;
use crate::updater::{check_github_release, download_and_schedule_replace, is_release_binary};
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, stream};
use serde::Deserialize;
use serde_json::json;
use std::io::SeekFrom;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter};

// 内嵌静态资源，实现零外部依赖的单文件 LanToolbox.exe
const MOBILE_HTML: &str = include_str!("../ui/index.html");
const PC_HTML: &str = include_str!("../ui/pc.html");
const STYLE_CSS: &str = include_str!("../ui/style.css");

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(handle_mobile_page))
        .route("/pc", get(handle_pc_page))
        .route("/ui/style.css", get(handle_style_css))
        .route("/api/info", get(handle_info))
        .route("/api/update/check", get(handle_update_check))
        .route("/api/update/apply", post(handle_update_apply))
        .route("/api/files", get(handle_files_list))
        .route(
            "/api/files/upload",
            post(handle_file_upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/files/download/{id}", get(handle_file_download))
        .route("/api/files/{id}", delete(handle_file_delete))
        .route("/api/files/open-folder", post(handle_open_folder))
        .route("/api/clipboard", get(handle_clipboard_list).post(handle_clipboard_push))
        .route("/api/clipboard/clear", post(handle_clipboard_clear))
        .route("/api/audio/toggle", post(handle_audio_toggle))
        .route("/api/audio/device", post(handle_audio_device))
        .route("/ws", get(handle_ui_ws))
        .route("/ws/audio", get(handle_audio_ws))
        .with_state(state)
}

async fn handle_mobile_page() -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Html(MOBILE_HTML),
    )
        .into_response()
}

async fn handle_pc_page() -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Html(PC_HTML),
    )
        .into_response()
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
        "hostname": state.hostname,
        "ips": ips,
        "primaryIp": primary,
        "httpPort": state.http_port,
        "tcpPort": state.tcp_port,
        "discoverPort": state.discover_port,
        "mobileUrl": mobile_url,
        "qrSvg": qr_svg,
        "sharedDir": state.shared_dir.to_string_lossy(),
        "diskFreeBytes": disk_free,
        "audio": state.audio.status(),
        "devices": state.audio.list_devices(),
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
#[serde(rename_all = "camelCase")]
struct UploadQuery {
    source: Option<String>,
    upload_id: Option<String>,
    total_size: Option<u64>,
}

struct PartCleanupGuard {
    path: std::path::PathBuf,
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

async fn handle_file_upload(
    State(state): State<Arc<AppState>>,
    Query(q): Query<UploadQuery>,
    mut multipart: Multipart,
) -> Response {
    let source = match q.source.as_deref() {
        Some("pc") => "pc",
        _ => "phone",
    };

    // 如果前端告知总大小，预先校验目标磁盘剩余空间
    if let Some(expected_total) = q.total_size {
        let free = get_disk_free_bytes(&state.shared_dir);
        if free > 0 && expected_total.saturating_add(DISK_RESERVE_BYTES) > free {
            return (
                StatusCode::INSUFFICIENT_STORAGE,
                Json(json!({
                    "error": format!(
                        "磁盘空间不足：可用 {:.2} GB，需预留 200 MB 安全空间",
                        free as f64 / 1073741824.0
                    )
                })),
            )
                .into_response();
        }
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
                    // 每写入 32MB 检查一次剩余磁盘空间，防止无 Content-Length 的超长流写爆磁盘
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
            name: orig_name,
            stored_name,
            size,
            source: source.to_string(),
            created_at: now_unix_secs(),
        };
        if let Ok(mut map) = state.files.write() {
            map.insert(fid, sf.clone());
        }
        uploaded.push(sf);
    }

    if !uploaded.is_empty() {
        state.broadcast(&json!({ "type": "files_updated" }));
    }
    Json(json!({ "uploaded": uploaded })).into_response()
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
    let sf = state
        .files
        .read()
        .ok()
        .and_then(|m| m.get(&id).cloned());
    let Some(sf) = sf else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "文件不存在" })),
        )
            .into_response();
    };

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

    let stream_state = (file, remaining, vec![0u8; DOWNLOAD_IO_BUF], Arc::clone(&state), handle, guard);
    let body_stream = stream::unfold(stream_state, |(mut file, left, mut buf, st, h, g)| async move {
        if left == 0 {
            return None;
        }
        let to_read = (left as usize).min(buf.len());
        match file.read(&mut buf[..to_read]).await {
            Ok(0) | Err(_) => None,
            Ok(n) => {
                st.record_download_bytes(&h, n as u64);
                let out = Bytes::copy_from_slice(&buf[..n]);
                Some((Ok::<Bytes, std::io::Error>(out), (file, left - n as u64, buf, st, h, g)))
            }
        }
    });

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
    let _ = tokio::fs::remove_file(path).await;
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
    if let Some(item) = state.add_clipboard_item(&body.text, source, true) {
        state.broadcast(&json!({ "type": "clipboard", "item": item }));
        Json(json!({ "ok": true, "item": item })).into_response()
    } else {
        Json(json!({ "ok": true, "duplicate": true })).into_response()
    }
}

async fn handle_clipboard_clear(State(state): State<Arc<AppState>>) -> Response {
    if let Ok(mut v) = state.clipboard.lock() {
        v.clear();
    }
    state.broadcast(&json!({ "type": "clipboard_cleared" }));
    Json(json!({ "ok": true })).into_response()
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

async fn handle_ui_ws(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> Response {
    ws.on_upgrade(move |socket| ui_ws_loop(socket, state))
}

async fn ui_ws_loop(socket: WebSocket, state: Arc<AppState>) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.events_tx.subscribe();
    let (pong_tx, mut pong_rx) = tokio::sync::mpsc::channel::<Message>(8);

    let send_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                Ok(msg) = rx.recv() => {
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
}

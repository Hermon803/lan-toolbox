use crate::core::{APP_VERSION, DISCOVER_REQ, ENC_PCM_FLOAT32, MAGIC};
use crate::state::AppState;
use serde_json::json;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

pub fn spawn_discovery_responder(state: Arc<AppState>) {
    let port = state.discover_port;
    let payload = json!({
        "magic": "LAUD",
        "name": state.hostname,
        "tcpPort": state.tcp_port,
        "httpPort": state.http_port,
        "version": APP_VERSION,
    })
    .to_string()
    .into_bytes();

    std::thread::Builder::new()
        .name("udp-discovery".to_string())
        .spawn(move || {
            let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)) else {
                return;
            };
            let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
            let mut buf = [0u8; 256];
            while !state.is_stopping() {
                match sock.recv_from(&mut buf) {
                    Ok((len, addr)) => {
                        let req = buf[..len].trim_ascii();
                        if req == DISCOVER_REQ {
                            let _ = sock.send_to(&payload, addr);
                        }
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        continue;
                    }
                    Err(_) => {
                        if state.is_stopping() {
                            break;
                        }
                    }
                }
            }
        })
        .ok();
}

pub async fn run_tcp_audio_server(state: Arc<AppState>) -> std::io::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", state.tcp_port)).await?;
    loop {
        if state.is_stopping() {
            break;
        }
        tokio::select! {
            res = listener.accept() => {
                if let Ok((stream, _)) = res {
                    let st = Arc::clone(&state);
                    tokio::spawn(handle_tcp_audio_client(st, stream));
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(300)) => {}
        }
    }
    Ok(())
}

async fn handle_tcp_audio_client(state: Arc<AppState>, mut stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let (client_id, mut rx) = state.audio_hub.add_tcp();

    let status = state.audio.status();
    let frame_bytes: u16 = status.channels.saturating_mul(4);
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(MAGIC);
    header[4..8].copy_from_slice(&status.sample_rate.to_le_bytes());
    header[8..10].copy_from_slice(&status.channels.to_le_bytes());
    header[10..12].copy_from_slice(&ENC_PCM_FLOAT32.to_le_bytes());
    header[12..14].copy_from_slice(&frame_bytes.to_le_bytes());
    header[14..16].copy_from_slice(&0u16.to_le_bytes());

    if stream.write_all(&header).await.is_err() {
        state.audio_hub.remove_tcp(client_id);
        return;
    }

    let heartbeat = 0u32.to_le_bytes();
    let mut frame_buf = Vec::with_capacity(8192);

    loop {
        if state.is_stopping() {
            break;
        }
        match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
            Ok(Some(chunk)) => {
                let len = chunk.len() as u32;
                frame_buf.clear();
                frame_buf.extend_from_slice(&len.to_le_bytes());
                frame_buf.extend_from_slice(&chunk);
                if stream.write_all(&frame_buf).await.is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => {
                if stream.write_all(&heartbeat).await.is_err() {
                    break;
                }
            }
        }
    }

    state.audio_hub.remove_tcp(client_id);
}

pub async fn run_periodic_broadcaster(state: Arc<AppState>) {
    let mut audio_tick = tokio::time::interval(Duration::from_millis(150));
    let mut speed_tick = tokio::time::interval(Duration::from_millis(500));
    let mut last_speed_at = Instant::now();
    let mut last_nonzero_speed = false;

    loop {
        if state.stop_flag.load(Ordering::Relaxed) {
            break;
        }
        tokio::select! {
            _ = audio_tick.tick() => {
                if state.events_tx.receiver_count() > 0 {
                    state.broadcast(&json!({
                        "type": "audio_status",
                        "audio": state.audio.status(),
                    }));
                }
            }
            _ = speed_tick.tick() => {
                let dt = last_speed_at.elapsed().as_secs_f64().max(0.1);
                last_speed_at = Instant::now();
                let (up_bps, down_bps, active) = state.snapshot_transfers(dt);
                let is_active = up_bps > 0 || down_bps > 0 || !active.is_empty();
                if state.events_tx.receiver_count() > 0 && (is_active || last_nonzero_speed) {
                    state.broadcast(&json!({
                        "type": "transfer_stats",
                        "uploadBps": up_bps,
                        "downloadBps": down_bps,
                        "activeTransfers": active,
                    }));
                }
                last_nonzero_speed = is_active;
            }
        }
    }
}

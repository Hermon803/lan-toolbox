use crate::core::{
    APP_VERSION, DISCOVER_REQ, ENC_PCM_FLOAT32, MAGIC, UDP_SUB_F32, UDP_SUB_I16, UDP_UNSUB,
    UdpAudioEncoding,
};
use crate::state::AppState;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

pub fn spawn_discovery_responder(state: Arc<AppState>) {
    let port = state.discover_port;
    let payload = json!({
        "magic": "LAUD",
        "deviceId": state.device_id,
        "name": state.hostname,
        "tcpPort": state.tcp_port,
        "udpAudioPort": state.udp_audio_port,
        "micPort": state.mic_port,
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
            let _ = sock.set_broadcast(true);
            let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
            let bcast_addr = SocketAddrV4::new(Ipv4Addr::BROADCAST, port);

            // 启动时主动广播信标 + 发送发现探测
            let _ = sock.send_to(&payload, bcast_addr);
            let _ = sock.send_to(DISCOVER_REQ, bcast_addr);
            let mut last_beacon = Instant::now();
            let mut last_probe = Instant::now();
            let mut buf = [0u8; 2048];

            while !state.is_stopping() {
                if last_beacon.elapsed() >= Duration::from_secs(5) {
                    let _ = sock.send_to(&payload, bcast_addr);
                    last_beacon = Instant::now();
                }
                if last_probe.elapsed() >= Duration::from_secs(15) {
                    let _ = sock.send_to(DISCOVER_REQ, bcast_addr);
                    last_probe = Instant::now();
                }
                match sock.recv_from(&mut buf) {
                    Ok((len, addr)) => {
                        let req = buf[..len].trim_ascii();
                        if req == DISCOVER_REQ {
                            let _ = sock.send_to(&payload, addr);
                        } else if let Ok(val) = serde_json::from_slice::<Value>(req) {
                            handle_discovery_beacon(&state, &val, addr);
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

fn handle_discovery_beacon(state: &AppState, val: &Value, addr: SocketAddr) {
    if val.get("magic").and_then(|v| v.as_str()) != Some("LAUD") {
        return;
    }
    let Some(peer_id) = val
        .get("deviceId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    if peer_id == state.device_id {
        return;
    }
    let http_port = val
        .get("httpPort")
        .and_then(|v| v.as_u64())
        .and_then(|n| u16::try_from(n).ok())
        .unwrap_or(0);
    if http_port == 0 {
        return;
    }
    let tcp_port = val
        .get("tcpPort")
        .and_then(|v| v.as_u64())
        .and_then(|n| u16::try_from(n).ok())
        .unwrap_or(0);
    let name = val
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let version = val
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let host = match addr.ip() {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(|v4| v4.to_string())
            .unwrap_or_else(|| v6.to_string()),
    };
    state
        .peers
        .record_discovered(peer_id.to_string(), name, host, http_port, tcp_port, version);
}

pub fn spawn_udp_audio_control(state: Arc<AppState>) {
    let port = state.udp_audio_port;
    std::thread::Builder::new()
        .name("udp-audio-ctrl".to_string())
        .spawn(move || {
            let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)) else {
                eprintln!("[audio] bind UDP audio port {port} failed");
                return;
            };
            let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
            let sock = Arc::new(sock);
            state.audio_hub.set_udp_socket(Arc::clone(&sock));

            let mut buf = [0u8; 256];
            let mut last_prune = Instant::now();

            while !state.is_stopping() {
                if last_prune.elapsed() >= Duration::from_secs(1) {
                    state.audio_hub.prune_expired_udp_subs();
                    last_prune = Instant::now();
                }
                match sock.recv_from(&mut buf) {
                    Ok((len, addr)) => {
                        let msg = buf[..len].trim_ascii();
                        if msg == UDP_SUB_F32 {
                            state.audio_hub.upsert_udp_sub(addr, UdpAudioEncoding::Float32);
                        } else if msg == UDP_SUB_I16 {
                            state.audio_hub.upsert_udp_sub(addr, UdpAudioEncoding::Int16);
                        } else if msg == UDP_UNSUB {
                            state.audio_hub.remove_udp_sub(&addr);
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
                    state.broadcast(&json!({
                        "type": "mic_status",
                        "mic": state.mic.status(),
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

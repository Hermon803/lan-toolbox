#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod audio;
mod clipboard;
mod core;
mod dialog;
mod folder_stream;
mod mic;
mod net_services;
mod peers;
mod state;
mod updater;
mod web;

use crate::audio::AudioEngine;
use crate::core::{
    APP_VERSION, AudioClientHub, DEFAULT_DISCOVER_PORT, DEFAULT_HTTP_PORT, DEFAULT_MIC_PORT,
    DEFAULT_TCP_PORT, DEFAULT_UDP_AUDIO_PORT, find_free_port, get_app_dir, get_hostname,
    get_primary_ip, get_shared_dir,
};
use crate::mic::MicReceiverEngine;
use crate::state::AppState;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

struct CliArgs {
    http_port: u16,
    tcp_port: u16,
    discover_port: u16,
    udp_audio_port: u16,
    mic_port: u16,
    device_index: Option<usize>,
    data_dir: Option<PathBuf>,
    browser: bool,
    headless: bool,
}

fn parse_args() -> CliArgs {
    let mut http_port = DEFAULT_HTTP_PORT;
    let mut tcp_port = DEFAULT_TCP_PORT;
    let mut discover_port = DEFAULT_DISCOVER_PORT;
    let mut udp_audio_port = DEFAULT_UDP_AUDIO_PORT;
    let mut mic_port = DEFAULT_MIC_PORT;
    let mut device_index = None;
    let mut data_dir = None;
    let mut browser = false;
    let mut headless = false;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-p" | "--port" => {
                if let Some(v) = it.next()
                    && let Ok(p) = v.parse::<u16>()
                {
                    http_port = p;
                }
            }
            "-t" | "--tcp-port" => {
                if let Some(v) = it.next()
                    && let Ok(p) = v.parse::<u16>()
                {
                    tcp_port = p;
                }
            }
            "--discover-port" => {
                if let Some(v) = it.next()
                    && let Ok(p) = v.parse::<u16>()
                {
                    discover_port = p;
                }
            }
            "--udp-audio-port" => {
                if let Some(v) = it.next()
                    && let Ok(p) = v.parse::<u16>()
                {
                    udp_audio_port = p;
                }
            }
            "--mic-port" => {
                if let Some(v) = it.next()
                    && let Ok(p) = v.parse::<u16>()
                {
                    mic_port = p;
                }
            }
            "-d" | "--device" => {
                if let Some(v) = it.next()
                    && let Ok(d) = v.parse::<usize>()
                {
                    device_index = Some(d);
                }
            }
            "--data-dir" => {
                if let Some(v) = it.next()
                    && !v.trim().is_empty()
                {
                    data_dir = Some(PathBuf::from(v));
                }
            }
            "--browser" => browser = true,
            "--headless" => headless = true,
            _ => {}
        }
    }

    CliArgs {
        http_port,
        tcp_port,
        discover_port,
        udp_audio_port,
        mic_port,
        device_index,
        data_dir,
        browser,
        headless,
    }
}

fn open_default_browser(url: &str) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::PCWSTR;

        let op: Vec<u16> = "open\0".encode_utf16().collect();
        let target: Vec<u16> = format!("{url}\0").encode_utf16().collect();
        unsafe {
            ShellExecuteW(
                None,
                PCWSTR(op.as_ptr()),
                PCWSTR(target.as_ptr()),
                None,
                None,
                SW_SHOWNORMAL,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = url;
    }
}

fn spawn_backend(
    http_port: u16,
    tcp_port: u16,
    discover_port: u16,
    udp_audio_port: u16,
    mic_port: u16,
    device_index: Option<usize>,
    data_dir_opt: Option<PathBuf>,
) -> Result<Arc<AppState>, String> {
    let data_dir = data_dir_opt.unwrap_or_else(get_app_dir);
    let _ = std::fs::create_dir_all(&data_dir);
    let shared_dir = get_shared_dir(&data_dir);
    let hostname = get_hostname();

    let audio_hub = AudioClientHub::default();
    let audio = AudioEngine::new(audio_hub.clone());
    let mic = MicReceiverEngine::new(mic_port);
    let state = AppState::new(
        data_dir,
        hostname,
        http_port,
        tcp_port,
        discover_port,
        udp_audio_port,
        mic_port,
        shared_dir,
        audio_hub,
        Arc::clone(&audio),
        mic,
    );
    audio.start(device_index);

    net_services::spawn_discovery_responder(Arc::clone(&state));
    net_services::spawn_udp_audio_control(Arc::clone(&state));

    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let server_state = Arc::clone(&state);

    std::thread::Builder::new()
        .name("tokio-backend".to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("创建异步运行时失败: {e}")));
                    return;
                }
            };

            rt.block_on(async move {
                server_state
                    .peers
                    .set_runtime_handle(tokio::runtime::Handle::current());
                let listener = match tokio::net::TcpListener::bind(("0.0.0.0", http_port)).await {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("绑定 HTTP 端口 {http_port} 失败: {e}")));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));

                let router = web::build_router(Arc::clone(&server_state));
                let tcp_state = Arc::clone(&server_state);
                let bcast_state = Arc::clone(&server_state);
                let peer_ws_state = Arc::clone(&server_state);
                let stop_state = Arc::clone(&server_state);

                let tcp_task = tokio::spawn(net_services::run_tcp_audio_server(tcp_state));
                let bcast_task = tokio::spawn(net_services::run_periodic_broadcaster(bcast_state));
                let peer_ws_task = tokio::spawn(peers::run_peer_ws_connector(peer_ws_state));

                let shutdown = async move {
                    while !stop_state.is_stopping() {
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    }
                };

                let _ = axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(shutdown)
                .await;

                tcp_task.abort();
                bcast_task.abort();
                peer_ws_task.abort();
            });
        })
        .map_err(|e| format!("启动后台服务线程失败: {e}"))?;

    ready_rx
        .recv_timeout(std::time::Duration::from_secs(8))
        .map_err(|_| "后台服务启动超时".to_string())??;

    // Start Win32 clipboard listener only after Tokio runtime handle is registered.
    clipboard::spawn_clipboard_watcher(Arc::clone(&state));

    Ok(state)
}

#[cfg(windows)]
fn load_window_icon() -> Option<tao::window::Icon> {
    const ICON_PNG: &[u8] = include_bytes!("../assets/icon_rounded.png");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(ICON_PNG));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let buf_len = reader.output_buffer_size()?;
    let mut buf = vec![0u8; buf_len];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for px in raw.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for px in raw.chunks_exact(2) {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        _ => return None,
    };
    tao::window::Icon::from_rgba(rgba, info.width, info.height).ok()
}

#[cfg(windows)]
fn run_webview_window(pc_url: &str, state: Arc<AppState>) -> Result<(), String> {
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoop};
    use tao::window::WindowBuilder;
    use wry::WebViewBuilder;

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("LAN Toolbox · 局域网工具箱")
        .with_inner_size(LogicalSize::new(1080.0, 740.0))
        .with_min_inner_size(LogicalSize::new(820.0, 580.0))
        .with_window_icon(load_window_icon())
        .build(&event_loop)
        .map_err(|e| format!("创建窗口失败: {e}"))?;

    let _webview = WebViewBuilder::new()
        .with_url(pc_url)
        .with_background_color((248, 250, 253, 255))
        .build(&window)
        .map_err(|e| format!("初始化 WebView2 失败: {e}"))?;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            state.request_stop();
            clipboard::stop_clipboard_watcher();
            state.audio.shutdown();
            state.mic.shutdown();
            *control_flow = ControlFlow::Exit;
        }
    });
}

fn wait_until_ctrl_c(state: Arc<AppState>) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    if let Ok(rt) = rt {
        rt.block_on(async {
            let _ = tokio::signal::ctrl_c().await;
        });
    } else {
        while !state.is_stopping() {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    state.request_stop();
    clipboard::stop_clipboard_watcher();
    state.audio.shutdown();
    state.mic.shutdown();
}

fn main() {
    let args = parse_args();
    let http_port = match find_free_port(args.http_port, 20) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[错误] {e}");
            std::process::exit(1);
        }
    };
    let preferred_tcp = if args.tcp_port == http_port {
        args.tcp_port.saturating_add(1)
    } else {
        args.tcp_port
    };
    let tcp_port = match find_free_port(preferred_tcp, 20) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[错误] {e}");
            std::process::exit(1);
        }
    };

    let state = match spawn_backend(
        http_port,
        tcp_port,
        args.discover_port,
        args.udp_audio_port,
        args.mic_port,
        args.device_index,
        args.data_dir,
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[错误] {e}");
            std::process::exit(1);
        }
    };

    let pc_url = format!("http://127.0.0.1:{http_port}/pc");
    let mobile_ip = get_primary_ip();
    println!(
        "LAN Toolbox v{APP_VERSION} (Rust) 已启动 -> 电脑控制台: {pc_url} | 手机访问: http://{mobile_ip}:{http_port}"
    );

    if args.headless {
        wait_until_ctrl_c(state);
        return;
    }

    #[cfg(windows)]
    if !args.browser {
        if let Err(e) = run_webview_window(&pc_url, Arc::clone(&state)) {
            eprintln!("[提示] WebView2 窗口启动失败 ({e})，自动改用默认浏览器打开。");
            open_default_browser(&pc_url);
            wait_until_ctrl_c(state);
        }
        return;
    }

    open_default_browser(&pc_url);
    wait_until_ctrl_c(state);
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn test_load_window_icon_decodes_rounded_png() {
        assert!(load_window_icon().is_some());
    }
}

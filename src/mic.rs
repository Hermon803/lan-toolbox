use crate::core::{MIC_STOP, MicOutputDeviceInfo, MicStatus, parse_mic_packet};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const MAX_RING_DURATION_MS: usize = 80; // 有界环形缓冲上限，防止堆积延迟

enum MicCmd {
    Start(Option<usize>),
    Stop,
    Shutdown,
}

struct MicShared {
    enabled: bool,
    running: bool,
    device_index: Option<usize>,
    device_name: String,
    is_virtual_cable: bool,
    sample_rate: u32,
    channels: u16,
    peak: f32,
    source_ip: Option<String>,
    last_packet_at: Option<Instant>,
    packets_received: u64,
    packets_lost: u64,
    error: Option<String>,
    devices: Vec<MicOutputDeviceInfo>,
}

/// 手机麦克风 -> 电脑输出（推荐输出至 VB-CABLE 的 `CABLE Input`，供聊天/游戏软件选择 `CABLE Output` 作为麦克风）。
pub struct MicReceiverEngine {
    shared: Arc<Mutex<MicShared>>,
    ring: Arc<Mutex<VecDeque<f32>>>,
    cmd_tx: mpsc::Sender<MicCmd>,
    stop_flag: Arc<AtomicBool>,
    mic_port: u16,
}

pub fn is_virtual_cable_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("cable input")
        || lower.contains("vb-audio")
        || lower.contains("virtual cable")
        || lower.contains("vb-cable")
        || lower.contains("virtual audio")
}

impl MicReceiverEngine {
    pub fn new(mic_port: u16) -> Arc<Self> {
        let shared = Arc::new(Mutex::new(MicShared {
            enabled: false,
            running: false,
            device_index: None,
            device_name: "未开启".to_string(),
            is_virtual_cable: false,
            sample_rate: 48000,
            channels: 1,
            peak: 0.0,
            source_ip: None,
            last_packet_at: None,
            packets_received: 0,
            packets_lost: 0,
            error: None,
            devices: Vec::new(),
        }));
        let ring = Arc::new(Mutex::new(VecDeque::with_capacity(8192)));
        let input_meta = Arc::new(Mutex::new((48000u32, 1u16)));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel();

        let worker_shared = Arc::clone(&shared);
        let worker_ring = Arc::clone(&ring);
        let worker_meta = Arc::clone(&input_meta);
        std::thread::Builder::new()
            .name("mic-output".to_string())
            .spawn(move || run_mic_output_worker(worker_shared, worker_ring, worker_meta, cmd_rx))
            .ok();

        let rx_shared = Arc::clone(&shared);
        let rx_ring = Arc::clone(&ring);
        let rx_meta = Arc::clone(&input_meta);
        let rx_stop = Arc::clone(&stop_flag);
        std::thread::Builder::new()
            .name("mic-udp-rx".to_string())
            .spawn(move || run_mic_udp_rx(mic_port, rx_shared, rx_ring, rx_meta, rx_stop))
            .ok();

        Arc::new(Self {
            shared,
            ring,
            cmd_tx,
            stop_flag,
            mic_port,
        })
    }

    #[allow(dead_code)]
    pub fn port(&self) -> u16 {
        self.mic_port
    }

    pub fn list_devices(&self) -> Vec<MicOutputDeviceInfo> {
        self.shared
            .lock()
            .map(|s| s.devices.clone())
            .unwrap_or_default()
    }

    pub fn status(&self) -> MicStatus {
        if let Ok(s) = self.shared.lock() {
            let receiving = s
                .last_packet_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(3));
            let peak = if receiving {
                (s.peak * 10000.0).round() / 10000.0
            } else {
                0.0
            };
            MicStatus {
                enabled: s.enabled,
                running: s.running,
                receiving,
                device_index: s.device_index,
                device_name: s.device_name.clone(),
                is_virtual_cable: s.is_virtual_cable,
                sample_rate: s.sample_rate,
                channels: s.channels,
                peak,
                source_ip: if receiving {
                    s.source_ip.clone()
                } else {
                    None
                },
                packets_received: s.packets_received,
                packets_lost: s.packets_lost,
                error: s.error.clone(),
            }
        } else {
            MicStatus {
                enabled: false,
                running: false,
                receiving: false,
                device_index: None,
                device_name: "未知".to_string(),
                is_virtual_cable: false,
                sample_rate: 48000,
                channels: 1,
                peak: 0.0,
                source_ip: None,
                packets_received: 0,
                packets_lost: 0,
                error: Some("状态锁异常".to_string()),
            }
        }
    }

    pub fn start(&self, device_index: Option<usize>) {
        if let Ok(mut s) = self.shared.lock() {
            s.enabled = true;
            s.error = None;
            s.packets_lost = 0;
        }
        if let Ok(mut r) = self.ring.lock() {
            r.clear();
        }
        let _ = self.cmd_tx.send(MicCmd::Start(device_index));
    }

    pub fn stop(&self) {
        if let Ok(mut s) = self.shared.lock() {
            s.enabled = false;
            s.running = false;
            s.peak = 0.0;
        }
        if let Ok(mut r) = self.ring.lock() {
            r.clear();
        }
        let _ = self.cmd_tx.send(MicCmd::Stop);
    }

    pub fn shutdown(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = self.cmd_tx.send(MicCmd::Shutdown);
    }
}

fn push_mic_samples(
    ring: &Mutex<VecDeque<f32>>,
    sample_rate: u32,
    channels: u16,
    pcm_i16_le: &[u8],
) -> f32 {
    let ch = channels.max(1) as usize;
    let max_samples = ((sample_rate as usize) * ch * MAX_RING_DURATION_MS / 1000).max(1024);
    let mut peak = 0.0f32;
    if let Ok(mut q) = ring.lock() {
        for chunk in pcm_i16_le.chunks_exact(2) {
            let s = i16::from_le_bytes([chunk[0], chunk[1]]) as f32 / 32768.0;
            let a = s.abs();
            if a > peak {
                peak = a;
            }
            q.push_back(s);
        }
        if q.len() > max_samples {
            let drop_n = q.len() - max_samples;
            q.drain(..drop_n);
        }
    }
    peak.min(1.0)
}

fn run_mic_udp_rx(
    mic_port: u16,
    shared: Arc<Mutex<MicShared>>,
    ring: Arc<Mutex<VecDeque<f32>>>,
    input_meta: Arc<Mutex<(u32, u16)>>,
    stop_flag: Arc<AtomicBool>,
) {
    let sock = match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, mic_port)) {
        Ok(s) => s,
        Err(e) => {
            if let Ok(mut st) = shared.lock() {
                st.error = Some(format!("绑定麦克风 UDP 端口 {mic_port} 失败: {e}"));
            }
            return;
        }
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(300)));

    let mut buf = [0u8; 4096];
    let mut last_seq: Option<u32> = None;
    let mut last_peak_at = Instant::now();
    let mut local_peak = 0.0f32;

    while !stop_flag.load(Ordering::Relaxed) {
        match sock.recv_from(&mut buf) {
            Ok((len, addr)) => {
                let data = &buf[..len];
                if data.trim_ascii() == MIC_STOP {
                    last_seq = None;
                    local_peak = 0.0;
                    if let Ok(mut q) = ring.lock() {
                        q.clear();
                    }
                    if let Ok(mut st) = shared.lock() {
                        st.last_packet_at = None;
                        st.peak = 0.0;
                        st.source_ip = None;
                    }
                    continue;
                }
                let Some(pkt) = parse_mic_packet(data) else {
                    continue;
                };

                let mut lost_delta = 0u64;
                if let Some(prev) = last_seq {
                    let diff = pkt.seq.wrapping_sub(prev) as i32;
                    if diff <= 0 {
                        // 丢弃重复或乱序旧包（但允许新会话重置序列号）
                        if diff > -1000 {
                            continue;
                        }
                    } else if diff > 1 && diff < 500 {
                        lost_delta = (diff - 1) as u64;
                    }
                }
                last_seq = Some(pkt.seq);

                if let Ok(mut meta) = input_meta.lock() {
                    if *meta != (pkt.sample_rate, pkt.channels) {
                        *meta = (pkt.sample_rate, pkt.channels);
                        if let Ok(mut q) = ring.lock() {
                            q.clear();
                        }
                    }
                }

                let batch_peak =
                    push_mic_samples(&ring, pkt.sample_rate, pkt.channels, pkt.pcm_i16_le);
                if batch_peak > local_peak {
                    local_peak = batch_peak;
                }

                let ip_str = match addr.ip() {
                    IpAddr::V4(v4) => v4.to_string(),
                    IpAddr::V6(v6) => v6
                        .to_ipv4_mapped()
                        .map(|v4| v4.to_string())
                        .unwrap_or_else(|| v6.to_string()),
                };

                let now = Instant::now();
                let flush_peak = now.duration_since(last_peak_at).as_millis() >= 60;
                if let Ok(mut st) = shared.lock() {
                    st.sample_rate = pkt.sample_rate;
                    st.channels = pkt.channels;
                    st.source_ip = Some(ip_str);
                    st.last_packet_at = Some(now);
                    st.packets_received = st.packets_received.saturating_add(1);
                    st.packets_lost = st.packets_lost.saturating_add(lost_delta);
                    if flush_peak {
                        st.peak = local_peak;
                        local_peak = 0.0;
                        last_peak_at = now;
                    }
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                if last_peak_at.elapsed() >= Duration::from_secs(1) {
                    local_peak = 0.0;
                    if let Ok(mut st) = shared.lock()
                        && st
                            .last_packet_at
                            .is_none_or(|t| t.elapsed() >= Duration::from_secs(3))
                    {
                        st.peak = 0.0;
                        last_seq = None;
                    }
                }
            }
            Err(_) => {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
            }
        }
    }
}

#[cfg(windows)]
fn run_mic_output_worker(
    shared: Arc<Mutex<MicShared>>,
    ring: Arc<Mutex<VecDeque<f32>>>,
    input_meta: Arc<Mutex<(u32, u16)>>,
    cmd_rx: mpsc::Receiver<MicCmd>,
) {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{BufferSize, Sample, SampleFormat, Stream, StreamConfig};

    let host = cpal::default_host();

    let enumerate = || -> (Vec<MicOutputDeviceInfo>, Vec<cpal::Device>) {
        let default_name = host
            .default_output_device()
            .and_then(|d| d.description().ok().map(|desc| desc.name().to_string()));
        let mut infos = Vec::new();
        let mut devs = Vec::new();
        if let Ok(iter) = host.output_devices() {
            for (idx, dev) in iter.enumerate() {
                let name = dev
                    .description()
                    .map(|d| d.name().to_string())
                    .unwrap_or_else(|_| format!("输出设备 {idx}"));
                let cfg = dev.default_output_config().ok();
                let sample_rate = cfg.as_ref().map(|c| c.sample_rate()).unwrap_or(48000);
                let channels = cfg.as_ref().map(|c| c.channels().max(1)).unwrap_or(2);
                let is_default = default_name.as_deref() == Some(name.as_str());
                let is_virtual_cable = is_virtual_cable_name(&name);
                infos.push(MicOutputDeviceInfo {
                    index: idx,
                    name,
                    sample_rate,
                    channels,
                    is_default,
                    is_virtual_cable,
                });
                devs.push(dev);
            }
        }
        (infos, devs)
    };

    let (init_infos, _) = enumerate();
    let default_cable = init_infos.iter().find(|d| d.is_virtual_cable).map(|d| d.index);
    if let Ok(mut s) = shared.lock() {
        s.devices = init_infos.clone();
        if let Some(idx) = default_cable {
            s.device_index = Some(idx);
            s.device_name = init_infos[idx].name.clone();
            s.is_virtual_cable = true;
        }
    }

    let mut active_stream: Option<Stream> = None;

    let build_output = |device_index: Option<usize>| -> Result<Stream, String> {
        let (infos, devs) = enumerate();
        if let Ok(mut s) = shared.lock() {
            s.devices = infos.clone();
        }
        if devs.is_empty() {
            return Err("未找到可用的音频输出设备".to_string());
        }

        // 优先使用用户指定设备；其次自动优先选中 VB-CABLE 虚拟声卡
        let target_idx = device_index
            .filter(|i| *i < devs.len())
            .or_else(|| infos.iter().position(|d| d.is_virtual_cable))
            .or_else(|| infos.iter().position(|d| d.is_default))
            .unwrap_or(0);

        let dev = &devs[target_idx];
        let info = &infos[target_idx];
        let default_cfg = dev
            .default_output_config()
            .map_err(|e| format!("读取输出设备格式失败: {e}"))?;

        let out_sr = default_cfg.sample_rate();
        let out_ch = default_cfg.channels().max(1) as usize;
        let sample_format = default_cfg.sample_format();

        let err_shared = Arc::clone(&shared);
        let err_fn = move |err: cpal::Error| {
            if crate::audio::is_transient_audio_error(&err) {
                return;
            }
            if let Ok(mut s) = err_shared.lock() {
                s.running = false;
                s.error = Some(format!("麦克风输出异常: {err}"));
            }
        };

        let make_stream = |cfg: StreamConfig| -> Result<Stream, cpal::Error> {
            let ring_cb = Arc::clone(&ring);
            let meta_cb = Arc::clone(&input_meta);
            let mut frac_pos = 0.0f64;
            let mut cur_frame = [0.0f32; 2];
            let mut next_frame = [0.0f32; 2];
            let mut has_next = false;

            let mut next_out_frame = move || -> [f32; 2] {
                let (in_sr, in_ch) = meta_cb.lock().map(|m| *m).unwrap_or((48000, 1));
                let step = (in_sr.max(8000) as f64) / (out_sr.max(8000) as f64);
                let pop_frame = |q: &mut VecDeque<f32>| -> Option<[f32; 2]> {
                    if in_ch <= 1 {
                        let s = q.pop_front()?;
                        Some([s, s])
                    } else {
                        let l = q.pop_front()?;
                        let r = q.pop_front().unwrap_or(l);
                        Some([l, r])
                    }
                };

                let Ok(mut q) = ring_cb.lock() else {
                    return [0.0, 0.0];
                };

                if !has_next {
                    if let Some(f) = pop_frame(&mut q) {
                        cur_frame = f;
                        next_frame = pop_frame(&mut q).unwrap_or(f);
                        has_next = true;
                        frac_pos = 0.0;
                    } else {
                        return [0.0, 0.0];
                    }
                }

                let t = frac_pos as f32;
                let out = [
                    cur_frame[0] + (next_frame[0] - cur_frame[0]) * t,
                    cur_frame[1] + (next_frame[1] - cur_frame[1]) * t,
                ];

                frac_pos += step;
                while frac_pos >= 1.0 {
                    frac_pos -= 1.0;
                    cur_frame = next_frame;
                    if let Some(f) = pop_frame(&mut q) {
                        next_frame = f;
                    } else {
                        has_next = false;
                        frac_pos = 0.0;
                        break;
                    }
                }
                out
            };

            match sample_format {
                SampleFormat::F32 => dev.build_output_stream(
                    cfg,
                    move |data: &mut [f32], _| {
                        for frame in data.chunks_mut(out_ch) {
                            let lr = next_out_frame();
                            for (i, slot) in frame.iter_mut().enumerate() {
                                *slot = if i == 1 { lr[1] } else { lr[0] };
                            }
                        }
                    },
                    err_fn.clone(),
                    None,
                ),
                SampleFormat::I16 => dev.build_output_stream(
                    cfg,
                    move |data: &mut [i16], _| {
                        for frame in data.chunks_mut(out_ch) {
                            let lr = next_out_frame();
                            for (i, slot) in frame.iter_mut().enumerate() {
                                let v = if i == 1 { lr[1] } else { lr[0] };
                                *slot = i16::from_sample(v.clamp(-1.0, 1.0));
                            }
                        }
                    },
                    err_fn.clone(),
                    None,
                ),
                SampleFormat::U16 => dev.build_output_stream(
                    cfg,
                    move |data: &mut [u16], _| {
                        for frame in data.chunks_mut(out_ch) {
                            let lr = next_out_frame();
                            for (i, slot) in frame.iter_mut().enumerate() {
                                let v = if i == 1 { lr[1] } else { lr[0] };
                                *slot = u16::from_sample(v.clamp(-1.0, 1.0));
                            }
                        }
                    },
                    err_fn.clone(),
                    None,
                ),
                SampleFormat::I32 => dev.build_output_stream(
                    cfg,
                    move |data: &mut [i32], _| {
                        for frame in data.chunks_mut(out_ch) {
                            let lr = next_out_frame();
                            for (i, slot) in frame.iter_mut().enumerate() {
                                let v = if i == 1 { lr[1] } else { lr[0] };
                                *slot = i32::from_sample(v.clamp(-1.0, 1.0));
                            }
                        }
                    },
                    err_fn.clone(),
                    None,
                ),
                other => Err(cpal::Error::with_message(
                    cpal::ErrorKind::UnsupportedOperation,
                    format!("不支持的输出格式: {other:?}"),
                )),
            }
        };

        let fixed_cfg = StreamConfig {
            channels: out_ch as u16,
            sample_rate: out_sr,
            buffer_size: BufferSize::Fixed(256),
        };
        let default_stream_cfg = StreamConfig {
            channels: out_ch as u16,
            sample_rate: out_sr,
            buffer_size: BufferSize::Default,
        };
        let stream = make_stream(fixed_cfg)
            .or_else(|_| make_stream(default_stream_cfg))
            .map_err(|e| format!("创建麦克风输出流失败: {e}"))?;
        stream
            .play()
            .map_err(|e| format!("启动麦克风输出失败: {e}"))?;

        if let Ok(mut s) = shared.lock() {
            s.device_index = Some(target_idx);
            s.device_name = info.name.clone();
            s.is_virtual_cable = info.is_virtual_cable;
            s.running = true;
            s.error = None;
        }
        Ok(stream)
    };

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            MicCmd::Start(idx) => {
                drop(active_stream.take());
                match build_output(idx) {
                    Ok(stream) => active_stream = Some(stream),
                    Err(e) => {
                        if let Ok(mut s) = shared.lock() {
                            s.running = false;
                            s.error = Some(e);
                        }
                    }
                }
            }
            MicCmd::Stop => {
                drop(active_stream.take());
                if let Ok(mut s) = shared.lock() {
                    s.running = false;
                    s.peak = 0.0;
                }
            }
            MicCmd::Shutdown => {
                drop(active_stream.take());
                break;
            }
        }
    }
}

#[cfg(not(windows))]
fn run_mic_output_worker(
    shared: Arc<Mutex<MicShared>>,
    _ring: Arc<Mutex<VecDeque<f32>>>,
    _input_meta: Arc<Mutex<(u32, u16)>>,
    cmd_rx: mpsc::Receiver<MicCmd>,
) {
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            MicCmd::Start(_) => {
                if let Ok(mut s) = shared.lock() {
                    s.running = false;
                    s.error = Some("当前平台不支持 Windows 麦克风虚拟输出".to_string());
                }
            }
            MicCmd::Stop => {}
            MicCmd::Shutdown => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_virtual_cable_name() {
        assert!(is_virtual_cable_name("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(is_virtual_cable_name("VB-Cable Input"));
        assert!(!is_virtual_cable_name("扬声器 (Realtek(R) Audio)"));
    }

    #[test]
    fn test_push_mic_samples_bounded_ring() {
        let ring = Mutex::new(VecDeque::new());
        let mut pcm = Vec::new();
        for _ in 0..8000 {
            pcm.extend_from_slice(&16384i16.to_le_bytes());
        }
        let peak = push_mic_samples(&ring, 48000, 1, &pcm);
        assert!((peak - 0.5).abs() < 0.01);
        let len = ring.lock().unwrap().len();
        // 48000 * 80ms = 3840 samples max
        assert!(len <= 3840);
    }
}

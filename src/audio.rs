use crate::core::{AudioClientHub, AudioDeviceInfo, AudioStatus};
use std::sync::{Arc, Mutex, mpsc};

enum AudioCmd {
    Start(Option<usize>),
    Stop,
    Shutdown,
}

struct AudioShared {
    enabled: bool,
    running: bool,
    device_index: Option<usize>,
    device_name: String,
    sample_rate: u32,
    channels: u16,
    peak: f32,
    error: Option<String>,
    devices: Vec<AudioDeviceInfo>,
}

pub struct AudioEngine {
    shared: Arc<Mutex<AudioShared>>,
    hub: AudioClientHub,
    cmd_tx: mpsc::Sender<AudioCmd>,
}

impl AudioEngine {
    pub fn new(hub: AudioClientHub) -> Arc<Self> {
        let shared = Arc::new(Mutex::new(AudioShared {
            enabled: true,
            running: false,
            device_index: None,
            device_name: "未初始化".to_string(),
            sample_rate: 48000,
            channels: 2,
            peak: 0.0,
            error: None,
            devices: Vec::new(),
        }));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let worker_hub = hub.clone();

        std::thread::Builder::new()
            .name("audio-engine".to_string())
            .spawn(move || run_audio_worker(worker_shared, worker_hub, cmd_rx))
            .ok();

        Arc::new(Self {
            shared,
            hub,
            cmd_tx,
        })
    }

    pub fn list_devices(&self) -> Vec<AudioDeviceInfo> {
        self.shared
            .lock()
            .map(|s| s.devices.clone())
            .unwrap_or_default()
    }

    pub fn status(&self) -> AudioStatus {
        let (app_clients, udp_clients, web_audio_clients) = self.hub.counts();
        if let Ok(s) = self.shared.lock() {
            AudioStatus {
                enabled: s.enabled,
                running: s.running,
                device_index: s.device_index,
                device_name: s.device_name.clone(),
                sample_rate: s.sample_rate,
                channels: s.channels,
                peak: (s.peak * 10000.0).round() / 10000.0,
                app_clients,
                udp_clients,
                web_audio_clients,
                error: s.error.clone(),
            }
        } else {
            AudioStatus {
                enabled: false,
                running: false,
                device_index: None,
                device_name: "未知".to_string(),
                sample_rate: 48000,
                channels: 2,
                peak: 0.0,
                app_clients,
                udp_clients,
                web_audio_clients,
                error: Some("状态锁异常".to_string()),
            }
        }
    }

    pub fn start(&self, device_index: Option<usize>) {
        if let Ok(mut s) = self.shared.lock() {
            s.enabled = true;
            s.error = None;
        }
        let _ = self.cmd_tx.send(AudioCmd::Start(device_index));
    }

    pub fn stop(&self) {
        if let Ok(mut s) = self.shared.lock() {
            s.enabled = false;
            s.running = false;
            s.peak = 0.0;
        }
        let _ = self.cmd_tx.send(AudioCmd::Stop);
    }

    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(AudioCmd::Shutdown);
    }
}

#[cfg(any(windows, test))]
pub(crate) fn is_transient_audio_error(err: &cpal::Error) -> bool {
    match err.kind() {
        cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied => true,
        _ => {
            let msg = err.to_string().to_ascii_lowercase();
            msg.contains("xrun") || msg.contains("underrun") || msg.contains("overrun")
        }
    }
}

#[cfg(windows)]
fn run_audio_worker(
    shared: Arc<Mutex<AudioShared>>,
    hub: AudioClientHub,
    cmd_rx: mpsc::Receiver<AudioCmd>,
) {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{BufferSize, Sample, SampleFormat, Stream, StreamConfig};
    use std::time::Instant;

    let host = cpal::default_host();

    let enumerate = || -> (Vec<AudioDeviceInfo>, Vec<cpal::Device>) {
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
                let channels = cfg
                    .as_ref()
                    .map(|c| c.channels().clamp(1, 2))
                    .unwrap_or(2);
                let is_default = default_name.as_deref() == Some(name.as_str());
                infos.push(AudioDeviceInfo {
                    index: idx,
                    name,
                    sample_rate,
                    channels,
                    is_default,
                });
                devs.push(dev);
            }
        }
        (infos, devs)
    };

    let (init_infos, _) = enumerate();
    if let Ok(mut s) = shared.lock() {
        s.devices = init_infos;
    }

    let mut active_stream: Option<Stream> = None;

    let build_loopback = |device_index: Option<usize>| -> Result<Stream, String> {
        let (infos, devs) = enumerate();
        if let Ok(mut s) = shared.lock() {
            s.devices = infos.clone();
        }
        if devs.is_empty() {
            return Err("未找到可用的 Windows 音频输出设备（WASAPI Loopback）".to_string());
        }

        let target_idx = device_index
            .filter(|i| *i < devs.len())
            .or_else(|| infos.iter().position(|d| d.is_default))
            .unwrap_or(0);

        let dev = &devs[target_idx];
        let info = &infos[target_idx];
        let default_cfg = dev
            .default_output_config()
            .map_err(|e| format!("读取音频设备格式失败: {e}"))?;

        let sample_rate = default_cfg.sample_rate();
        let src_channels = default_cfg.channels().max(1) as usize;
        let out_channels = src_channels.min(2) as u16;
        let sample_format = default_cfg.sample_format();

        let err_shared = Arc::clone(&shared);
        let last_transient_log = Arc::new(Mutex::new(Option::<Instant>::None));
        let err_fn = move |err: cpal::Error| {
            if is_transient_audio_error(&err) {
                let should_log = last_transient_log
                    .lock()
                    .map(|mut last| match *last {
                        Some(prev) if prev.elapsed().as_secs() < 5 => false,
                        _ => {
                            *last = Some(Instant::now());
                            true
                        }
                    })
                    .unwrap_or(false);
                if should_log {
                    eprintln!("[audio] transient warning (ignored): {err}");
                }
                return;
            }
            if let Ok(mut s) = err_shared.lock() {
                s.running = false;
                s.peak = 0.0;
                s.error = Some(format!("音频采集异常: {err}"));
            }
        };

        let make_stream = |cfg: StreamConfig| -> Result<Stream, cpal::Error> {
            let shared_cb = Arc::clone(&shared);
            let hub_cb = hub.clone();
            let mut last_peak_at = Instant::now();
            let mut local_peak = 0.0f32;
            let mut pcm_f32_bytes: Vec<u8> = Vec::with_capacity(4096);

            let mut push_f32_samples = move |iter: &mut dyn Iterator<Item = f32>| {
                pcm_f32_bytes.clear();
                let mut ch_idx = 0usize;
                let mut peak_batch = 0.0f32;
                for sample in iter {
                    let s = sample.clamp(-1.0, 1.0);
                    if ch_idx < out_channels as usize {
                        let a = s.abs();
                        if a > peak_batch {
                            peak_batch = a;
                        }
                        pcm_f32_bytes.extend_from_slice(&s.to_le_bytes());
                    }
                    ch_idx += 1;
                    if ch_idx >= src_channels {
                        ch_idx = 0;
                    }
                }
                if peak_batch > local_peak {
                    local_peak = peak_batch;
                }
                if last_peak_at.elapsed().as_millis() >= 80 {
                    if let Ok(mut st) = shared_cb.lock() {
                        if st.enabled {
                            st.peak = local_peak.min(1.0);
                            if st.error.is_some() {
                                st.error = None;
                            }
                            if !st.running {
                                st.running = true;
                            }
                        }
                    }
                    local_peak = 0.0;
                    last_peak_at = Instant::now();
                }
                if !pcm_f32_bytes.is_empty() {
                    hub_cb.fanout_f32(&pcm_f32_bytes);
                }
            };

            match sample_format {
                SampleFormat::F32 => dev.build_input_stream(
                    cfg,
                    move |data: &[f32], _| {
                        let mut it = data.iter().copied();
                        push_f32_samples(&mut it);
                    },
                    err_fn.clone(),
                    None,
                ),
                SampleFormat::I16 => dev.build_input_stream(
                    cfg,
                    move |data: &[i16], _| {
                        let mut it = data.iter().map(|&x| f32::from_sample(x));
                        push_f32_samples(&mut it);
                    },
                    err_fn.clone(),
                    None,
                ),
                SampleFormat::U16 => dev.build_input_stream(
                    cfg,
                    move |data: &[u16], _| {
                        let mut it = data.iter().map(|&x| f32::from_sample(x));
                        push_f32_samples(&mut it);
                    },
                    err_fn.clone(),
                    None,
                ),
                SampleFormat::I32 => dev.build_input_stream(
                    cfg,
                    move |data: &[i32], _| {
                        let mut it = data.iter().map(|&x| f32::from_sample(x));
                        push_f32_samples(&mut it);
                    },
                    err_fn.clone(),
                    None,
                ),
                SampleFormat::F64 => dev.build_input_stream(
                    cfg,
                    move |data: &[f64], _| {
                        let mut it = data.iter().map(|&x| x as f32);
                        push_f32_samples(&mut it);
                    },
                    err_fn.clone(),
                    None,
                ),
                other => {
                    return Err(cpal::Error::with_message(
                        cpal::ErrorKind::UnsupportedOperation,
                        format!("不支持的音频采样格式: {other:?}"),
                    ));
                }
            }
        };

        // 优先低延迟固定帧缓冲；部分设备不支持则自动回退默认缓冲
        let fixed_cfg = StreamConfig {
            channels: src_channels as u16,
            sample_rate,
            buffer_size: BufferSize::Fixed(crate::core::CHUNK_FRAMES as u32),
        };
        let default_stream_cfg = StreamConfig {
            channels: src_channels as u16,
            sample_rate,
            buffer_size: BufferSize::Default,
        };
        let stream = make_stream(fixed_cfg)
            .or_else(|_| make_stream(default_stream_cfg))
            .map_err(|e| format!("创建 WASAPI Loopback 流失败: {e}"))?;

        stream
            .play()
            .map_err(|e| format!("启动音频采集失败: {e}"))?;

        hub.set_stream_meta(sample_rate, out_channels);
        if let Ok(mut s) = shared.lock() {
            s.device_index = Some(target_idx);
            s.device_name = info.name.clone();
            s.sample_rate = sample_rate;
            s.channels = out_channels;
            s.running = true;
            s.error = None;
        }
        Ok(stream)
    };

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            AudioCmd::Start(idx) => {
                // 先释放旧流再打开新设备
                drop(active_stream.take());
                match build_loopback(idx) {
                    Ok(stream) => active_stream = Some(stream),
                    Err(e) => {
                        if let Ok(mut s) = shared.lock() {
                            s.running = false;
                            s.peak = 0.0;
                            s.error = Some(e);
                        }
                    }
                }
            }
            AudioCmd::Stop => {
                drop(active_stream.take());
                if let Ok(mut s) = shared.lock() {
                    s.running = false;
                    s.peak = 0.0;
                }
            }
            AudioCmd::Shutdown => {
                drop(active_stream.take());
                break;
            }
        }
    }
}

#[cfg(not(windows))]
fn run_audio_worker(
    shared: Arc<Mutex<AudioShared>>,
    _hub: AudioClientHub,
    cmd_rx: mpsc::Receiver<AudioCmd>,
) {
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            AudioCmd::Start(_) => {
                if let Ok(mut s) = shared.lock() {
                    s.running = false;
                    s.error = Some("当前平台不支持 Windows WASAPI Loopback 采集".to_string());
                }
            }
            AudioCmd::Stop => {}
            AudioCmd::Shutdown => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_transient_audio_errors_ignored() {
        assert!(is_transient_audio_error(&cpal::Error::new(
            cpal::ErrorKind::Xrun
        )));
        assert!(is_transient_audio_error(&cpal::Error::with_message(
            cpal::ErrorKind::BackendError,
            "A buffer underrun or overrun occurred."
        )));
        assert!(is_transient_audio_error(&cpal::Error::new(
            cpal::ErrorKind::RealtimeDenied
        )));
        assert!(!is_transient_audio_error(&cpal::Error::new(
            cpal::ErrorKind::DeviceNotAvailable
        )));
        assert!(!is_transient_audio_error(&cpal::Error::new(
            cpal::ErrorKind::StreamInvalidated
        )));
        assert!(!is_transient_audio_error(&cpal::Error::new(
            cpal::ErrorKind::DeviceChanged
        )));
    }
}

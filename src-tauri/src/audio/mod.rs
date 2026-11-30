pub mod resampler;
pub mod vad;
pub mod wav;

use crate::audio::resampler::downsample_to_16k_mono;
use crate::audio::vad::{VadConfig, VadProcessor};
use crate::audio::wav::encode_wav_16khz_mono;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioLevelPayload {
    pub rms: f32,
    pub speech_active: bool,
    pub device_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceInfo {
    pub name: String,
    pub is_default: bool,
}

pub struct AudioCaptureManager {
    running: Arc<AtomicBool>,
    flush_requested: Arc<AtomicBool>,
    vad_config: Arc<Mutex<VadConfig>>,
    active_device: Arc<Mutex<String>>,
}

impl AudioCaptureManager {
    pub fn new(initial_vad: VadConfig) -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            flush_requested: Arc::new(AtomicBool::new(false)),
            vad_config: Arc::new(Mutex::new(initial_vad)),
            active_device: Arc::new(Mutex::new(String::new())),
        }
    }

    pub fn update_vad_config(&self, config: VadConfig) {
        if let Ok(mut guard) = self.vad_config.lock() {
            *guard = config;
        }
    }

    pub fn request_flush(&self) {
        self.flush_requested.store(true, Ordering::SeqCst);
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn list_output_devices() -> Vec<AudioDeviceInfo> {
        let host = cpal::default_host();
        let default_name = host
            .default_output_device()
            .and_then(|d| d.name().ok())
            .unwrap_or_default();

        host.output_devices()
            .map(|devices| {
                devices
                    .filter_map(|d| d.name().ok())
                    .map(|name| AudioDeviceInfo {
                        is_default: name == default_name,
                        name,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn start(
        &self,
        app: AppHandle,
        utterance_tx: mpsc::UnboundedSender<Vec<u8>>,
        preferred_device: Option<String>,
    ) -> Result<String, String> {
        if self.running.swap(true, Ordering::SeqCst) {
            let name = self
                .active_device
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "System Loopback".to_string());
            return Ok(name);
        }

        let host = cpal::default_host();
        let device = if let Some(ref target) = preferred_device {
            host.output_devices()
                .ok()
                .and_then(|mut list| list.find(|d| d.name().ok().as_deref() == Some(target)))
                .or_else(|| host.default_output_device())
        } else {
            host.default_output_device()
        }
        .ok_or_else(|| {
            self.running.store(false, Ordering::SeqCst);
            "No system output audio device found for loopback capture".to_string()
        })?;

        let device_name = device
            .name()
            .unwrap_or_else(|_| "Default System Output".to_string());

        if let Ok(mut guard) = self.active_device.lock() {
            *guard = device_name.clone();
        }

        let supported_config = device.default_output_config().map_err(|e| {
            self.running.store(false, Ordering::SeqCst);
            format!("Failed to query output audio config: {e}")
        })?;

        let sample_format = supported_config.sample_format();
        let stream_config: StreamConfig = supported_config.into();
        let src_rate = stream_config.sample_rate.0;
        let channels = stream_config.channels;

        let running = Arc::clone(&self.running);
        let flush_requested = Arc::clone(&self.flush_requested);
        let vad_config = Arc::clone(&self.vad_config);
        let dev_name_clone = device_name.clone();

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

        std::thread::spawn(move || {
            let initial_cfg = vad_config
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let vad = Arc::new(Mutex::new(VadProcessor::new(initial_cfg)));
            let last_level_emit = Arc::new(Mutex::new(Instant::now()));

            let vad_cb = Arc::clone(&vad);
            let vad_cfg_cb = Arc::clone(&vad_config);
            let app_cb = app.clone();
            let tx_cb = utterance_tx.clone();
            let dev_cb = dev_name_clone.clone();
            let emit_timer = Arc::clone(&last_level_emit);

            let process_f32 = move |samples: &[f32]| {
                let mono_16k = downsample_to_16k_mono(samples, src_rate, channels);
                if mono_16k.is_empty() {
                    return;
                }

                let (completed, rms, speech_active) = {
                    let Ok(mut guard) = vad_cb.lock() else {
                        return;
                    };
                    if let Ok(cfg) = vad_cfg_cb.lock() {
                        guard.update_config(cfg.clone());
                    }
                    let (chunks, rms) = guard.push_samples(&mono_16k);
                    (chunks, rms, guard.is_in_speech())
                };

                if let Ok(mut last) = emit_timer.lock() {
                    if last.elapsed() >= Duration::from_millis(65) {
                        *last = Instant::now();
                        let _ = app_cb.emit(
                            "audio:level",
                            AudioLevelPayload {
                                rms,
                                speech_active,
                                device_name: dev_cb.clone(),
                            },
                        );
                    }
                }

                for chunk in completed {
                    let wav = encode_wav_16khz_mono(&chunk);
                    let _ = tx_cb.send(wav);
                }
            };

            let app_err = app.clone();
            let running_err = Arc::clone(&running);
            let err_fn = move |err: cpal::StreamError| {
                running_err.store(false, Ordering::SeqCst);
                let _ = app_err.emit("audio:error", format!("Audio loopback error: {err}"));
            };

            let stream_res = match sample_format {
                SampleFormat::F32 => device.build_input_stream(
                    &stream_config,
                    move |data: &[f32], _| process_f32(data),
                    err_fn,
                    None,
                ),
                SampleFormat::I16 => device.build_input_stream(
                    &stream_config,
                    move |data: &[i16], _| {
                        let f32_buf: Vec<f32> =
                            data.iter().map(|&s| s as f32 / i16::MAX as f32).collect();
                        process_f32(&f32_buf);
                    },
                    err_fn,
                    None,
                ),
                SampleFormat::U16 => device.build_input_stream(
                    &stream_config,
                    move |data: &[u16], _| {
                        let f32_buf: Vec<f32> = data
                            .iter()
                            .map(|&s| (s as f32 / u16::MAX as f32) * 2.0 - 1.0)
                            .collect();
                        process_f32(&f32_buf);
                    },
                    err_fn,
                    None,
                ),
                other => {
                    let _ = ready_tx.send(Err(format!("Unsupported sample format: {other:?}")));
                    running.store(false, Ordering::SeqCst);
                    return;
                }
            };

            let stream = match stream_res {
                Ok(s) => s,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!(
                        "Failed to open WASAPI loopback stream on '{dev_name_clone}': {e}"
                    )));
                    running.store(false, Ordering::SeqCst);
                    return;
                }
            };

            if let Err(e) = stream.play() {
                let _ = ready_tx.send(Err(format!("Failed to start loopback stream: {e}")));
                running.store(false, Ordering::SeqCst);
                return;
            }

            let _ = ready_tx.send(Ok(()));

            while running.load(Ordering::SeqCst) {
                if flush_requested.swap(false, Ordering::SeqCst) {
                    if let Ok(mut guard) = vad.lock() {
                        if let Some(chunk) = guard.flush() {
                            let wav = encode_wav_16khz_mono(&chunk);
                            let _ = utterance_tx.send(wav);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(30));
            }

            // Flush any remaining active utterance on clean stop.
            if let Ok(mut guard) = vad.lock() {
                if let Some(chunk) = guard.flush() {
                    let wav = encode_wav_16khz_mono(&chunk);
                    let _ = utterance_tx.send(wav);
                }
            }
            drop(stream);
            let _ = app.emit(
                "audio:level",
                AudioLevelPayload {
                    rms: 0.0,
                    speech_active: false,
                    device_name: dev_name_clone,
                },
            );
        });

        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(device_name),
            Ok(Err(err)) => {
                self.running.store(false, Ordering::SeqCst);
                Err(err)
            }
            Err(_) => {
                self.running.store(false, Ordering::SeqCst);
                Err("Timed out initializing system audio loopback".to_string())
            }
        }
    }
}

pub mod resampler;
pub mod vad;
pub mod wav;

use crate::audio::resampler::downsample_to_16k_mono;
use crate::audio::vad::{VadConfig, VadProcessor};
use crate::audio::wav::{encode_wav_16khz_mono, f32_samples_to_pcm16_le};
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

#[derive(Debug, Clone)]
pub struct AudioUtterance {
    pub wav_bytes: Vec<u8>,
    pub vad_end_at: Instant,
    pub is_preview: bool,
}

pub struct AudioCaptureManager {
    running: Arc<AtomicBool>,
    flush_requested: Arc<AtomicBool>,
    vad_config: Arc<Mutex<VadConfig>>,
    active_device: Arc<Mutex<String>>,
    pcm_stream_tx: Arc<Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>>,
}

impl AudioCaptureManager {
    pub fn new(initial_vad: VadConfig) -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            flush_requested: Arc::new(AtomicBool::new(false)),
            vad_config: Arc::new(Mutex::new(initial_vad)),
            active_device: Arc::new(Mutex::new(String::new())),
            pcm_stream_tx: Arc::new(Mutex::new(None)),
        }
    }

    pub fn update_vad_config(&self, config: VadConfig) {
        if let Ok(mut guard) = self.vad_config.lock() {
            *guard = config;
        }
    }

    pub fn set_pcm_stream_sender(&self, sender: Option<mpsc::UnboundedSender<Vec<u8>>>) {
        if let Ok(mut guard) = self.pcm_stream_tx.lock() {
            *guard = sender;
        }
    }

    pub fn request_flush(&self) {
        self.flush_requested.store(true, Ordering::SeqCst);
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.set_pcm_stream_sender(None);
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
        utterance_tx: mpsc::UnboundedSender<AudioUtterance>,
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
        let pcm_stream_tx = Arc::clone(&self.pcm_stream_tx);
        let dev_name_clone = device_name.clone();

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

        std::thread::spawn(move || {
            // Bounded non-blocking channel keeps the real-time cpal audio callback lock-free & fast.
            let (raw_tx, raw_rx) = std::sync::mpsc::sync_channel::<Vec<f32>>(256);

            let raw_tx_f32 = raw_tx.clone();
            let raw_tx_i16 = raw_tx.clone();
            let raw_tx_u16 = raw_tx;

            let app_err = app.clone();
            let running_err = Arc::clone(&running);
            let err_fn = move |err: cpal::StreamError| {
                running_err.store(false, Ordering::SeqCst);
                let _ = app_err.emit("audio:error", format!("Audio loopback error: {err}"));
            };

            let stream_res = match sample_format {
                SampleFormat::F32 => device.build_input_stream(
                    &stream_config,
                    move |data: &[f32], _| {
                        let _ = raw_tx_f32.try_send(data.to_vec());
                    },
                    err_fn,
                    None,
                ),
                SampleFormat::I16 => device.build_input_stream(
                    &stream_config,
                    move |data: &[i16], _| {
                        let f32_buf: Vec<f32> =
                            data.iter().map(|&s| s as f32 / i16::MAX as f32).collect();
                        let _ = raw_tx_i16.try_send(f32_buf);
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
                        let _ = raw_tx_u16.try_send(f32_buf);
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

            let initial_cfg = vad_config
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let mut vad = VadProcessor::new(initial_cfg);
            let mut last_level_emit = Instant::now();

            while running.load(Ordering::SeqCst) {
                match raw_rx.recv_timeout(Duration::from_millis(25)) {
                    Ok(samples) => {
                        let mono_16k = downsample_to_16k_mono(&samples, src_rate, channels);
                        if mono_16k.is_empty() {
                            continue;
                        }

                        // Forward raw 16kHz mono PCM16 immediately when WebSocket streaming STT is active.
                        let streaming_ws_active = {
                            if let Ok(guard) = pcm_stream_tx.lock() {
                                if let Some(ref ws_tx) = *guard {
                                    let pcm_bytes = f32_samples_to_pcm16_le(&mono_16k);
                                    ws_tx.send(pcm_bytes).is_ok()
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        };

                        if let Ok(cfg) = vad_config.lock() {
                            vad.update_config(cfg.clone());
                        }
                        let vad_out = vad.push_samples_detailed(&mono_16k);
                        let speech_active = vad.is_in_speech();

                        if last_level_emit.elapsed() >= Duration::from_millis(60) {
                            last_level_emit = Instant::now();
                            let _ = app.emit(
                                "audio:level",
                                AudioLevelPayload {
                                    rms: vad_out.latest_rms,
                                    speech_active,
                                    device_name: dev_name_clone.clone(),
                                },
                            );
                        }

                        // In HTTP/Gemini Web STT fallback mode, send progressive previews and completed utterances.
                        if !streaming_ws_active {
                            for preview in vad_out.progressive_previews {
                                let wav = encode_wav_16khz_mono(&preview);
                                let _ = utterance_tx.send(AudioUtterance {
                                    wav_bytes: wav,
                                    vad_end_at: Instant::now(),
                                    is_preview: true,
                                });
                            }
                            for utt in vad_out.completed {
                                let wav = encode_wav_16khz_mono(&utt.samples);
                                let _ = utterance_tx.send(AudioUtterance {
                                    wav_bytes: wav,
                                    vad_end_at: utt.vad_end_at,
                                    is_preview: false,
                                });
                            }
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }

                if flush_requested.swap(false, Ordering::SeqCst) {
                    if let Some(utt) = vad.flush() {
                        let streaming_ws_active = pcm_stream_tx
                            .lock()
                            .ok()
                            .and_then(|g| g.as_ref().map(|tx| !tx.is_closed()))
                            .unwrap_or(false);
                        if !streaming_ws_active {
                            let wav = encode_wav_16khz_mono(&utt.samples);
                            let _ = utterance_tx.send(AudioUtterance {
                                wav_bytes: wav,
                                vad_end_at: utt.vad_end_at,
                                is_preview: false,
                            });
                        }
                    }
                }
            }

            if let Some(utt) = vad.flush() {
                let streaming_ws_active = pcm_stream_tx
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|tx| !tx.is_closed()))
                    .unwrap_or(false);
                if !streaming_ws_active {
                    let wav = encode_wav_16khz_mono(&utt.samples);
                    let _ = utterance_tx.send(AudioUtterance {
                        wav_bytes: wav,
                        vad_end_at: utt.vad_end_at,
                        is_preview: false,
                    });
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

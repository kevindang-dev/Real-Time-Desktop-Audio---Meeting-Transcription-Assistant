use std::collections::VecDeque;
use std::time::Instant;

const SAMPLE_RATE: usize = 16_000;
const FRAME_SAMPLES: usize = 320; // 20ms per frame at 16kHz
const PRE_ROLL_FRAMES: usize = 13; // 260ms pre-roll so word onsets aren't clipped
const MIN_SPEECH_MS: u64 = 300;
const SHORT_BREATH_PAUSE_MS: u64 = 300;
const MAX_UTTERANCE_MS: u64 = 20_000;
const PROGRESSIVE_CHUNK_SAMPLES: usize = SAMPLE_RATE * 45 / 10; // 4.5s continuous speech
const PROGRESSIVE_OVERLAP_SAMPLES: usize = SAMPLE_RATE * 3 / 10; // 300ms overlap

#[derive(Debug, Clone)]
pub struct VadConfig {
    pub rms_threshold: f32,
    pub silence_hangover_ms: u64,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            rms_threshold: 0.006,
            silence_hangover_ms: 500,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VadUtterance {
    pub samples: Vec<f32>,
    pub vad_end_at: Instant,
}

#[derive(Debug, Clone)]
pub struct VadStepOutput {
    pub completed: Vec<VadUtterance>,
    pub progressive_previews: Vec<Vec<f32>>,
    pub latest_rms: f32,
}

/// Adaptive RMS Voice Activity Detector with 260ms pre-roll ring buffer,
/// short-breath vs true end-of-utterance differentiation, and 4.5s progressive preview chunks.
pub struct VadProcessor {
    config: VadConfig,
    pending_samples: Vec<f32>,
    pre_roll: VecDeque<Vec<f32>>,
    speech_buffer: Vec<f32>,
    last_preview_end: usize,
    in_speech: bool,
    speech_ms: u64,
    silence_ms: u64,
    noise_floor: f32,
}

impl VadProcessor {
    pub fn new(config: VadConfig) -> Self {
        Self {
            config,
            pending_samples: Vec::with_capacity(FRAME_SAMPLES * 2),
            pre_roll: VecDeque::with_capacity(PRE_ROLL_FRAMES + 1),
            speech_buffer: Vec::new(),
            last_preview_end: 0,
            in_speech: false,
            speech_ms: 0,
            silence_ms: 0,
            noise_floor: 0.004,
        }
    }

    pub fn update_config(&mut self, config: VadConfig) {
        self.config = config;
    }

    pub fn is_in_speech(&self) -> bool {
        self.in_speech
    }

    /// Feed 16kHz mono PCM samples. Returns completed speech utterances, progressive previews, and RMS.
    pub fn push_samples_detailed(&mut self, samples: &[f32]) -> VadStepOutput {
        self.pending_samples.extend_from_slice(samples);
        let mut completed = Vec::new();
        let mut progressive_previews = Vec::new();
        let mut latest_rms = 0.0f32;

        // Require at least SHORT_BREATH_PAUSE_MS (300ms) so brief breaths don't prematurely split phrases.
        let effective_hangover_ms = self.config.silence_hangover_ms.max(SHORT_BREATH_PAUSE_MS);

        while self.pending_samples.len() >= FRAME_SAMPLES {
            let frame: Vec<f32> = self.pending_samples.drain(..FRAME_SAMPLES).collect();
            let rms = compute_rms(&frame);
            latest_rms = rms;

            let dynamic_threshold = self.config.rms_threshold.max(self.noise_floor * 2.4);
            let is_voice = rms >= dynamic_threshold;

            if !self.in_speech {
                if is_voice {
                    self.in_speech = true;
                    self.speech_ms = 20;
                    self.silence_ms = 0;
                    self.last_preview_end = 0;
                    for pre in self.pre_roll.drain(..) {
                        self.speech_buffer.extend_from_slice(&pre);
                    }
                    self.speech_buffer.extend_from_slice(&frame);
                } else {
                    // Track ambient noise floor smoothly when silent.
                    self.noise_floor = (self.noise_floor * 0.96 + rms * 0.04).clamp(0.001, 0.025);
                    if self.pre_roll.len() >= PRE_ROLL_FRAMES {
                        self.pre_roll.pop_front();
                    }
                    self.pre_roll.push_back(frame);
                }
            } else {
                self.speech_buffer.extend_from_slice(&frame);
                if is_voice {
                    self.speech_ms += 20;
                    self.silence_ms = 0;
                } else {
                    self.silence_ms += 20;
                }

                // Emit progressive chunked preview with 300ms overlap when speech runs continuously past 4.5s.
                let new_samples = self.speech_buffer.len().saturating_sub(self.last_preview_end);
                if new_samples >= PROGRESSIVE_CHUNK_SAMPLES && self.silence_ms < SHORT_BREATH_PAUSE_MS
                {
                    let start_idx = self
                        .last_preview_end
                        .saturating_sub(PROGRESSIVE_OVERLAP_SAMPLES);
                    progressive_previews.push(self.speech_buffer[start_idx..].to_vec());
                    self.last_preview_end = self.speech_buffer.len();
                }

                let total_ms = (self.speech_buffer.len() as u64 * 1000) / SAMPLE_RATE as u64;
                let end_by_silence = self.silence_ms >= effective_hangover_ms;
                let end_by_cap = total_ms >= MAX_UTTERANCE_MS;

                if end_by_silence || end_by_cap {
                    if self.speech_ms >= MIN_SPEECH_MS {
                        completed.push(VadUtterance {
                            samples: std::mem::take(&mut self.speech_buffer),
                            vad_end_at: Instant::now(),
                        });
                    } else {
                        self.speech_buffer.clear();
                    }
                    self.in_speech = false;
                    self.speech_ms = 0;
                    self.silence_ms = 0;
                    self.last_preview_end = 0;
                    self.pre_roll.clear();
                }
            }
        }

        VadStepOutput {
            completed,
            progressive_previews,
            latest_rms,
        }
    }

    /// Backwards-compatible test helper returning completed utterances and RMS.
    #[cfg(test)]
    pub fn push_samples(&mut self, samples: &[f32]) -> (Vec<Vec<f32>>, f32) {
        let out = self.push_samples_detailed(samples);
        (
            out.completed.into_iter().map(|u| u.samples).collect(),
            out.latest_rms,
        )
    }

    /// Force flush any buffered speech (e.g., when user stops listening or clicks manual submit).
    pub fn flush(&mut self) -> Option<VadUtterance> {
        if self.in_speech && self.speech_ms >= MIN_SPEECH_MS && !self.speech_buffer.is_empty() {
            let samples = std::mem::take(&mut self.speech_buffer);
            self.in_speech = false;
            self.speech_ms = 0;
            self.silence_ms = 0;
            self.last_preview_end = 0;
            self.pre_roll.clear();
            Some(VadUtterance {
                samples,
                vad_end_at: Instant::now(),
            })
        } else {
            self.reset();
            None
        }
    }

    pub fn reset(&mut self) {
        self.pending_samples.clear();
        self.pre_roll.clear();
        self.speech_buffer.clear();
        self.last_preview_end = 0;
        self.in_speech = false;
        self.speech_ms = 0;
        self.silence_ms = 0;
    }
}

pub fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    (sum_sq / samples.len() as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silence(ms: usize) -> Vec<f32> {
        vec![0.0; ms * 16]
    }

    fn tone(ms: usize, amp: f32) -> Vec<f32> {
        (0..ms * 16)
            .map(|i| amp * ((i as f32) * 0.15).sin())
            .collect()
    }

    #[test]
    fn defaults_to_500ms_hangover_for_fast_turn_detection() {
        let cfg = VadConfig::default();
        assert_eq!(cfg.silence_hangover_ms, 500);
    }

    #[test]
    fn ignores_short_breath_pause_under_300ms_and_emits_after_500ms_hangover() {
        let mut vad = VadProcessor::new(VadConfig {
            rms_threshold: 0.015,
            silence_hangover_ms: 500,
        });

        let _ = vad.push_samples(&silence(300));
        let _ = vad.push_samples(&tone(500, 0.2));
        // Short 240ms breath pause should NOT finalize the utterance
        let (chunks, _) = vad.push_samples(&silence(240));
        assert!(chunks.is_empty());
        assert!(vad.is_in_speech());

        // Resume speaking
        let (chunks, _) = vad.push_samples(&tone(400, 0.2));
        assert!(chunks.is_empty());

        // 500ms true end-of-utterance silence -> emits chunk
        let (chunks, _) = vad.push_samples(&silence(520));
        assert_eq!(chunks.len(), 1);
        assert!(!vad.is_in_speech());
        // Should include ~260ms pre-roll + speech + breath + hangover
        assert!(chunks[0].len() >= 1400 * 16);
    }

    #[test]
    fn emits_progressive_preview_with_300ms_overlap_during_long_speech() {
        let mut vad = VadProcessor::new(VadConfig {
            rms_threshold: 0.015,
            silence_hangover_ms: 500,
        });

        let out1 = vad.push_samples_detailed(&tone(4600, 0.2));
        assert!(out1.completed.is_empty());
        assert_eq!(out1.progressive_previews.len(), 1);

        let out2 = vad.push_samples_detailed(&tone(4600, 0.2));
        assert_eq!(out2.progressive_previews.len(), 1);
        // Second preview includes 300ms (4800 samples) overlap before the checkpoint
        assert!(out2.progressive_previews[0].len() >= PROGRESSIVE_CHUNK_SAMPLES + PROGRESSIVE_OVERLAP_SAMPLES);
    }

    #[test]
    fn rejects_transient_click_shorter_than_min_speech() {
        let mut vad = VadProcessor::new(VadConfig {
            rms_threshold: 0.015,
            silence_hangover_ms: 500,
        });

        let _ = vad.push_samples(&tone(100, 0.25));
        let (chunks, _) = vad.push_samples(&silence(600));
        assert!(chunks.is_empty());
    }
}

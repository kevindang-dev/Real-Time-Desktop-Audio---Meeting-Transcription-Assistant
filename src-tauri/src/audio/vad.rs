use std::collections::VecDeque;

const SAMPLE_RATE: usize = 16_000;
const FRAME_SAMPLES: usize = 320; // 20ms per frame at 16kHz
const PRE_ROLL_FRAMES: usize = 15; // 300ms pre-roll so word onsets aren't clipped
const MIN_SPEECH_MS: u64 = 350;
const MAX_UTTERANCE_MS: u64 = 25_000;

#[derive(Debug, Clone)]
pub struct VadConfig {
    pub rms_threshold: f32,
    pub silence_hangover_ms: u64,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            rms_threshold: 0.006,
            silence_hangover_ms: 950,
        }
    }
}

/// Adaptive RMS Voice Activity Detector with pre-roll buffer and configurable end-of-utterance hangover.
pub struct VadProcessor {
    config: VadConfig,
    pending_samples: Vec<f32>,
    pre_roll: VecDeque<Vec<f32>>,
    speech_buffer: Vec<f32>,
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

    /// Feed 16kHz mono PCM samples. Returns completed speech utterances and the latest RMS level.
    pub fn push_samples(&mut self, samples: &[f32]) -> (Vec<Vec<f32>>, f32) {
        self.pending_samples.extend_from_slice(samples);
        let mut completed = Vec::new();
        let mut latest_rms = 0.0f32;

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

                let total_ms = (self.speech_buffer.len() as u64 * 1000) / SAMPLE_RATE as u64;
                let end_by_silence = self.silence_ms >= self.config.silence_hangover_ms;
                let end_by_cap = total_ms >= MAX_UTTERANCE_MS;

                if end_by_silence || end_by_cap {
                    if self.speech_ms >= MIN_SPEECH_MS {
                        completed.push(std::mem::take(&mut self.speech_buffer));
                    } else {
                        self.speech_buffer.clear();
                    }
                    self.in_speech = false;
                    self.speech_ms = 0;
                    self.silence_ms = 0;
                    self.pre_roll.clear();
                }
            }
        }

        (completed, latest_rms)
    }

    /// Force flush any buffered speech (e.g., when user stops listening or clicks manual submit).
    pub fn flush(&mut self) -> Option<Vec<f32>> {
        if self.in_speech && self.speech_ms >= MIN_SPEECH_MS && !self.speech_buffer.is_empty() {
            let chunk = std::mem::take(&mut self.speech_buffer);
            self.in_speech = false;
            self.speech_ms = 0;
            self.silence_ms = 0;
            self.pre_roll.clear();
            Some(chunk)
        } else {
            self.reset();
            None
        }
    }

    pub fn reset(&mut self) {
        self.pending_samples.clear();
        self.pre_roll.clear();
        self.speech_buffer.clear();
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
    fn emits_utterance_after_configured_silence_hangover() {
        let mut vad = VadProcessor::new(VadConfig {
            rms_threshold: 0.015,
            silence_hangover_ms: 900,
        });

        let (chunks, _) = vad.push_samples(&silence(400));
        assert!(chunks.is_empty());

        let (chunks, _) = vad.push_samples(&tone(600, 0.2));
        assert!(chunks.is_empty());
        assert!(vad.is_in_speech());

        // 700ms silence is shorter than 900ms hangover -> still waiting
        let (chunks, _) = vad.push_samples(&silence(700));
        assert!(chunks.is_empty());

        // Another 300ms silence crosses 900ms hangover -> emits chunk
        let (chunks, _) = vad.push_samples(&silence(300));
        assert_eq!(chunks.len(), 1);
        assert!(!vad.is_in_speech());
        // Should include pre-roll + speech + hangover
        assert!(chunks[0].len() >= 1500 * 16);
    }

    #[test]
    fn rejects_transient_click_shorter_than_min_speech() {
        let mut vad = VadProcessor::new(VadConfig {
            rms_threshold: 0.015,
            silence_hangover_ms: 800,
        });

        let _ = vad.push_samples(&tone(100, 0.25));
        let (chunks, _) = vad.push_samples(&silence(900));
        assert!(chunks.is_empty());
    }
}

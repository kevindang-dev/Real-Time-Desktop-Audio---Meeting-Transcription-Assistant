/// Downmix multi-channel audio to mono and linearly resample to 16,000 Hz for Whisper / Deepgram.
pub fn downsample_to_16k_mono(interleaved: &[f32], src_rate: u32, channels: u16) -> Vec<f32> {
    if interleaved.is_empty() || src_rate == 0 || channels == 0 {
        return Vec::new();
    }

    let ch = channels as usize;
    let frame_count = interleaved.len() / ch;
    if frame_count == 0 {
        return Vec::new();
    }

    let mut mono = Vec::with_capacity(frame_count);
    for frame in interleaved.chunks_exact(ch) {
        let sum: f32 = frame.iter().copied().sum();
        mono.push(sum / ch as f32);
    }

    const TARGET_RATE: f64 = 16_000.0;
    if src_rate == 16_000 {
        return mono;
    }

    let ratio = src_rate as f64 / TARGET_RATE;
    let out_len = ((mono.len() as f64) / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);

    for i in 0..out_len {
        let src_pos = i as f64 * ratio;
        let idx = src_pos.floor() as usize;
        let frac = (src_pos - idx as f64) as f32;
        let s0 = mono[idx];
        let s1 = mono.get(idx + 1).copied().unwrap_or(s0);
        out.push(s0 + (s1 - s0) * frac);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downmixes_stereo_and_resamples_48k_to_16k() {
        // 480 stereo frames (10ms at 48kHz) -> 160 mono frames (10ms at 16kHz)
        let mut stereo = Vec::with_capacity(480 * 2);
        for _ in 0..480 {
            stereo.push(0.5);
            stereo.push(-0.1);
        }
        let out = downsample_to_16k_mono(&stereo, 48_000, 2);
        assert_eq!(out.len(), 160);
        for sample in out {
            assert!((sample - 0.2).abs() < 1e-5);
        }
    }

    #[test]
    fn preserves_16k_mono_identity() {
        let input = vec![0.1, -0.2, 0.3, 0.0];
        let out = downsample_to_16k_mono(&input, 16_000, 1);
        assert_eq!(out, input);
    }
}

/// Convert 16kHz mono float32 samples [-1.0, 1.0] into tightly packed little-endian PCM16 bytes.
pub fn f32_samples_to_pcm16_le(samples: &[f32]) -> Vec<u8> {
    let mut pcm_bytes = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let pcm = (clamped * 32_767.0).round() as i16;
        pcm_bytes.extend_from_slice(&pcm.to_le_bytes());
    }
    pcm_bytes
}

/// Encode 16kHz mono float32 samples [-1.0, 1.0] into a valid RIFF/WAVE PCM16 buffer.
pub fn encode_wav_16khz_mono(samples: &[f32]) -> Vec<u8> {
    let num_samples = samples.len();
    let data_size = (num_samples * 2) as u32;
    let file_size = 36 + data_size;

    let mut buf = Vec::with_capacity(44 + data_size as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&file_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");

    // fmt chunk
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat = 1 (PCM)
    buf.extend_from_slice(&1u16.to_le_bytes()); // NumChannels = 1 (mono)
    buf.extend_from_slice(&16_000u32.to_le_bytes()); // SampleRate = 16000
    buf.extend_from_slice(&32_000u32.to_le_bytes()); // ByteRate = 16000 * 1 * 2
    buf.extend_from_slice(&2u16.to_le_bytes()); // BlockAlign = 2
    buf.extend_from_slice(&16u16.to_le_bytes()); // BitsPerSample = 16

    // data chunk
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_size.to_le_bytes());
    buf.extend_from_slice(&f32_samples_to_pcm16_le(samples));

    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_valid_wav_header_and_payload() {
        let samples = vec![0.0, 0.5, -0.5, 1.0];
        let wav = encode_wav_16khz_mono(&samples);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + 8);
        let sample_rate = u32::from_le_bytes(wav[24..28].try_into().unwrap());
        assert_eq!(sample_rate, 16_000);
    }

    #[test]
    fn converts_f32_samples_to_pcm16_le_bytes() {
        let pcm = f32_samples_to_pcm16_le(&[0.0, 1.0, -1.0]);
        assert_eq!(pcm.len(), 6);
        assert_eq!(i16::from_le_bytes([pcm[0], pcm[1]]), 0);
        assert_eq!(i16::from_le_bytes([pcm[2], pcm[3]]), 32_767);
        assert_eq!(i16::from_le_bytes([pcm[4], pcm[5]]), -32_767);
    }
}

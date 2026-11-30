use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use xcap::Monitor;

const MAX_CAPTURE_WIDTH: u32 = 1280;
const JPEG_QUALITY: u8 = 80;

/// Compute proportional dimensions capped at `MAX_CAPTURE_WIDTH` without upscaling.
pub fn scaled_dimensions(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    if width == 0 || height == 0 || width <= max_width {
        return (width.max(1), height.max(1));
    }
    let scale = max_width as f64 / width as f64;
    let new_height = ((height as f64) * scale).round().max(1.0) as u32;
    (max_width, new_height)
}

/// Resize an RGBA buffer to at most 1280px wide, encode as 80%-quality JPEG, and return Base64.
pub fn encode_rgba_to_jpeg_b64(width: u32, height: u32, rgba_raw: Vec<u8>) -> Result<String, String> {
    let rgba = RgbaImage::from_raw(width, height, rgba_raw)
        .ok_or_else(|| "Dữ liệu ảnh chụp màn hình không hợp lệ.".to_string())?;

    let (target_w, target_h) = scaled_dimensions(width, height, MAX_CAPTURE_WIDTH);
    let resized = if target_w != width || target_h != height {
        image::imageops::resize(&rgba, target_w, target_h, FilterType::Triangle)
    } else {
        rgba
    };

    // Strip alpha channel into tightly packed RGB bytes for JPEG encoding.
    let raw_rgba = resized.into_raw();
    let mut rgb_bytes = Vec::with_capacity((target_w * target_h * 3) as usize);
    for px in raw_rgba.chunks_exact(4) {
        rgb_bytes.extend_from_slice(&px[..3]);
    }

    let mut jpeg_buf = Vec::with_capacity(128 * 1024);
    let encoder = JpegEncoder::new_with_quality(&mut jpeg_buf, JPEG_QUALITY);
    encoder
        .write_image(&rgb_bytes, target_w, target_h, ExtendedColorType::Rgb8)
        .map_err(|e| format!("Không thể nén ảnh JPEG: {e}"))?;

    Ok(BASE64_STANDARD.encode(&jpeg_buf))
}

/// Capture the primary monitor (HUD is automatically excluded via WDA_EXCLUDEFROMCAPTURE on Windows),
/// downscale to max 1280px width, compress to 80% JPEG, and return Base64 string.
pub fn capture_primary_screen_jpeg_b64() -> Result<String, String> {
    let mut monitors = Monitor::all()
        .map_err(|e| format!("Không thể truy cập danh sách màn hình: {e}"))?;
    if monitors.is_empty() {
        return Err("Không tìm thấy màn hình chính để chụp.".to_string());
    }

    let primary_idx = monitors
        .iter()
        .position(|m| m.is_primary().unwrap_or(false))
        .unwrap_or(0);
    let primary = monitors.swap_remove(primary_idx);

    let captured = primary
        .capture_image()
        .map_err(|e| format!("Lỗi chụp màn hình chính: {e}"))?;

    let width = captured.width();
    let height = captured.height();
    let raw = captured.into_raw();
    encode_rgba_to_jpeg_b64(width, height, raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_proportionally_only_when_wider_than_1280() {
        assert_eq!(scaled_dimensions(1920, 1080, 1280), (1280, 720));
        assert_eq!(scaled_dimensions(2560, 1440, 1280), (1280, 720));
        assert_eq!(scaled_dimensions(3840, 2160, 1280), (1280, 720));
        assert_eq!(scaled_dimensions(1024, 768, 1280), (1024, 768));
    }

    #[test]
    fn encodes_resized_jpeg_base64_cleanly() {
        let w = 1600u32;
        let h = 900u32;
        let rgba = vec![200u8; (w * h * 4) as usize];
        let b64 = encode_rgba_to_jpeg_b64(w, h, rgba).expect("encode should succeed");
        assert!(!b64.is_empty());
        let decoded = BASE64_STANDARD.decode(&b64).expect("valid base64");
        // JPEG SOI marker 0xFF 0xD8
        assert_eq!(&decoded[..2], &[0xFF, 0xD8]);
    }
}

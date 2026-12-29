//! Conversion from desktop camera frame layouts to the grayscale frames the
//! QR pipeline decodes.
//!
//! Pure functions over raw buffers — no I/O, no `unsafe` — so they are
//! unit-tested on every desktop host. Both desktop backends deliver frames
//! in packed or planar YUV layouts; QR decoding needs only luma, so each
//! converter extracts luma directly instead of round-tripping through RGB.
//!
//! `stride` is the byte distance between consecutive rows in `data` (camera
//! buffers may pad rows); every converter validates the buffer length
//! against the geometry before reading. The macOS backend additionally
//! disambiguates layouts from buffer lengths in `macos::auto_to_gray`.

use std::io::Cursor;

use super::super::GrayFrame;

/// Rec.601 luma approximation over 8-bit RGB: `(77·R + 150·G + 29·B) >> 8`.
fn luma(r: u8, g: u8, b: u8) -> u8 {
    ((77 * u16::from(r) + 150 * u16::from(g) + 29 * u16::from(b)) >> 8) as u8
}

/// Validate `width`×`height` geometry against `data`: `stride` must cover a
/// row of `min_row_bytes` and the buffer must hold `stride * height` bytes.
fn validate_geometry(
    width: usize,
    height: usize,
    stride: usize,
    min_row_bytes: usize,
    data: &[u8],
) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("frame has zero width or height".to_string());
    }
    if stride < min_row_bytes {
        return Err(format!(
            "row stride {stride} is smaller than the {min_row_bytes} bytes a row needs"
        ));
    }
    let needed = stride
        .checked_mul(height)
        .ok_or_else(|| "frame geometry overflows".to_string())?;
    if data.len() < needed {
        return Err(format!(
            "frame buffer holds {} bytes but {width}x{height} at stride {stride} needs {needed}",
            data.len()
        ));
    }
    Ok(())
}

/// Copy the luma plane of a semi-planar or grayscale frame.
///
/// Used for NV12 (full-resolution luma plane first, chroma after — only the
/// luma plane is read) and for 8-bit grayscale frames, which already are
/// luma. `stride` must be at least `width`.
// Only the macOS backend uses this (the Linux GStreamer pipeline negotiates
// GRAY8 directly), so it is dead code on Linux non-test builds — but it stays
// here, platform-independent, so its unit tests run on every desktop host.
#[allow(dead_code)]
pub fn copy_luma_plane(
    width: usize,
    height: usize,
    stride: usize,
    data: &[u8],
) -> Result<GrayFrame, String> {
    validate_geometry(width, height, stride, width, data)?;
    let mut pixels = vec![0u8; width * height];
    for y in 0..height {
        let row = &data[y * stride..y * stride + width];
        pixels[y * width..(y + 1) * width].copy_from_slice(row);
    }
    GrayFrame::new(width, height, pixels)
}

/// Packed 4:2:2 with luma at even byte offsets (`Y0 U0 Y1 V0 …`): V4L2
/// `YUYV`, AVFoundation `yuvs`.
// Only the macOS backend uses this (the Linux GStreamer pipeline negotiates
// GRAY8 directly), so it is dead code on Linux non-test builds.
#[allow(dead_code)]
pub fn yuyv_to_gray(
    width: usize,
    height: usize,
    stride: usize,
    data: &[u8],
) -> Result<GrayFrame, String> {
    packed422_to_gray(width, height, stride, data, 0)
}

/// Packed 4:2:2 with luma at odd byte offsets (`U0 Y0 V0 Y1 …`): V4L2 `UYVY`.
// Only the Linux backend negotiates UYVY (nokhwa's FrameFormat cannot express
// it), so this is dead code on macOS builds — but it stays here, platform-
// independent, so its unit tests run on every desktop host.
#[allow(dead_code)]
pub fn uyvy_to_gray(
    width: usize,
    height: usize,
    stride: usize,
    data: &[u8],
) -> Result<GrayFrame, String> {
    packed422_to_gray(width, height, stride, data, 1)
}

fn packed422_to_gray(
    width: usize,
    height: usize,
    stride: usize,
    data: &[u8],
    luma_offset: usize,
) -> Result<GrayFrame, String> {
    validate_geometry(width, height, stride, width * 2, data)?;
    let mut pixels = vec![0u8; width * height];
    for y in 0..height {
        let row = &data[y * stride..y * stride + width * 2];
        for x in 0..width {
            pixels[y * width + x] = row[x * 2 + luma_offset];
        }
    }
    GrayFrame::new(width, height, pixels)
}

/// Packed RGB24 (`swapped = false`) or BGR24 (`swapped = true`) to luma.
// Only the macOS backend uses this (the Linux GStreamer pipeline negotiates
// GRAY8 directly), so it is dead code on Linux non-test builds.
#[allow(dead_code)]
pub fn rgb_to_gray(
    width: usize,
    height: usize,
    stride: usize,
    data: &[u8],
    swapped: bool,
) -> Result<GrayFrame, String> {
    validate_geometry(width, height, stride, width * 3, data)?;
    let mut pixels = vec![0u8; width * height];
    for y in 0..height {
        let row = &data[y * stride..y * stride + width * 3];
        for x in 0..width {
            let px = &row[x * 3..x * 3 + 3];
            pixels[y * width + x] = if swapped {
                luma(px[2], px[1], px[0])
            } else {
                luma(px[0], px[1], px[2])
            };
        }
    }
    GrayFrame::new(width, height, pixels)
}

/// Decode one MJPEG frame (a single baseline JPEG image) to grayscale.
///
/// Webcam MJPEG streams are color JPEGs, so the decoder returns RGB24 and
/// the luma approximation is applied; grayscale-encoded JPEGs (L8) pass
/// through directly. Dimensions come from the JPEG header, not the stream
/// negotiation.
// Only the macOS backend negotiates MJPEG (the Linux portal backend offers
// raw formats only), so this is dead code on Linux non-test builds — but it
// stays here, platform-independent, so its unit tests run on every desktop
// host.
#[allow(dead_code)]
pub fn mjpeg_to_gray(data: &[u8]) -> Result<GrayFrame, String> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(data));
    let pixels = decoder
        .decode()
        .map_err(|error| format!("decoding a MJPEG frame failed: {error}"))?;
    let info = decoder
        .info()
        .ok_or_else(|| "decoding a MJPEG frame yielded no image info".to_string())?;
    let (width, height) = (usize::from(info.width), usize::from(info.height));
    let gray = match info.pixel_format {
        jpeg_decoder::PixelFormat::L8 => pixels,
        jpeg_decoder::PixelFormat::RGB24 => (0..pixels.len() / 3)
            .map(|i| luma(pixels[i * 3], pixels[i * 3 + 1], pixels[i * 3 + 2]))
            .collect(),
        jpeg_decoder::PixelFormat::L16 => {
            return Err("16-bit grayscale MJPEG frames are not supported".to_string());
        }
        jpeg_decoder::PixelFormat::CMYK32 => {
            return Err("CMYK MJPEG frames are not supported".to_string());
        }
    };
    GrayFrame::new(width, height, gray)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2x2 test frame: luma values 10, 20, 30, 40 in row-major order.
    const W: usize = 2;
    const H: usize = 2;

    fn yuyv_frame(stride: usize) -> Vec<u8> {
        // Row 0: Y=10 U=90 Y=20 U=91; row 1: Y=30 U=92 Y=40 U=93.
        // Padded rows carry sentinel 0xEE bytes that must never be read.
        let mut data = vec![0xEE; stride * H];
        data[0] = 10;
        data[1] = 90;
        data[2] = 20;
        data[3] = 91;
        data[stride] = 30;
        data[stride + 1] = 92;
        data[stride + 2] = 40;
        data[stride + 3] = 93;
        data
    }

    #[test]
    fn yuyv_extracts_luma_at_even_offsets() {
        let frame = yuyv_to_gray(W, H, W * 2, &yuyv_frame(W * 2)).unwrap();
        assert_eq!(frame.pixels, vec![10, 20, 30, 40]);
    }

    #[test]
    fn uyvy_extracts_luma_at_odd_offsets() {
        // U0 Y0 V0 Y1 layout: luma sits at odd byte offsets.
        let mut data = vec![0u8; W * H * 2];
        data[0] = 90;
        data[1] = 10;
        data[2] = 91;
        data[3] = 20;
        data[4] = 92;
        data[5] = 30;
        data[6] = 93;
        data[7] = 40;
        let frame = uyvy_to_gray(W, H, W * 2, &data).unwrap();
        assert_eq!(frame.pixels, vec![10, 20, 30, 40]);
    }

    #[test]
    fn padded_rows_are_skipped_via_stride() {
        let stride = W * 2 + 4;
        let frame = yuyv_to_gray(W, H, stride, &yuyv_frame(stride)).unwrap();
        assert_eq!(frame.pixels, vec![10, 20, 30, 40]);
    }

    #[test]
    fn nv12_reads_only_the_luma_plane() {
        // Luma plane (W*H bytes) followed by interleaved chroma that must
        // not leak into the grayscale output.
        let mut data = vec![10, 20, 30, 40];
        data.extend_from_slice(&[200, 201, 202, 203]);
        let frame = copy_luma_plane(W, H, W, &data).unwrap();
        assert_eq!(frame.pixels, vec![10, 20, 30, 40]);
    }

    #[test]
    fn short_buffer_is_rejected() {
        let data = vec![0u8; W * H * 2 - 1];
        assert!(yuyv_to_gray(W, H, W * 2, &data).is_err());
        assert!(copy_luma_plane(W, H, W, &data[..3]).is_err());
    }

    #[test]
    fn too_small_stride_is_rejected() {
        let data = vec![0u8; W * H * 2];
        assert!(yuyv_to_gray(W, H, W * 2 - 1, &data).is_err());
    }

    #[test]
    fn rgb_uses_rec601_luma() {
        // Pure red, green, blue, white.
        let data = vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
        let frame = rgb_to_gray(2, 2, 6, &data, false).unwrap();
        assert_eq!(frame.pixels[0], luma(255, 0, 0));
        assert_eq!(frame.pixels[1], luma(0, 255, 0));
        assert_eq!(frame.pixels[2], luma(0, 0, 255));
        assert_eq!(frame.pixels[3], 255);
        // BGR order reads the same pixels swapped.
        let bgr = vec![0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255];
        let frame = rgb_to_gray(2, 2, 6, &bgr, true).unwrap();
        assert_eq!(
            frame.pixels,
            vec![luma(255, 0, 0), luma(0, 255, 0), luma(0, 0, 255), 255]
        );
    }

    #[test]
    fn mjpeg_decodes_a_jpeg_to_gray() {
        // Encode a small RGB image as JPEG with the image crate's encoder
        // (dev-dependency) and decode it back through the MJPEG path.
        let rgb = image::RgbImage::from_fn(8, 8, |x, _y| {
            if x < 4 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        });
        let mut jpeg = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut jpeg);
        encoder.encode_image(&rgb).unwrap();
        let frame = mjpeg_to_gray(&jpeg).unwrap();
        assert_eq!((frame.width, frame.height), (8, 8));
        // Left half red-ish, right half blue-ish after lossy JPEG.
        assert!(frame.pixels[0] > 60, "red luma: {}", frame.pixels[0]);
        assert!(frame.pixels[7] < 60, "blue luma: {}", frame.pixels[7]);
    }

    #[test]
    fn mjpeg_rejects_non_jpeg_data() {
        assert!(mjpeg_to_gray(b"not a jpeg").is_err());
    }
}

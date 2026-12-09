//! Preparing an image for a vision model: decode, downscale, encode, preview.
//! Image bytes are personal data: nothing here logs content or paths.

use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::{
    ExtendedColorType, ImageEncoder, ImageFormat, ImageReader, Limits, RgbImage, RgbaImage,
};

/// Longest side sent to the model.
pub const MAX_SIDE: u32 = 2048;
/// Longest side of the on-screen preview.
pub const PREVIEW_SIDE: u32 = 1280;

const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_PIXELS: u64 = 100_000_000;
/// A PNG above this switches to JPEG: base64 adds a third and the gateway
/// refuses request bodies over 11 MB.
const MAX_PNG_BYTES: usize = 3 * 1024 * 1024;
const JPEG_QUALITY: u8 = 90;
const HISTORY_JPEG_QUALITY: u8 = 85;

const NOT_AN_IMAGE: &str =
    "This file is not an image MyAIBuddy can read (PNG, JPEG, WebP, GIF, BMP)";
const TOO_LARGE: &str = "The image is too large (max 100 megapixels)";
const FILE_TOO_LARGE: &str = "The file is too large (max 50 MB)";

/// RGBA8, unpremultiplied.
pub struct Preview {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Vision-ready downscaled and encoded bytes for the language model.
pub struct Encoded {
    /// Size of `data`.
    pub width: u32,
    pub height: u32,
    /// `image/png` or `image/jpeg`.
    pub media_type: &'static str,
    pub data: Vec<u8>,
}

impl Encoded {
    pub fn base64(&self) -> String {
        STANDARD.encode(&self.data)
    }
}

struct RawPixels {
    image: RgbaImage,
    prefer_jpeg: bool,
}

pub struct Picture {
    /// Size before scaling.
    pub source_width: u32,
    pub source_height: u32,
    pub preview: Preview,
    encoded: OnceLock<Result<Encoded, String>>,
    raw: Mutex<Option<RawPixels>>,
}

/// Sizes only: the pixels are personal data and never belong in a log line.
impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("Picture");
        s.field("source_width", &self.source_width)
            .field("source_height", &self.source_height);
        if let Some(Ok(enc)) = self.encoded.get() {
            s.field("width", &enc.width)
                .field("height", &enc.height)
                .field("media_type", &enc.media_type)
                .field("bytes", &enc.data.len());
        }
        s.finish_non_exhaustive()
    }
}

impl Picture {
    /// Downscales and encodes the picture for the vision model on first use,
    /// caching the result and releasing the full-resolution source pixels so
    /// the Image window can open immediately without waiting for PNG/JPEG work.
    pub fn encoded(&self) -> Result<&Encoded, String> {
        let result = self.encoded.get_or_init(|| {
            let raw = self
                .raw
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .ok_or_else(|| "Image pixels are no longer available".to_string())?;
            let scaled = fit(&raw.image, MAX_SIDE);
            let (width, height) = scaled.dimensions();
            let (media_type, data) = encode(&scaled, raw.prefer_jpeg)?;
            Ok(Encoded {
                width,
                height,
                media_type,
                data,
            })
        });
        match result {
            Ok(encoded) => Ok(encoded),
            Err(e) => Err(e.clone()),
        }
    }

    /// Compact JPEG of the 1280 px preview for opt-in local history storage.
    pub fn history_jpeg(&self) -> Result<Vec<u8>, String> {
        encode_history_jpeg(self.preview.width, self.preview.height, &self.preview.rgba)
    }
}

/// Encodes RGBA8 pixels into a compact 1280 px JPEG for opt-in local history storage.
pub fn encode_history_jpeg(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    check_size(width, height)?;
    let expected = u64::from(width) * u64::from(height) * 4;
    if rgba.len() as u64 != expected {
        return Err("Could not prepare the image preview".into());
    }
    let image = RgbaImage::from_raw(width, height, rgba.to_vec())
        .ok_or("Could not prepare the image preview")?;
    let fitted = fit(&image, PREVIEW_SIDE);
    encode_jpeg_quality(&fitted, HISTORY_JPEG_QUALITY)
}

/// PNG, JPEG, WebP, GIF (first frame), or BMP bytes.
pub fn from_encoded(bytes: &[u8]) -> Result<Picture, String> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(FILE_TOO_LARGE.into());
    }
    let reader = || {
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|_| NOT_AN_IMAGE.to_string())
    };
    let format = reader()?.format().ok_or(NOT_AN_IMAGE)?;
    if !matches!(
        format,
        ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::WebP
            | ImageFormat::Gif
            | ImageFormat::Bmp
    ) {
        return Err(NOT_AN_IMAGE.into());
    }

    // Header first, so a decompression bomb is refused before any pixels exist.
    let (width, height) = reader()?
        .into_dimensions()
        .map_err(|_| NOT_AN_IMAGE.to_string())?;
    check_size(width, height)?;

    let mut reader = reader()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    // RGBA8 of the largest allowed image is 400 MB; leave room for a copy.
    limits.max_alloc = Some(1024 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|e| match e {
        image::ImageError::Limits(_) => TOO_LARGE.to_string(),
        _ => NOT_AN_IMAGE.to_string(),
    })?;
    prepare(decoded.to_rgba8(), format == ImageFormat::Jpeg)
}

/// Clipboard pixels: RGBA8, `width * height * 4` bytes.
pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Picture, String> {
    check_size(width, height)?;
    // `from_raw` accepts a longer buffer, and the encoders then panic on it.
    let expected = u64::from(width) * u64::from(height) * 4;
    if rgba.len() as u64 != expected {
        return Err("The pasted image data is incomplete".into());
    }
    let image = RgbaImage::from_raw(width, height, rgba)
        .ok_or("The pasted image data is incomplete".to_string())?;
    prepare(image, false)
}

/// A file the user picked or dropped.
pub fn from_path(path: &Path) -> Result<Picture, String> {
    let open_error = |e: std::io::Error| format!("Could not read the image file: {e}");
    let file = std::fs::File::open(path).map_err(open_error)?;
    let meta = file.metadata().map_err(open_error)?;
    if !meta.is_file() {
        return Err(NOT_AN_IMAGE.into());
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(FILE_TOO_LARGE.into());
    }
    // The cap also holds if the file grows after the metadata check.
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(open_error)?;
    from_encoded(&bytes)
}

/// `Ok(None)` when the clipboard holds no image.
pub fn from_clipboard() -> Result<Option<Picture>, String> {
    let fail = |e: arboard::Error| format!("Could not read the clipboard: {e}");
    let mut clipboard = arboard::Clipboard::new().map_err(fail)?;
    match clipboard.get_image() {
        Ok(data) => {
            let (width, height) = (data.width as u32, data.height as u32);
            from_rgba(width, height, data.bytes.into_owned()).map(Some)
        }
        Err(arboard::Error::ContentNotAvailable) => {
            if let Ok(files) = clipboard.get().file_list()
                && let Some(path) = files.into_iter().next()
                && is_image_path(&path)
            {
                return from_path(&path).map(Some);
            }
            if let Ok(text) = clipboard.get_text()
                && let Some(path) = crate::pick::path_from_text(&text)
                && is_image_path(&path)
            {
                return from_path(&path).map(Some);
            }
            Ok(None)
        }
        Err(e) => Err(fail(e)),
    }
}

/// Whether `path` has a supported image file extension.
pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
            )
        })
}

fn check_size(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err(NOT_AN_IMAGE.into());
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(TOO_LARGE.into());
    }
    Ok(())
}

fn prepare(source: RgbaImage, source_is_jpeg: bool) -> Result<Picture, String> {
    let (source_width, source_height) = source.dimensions();
    let preview = fit(&source, PREVIEW_SIDE);
    let (preview_width, preview_height) = preview.dimensions();
    Ok(Picture {
        source_width,
        source_height,
        preview: Preview {
            width: preview_width,
            height: preview_height,
            rgba: preview.into_raw(),
        },
        encoded: OnceLock::new(),
        raw: Mutex::new(Some(RawPixels {
            image: source,
            prefer_jpeg: source_is_jpeg,
        })),
    })
}

/// Downscales so the longest side is at most `side`; never upscales.
/// Uses direct-slice fixed-point bilinear resampling so full-screen previews
/// stay fast even in unoptimized builds.
fn fit(image: &RgbaImage, side: u32) -> RgbaImage {
    let (width, height) = image.dimensions();
    if width.max(height) <= side {
        return image.clone();
    }
    let scale = f64::from(side) / f64::from(width.max(height));
    let dst_w = ((f64::from(width) * scale).round() as u32).clamp(1, side);
    let dst_h = ((f64::from(height) * scale).round() as u32).clamp(1, side);
    let raw = downscale_rgba(image.as_raw(), width, height, dst_w, dst_h);
    RgbaImage::from_raw(dst_w, dst_h, raw).unwrap_or_else(|| image.clone())
}

fn downscale_rgba(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let stride = sw * 4;
    let max_x = (sw - 1) as f64;
    let max_y = (sh - 1) as f64;
    let x_scale = sw as f64 / dw as f64;
    let y_scale = sh as f64 / dh as f64;

    let x_map: Vec<(usize, usize, u32)> = (0..dw)
        .map(|dx| {
            let fx = ((dx as f64 + 0.5) * x_scale - 0.5).clamp(0.0, max_x);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = ((fx - x0 as f64) * 256.0).round() as u32;
            (x0 * 4, x1 * 4, wx)
        })
        .collect();

    let mut out = vec![0u8; dw * dh * 4];
    for dy in 0..dh {
        let fy = ((dy as f64 + 0.5) * y_scale - 0.5).clamp(0.0, max_y);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = ((fy - y0 as f64) * 256.0).round() as u32;
        let iwy = 256 - wy;
        let row0 = &src[y0 * stride..(y0 + 1) * stride];
        let row1 = &src[y1 * stride..(y1 + 1) * stride];
        let dst_row = &mut out[dy * dw * 4..(dy + 1) * dw * 4];
        for (dst, &(o0, o1, wx)) in dst_row.as_chunks_mut::<4>().0.iter_mut().zip(&x_map) {
            let iwx = 256 - wx;
            let w00 = iwx * iwy;
            let w10 = wx * iwy;
            let w01 = iwx * wy;
            let w11 = wx * wy;
            for c in 0..4 {
                let sum = u32::from(row0[o0 + c]) * w00
                    + u32::from(row0[o1 + c]) * w10
                    + u32::from(row1[o0 + c]) * w01
                    + u32::from(row1[o1 + c]) * w11;
                dst[c] = ((sum + 32_768) >> 16) as u8;
            }
        }
    }
    out
}

fn encode(image: &RgbaImage, prefer_jpeg: bool) -> Result<(&'static str, Vec<u8>), String> {
    if !prefer_jpeg {
        let png = encode_png(image)?;
        if png.len() <= MAX_PNG_BYTES {
            return Ok(("image/png", png));
        }
    }
    Ok(("image/jpeg", encode_jpeg(image)?))
}

// Reuse(image, png): encode raw RGBA8 pixels as PNG without downscaling
/// Encodes raw RGBA8 pixels directly as PNG at their native resolution.
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    check_size(width, height)?;
    let expected = u64::from(width) * u64::from(height) * 4;
    if rgba.len() as u64 != expected {
        return Err("The screenshot pixel data is incomplete".into());
    }
    let image = RgbaImage::from_raw(width, height, rgba.to_vec())
        .ok_or("The screenshot pixel data is incomplete")?;
    encode_png(&image)
}

fn encode_png(image: &RgbaImage) -> Result<Vec<u8>, String> {
    let (width, height) = image.dimensions();
    let mut out = Vec::new();
    let encoder = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, PngFilter::Sub);
    let raw = image.as_raw();
    let opaque = raw.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
    let result = if opaque {
        let mut rgb = Vec::with_capacity(raw.len() / 4 * 3);
        for p in raw.as_chunks::<4>().0 {
            rgb.extend_from_slice(&p[..3]);
        }
        encoder.write_image(&rgb, width, height, ExtendedColorType::Rgb8)
    } else {
        encoder.write_image(raw, width, height, ExtendedColorType::Rgba8)
    };
    result.map_err(|e| format!("Could not encode the image: {e}"))?;
    Ok(out)
}

fn encode_jpeg(image: &RgbaImage) -> Result<Vec<u8>, String> {
    encode_jpeg_quality(image, JPEG_QUALITY)
}

fn encode_jpeg_quality(image: &RgbaImage, quality: u8) -> Result<Vec<u8>, String> {
    let flat = flatten_on_white(image);
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(
            flat.as_raw(),
            flat.width(),
            flat.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|e| format!("Could not encode the image: {e}"))?;
    Ok(out)
}

/// JPEG has no alpha: black would hide dark text on a transparent screenshot.
fn flatten_on_white(image: &RgbaImage) -> RgbImage {
    let mut flat = RgbImage::new(image.width(), image.height());
    for (src, dst) in image.pixels().zip(flat.pixels_mut()) {
        let alpha = u32::from(src.0[3]);
        for channel in 0..3 {
            let value = u32::from(src.0[channel]);
            dst.0[channel] = ((value * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
        }
    }
    flat
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes(image: &RgbaImage) -> Vec<u8> {
        let mut out = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    fn jpeg_bytes(width: u32, height: u32) -> Vec<u8> {
        let image = RgbImage::from_pixel(width, height, image::Rgb([30, 90, 200]));
        let mut out = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Jpeg)
            .unwrap();
        out
    }

    fn noise(width: u32, height: u32) -> RgbaImage {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        RgbaImage::from_fn(width, height, |_, _| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let b = state.to_le_bytes();
            image::Rgba([b[0], b[1], b[2], 255])
        })
    }

    #[test]
    fn large_png_is_downscaled_keeping_aspect_ratio() {
        let source = RgbaImage::from_pixel(4096, 1024, image::Rgba([255, 255, 255, 255]));
        let picture = from_encoded(&png_bytes(&source)).unwrap();
        assert_eq!((picture.source_width, picture.source_height), (4096, 1024));
        assert_eq!((picture.preview.width, picture.preview.height), (1280, 320));
        assert_eq!(picture.preview.rgba.len(), 1280 * 320 * 4);
        assert!(
            picture.encoded.get().is_none(),
            "LLM encoding is deferred until requested"
        );
        let encoded = picture.encoded().unwrap();
        assert_eq!((encoded.width, encoded.height), (2048, 512));
        assert_eq!(encoded.media_type, "image/png");
        let decoded = image::load_from_memory(&encoded.data).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2048, 512));
        assert!(
            picture.raw.lock().unwrap().is_none(),
            "source pixels are released once encoded"
        );
    }

    #[test]
    fn small_image_is_not_upscaled() {
        let source = RgbaImage::from_pixel(300, 200, image::Rgba([10, 20, 30, 255]));
        let picture = from_encoded(&png_bytes(&source)).unwrap();
        let encoded = picture.encoded().unwrap();
        assert_eq!((encoded.width, encoded.height), (300, 200));
        assert_eq!((picture.preview.width, picture.preview.height), (300, 200));
    }

    #[test]
    fn jpeg_source_stays_jpeg() {
        let picture = from_encoded(&jpeg_bytes(64, 48)).unwrap();
        let encoded = picture.encoded().unwrap();
        assert_eq!(encoded.media_type, "image/jpeg");
        assert_eq!(&encoded.data[..2], &[0xFF, 0xD8]);
    }

    #[test]
    fn oversized_png_falls_back_to_jpeg() {
        let source = noise(1200, 1200);
        assert!(encode_png(&source).unwrap().len() > MAX_PNG_BYTES);
        let picture = from_rgba(1200, 1200, source.into_raw()).unwrap();
        let encoded = picture.encoded().unwrap();
        assert_eq!(encoded.media_type, "image/jpeg");
        assert!(encoded.data.len() < MAX_PNG_BYTES);
    }

    #[test]
    fn transparency_flattens_to_white_in_jpeg() {
        let clear = RgbaImage::from_pixel(32, 32, image::Rgba([0, 0, 0, 0]));
        let jpeg = encode_jpeg(&clear).unwrap();
        let decoded = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        assert!(decoded.pixels().all(|p| p.0.iter().all(|&c| c >= 250)));
        assert_eq!(flatten_on_white(&clear).get_pixel(0, 0).0, [255, 255, 255]);
    }

    #[test]
    fn base64_round_trips() {
        let source = RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]));
        let picture = from_encoded(&png_bytes(&source)).unwrap();
        let encoded = picture.encoded().unwrap();
        assert_eq!(encoded.media_type, "image/png");
        assert_eq!(STANDARD.decode(encoded.base64()).unwrap(), encoded.data);
    }

    #[test]
    fn garbage_is_rejected_with_a_friendly_message() {
        let error = from_encoded(b"definitely not an image").err().unwrap();
        assert!(error.starts_with("This file is not an image MyAIBuddy can read"));
        assert!(from_encoded(&[]).is_err());
    }

    #[test]
    fn truncated_image_is_rejected() {
        let source = noise(64, 64);
        let bytes = png_bytes(&source);
        assert!(from_encoded(&bytes[..bytes.len() / 2]).is_err());
    }

    #[test]
    fn over_limit_sizes_are_rejected() {
        let huge = vec![0u8; MAX_FILE_BYTES as usize + 1];
        assert_eq!(from_encoded(&huge).err().unwrap(), FILE_TOO_LARGE);
        // Flat grey compresses to a small file but exceeds 100 megapixels.
        let grey = image::GrayImage::new(10_001, 10_001);
        let mut bytes = Vec::new();
        grey.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        assert!(bytes.len() < 10 * 1024 * 1024);
        assert_eq!(from_encoded(&bytes).err().unwrap(), TOO_LARGE);
        assert_eq!(
            from_rgba(20_000, 20_000, Vec::new()).err().unwrap(),
            TOO_LARGE
        );
    }

    #[test]
    fn from_rgba_rejects_bad_buffers_without_panicking() {
        assert!(from_rgba(10, 10, vec![0; 399]).is_err());
        assert!(from_rgba(10, 10, vec![0; 401]).is_err());
        assert!(from_rgba(0, 10, Vec::new()).is_err());
        assert!(from_rgba(u32::MAX, u32::MAX, Vec::new()).is_err());
        assert!(from_rgba(2, 2, vec![255; 16]).is_ok());
    }

    #[test]
    fn from_path_reads_a_file_and_rejects_a_directory() {
        let dir = std::env::temp_dir().join(format!("mab-picture-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.png");
        std::fs::write(&file, png_bytes(&RgbaImage::new(4, 4))).unwrap();
        let picture = from_path(&file).unwrap();
        let encoded = picture.encoded().unwrap();
        assert_eq!((encoded.width, encoded.height), (4, 4));
        assert!(from_path(&dir).is_err());
        assert!(from_path(&dir.join("missing.png")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

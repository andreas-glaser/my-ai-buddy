//! Screen capture: native X11 desktop grab on Linux (paired with our own
//! minimal region-selector overlay in `ui/capture.rs`), macOS's built-in
//! `screencapture` on macOS, and shared PNG saving / clipboard delivery.
//!
//! Screenshots are personal data: nothing here logs pixels or file paths.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::{AfterScreenshot, Config};
use crate::{folder, history, output, picture};

/// What happened when delivering a general screenshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenshotOutcome {
    pub copied: bool,
    pub saved: Option<PathBuf>,
}

/// A full-desktop or cropped RGBA8 snapshot ready for selection, saving, or clipboard.
pub struct ScreenShot {
    pub width: u32,
    pub height: u32,
    /// Unpremultiplied RGBA8 pixels, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

/// Dimensions only: pixels are personal data and never belong in logs.
impl std::fmt::Debug for ScreenShot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenShot")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

impl ScreenShot {
    /// Extracts a clamped RGBA8 sub-rectangle. Returns `None` if the clamped
    /// region is empty.
    pub fn crop(&self, x: u32, y: u32, width: u32, height: u32) -> Option<(u32, u32, Vec<u8>)> {
        crop_rgba(&self.rgba, self.width, self.height, x, y, width, height)
    }

    /// Decodes encoded PNG/JPEG bytes into an unscaled RGBA8 `ScreenShot`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn from_encoded(bytes: &[u8]) -> Result<Self, String> {
        let decoded = image::load_from_memory(bytes)
            .map_err(|_| "Could not decode the captured screenshot".to_string())?
            .to_rgba8();
        let (width, height) = decoded.dimensions();
        Ok(Self {
            width,
            height,
            rgba: decoded.into_raw(),
        })
    }
}

/// Formats Unix UTC seconds as `Screenshot-YYYY-MM-DD-HHMMSS`.
fn screenshot_stem(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    // Howard Hinnant's civil-from-days algorithm (UTC).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    format!("Screenshot-{year:04}-{month:02}-{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Saves `shot` as a unique PNG in `dir`, creating `dir` if needed.
pub fn save_screenshot(shot: &ScreenShot, dir: &Path, unix_secs: u64) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| format!("Could not create the screenshot folder: {e}"))?;
    let png = picture::encode_rgba_png(shot.width, shot.height, &shot.rgba)?;
    let stem = screenshot_stem(unix_secs);
    for suffix in 0u32..1000 {
        let name = if suffix == 0 {
            format!("{stem}.png")
        } else {
            format!("{stem}-{suffix}.png")
        };
        let path = dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(&png)
                    .map_err(|e| format!("Could not save the screenshot: {e}"))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Could not save the screenshot: {e}")),
        }
    }
    Err("Could not choose a filename for the screenshot".into())
}

// Reuse(capture, screenshot): deliver any captured screenshot (area or full screen)
/// Copies `shot` to the clipboard and/or saves it as PNG per `config.screenshot`,
/// and runs the configured post-save action (`OpenFile` / `OpenFolder`).
pub fn deliver_screenshot(shot: &ScreenShot, config: &Config) -> Result<ScreenshotOutcome, String> {
    let want_copy = config.screenshot.copy_to_clipboard || !config.screenshot.save_to_file;
    let want_save = config.screenshot.save_to_file;
    let mut copied = false;
    let mut saved = None;
    let mut first_error = None;

    if want_copy {
        match output::copy_image(shot.width as usize, shot.height as usize, &shot.rgba) {
            Ok(()) => copied = true,
            Err(e) => first_error = Some(e),
        }
    }
    if want_save {
        match config
            .screenshot_save_dir()
            .ok_or_else(|| "Could not find a folder for screenshots".to_string())
            .and_then(|dir| save_screenshot(shot, &dir, history::unix_now()))
        {
            Ok(path) => {
                match config.screenshot.after_save {
                    AfterScreenshot::Nothing => {}
                    AfterScreenshot::OpenFile => {
                        if folder::open_path(&path).is_err() {
                            log::warn!("opening saved screenshot failed");
                        }
                    }
                    AfterScreenshot::OpenFolder => {
                        if folder::open_for_file(
                            &path,
                            config.screenshot.open_folder_only_if_closed,
                            config.screenshot.bring_folder_to_front,
                        )
                        .is_err()
                        {
                            log::warn!("opening screenshot folder failed");
                        }
                    }
                }
                saved = Some(path);
            }
            Err(e) => {
                if first_error.is_none() {
                    first_error = Some(e);
                }
            }
        }
    }
    if let Some(err) = first_error
        && !copied
        && saved.is_none()
    {
        return Err(err);
    }
    Ok(ScreenshotOutcome { copied, saved })
}

/// Crops `src` (RGBA8, `src_w * src_h * 4` bytes) to `(x, y, width, height)`,
/// clamping safely to image bounds.
pub fn crop_rgba(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    if src_w == 0 || src_h == 0 || x >= src_w || y >= src_h {
        return None;
    }
    let expected = usize::try_from(u64::from(src_w) * u64::from(src_h) * 4).ok()?;
    if src.len() != expected {
        return None;
    }
    let w = width.min(src_w - x);
    let h = height.min(src_h - y);
    if w == 0 || h == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    let src_stride = src_w as usize * 4;
    let row_bytes = w as usize * 4;
    let x_offset = x as usize * 4;
    for row in y..(y + h) {
        let start = row as usize * src_stride + x_offset;
        out.extend_from_slice(&src[start..start + row_bytes]);
    }
    Some((w, h, out))
}

/// Channel layout of a raw X11 ZPixmap image.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelFormat {
    bytes_per_pixel: usize,
    msb_first: bool,
    red_mask: u32,
    green_mask: u32,
    blue_mask: u32,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn channel_to_u8(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max = mask >> shift;
    let value = (pixel & mask) >> shift;
    if max == 255 {
        value as u8
    } else {
        ((u64::from(value) * 255 + u64::from(max) / 2) / u64::from(max)) as u8
    }
}

/// Appends decoded RGBA8 pixels from one ZPixmap band into `out`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn decode_pixels(
    raw: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let bpp = format.bytes_per_pixel;
    if !(2..=4).contains(&bpp) {
        return Err(format!(
            "Unsupported screen pixel depth ({} bits per pixel)",
            bpp * 8
        ));
    }
    let pixels = usize::try_from(u64::from(width) * u64::from(height))
        .map_err(|_| "The desktop size is too large to capture".to_string())?;
    let expected = pixels
        .checked_mul(bpp)
        .ok_or("The desktop size is too large to capture")?;
    if raw.len() < expected {
        return Err("The display returned an incomplete screenshot".into());
    }
    // Fast path for the common 32-bit little-endian BGRX desktop format.
    if bpp == 4
        && !format.msb_first
        && format.red_mask == 0x00ff_0000
        && format.green_mask == 0x0000_ff00
        && format.blue_mask == 0x0000_00ff
    {
        let start = out.len();
        out.resize(start + expected, 255);
        for (dst, src) in out[start..]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(raw[..expected].as_chunks::<4>().0)
        {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
        }
        return Ok(());
    }
    for chunk in raw[..expected].chunks_exact(bpp) {
        let pixel = if format.msb_first {
            chunk
                .iter()
                .fold(0u32, |acc, &byte| (acc << 8) | u32::from(byte))
        } else {
            chunk
                .iter()
                .rev()
                .fold(0u32, |acc, &byte| (acc << 8) | u32::from(byte))
        };
        out.extend_from_slice(&[
            channel_to_u8(pixel, format.red_mask),
            channel_to_u8(pixel, format.green_mask),
            channel_to_u8(pixel, format.blue_mask),
            255,
        ]);
    }
    Ok(())
}

/// Captures the full X11 virtual desktop (all monitors) directly over X11,
/// with no external screenshot program required.
#[cfg(target_os = "linux")]
pub fn grab_screen() -> Result<ScreenShot, String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder};

    const BAND_HEIGHT: u16 = 512;

    let (conn, screen_num) =
        x11rb::connect(None).map_err(|_| "Could not connect to the X11 display".to_string())?;
    let setup = conn.setup();
    let screen = setup
        .roots
        .get(screen_num)
        .ok_or("No X11 screen is available")?;
    let width = screen.width_in_pixels;
    let height = screen.height_in_pixels;
    if width == 0 || height == 0 {
        return Err("The display reported an empty screen".into());
    }
    let msb_first = setup.image_byte_order == ImageOrder::MSB_FIRST;

    let find_visual = |visual_id: u32| {
        screen.allowed_depths.iter().find_map(|depth| {
            depth
                .visuals
                .iter()
                .find(|v| v.visual_id == visual_id)
                .map(|v| (v.red_mask, v.green_mask, v.blue_mask))
        })
    };
    let find_bpp = |depth: u8| {
        setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == depth)
            .map(|f| usize::from(f.bits_per_pixel / 8))
    };

    // Pipeline all X11 GetImage band requests before awaiting replies so we
    // don't pay a full round-trip per band on tall or multi-monitor desktops.
    let mut pending = Vec::new();
    let mut y: u16 = 0;
    while y < height {
        let band_h = BAND_HEIGHT.min(height - y);
        let cookie = conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                screen.root,
                0,
                y as i16,
                width,
                band_h,
                u32::MAX,
            )
            .map_err(|e| format!("Could not read the screen: {e}"))?;
        pending.push((band_h, cookie));
        y += band_h;
    }

    let mut rgba = Vec::with_capacity(usize::from(width) * usize::from(height) * 4);
    for (band_h, cookie) in pending {
        let reply = cookie
            .reply()
            .map_err(|e| format!("Could not read the screen: {e}"))?;
        let (red_mask, green_mask, blue_mask) = find_visual(reply.visual)
            .or_else(|| find_visual(screen.root_visual))
            .ok_or("Could not determine the screen color layout")?;
        let bytes_per_pixel =
            find_bpp(reply.depth).ok_or("Could not determine the screen pixel depth")?;
        let format = PixelFormat {
            bytes_per_pixel,
            msb_first,
            red_mask,
            green_mask,
            blue_mask,
        };
        decode_pixels(
            &reply.data,
            u32::from(width),
            u32::from(band_h),
            format,
            &mut rgba,
        )?;
    }

    Ok(ScreenShot {
        width: u32::from(width),
        height: u32::from(height),
        rgba,
    })
}

/// Captures the primary monitor on Windows using Win32 GDI.
#[cfg(target_os = "windows")]
pub fn grab_screen() -> Result<ScreenShot, String> {
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HDC, HGDIOBJ, RGBQUAD, ReleaseDC,
        SRCCOPY, SelectObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

    struct ScreenDc(HDC);
    impl Drop for ScreenDc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: releases the desktop DC returned by `GetDC(null_mut())`.
                unsafe {
                    ReleaseDC(std::ptr::null_mut(), self.0);
                }
            }
        }
    }

    struct MemDc(HDC);
    impl Drop for MemDc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: deletes the memory DC created by `CreateCompatibleDC`.
                unsafe {
                    DeleteDC(self.0);
                }
            }
        }
    }

    struct Bitmap(HGDIOBJ);
    impl Drop for Bitmap {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: deletes the bitmap once it is no longer selected into any DC.
                unsafe {
                    DeleteObject(self.0);
                }
            }
        }
    }

    struct Selected {
        dc: HDC,
        prev: HGDIOBJ,
    }
    impl Drop for Selected {
        fn drop(&mut self) {
            if !self.prev.is_null() {
                // SAFETY: restores the prior GDI object into `self.dc`.
                unsafe {
                    SelectObject(self.dc, self.prev);
                }
            }
        }
    }

    // SAFETY: reads the primary monitor pixel dimensions.
    let width_i32 = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let height_i32 = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    if width_i32 <= 0 || height_i32 <= 0 {
        return Err("The display reported an empty screen".into());
    }
    let width = width_i32 as u32;
    let height = height_i32 as u32;
    let pixels = usize::try_from(u64::from(width) * u64::from(height))
        .map_err(|_| "The screen size is too large to capture".to_string())?;
    let byte_len = pixels
        .checked_mul(4)
        .ok_or("The screen size is too large to capture")?;

    // SAFETY: acquires the screen DC; released by `ScreenDc::drop`.
    let screen_dc = ScreenDc(unsafe { GetDC(std::ptr::null_mut()) });
    if screen_dc.0.is_null() {
        return Err("Could not access the screen".into());
    }

    // SAFETY: creates a compatible memory DC; deleted by `MemDc::drop`.
    let mem_dc = MemDc(unsafe { CreateCompatibleDC(screen_dc.0) });
    if mem_dc.0.is_null() {
        return Err("Could not prepare screen capture".into());
    }

    // SAFETY: creates a compatible bitmap for the primary monitor; deleted by `Bitmap::drop`.
    let raw_bmp = unsafe { CreateCompatibleBitmap(screen_dc.0, width_i32, height_i32) };
    let bitmap = Bitmap(raw_bmp.cast());
    if bitmap.0.is_null() {
        return Err("Could not allocate the screenshot image".into());
    }

    let blit_ok = {
        // SAFETY: selects our bitmap into `mem_dc`; `Selected::drop` restores the old
        // object before `GetDIBits` runs and before `bitmap` or `mem_dc` are destroyed.
        let prev = unsafe { SelectObject(mem_dc.0, bitmap.0) };
        if prev.is_null() {
            return Err("Could not select the screenshot bitmap".into());
        }
        let _selected = Selected { dc: mem_dc.0, prev };
        unsafe {
            BitBlt(
                mem_dc.0,
                0,
                0,
                width_i32,
                height_i32,
                screen_dc.0,
                0,
                0,
                SRCCOPY,
            ) != 0
        }
    };
    if !blit_ok {
        return Err("Could not copy pixels from the screen".into());
    }

    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width_i32,
            // Negative height requests a top-down DIB (row 0 at the top).
            biHeight: -height_i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [RGBQUAD {
            rgbBlue: 0,
            rgbGreen: 0,
            rgbRed: 0,
            rgbReserved: 0,
        }; 1],
    };

    let mut bgra = vec![0u8; byte_len];
    // SAFETY: `raw_bmp` is no longer selected into `mem_dc`, and `bgra` has exact
    // length `width * height * 4` bytes for a 32-bit uncompressed top-down DIB.
    let rows = unsafe {
        GetDIBits(
            mem_dc.0,
            raw_bmp,
            0,
            height,
            bgra.as_mut_ptr().cast(),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    if rows <= 0 {
        return Err("Could not read pixels from the screenshot".into());
    }

    let mut rgba = vec![255u8; byte_len];
    for (dst, src) in rgba
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(bgra.as_chunks::<4>().0)
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
    }

    Ok(ScreenShot {
        width,
        height,
        rgba,
    })
}

/// Encoded image bytes returned by macOS `screencapture`.
#[cfg(target_os = "macos")]
pub enum Captured {
    Image(Vec<u8>),
    Cancelled,
}

/// Opens macOS's built-in interactive area selector (`screencapture -i -x`).
#[cfg(target_os = "macos")]
pub fn capture_region(cancel: &std::sync::atomic::AtomicBool) -> Result<Captured, String> {
    run_screencapture(&["-i", "-x"], cancel)
}

/// Captures the full screen silently on macOS (`screencapture -x`).
#[cfg(target_os = "macos")]
pub fn capture_full(cancel: &std::sync::atomic::AtomicBool) -> Result<Captured, String> {
    run_screencapture(&["-x"], cancel)
}

#[cfg(target_os = "macos")]
fn ensure_screen_recording_permission() -> Result<(), String> {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }

    // Without Screen Recording permission, `screencapture` either fails silently
    // or returns an image containing only the desktop wallpaper.
    if unsafe { CGPreflightScreenCaptureAccess() } {
        return Ok(());
    }
    let _ = unsafe { CGRequestScreenCaptureAccess() };
    Err(
        "Screen Recording permission is required. Allow MyAIBuddy in System Settings → Privacy & Security → Screen & System Audio Recording, then try again."
            .into(),
    )
}

#[cfg(target_os = "macos")]
fn run_screencapture(
    flags: &[&str],
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Captured, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use crate::private_file;

    ensure_screen_recording_permission()?;

    const POLL: Duration = Duration::from_millis(50);
    const TIMEOUT: Duration = Duration::from_secs(5 * 60);
    const MAX_OUTPUT_BYTES: u64 = 100 * 1024 * 1024;
    const PNG_SIGNATURE: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let path: PathBuf = std::env::temp_dir()
        .join("my-ai-buddy-capture")
        .join(format!(
            "capture-{}-{}-{nanos:x}.png",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
    private_file::ensure_dir(&path)?;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());

    let mut child = Command::new("/usr/sbin/screencapture")
        .args(flags)
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not start screencapture: {e}"))?;

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Could not wait for screencapture: {e}"));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(Captured::Cancelled);
        }
        if started.elapsed() >= TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("screencapture did not finish in time. Try again".into());
        }
        std::thread::sleep(POLL);
    };

    if !status.success() {
        return Ok(Captured::Cancelled);
    }
    let Ok(file) = std::fs::File::open(&path) else {
        return Ok(Captured::Cancelled);
    };
    let mut bytes = Vec::new();
    if file.take(MAX_OUTPUT_BYTES).read_to_end(&mut bytes).is_err() || bytes.is_empty() {
        return Ok(Captured::Cancelled);
    }
    if !bytes.starts_with(PNG_SIGNATURE) {
        return Err("screencapture did not produce a PNG image".into());
    }
    Ok(Captured::Image(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_bgrx_little_endian_fast_path() {
        let format = PixelFormat {
            bytes_per_pixel: 4,
            msb_first: false,
            red_mask: 0x00ff_0000,
            green_mask: 0x0000_ff00,
            blue_mask: 0x0000_00ff,
        };
        // Two pixels: BGRX = (10, 20, 30, 0) and (200, 150, 100, 99)
        let raw = [10, 20, 30, 0, 200, 150, 100, 99];
        let mut out = Vec::new();
        decode_pixels(&raw, 2, 1, format, &mut out).unwrap();
        assert_eq!(out, [30, 20, 10, 255, 100, 150, 200, 255]);
    }

    #[test]
    fn decodes_msb_first_and_16bit_rgb565() {
        let msb = PixelFormat {
            bytes_per_pixel: 4,
            msb_first: true,
            red_mask: 0x00ff_0000,
            green_mask: 0x0000_ff00,
            blue_mask: 0x0000_00ff,
        };
        let mut out = Vec::new();
        decode_pixels(&[0, 12, 34, 56], 1, 1, msb, &mut out).unwrap();
        assert_eq!(out, [12, 34, 56, 255]);

        // RGB565 pure red (0xF800) in little-endian: [0x00, 0xF8]
        let rgb565 = PixelFormat {
            bytes_per_pixel: 2,
            msb_first: false,
            red_mask: 0xf800,
            green_mask: 0x07e0,
            blue_mask: 0x001f,
        };
        out.clear();
        decode_pixels(&[0x00, 0xf8], 1, 1, rgb565, &mut out).unwrap();
        assert_eq!(out, [255, 0, 0, 255]);
    }

    #[test]
    fn rejects_truncated_or_unsupported_pixel_buffers() {
        let format = PixelFormat {
            bytes_per_pixel: 4,
            msb_first: false,
            red_mask: 0x00ff_0000,
            green_mask: 0x0000_ff00,
            blue_mask: 0x0000_00ff,
        };
        let mut out = Vec::new();
        assert!(decode_pixels(&[0, 0, 0], 1, 1, format, &mut out).is_err());
        let bad = PixelFormat {
            bytes_per_pixel: 1,
            ..format
        };
        assert!(decode_pixels(&[0], 1, 1, bad, &mut out).is_err());
    }

    #[test]
    fn crops_and_clamps_regions_accurately() {
        // 4x3 image where each pixel encodes [x, y, 0, 255].
        let mut rgba = Vec::new();
        for y in 0..3u8 {
            for x in 0..4u8 {
                rgba.extend_from_slice(&[x, y, 0, 255]);
            }
        }
        let shot = ScreenShot {
            width: 4,
            height: 3,
            rgba,
        };
        let (w, h, cropped) = shot.crop(1, 1, 2, 2).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            cropped,
            [
                1, 1, 0, 255, 2, 1, 0, 255, // row 1
                1, 2, 0, 255, 2, 2, 0, 255, // row 2
            ]
        );
        // Oversized crop clamps cleanly to the right/bottom edge.
        let (w, h, _) = shot.crop(2, 1, 50, 50).unwrap();
        assert_eq!((w, h), (2, 2));
        // Out-of-bounds or zero-sized crops return None.
        assert!(shot.crop(4, 0, 1, 1).is_none());
        assert!(shot.crop(0, 0, 0, 2).is_none());
    }

    #[test]
    fn saves_unique_png_screenshots_with_readable_timestamp_names() {
        assert_eq!(screenshot_stem(0), "Screenshot-1970-01-01-000000");
        assert_eq!(
            screenshot_stem(1_733_136_005),
            "Screenshot-2024-12-02-104005"
        );

        let dir = std::env::temp_dir().join(format!("mab-shot-save-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let shot = ScreenShot {
            width: 2,
            height: 2,
            rgba: vec![255; 16],
        };
        let first = save_screenshot(&shot, &dir, 1_733_136_005).unwrap();
        let second = save_screenshot(&shot, &dir, 1_733_136_005).unwrap();
        assert_ne!(first, second);
        assert!(
            first
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(".png")
        );
        assert!(
            second
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("-1.png")
        );
        let decoded = image::open(&first).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2, 2));
        fs::remove_dir_all(&dir).unwrap();
    }
}

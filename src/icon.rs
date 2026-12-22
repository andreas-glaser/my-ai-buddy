//! The app's images. The logo (window, panel, Alt-Tab, tray, the Settings
//! sidebar) is rasterized from the official SVGs in `assets/logo/`, embedded
//! at build time. The tray's status badge is drawn in code from the shape
//! primitives here.
//!
//! Shapes are signed distance functions in unit coordinates (0..1, y down);
//! negative is inside. Pixels are supersampled 4x4 with a smooth edge.

use std::sync::{Arc, OnceLock};

use eframe::egui::IconData;
use resvg::{tiny_skia, usvg};

const LOGO_DARK: &str = include_str!("../assets/logo/logo-dark.svg");
const LOGO_LIGHT: &str = include_str!("../assets/logo/logo-light.svg");

const SAMPLES: u32 = 4;
/// Size of the icon handed to the window system.
const WINDOW_ICON_SIZE: u32 = 256;

pub type Point = (f32, f32);

/// Straight-alpha colour, components 0..1.
type Rgba = [f32; 4];

pub fn rgb(r: u8, g: u8, b: u8) -> [f32; 3] {
    [
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    ]
}

/// Signed distance to a circle.
pub fn circle(p: Point, center: Point, radius: f32) -> f32 {
    ((p.0 - center.0).powi(2) + (p.1 - center.1).powi(2)).sqrt() - radius
}

/// Coverage of a shape from its distance, `size` pixels across.
pub fn coverage(distance: f32, size: u32) -> f32 {
    (0.5 - distance * size as f32).clamp(0.0, 1.0)
}

/// `top` over `bottom`, both straight alpha.
pub fn over(top: Rgba, bottom: Rgba) -> Rgba {
    let alpha = top[3] + bottom[3] * (1.0 - top[3]);
    if alpha <= 0.0 {
        return [0.0; 4];
    }
    let mix = |t: f32, b: f32| (t * top[3] + b * bottom[3] * (1.0 - top[3])) / alpha;
    [
        mix(top[0], bottom[0]),
        mix(top[1], bottom[1]),
        mix(top[2], bottom[2]),
        alpha,
    ]
}

pub fn layer(color: [f32; 3], alpha: f32) -> Rgba {
    [color[0], color[1], color[2], alpha]
}

// Reuse(icon, image): composite two straight-alpha RGBA images
/// `top` over `bottom`, both straight-alpha RGBA bytes of the same size.
pub fn over_bytes(top: &[u8], bottom: &[u8]) -> Vec<u8> {
    let unit = |p: &[u8; 4]| p.map(|c| f32::from(c) / 255.0);
    top.as_chunks::<4>()
        .0
        .iter()
        .zip(bottom.as_chunks::<4>().0)
        .flat_map(|(t, b)| over(unit(t), unit(b)).map(|c| (c * 255.0).round() as u8))
        .collect()
}

/// Renders `shade` (unit coordinates to a straight-alpha colour) into RGBA bytes.
pub fn render(size: u32, shade: impl Fn(f32, f32) -> Rgba) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    let total = (SAMPLES * SAMPLES) as f32;
    for py in 0..size {
        for px in 0..size {
            // Premultiplied sum, so edges blend without colour fringes.
            let mut sum = [0.0f32; 4];
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = (px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) / size as f32;
                    let c = shade(x, y);
                    sum[0] += c[0] * c[3];
                    sum[1] += c[1] * c[3];
                    sum[2] += c[2] * c[3];
                    sum[3] += c[3];
                }
            }
            let alpha = sum[3] / total;
            let channel = |v: f32| {
                if sum[3] > 0.0 {
                    ((v / sum[3]) * 255.0).round() as u8
                } else {
                    0
                }
            };
            pixels.extend_from_slice(&[
                channel(sum[0]),
                channel(sum[1]),
                channel(sum[2]),
                (alpha * 255.0).round() as u8,
            ]);
        }
    }
    pixels
}

// Reuse(icon, logo, image): rasterize the logo SVG at any size
/// The logo variant for a light or dark background, as premultiplied RGBA
/// bytes, `size` pixels square. The window system gets the dark original;
/// the light variant is for light UI surfaces.
pub fn logo_premultiplied(dark: bool, size: u32) -> Vec<u8> {
    let svg = if dark { LOGO_DARK } else { LOGO_LIGHT };
    // The SVGs are fixed build inputs, pinned by the tests below.
    let Ok(tree) =
        usvg::Tree::from_str(svg, &usvg::Options::default(), &usvg::Resolvers::default())
    else {
        log::error!("the embedded logo SVG does not parse");
        return vec![0; (size * size * 4) as usize];
    };
    let Some(mut pixmap) = tiny_skia::Pixmap::new(size, size) else {
        return Vec::new(); // only a zero size has no pixmap, and no pixels
    };
    let scale = size as f32 / tree.size().width().max(tree.size().height());
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.take()
}

/// The app icon (the dark logo) as straight-alpha RGBA bytes.
pub fn app_icon_rgba(size: u32) -> Vec<u8> {
    let mut pixels = logo_premultiplied(true, size);
    for p in pixels.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        if a > 0 && a < 255 {
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    pixels
}

/// The window icon, built once.
pub fn window_icon() -> Arc<IconData> {
    static ICON: OnceLock<Arc<IconData>> = OnceLock::new();
    Arc::clone(ICON.get_or_init(|| {
        Arc::new(IconData {
            rgba: app_icon_rgba(WINDOW_ICON_SIZE),
            width: WINDOW_ICON_SIZE,
            height: WINDOW_ICON_SIZE,
        })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::IndicatorKind;

    fn pixel(pixels: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * size + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    }

    #[test]
    fn app_icon_is_the_dark_logo_with_transparent_corners() {
        for size in [16, 32, 256] {
            let icon = app_icon_rgba(size);
            assert_eq!(icon.len(), (size * size * 4) as usize);
            assert_eq!(pixel(&icon, size, 0, 0)[3], 0, "corner is transparent");
        }
        let icon = app_icon_rgba(512);
        // Tile, head, and screen at their SVG coordinates (viewBox 512).
        assert_eq!(pixel(&icon, 512, 256, 20), [0x16, 0x1B, 0x2E, 255]);
        assert_eq!(pixel(&icon, 512, 256, 140), [0xF8, 0xFA, 0xFC, 255]);
        assert_eq!(pixel(&icon, 512, 256, 180), [0x16, 0x1B, 0x2E, 255]);
    }

    #[test]
    fn the_light_logo_inverts_the_tile_and_head() {
        let logo = logo_premultiplied(false, 512);
        assert_eq!(pixel(&logo, 512, 0, 0)[3], 0, "corner is transparent");
        assert_eq!(pixel(&logo, 512, 256, 20), [0xEE, 0xF2, 0xFF, 255]);
        assert_eq!(pixel(&logo, 512, 256, 140), [0x16, 0x1B, 0x2E, 255]);
        assert_eq!(pixel(&logo, 512, 256, 180), [0xF8, 0xFA, 0xFC, 255]);
    }

    fn write_pam(path: &std::path::Path, size: u32, rgba: &[u8]) {
        let mut bytes = format!(
            "P7\nWIDTH {size}\nHEIGHT {size}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
        )
        .into_bytes();
        bytes.extend_from_slice(rgba);
        std::fs::write(path, bytes).expect("write pam");
    }

    fn on_background(rgba: &[u8], background: [u8; 3]) -> Vec<u8> {
        rgba.chunks(4)
            .flat_map(|p| {
                let a = f32::from(p[3]) / 255.0;
                let mix =
                    |f: u8, b: u8| (f32::from(f) * a + f32::from(b) * (1.0 - a)).round() as u8;
                [
                    mix(p[0], background[0]),
                    mix(p[1], background[1]),
                    mix(p[2], background[2]),
                    255,
                ]
            })
            .collect()
    }

    /// Run with `cargo test -- --ignored export_icons`; look at the files
    /// in .cache/shots/icons/.
    #[test]
    #[ignore = "writes preview images"]
    fn export_icons() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".cache/shots/icons");
        std::fs::create_dir_all(&dir).expect("create dir");
        for size in [16, 24, 32, 48, 64, 256] {
            write_pam(
                &dir.join(format!("app_{size}.pam")),
                size,
                &app_icon_rgba(size),
            );
        }
        let light = logo_premultiplied(false, 256);
        write_pam(
            &dir.join("logo_light_256.pam"),
            256,
            &on_background(&light, [0xff, 0xff, 0xff]),
        );
        let states = [
            ("idle", IndicatorKind::Idle),
            ("recording", IndicatorKind::Recording),
            ("busy", IndicatorKind::Busy),
            ("error", IndicatorKind::Error),
        ];
        for (name, kind) in states {
            let icon = crate::tray::icon_rgba(kind, 24);
            for (theme, background) in [("dark", [0x2b, 0x2b, 0x2b]), ("light", [0xf0, 0xf0, 0xf0])]
            {
                write_pam(
                    &dir.join(format!("tray_{name}_{theme}.pam")),
                    24,
                    &on_background(&icon, background),
                );
            }
        }
    }
}

//! One look for every window: the system UI font where available, compact
//! controls, a single blue accent, light and dark variants that follow the system.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke,
    TextStyle, Theme, ThemePreference, Vec2,
};

use crate::config::AppTheme;

pub const ACCENT_DARK: Color32 = Color32::from_rgb(76, 139, 245);
pub const ACCENT_LIGHT: Color32 = Color32::from_rgb(0, 110, 230);
const ACCENT_HOVER_DARK: Color32 = Color32::from_rgb(98, 156, 250);
const ACCENT_HOVER_LIGHT: Color32 = Color32::from_rgb(0, 96, 206);
const ACCENT_ACTIVE_DARK: Color32 = Color32::from_rgb(60, 122, 228);
const ACCENT_ACTIVE_LIGHT: Color32 = Color32::from_rgb(0, 82, 180);
pub const OK: Color32 = Color32::from_rgb(46, 160, 90);
pub const ERROR: Color32 = Color32::from_rgb(226, 72, 72);

pub const RADIUS: u8 = 6;
/// Corner radius of boxed groups and cards.
pub const CARD_RADIUS: u8 = 8;
pub const CONTROL_HEIGHT: f32 = 28.0;

const FONT_NAME: &str = "system-ui";
const BUNDLED_EMOJI_NAME: &str = "noto-emoji";
const BUNDLED_EMOJI_TTF: &[u8] = include_bytes!("../../assets/fonts/NotoEmoji.ttf");
const FONT_LOOKUP_TIMEOUT: Duration = Duration::from_millis(1200);
/// Allows full CJK font collections (such as NotoSansCJK-Regular.ttc, ~20 MB)
/// while still refusing unexpectedly huge files.
const MAX_FONT_BYTES: u64 = 32 * 1024 * 1024;

pub fn accent(dark: bool) -> Color32 {
    if dark { ACCENT_DARK } else { ACCENT_LIGHT }
}

pub fn accent_hover(dark: bool) -> Color32 {
    if dark {
        ACCENT_HOVER_DARK
    } else {
        ACCENT_HOVER_LIGHT
    }
}

pub fn accent_active(dark: bool) -> Color32 {
    if dark {
        ACCENT_ACTIVE_DARK
    } else {
        ACCENT_ACTIVE_LIGHT
    }
}

pub fn muted(ui: &egui::Ui) -> Color32 {
    ui.visuals().weak_text_color()
}

pub fn is_dark(ui: &egui::Ui) -> bool {
    ui.visuals().dark_mode
}

/// Concrete visual variant after resolving [`AppTheme::System`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedTheme {
    Light,
    Dark,
    DeadDark,
}

/// Unified color tokens shared across every floating overlay (Launcher, Status
/// Pill, Ask, Polish, Image, Transcribe, Read aloud) and Settings.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub is_dark: bool,
    pub overlay_bg: Color32,
    pub overlay_card_bg: Color32,
    pub overlay_border: Color32,
    pub divider: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub pill_fill: Color32,
    pub pill_hover: Color32,
    pub pill_active: Color32,
    pub pill_hover_border: Color32,
    pub row_selected: Color32,
    pub row_hover: Color32,
    pub error_text: Color32,
}

impl Palette {
    pub const fn for_resolved(mode: ResolvedTheme) -> Self {
        match mode {
            ResolvedTheme::Light => Self {
                is_dark: false,
                overlay_bg: Color32::from_rgba_premultiplied(239, 240, 243, 248),
                overlay_card_bg: Color32::from_rgba_premultiplied(250, 250, 250, 250),
                overlay_border: Color32::from_rgba_premultiplied(3, 3, 5, 40),
                divider: Color32::from_rgba_premultiplied(2, 2, 3, 24),
                text: Color32::from_rgb(24, 26, 32),
                muted: Color32::from_rgb(102, 108, 122),
                accent: ACCENT_LIGHT,
                pill_fill: Color32::from_rgba_premultiplied(1, 2, 3, 18),
                pill_hover: Color32::from_rgba_premultiplied(2, 3, 4, 32),
                pill_active: Color32::from_rgba_premultiplied(3, 4, 6, 48),
                pill_hover_border: Color32::from_rgba_premultiplied(3, 4, 7, 52),
                row_selected: Color32::from_rgba_premultiplied(0, 12, 25, 28),
                row_hover: Color32::from_rgba_premultiplied(1, 1, 2, 14),
                error_text: Color32::from_rgb(200, 42, 42),
            },
            ResolvedTheme::Dark => Self {
                is_dark: true,
                overlay_bg: Color32::from_rgba_premultiplied(22, 24, 29, 242),
                overlay_card_bg: Color32::from_rgba_premultiplied(32, 35, 42, 245),
                overlay_border: Color32::from_rgba_premultiplied(32, 32, 32, 32),
                divider: Color32::from_rgba_premultiplied(20, 20, 20, 20),
                text: Color32::from_rgb(236, 238, 242),
                muted: Color32::from_rgb(156, 162, 174),
                accent: Color32::from_rgb(90, 150, 255),
                pill_fill: Color32::from_rgba_premultiplied(20, 20, 20, 20),
                pill_hover: Color32::from_rgba_premultiplied(38, 38, 38, 38),
                pill_active: Color32::from_rgba_premultiplied(54, 54, 54, 54),
                pill_hover_border: Color32::from_rgba_premultiplied(60, 60, 60, 60),
                row_selected: Color32::from_rgba_premultiplied(22, 22, 22, 22),
                row_hover: Color32::from_rgba_premultiplied(12, 12, 12, 12),
                error_text: Color32::from_rgb(255, 130, 130),
            },
            ResolvedTheme::DeadDark => Self {
                is_dark: true,
                overlay_bg: Color32::from_rgba_premultiplied(5, 6, 8, 248),
                overlay_card_bg: Color32::from_rgba_premultiplied(13, 14, 18, 250),
                overlay_border: Color32::from_rgba_premultiplied(28, 28, 28, 28),
                divider: Color32::from_rgba_premultiplied(18, 18, 18, 18),
                text: Color32::from_rgb(242, 244, 248),
                muted: Color32::from_rgb(138, 144, 158),
                accent: Color32::from_rgb(96, 158, 255),
                pill_fill: Color32::from_rgba_premultiplied(16, 16, 16, 16),
                pill_hover: Color32::from_rgba_premultiplied(32, 32, 32, 32),
                pill_active: Color32::from_rgba_premultiplied(48, 48, 48, 48),
                pill_hover_border: Color32::from_rgba_premultiplied(52, 52, 52, 52),
                row_selected: Color32::from_rgba_premultiplied(18, 18, 18, 18),
                row_hover: Color32::from_rgba_premultiplied(10, 10, 10, 10),
                error_text: Color32::from_rgb(255, 122, 122),
            },
        }
    }
}

/// 0 = System, 1 = Light, 2 = Dark, 3 = DeadDark.
static PREFERRED_THEME: AtomicU8 = AtomicU8::new(0);
/// 0 = unknown, 1 = light, 2 = dark (reported by Linux portal / GTK).
static SYSTEM_DARK: AtomicU8 = AtomicU8::new(0);

fn encode_pref(pref: AppTheme) -> u8 {
    match pref {
        AppTheme::System => 0,
        AppTheme::Light => 1,
        AppTheme::Dark => 2,
        AppTheme::DeadDark => 3,
    }
}

pub fn preference() -> AppTheme {
    match PREFERRED_THEME.load(Ordering::Relaxed) {
        1 => AppTheme::Light,
        2 => AppTheme::Dark,
        3 => AppTheme::DeadDark,
        _ => AppTheme::System,
    }
}

pub fn is_dead_dark() -> bool {
    preference() == AppTheme::DeadDark
}

/// Resolves the active theme for a given egui `Ui`.
pub fn resolved(ui: &egui::Ui) -> ResolvedTheme {
    match preference() {
        AppTheme::Light => ResolvedTheme::Light,
        AppTheme::Dark => ResolvedTheme::Dark,
        AppTheme::DeadDark => ResolvedTheme::DeadDark,
        AppTheme::System => {
            if ui.visuals().dark_mode {
                ResolvedTheme::Dark
            } else {
                ResolvedTheme::Light
            }
        }
    }
}

/// Returns the active unified color palette for any window or overlay.
pub fn palette(ui: &egui::Ui) -> Palette {
    Palette::for_resolved(resolved(ui))
}

/// Applies the user's chosen theme live across every viewport.
pub fn set_preference(ctx: &egui::Context, pref: AppTheme) {
    PREFERRED_THEME.store(encode_pref(pref), Ordering::Relaxed);
    let dead_dark = pref == AppTheme::DeadDark;
    ctx.style_mut_of(Theme::Dark, |style| style_for(style, true, dead_dark));
    let egui_pref = match pref {
        AppTheme::Light => ThemePreference::Light,
        AppTheme::Dark | AppTheme::DeadDark => ThemePreference::Dark,
        AppTheme::System => match SYSTEM_DARK.load(Ordering::Relaxed) {
            1 => ThemePreference::Light,
            2 => ThemePreference::Dark,
            _ => ThemePreference::System,
        },
    };
    ctx.set_theme(egui_pref);
    ctx.request_repaint();
}

/// Called by the Linux system-theme watcher when the desktop changes between light and dark.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn set_system_dark(ctx: &egui::Context, dark: bool) {
    SYSTEM_DARK.store(if dark { 2 } else { 1 }, Ordering::Relaxed);
    if preference() == AppTheme::System {
        ctx.set_theme(if dark {
            ThemePreference::Dark
        } else {
            ThemePreference::Light
        });
        ctx.request_repaint();
    }
}

/// The background of the sidebar, slightly apart from the content.
pub fn sidebar_fill(dark: bool) -> Color32 {
    if dark {
        if is_dead_dark() {
            Color32::from_rgb(10, 11, 14)
        } else {
            Color32::from_rgb(30, 32, 38)
        }
    } else {
        Color32::from_rgb(236, 237, 241)
    }
}

/// Fill of boxed groups and cards: slightly apart from the window background.
pub fn card_fill(dark: bool) -> Color32 {
    if dark {
        if is_dead_dark() {
            Color32::from_rgb(14, 15, 19)
        } else {
            Color32::from_rgb(32, 35, 42)
        }
    } else {
        Color32::WHITE
    }
}

pub fn card_border(dark: bool) -> Color32 {
    if dark {
        if is_dead_dark() {
            Color32::from_rgb(34, 36, 42)
        } else {
            Color32::from_rgb(56, 59, 68)
        }
    } else {
        Color32::from_rgb(220, 222, 228)
    }
}

/// A faint fill for hovered list items and sidebar entries.
pub fn hover_fill(dark: bool) -> Color32 {
    if dark {
        Color32::from_white_alpha(14)
    } else {
        Color32::from_black_alpha(12)
    }
}

pub fn apply(ctx: &egui::Context, pref: AppTheme) {
    install_system_font(ctx);
    ctx.style_mut_of(Theme::Dark, |style| {
        style_for(style, true, pref == AppTheme::DeadDark)
    });
    ctx.style_mut_of(Theme::Light, |style| style_for(style, false, false));
    set_preference(ctx, pref);
}

/// A resolved font file on disk and the face index inside a `.ttc` collection.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FontSpec {
    path: PathBuf,
    index: u32,
}

struct LoadedFont {
    name: String,
    data: FontData,
    /// Primary UI font goes ahead of egui's defaults; fallback fonts (CJK,
    /// symbols, emoji) go behind the primary font and ahead of egui's tiny
    /// subsetted emoji fallback.
    primary: bool,
}

fn install_system_font(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let loaded = load_system_fonts();
    let mut primary_name = None;
    let mut fallback_names = Vec::new();
    for font in loaded {
        fonts
            .font_data
            .insert(font.name.clone(), Arc::new(font.data));
        if font.primary && primary_name.is_none() {
            primary_name = Some(font.name);
        } else {
            fallback_names.push(font.name);
        }
    }

    // Bundled full monochrome Google Noto Emoji (OFL-1.1): egui's single-channel
    // vector font atlas cannot rasterize bitmap color emoji fonts, and egui's
    // built-in NotoEmoji subset is missing most modern emojis. Placed after
    // primary, CJK, and symbol fonts so digits, punctuation, and symbols never
    // get stolen by emoji glyphs.
    fonts.font_data.insert(
        BUNDLED_EMOJI_NAME.into(),
        Arc::new(FontData::from_static(BUNDLED_EMOJI_TTF)),
    );
    fallback_names.push(BUNDLED_EMOJI_NAME.into());

    let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
    let mut insert_at = 0;
    if let Some(name) = primary_name {
        proportional.insert(0, name);
        insert_at = 1;
    }
    // Insert CJK, symbol, and full emoji fallbacks right after the primary UI
    // font (and ahead of egui's built-in subsetted emoji font).
    for name in &fallback_names {
        proportional.insert(insert_at, name.clone());
        insert_at += 1;
    }

    // Keep Hack first for Monospace, then append the same CJK/symbol/emoji
    // fallbacks so code blocks with Unicode comments or emojis render cleanly.
    let monospace = fonts.families.entry(FontFamily::Monospace).or_default();
    let mono_insert_at = usize::from(!monospace.is_empty());
    for (offset, name) in fallback_names.iter().enumerate() {
        monospace.insert(mono_insert_at + offset, name.clone());
    }

    log::debug!(
        "configured {} custom/fallback font(s) ({} proportional entries)",
        fallback_names.len() + usize::from(fonts.font_data.contains_key(FONT_NAME)),
        fonts
            .families
            .get(&FontFamily::Proportional)
            .map_or(0, Vec::len)
    );
    ctx.set_fonts(fonts);
}

fn load_font_file(spec: &FontSpec) -> Option<FontData> {
    if std::fs::metadata(&spec.path).ok()?.len() > MAX_FONT_BYTES {
        return None;
    }
    let bytes = std::fs::read(&spec.path).ok()?;
    let mut data = FontData::from_owned(bytes);
    data.index = spec.index;
    Some(data)
}

#[cfg(target_os = "linux")]
fn load_system_fonts() -> Vec<LoadedFont> {
    use std::collections::HashSet;
    use std::process::Command;
    use std::sync::mpsc;

    // Primary UI font first, then CJK (Chinese/Japanese/Korean), broad script
    // fallback, and Unicode symbols. Each query resolves via fontconfig.
    const QUERIES: &[(&str, &str, bool)] = &[
        (FONT_NAME, "sans-serif:weight=regular", true),
        ("system-cjk", "sans-serif:lang=zh-cn:weight=regular", false),
        ("system-cjk-alt", "sans-serif:lang=ja:weight=regular", false),
        ("system-cjk-kr", "sans-serif:lang=ko:weight=regular", false),
        (
            "system-symbols-2",
            "Noto Sans Symbols 2:weight=regular",
            false,
        ),
        ("system-symbols", "Noto Sans Symbols:weight=regular", false),
        ("system-dejavu", "DejaVu Sans:weight=regular", false),
    ];

    let (tx, rx) = mpsc::channel();
    // A hung fc-match is abandoned; the thread ends whenever it does.
    let spawned = std::thread::Builder::new()
        .name("font-lookup".into())
        .spawn(move || {
            let mut found = Vec::new();
            for &(name, pattern, primary) in QUERIES {
                let Ok(output) = Command::new("fc-match")
                    .args(["-f", "%{file}\t%{index}", pattern])
                    .output()
                else {
                    continue;
                };
                if !output.status.success() {
                    continue;
                }
                if let Some(spec) = parse_font_match(&String::from_utf8_lossy(&output.stdout)) {
                    found.push((name, spec, primary));
                }
            }
            let _ = tx.send(found);
        });
    if spawned.is_err() {
        return Vec::new();
    }
    let Ok(matches) = rx.recv_timeout(FONT_LOOKUP_TIMEOUT) else {
        return Vec::new();
    };

    let mut seen_paths = HashSet::new();
    let mut loaded = Vec::new();
    for (name, spec, primary) in matches {
        // Skip duplicate files (e.g. a second face in an already-loaded 20 MB
        // CJK collection, or queries that fell back to the primary Latin font).
        if !seen_paths.insert(spec.path.clone()) {
            continue;
        }
        if let Some(data) = load_font_file(&spec) {
            loaded.push(LoadedFont {
                name: name.into(),
                data,
                primary,
            });
        }
    }
    loaded
}

#[cfg(target_os = "macos")]
fn load_system_fonts() -> Vec<LoadedFont> {
    let _ = FONT_LOOKUP_TIMEOUT;
    const CANDIDATES: &[(&str, &str, u32, bool)] = &[
        (FONT_NAME, "/System/Library/Fonts/SFNS.ttf", 0, true),
        ("system-cjk", "/System/Library/Fonts/PingFang.ttc", 0, false),
        (
            "system-cjk-alt",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            0,
            false,
        ),
        (
            "system-symbols",
            "/System/Library/Fonts/Apple Symbols.ttf",
            0,
            false,
        ),
        (
            "system-unicode",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            0,
            false,
        ),
    ];
    let mut loaded = Vec::new();
    for &(name, path, index, primary) in CANDIDATES {
        let spec = FontSpec {
            path: PathBuf::from(path),
            index,
        };
        if let Some(data) = load_font_file(&spec) {
            loaded.push(LoadedFont {
                name: name.into(),
                data,
                primary,
            });
        }
    }
    loaded
}

#[cfg(target_os = "windows")]
fn load_system_fonts() -> Vec<LoadedFont> {
    let _ = FONT_LOOKUP_TIMEOUT;
    let fonts_dir = std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("Fonts");
    const CANDIDATES: &[(&str, &str, u32, bool)] = &[
        (FONT_NAME, "segoeui.ttf", 0, true),
        ("system-symbols", "seguisym.ttf", 0, false),
        ("system-cjk", "msyh.ttc", 0, false),
        ("system-cjk-alt", "msgothic.ttc", 0, false),
        ("system-cjk-kr", "malgun.ttf", 0, false),
        ("system-arial", "arial.ttf", 0, false),
    ];
    let mut loaded = Vec::new();
    for &(name, file, index, primary) in CANDIDATES {
        let spec = FontSpec {
            path: fonts_dir.join(file),
            index,
        };
        if let Some(data) = load_font_file(&spec) {
            loaded.push(LoadedFont {
                name: name.into(),
                data,
                primary,
            });
        }
    }
    loaded
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn load_system_fonts() -> Vec<LoadedFont> {
    let _ = (FONT_LOOKUP_TIMEOUT, MAX_FONT_BYTES);
    Vec::new()
}

/// Parses `fc-match -f "%{file}\t%{index}"` (or a bare path), accepting only
/// absolute vector font files (`ttf`, `otf`, `ttc`) that egui can rasterize.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_font_match(output: &str) -> Option<FontSpec> {
    let trimmed = output.trim();
    let (raw_path, index) = match trimmed.split_once('\t') {
        Some((p, idx)) => (p.trim(), idx.trim().parse::<u32>().ok()?),
        None => (trimmed, 0),
    };
    let path = PathBuf::from(raw_path);
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    (path.is_absolute() && matches!(ext.as_str(), "ttf" | "otf" | "ttc"))
        .then_some(FontSpec { path, index })
}

fn style_for(style: &mut egui::Style, dark: bool, dead_dark: bool) {
    let accent = accent(dark);
    let radius = CornerRadius::same(RADIUS);

    style.text_styles = [
        (
            TextStyle::Heading,
            FontId::new(17.0, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
        (
            TextStyle::Button,
            FontId::new(13.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Small,
            FontId::new(12.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        ),
    ]
    .into();

    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(12.0, 4.0);
    style.spacing.interact_size.y = CONTROL_HEIGHT;
    style.spacing.window_margin = Margin::same(16);
    style.spacing.text_edit_width = 240.0;
    style.spacing.combo_width = 200.0;
    // Fixed-width, quiet overlay scrollbar flush with the container's right edge
    // (no hover-expand animation, no bright track box).
    style.spacing.scroll = egui::style::ScrollStyle {
        floating: true,
        bar_width: 6.0,
        floating_width: 6.0,
        floating_allocated_width: 0.0,
        bar_outer_margin: 3.0,
        bar_inner_margin: 4.0,
        foreground_color: true,
        dormant_background_opacity: 0.0,
        active_background_opacity: 0.0,
        interact_background_opacity: 0.0,
        dormant_handle_opacity: 0.22,
        active_handle_opacity: 0.35,
        interact_handle_opacity: 0.55,
        ..egui::style::ScrollStyle::floating()
    };

    let (panel, input, border, text, button, button_hover, button_active) = if dark && dead_dark {
        (
            Color32::from_rgb(7, 8, 10),
            Color32::from_rgb(13, 14, 18),
            Color32::from_rgb(36, 38, 44),
            Color32::from_rgb(242, 244, 248),
            Color32::from_rgb(22, 24, 30),
            Color32::from_rgb(34, 37, 45),
            Color32::from_rgb(46, 50, 60),
        )
    } else if dark {
        (
            Color32::from_rgb(24, 26, 31),
            Color32::from_rgb(32, 35, 42),
            Color32::from_rgb(58, 61, 70),
            Color32::from_rgb(236, 238, 242),
            Color32::from_rgb(42, 45, 54),
            Color32::from_rgb(54, 58, 68),
            Color32::from_rgb(66, 70, 82),
        )
    } else {
        (
            Color32::from_rgb(245, 246, 249),
            Color32::WHITE,
            Color32::from_rgb(208, 210, 218),
            Color32::from_rgb(24, 26, 32),
            Color32::WHITE,
            Color32::from_rgb(238, 240, 244),
            Color32::from_rgb(226, 228, 234),
        )
    };

    let visuals = &mut style.visuals;
    visuals.panel_fill = panel;
    visuals.window_fill = panel;
    visuals.extreme_bg_color = input;
    visuals.faint_bg_color = if dark && dead_dark {
        Color32::from_rgb(14, 15, 19)
    } else if dark {
        Color32::from_rgb(30, 32, 38)
    } else {
        Color32::from_rgb(239, 240, 244)
    };
    visuals.window_corner_radius = CornerRadius::same(8);
    visuals.menu_corner_radius = CornerRadius::same(6);
    visuals.selection.bg_fill = accent.gamma_multiply(if dark { 0.5 } else { 0.35 });
    visuals.selection.stroke = Stroke::new(1.0, accent);
    visuals.hyperlink_color = accent;

    let states = [
        (&mut visuals.widgets.noninteractive, panel, border),
        (&mut visuals.widgets.inactive, button, border),
        (&mut visuals.widgets.hovered, button_hover, border),
        (&mut visuals.widgets.active, button_active, accent),
        (&mut visuals.widgets.open, button_hover, border),
    ];
    for (widget, fill, stroke) in states {
        widget.corner_radius = radius;
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0, stroke);
        widget.fg_stroke = Stroke::new(1.0, text);
        widget.expansion = 0.0;
    }
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, accent.gamma_multiply(0.7));
}

/// The hues of kind badges, one per kind of job or result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tint {
    Blue,
    Purple,
    Green,
    Amber,
    Teal,
    Rose,
}

// Reuse(ui, badge): the badge hues shared by history entries, image results, and stats
pub fn tint(tint: Tint, dark: bool) -> Color32 {
    match (tint, dark) {
        (Tint::Blue, _) => accent(dark),
        (Tint::Purple, true) => Color32::from_rgb(176, 130, 245),
        (Tint::Purple, false) => Color32::from_rgb(124, 77, 210),
        (Tint::Green, true) => Color32::from_rgb(66, 190, 120),
        (Tint::Green, false) => Color32::from_rgb(28, 135, 76),
        (Tint::Amber, true) => Color32::from_rgb(235, 165, 70),
        (Tint::Amber, false) => Color32::from_rgb(178, 105, 10),
        (Tint::Teal, true) => Color32::from_rgb(72, 192, 206),
        (Tint::Teal, false) => Color32::from_rgb(18, 134, 152),
        (Tint::Rose, true) => Color32::from_rgb(232, 118, 146),
        (Tint::Rose, false) => Color32::from_rgb(194, 54, 92),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn font_match_parsing_accepts_only_absolute_font_files_and_indices() {
        assert_eq!(
            parse_font_match("/usr/share/fonts/DejaVuSans.ttf\n"),
            Some(FontSpec {
                path: PathBuf::from("/usr/share/fonts/DejaVuSans.ttf"),
                index: 0,
            })
        );
        assert_eq!(
            parse_font_match("/usr/share/fonts/NotoSansCJK-Regular.ttc\t2\n"),
            Some(FontSpec {
                path: PathBuf::from("/usr/share/fonts/NotoSansCJK-Regular.ttc"),
                index: 2,
            })
        );
        assert!(parse_font_match("/x/Font.OTF\t0").is_some());
        assert!(parse_font_match("/x/Font.ttf\tnotanumber").is_none());
        assert!(parse_font_match("/x/Font.pcf.gz").is_none());
        assert!(parse_font_match("Font.ttf").is_none());
        assert!(parse_font_match("").is_none());
    }

    #[test]
    fn bundled_emoji_and_fallbacks_resolve_real_glyphs_in_egui() {
        let ctx = egui::Context::default();
        apply(&ctx, AppTheme::System);
        // Run one minimal frame so egui initializes its font atlas/definitions.
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let prop = FontId::proportional(15.0);
            let mono = FontId::monospace(13.0);
            ui.fonts_mut(|fonts| {
                // Modern emojis (including megaphone 📣 from the user's screenshot)
                // must resolve in both Proportional and Monospace via the bundled NotoEmoji font.
                for ch in ['📣', '😀', '🚀', '🔥', '🎉', '👍', '❤', '✅', '→', '✔']
                {
                    assert!(
                        fonts.has_glyph(&prop, ch),
                        "Proportional missing glyph for U+{:X} ({ch})",
                        ch as u32
                    );
                    assert!(
                        fonts.has_glyph(&mono, ch),
                        "Monospace missing glyph for U+{:X} ({ch})",
                        ch as u32
                    );
                }
                // ASCII digits and letters must stay available on the primary UI font.
                for ch in ['0', '9', 'A', 'z'] {
                    assert!(fonts.has_glyph(&prop, ch));
                }
                // On macOS, native keycap symbols must resolve to real glyphs.
                #[cfg(target_os = "macos")]
                for ch in [
                    '⌃', '⌥', '⇧', '⌘', '↩', '⌫', '⌦', '⇥', '⎋', '↑', '↓', '←', '→', '⇞', '⇟', '↖',
                    '↘',
                ] {
                    assert!(
                        fonts.has_glyph(&prop, ch),
                        "Proportional missing macOS keycap glyph U+{:X} ({ch})",
                        ch as u32
                    );
                }
            });
        });
        output.textures_delta.clear();
    }

    #[test]
    fn palettes_distinguish_light_dark_and_dead_dark() {
        let light = Palette::for_resolved(ResolvedTheme::Light);
        let dark = Palette::for_resolved(ResolvedTheme::Dark);
        let dead = Palette::for_resolved(ResolvedTheme::DeadDark);

        assert!(!light.is_dark);
        assert!(dark.is_dark);
        assert!(dead.is_dark);
        assert!(light.overlay_bg.r() > 200);
        assert!(dark.overlay_bg.r() < 40);
        assert!(dead.overlay_bg.r() < dark.overlay_bg.r());
    }
}

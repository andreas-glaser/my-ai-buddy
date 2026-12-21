//! Minimal built-in region-selector overlay (Linux X11 and Windows).
//!
//! Grabs the desktop via `capture::grab_screen`, displays the frozen screen in
//! a borderless fullscreen viewport, and crops the dragged rectangle on release.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind,
    Vec2, ViewportBuilder, ViewportCommand, ViewportId, X11WindowType,
};

use super::task::Task;
use super::theme;
use crate::capture::ScreenShot;
use crate::engine::{CaptureTarget, CapturedInput};
use crate::picture;

/// Smallest selection accepted (in physical pixels); smaller clicks reset
/// instead of sending a stray 1×1 patch to the model.
const MIN_SIDE_PX: u32 = 4;
/// Safe upper bound for the overlay preview texture (most GPUs support at least
/// 4096×4096; cropping still uses the full-resolution `ScreenShot`).
const MAX_TEXTURE_SIDE: u32 = 4096;
/// Brief pause so X11 unmaps our own windows (pill / Image window) before grab.
const HIDE_SETTLE: Duration = Duration::from_millis(70);

/// Result of polling or showing the capture overlay.
pub enum Outcome {
    /// Still working or idle.
    None,
    /// User selected a region or captured full screen; carries a vision-ready
    /// `Picture` or raw `ScreenShot`.
    Captured {
        target: CaptureTarget,
        input: CapturedInput,
    },
    /// User cancelled (Escape, right-click, or window closed).
    Cancelled {
        target: CaptureTarget,
        restore_image: bool,
    },
    /// Screen grab or encoding failed.
    Failed {
        target: CaptureTarget,
        message: String,
        restore_image: bool,
    },
}

enum State {
    Idle,
    Waiting {
        ready_at: Instant,
        target: CaptureTarget,
        restore_image: bool,
    },
    Grabbing {
        task: Task<Result<ScreenShot, String>>,
        target: CaptureTarget,
        restore_image: bool,
    },
    Selecting {
        shot: Arc<ScreenShot>,
        target: CaptureTarget,
        texture: Option<egui::TextureHandle>,
        anchor: Option<Pos2>,
        current: Option<Pos2>,
        restore_image: bool,
        focus: bool,
        escape: EscapeGrab,
    },
    Encoding {
        task: Task<Result<CapturedInput, String>>,
        target: CaptureTarget,
        restore_image: bool,
    },
}

pub struct CaptureOverlay {
    state: State,
}

impl Default for CaptureOverlay {
    fn default() -> Self {
        Self { state: State::Idle }
    }
}

impl CaptureOverlay {
    /// True while a capture is in progress (including settling, grabbing, or selecting).
    pub fn active(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    /// Which target the active capture belongs to, if any.
    pub fn active_target(&self) -> Option<CaptureTarget> {
        match &self.state {
            State::Idle => None,
            State::Waiting { target, .. }
            | State::Grabbing { target, .. }
            | State::Selecting { target, .. }
            | State::Encoding { target, .. } => Some(*target),
        }
    }

    /// Starts a new capture. If `was_visible` is true, waits briefly so the
    /// Image window / pill unmap before the X11 grab.
    pub fn start(
        &mut self,
        ctx: &egui::Context,
        target: CaptureTarget,
        restore_image: bool,
        was_visible: bool,
    ) {
        if self.active() {
            return;
        }
        if was_visible {
            let ready_at = Instant::now() + HIDE_SETTLE;
            self.state = State::Waiting {
                ready_at,
                target,
                restore_image,
            };
            ctx.request_repaint_after(HIDE_SETTLE);
        } else {
            self.spawn_grab(ctx, target, restore_image);
        }
    }

    /// Cancels an active capture cleanly.
    pub fn cancel(&mut self) -> bool {
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Idle => false,
            State::Waiting { restore_image, .. }
            | State::Grabbing { restore_image, .. }
            | State::Selecting { restore_image, .. }
            | State::Encoding { restore_image, .. } => restore_image,
        }
    }

    fn spawn_grab(&mut self, ctx: &egui::Context, target: CaptureTarget, restore_image: bool) {
        if target == CaptureTarget::ReadImageFull {
            let mut task = Task::idle();
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            task.spawn(ctx, || {
                let shot = crate::capture::grab_screen()?;
                Ok(CapturedInput::Picture(Arc::new(picture::from_rgba(
                    shot.width,
                    shot.height,
                    shot.rgba,
                )?)))
            });
            #[cfg(not(any(target_os = "linux", target_os = "windows")))]
            task.spawn(ctx, || {
                Err("Built-in screen capture is only used on Linux and Windows".into())
            });
            self.state = State::Encoding {
                task,
                target,
                restore_image,
            };
            return;
        }
        let mut task = Task::idle();
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        task.spawn(ctx, crate::capture::grab_screen);
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        task.spawn(ctx, || {
            Err("Built-in screen capture is only used on Linux and Windows".into())
        });
        self.state = State::Grabbing {
            task,
            target,
            restore_image,
        };
    }

    /// Advances non-UI phases (settle timer, X11 grab, cropping/encoding).
    pub fn poll(&mut self, ctx: &egui::Context) -> Outcome {
        match &mut self.state {
            State::Idle | State::Selecting { .. } => Outcome::None,
            State::Waiting {
                ready_at,
                target,
                restore_image,
            } => {
                let now = Instant::now();
                if now >= *ready_at {
                    let (target, restore) = (*target, *restore_image);
                    self.spawn_grab(ctx, target, restore);
                } else {
                    ctx.request_repaint_after(ready_at.saturating_duration_since(now));
                }
                Outcome::None
            }
            State::Grabbing {
                task,
                target,
                restore_image,
            } => {
                let Some(result) =
                    task.poll_or(|| Err("Capturing the screen stopped unexpectedly".into()))
                else {
                    return Outcome::None;
                };
                let (target, restore) = (*target, *restore_image);
                match result {
                    Ok(shot) => {
                        self.state = State::Selecting {
                            shot: Arc::new(shot),
                            target,
                            texture: None,
                            anchor: None,
                            current: None,
                            restore_image: restore,
                            focus: true,
                            escape: EscapeGrab::start(ctx),
                        };
                        ctx.request_repaint();
                        Outcome::None
                    }
                    Err(message) => {
                        self.state = State::Idle;
                        Outcome::Failed {
                            target,
                            message,
                            restore_image: restore,
                        }
                    }
                }
            }
            State::Encoding {
                task,
                target,
                restore_image,
            } => {
                let Some(result) =
                    task.poll_or(|| Err("Preparing the screenshot stopped unexpectedly".into()))
                else {
                    return Outcome::None;
                };
                let (target, restore) = (*target, *restore_image);
                self.state = State::Idle;
                match result {
                    Ok(input) => Outcome::Captured { target, input },
                    Err(message) => Outcome::Failed {
                        target,
                        message,
                        restore_image: restore,
                    },
                }
            }
        }
    }

    /// Renders the fullscreen selection overlay while in `Selecting`.
    pub fn show(&mut self, ctx: &egui::Context) -> Outcome {
        let State::Selecting {
            shot,
            target,
            texture,
            anchor,
            current,
            restore_image,
            focus,
            escape,
        } = &mut self.state
        else {
            return Outcome::None;
        };

        let mut cancelled = escape.pressed();
        let mut selected: Option<(u32, u32, u32, u32)> = None;

        if !cancelled {
            let ppp = ctx.pixels_per_point().max(1.0);
            let logical_size = [shot.width as f32 / ppp, shot.height as f32 / ppp];
            let builder = overlay_viewport(logical_size);

            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("capture-overlay"),
                builder,
                |ui, _class| {
                    let vctx = ui.ctx().clone();
                    if std::mem::take(focus) {
                        vctx.send_viewport_cmd(ViewportCommand::Focus);
                    }
                    if ui.input(|i| {
                        i.key_pressed(egui::Key::Escape)
                            || i.pointer.secondary_clicked()
                            || i.viewport().close_requested()
                    }) {
                        cancelled = true;
                        return;
                    }

                    let tex = texture.get_or_insert_with(|| {
                        vctx.load_texture(
                            "capture-desktop",
                            display_image(shot),
                            egui::TextureOptions::LINEAR,
                        )
                    });

                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ui, |ui| {
                            let full = ui.max_rect();
                            let response = ui
                                .allocate_rect(full, Sense::click_and_drag())
                                .on_hover_cursor(CursorIcon::Crosshair);

                            let pointer_pos = ui.input(|i| i.pointer.interact_pos());
                            if response.drag_started_by(egui::PointerButton::Primary)
                                && let Some(pos) = pointer_pos
                            {
                                *anchor = Some(pos);
                                *current = Some(pos);
                            } else if response.dragged_by(egui::PointerButton::Primary)
                                && let Some(pos) = pointer_pos
                            {
                                *current = Some(pos);
                            } else if response.drag_stopped_by(egui::PointerButton::Primary) {
                                if let Some(pos) = pointer_pos {
                                    *current = Some(pos);
                                }
                                if let (Some(a), Some(b)) = (*anchor, *current) {
                                    let rect = Rect::from_two_pos(a, b).intersect(full);
                                    selected =
                                        selection_pixels(rect, full, shot.width, shot.height);
                                }
                                *anchor = None;
                                *current = None;
                            }

                            let painter = ui.painter();
                            painter.image(
                                tex.id(),
                                full,
                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );

                            let scrim = Color32::from_black_alpha(115);
                            if let (Some(a), Some(b)) = (*anchor, *current) {
                                let sel = Rect::from_two_pos(a, b).intersect(full);
                                paint_scrim_around(painter, full, sel, scrim);
                                painter.rect_stroke(
                                    sel,
                                    CornerRadius::ZERO,
                                    Stroke::new(1.5, theme::ACCENT_DARK),
                                    StrokeKind::Outside,
                                );
                                if let Some((_, _, w, h)) =
                                    selection_pixels(sel, full, shot.width, shot.height)
                                {
                                    paint_badge(
                                        painter,
                                        &format!("{w} \u{d7} {h}"),
                                        badge_pos(sel, full),
                                    );
                                }
                            } else {
                                painter.rect_filled(full, CornerRadius::ZERO, scrim);
                                let hint_pos = Pos2::new(full.center().x, full.top() + 36.0);
                                paint_badge(
                                    painter,
                                    "Drag to select an area \u{b7} Esc or right-click to cancel",
                                    hint_pos,
                                );
                            }
                        });
                },
            );
        }

        let (target, restore) = (*target, *restore_image);
        if cancelled {
            self.state = State::Idle;
            ctx.request_repaint();
            return Outcome::Cancelled {
                target,
                restore_image: restore,
            };
        }
        if let Some((x, y, w, h)) = selected {
            let result = (|| -> Result<CapturedInput, String> {
                let (cw, ch, rgba) = shot
                    .crop(x, y, w, h)
                    .ok_or("Could not crop the selected area")?;
                match target {
                    CaptureTarget::ReadImage | CaptureTarget::ReadImageFull => Ok(
                        CapturedInput::Picture(Arc::new(picture::from_rgba(cw, ch, rgba)?)),
                    ),
                    CaptureTarget::ScreenshotArea => Ok(CapturedInput::Shot(ScreenShot {
                        width: cw,
                        height: ch,
                        rgba,
                    })),
                }
            })();
            self.state = State::Idle;
            ctx.request_repaint();
            return match result {
                Ok(input) => Outcome::Captured { target, input },
                Err(message) => Outcome::Failed {
                    target,
                    message,
                    restore_image: restore,
                },
            };
        }
        Outcome::None
    }
}

fn overlay_viewport(size: [f32; 2]) -> ViewportBuilder {
    ViewportBuilder::default()
        .with_app_id("my-ai-buddy")
        .with_title("Select area")
        .with_inner_size(size)
        .with_position([0.0, 0.0])
        .with_decorations(false)
        .with_transparent(false)
        .with_resizable(false)
        .with_taskbar(false)
        .with_active(true)
        .with_always_on_top()
        .with_window_type(X11WindowType::Utility)
        .with_override_redirect(true)
}

/// Grabs `Escape` on the X11 root window while the override-redirect overlay is
/// visible (window managers do not route keyboard focus to override-redirect
/// windows). Dropped as soon as selection ends or cancels, releasing the grab.
struct EscapeGrab {
    pressed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl EscapeGrab {
    fn start(ctx: &egui::Context) -> Self {
        let pressed = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "linux")]
        {
            let wake = ctx.clone();
            let pressed_flag = Arc::clone(&pressed);
            let stop_flag = Arc::clone(&stop);
            if let Err(e) = std::thread::Builder::new()
                .name("capture-escape".into())
                .spawn(move || watch_x11_escape(&wake, &pressed_flag, &stop_flag))
            {
                log::warn!("could not start capture escape watcher: {e}");
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = ctx;
        Self { pressed, stop }
    }

    fn pressed(&self) -> bool {
        self.pressed.load(Ordering::Acquire)
    }
}

impl Drop for EscapeGrab {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[cfg(target_os = "linux")]
fn watch_x11_escape(ctx: &egui::Context, pressed: &AtomicBool, stop: &AtomicBool) {
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{ConnectionExt as _, GrabMode, ModMask};

    const LOCK: u16 = 0x02; // CapsLock
    const MOD2: u16 = 0x10; // NumLock
    const MASKS: [u16; 4] = [0, LOCK, MOD2, LOCK | MOD2];

    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return;
    };
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return;
    };
    let root = screen.root;
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let Some(mapping) = conn
        .get_keyboard_mapping(min, max - min + 1)
        .ok()
        .and_then(|c| c.reply().ok())
    else {
        return;
    };
    let per = usize::from(mapping.keysyms_per_keycode).max(1);
    let esc_sym = xkeysym::key::Escape;
    let rows = mapping.keysyms.len() / per;
    let codes: Vec<u8> = (0..rows)
        .filter_map(|row| u8::try_from(row + usize::from(min)).ok())
        .filter(|&code| {
            let base = usize::from(code - min) * per;
            (0..2.min(per)).any(|col| mapping.keysyms.get(base + col) == Some(&esc_sym))
        })
        .collect();
    if codes.is_empty() {
        return;
    }

    // Grab plain Escape across CapsLock/NumLock combinations rather than
    // ModMask::ANY, which fails with BadAccess when the WM holds Alt+Escape.
    let mut grabbed = Vec::new();
    for &code in &codes {
        for mask in MASKS {
            if conn
                .grab_key(
                    false,
                    root,
                    ModMask::from(mask),
                    code,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )
                .ok()
                .and_then(|c| c.check().ok())
                .is_some()
            {
                grabbed.push((code, mask));
            }
        }
    }
    let _ = conn.flush();
    if grabbed.is_empty() {
        log::debug!("capture escape grab unavailable; right-click still cancels");
        return;
    }

    while !stop.load(Ordering::Acquire) {
        match conn.poll_for_event() {
            Ok(Some(Event::KeyPress(ev))) if codes.contains(&ev.detail) => {
                pressed.store(true, Ordering::Release);
                ctx.request_repaint();
                ctx.request_repaint_of(ViewportId::ROOT);
                ctx.request_repaint_of(ViewportId::from_hash_of("capture-overlay"));
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(_) => break,
        }
    }

    for (code, mask) in grabbed {
        let _ = conn.ungrab_key(code, root, ModMask::from(mask));
    }
    let _ = conn.flush();
}

/// Converts a `ScreenShot` to an egui `ColorImage`, downscaling only if a giant
/// multi-monitor desktop exceeds `MAX_TEXTURE_SIDE`.
fn display_image(shot: &ScreenShot) -> egui::ColorImage {
    let max_side = shot.width.max(shot.height);
    if max_side <= MAX_TEXTURE_SIDE {
        return egui::ColorImage::from_rgba_unmultiplied(
            [shot.width as usize, shot.height as usize],
            &shot.rgba,
        );
    }
    let scale = f64::from(MAX_TEXTURE_SIDE) / f64::from(max_side);
    let w = ((f64::from(shot.width) * scale).round() as u32).clamp(1, MAX_TEXTURE_SIDE);
    let h = ((f64::from(shot.height) * scale).round() as u32).clamp(1, MAX_TEXTURE_SIDE);
    if let Some(img) = image::RgbaImage::from_raw(shot.width, shot.height, shot.rgba.clone()) {
        let resized = image::imageops::resize(&img, w, h, image::imageops::FilterType::Triangle);
        return egui::ColorImage::from_rgba_unmultiplied(
            [w as usize, h as usize],
            resized.as_raw(),
        );
    }
    egui::ColorImage::from_rgba_unmultiplied(
        [shot.width as usize, shot.height as usize],
        &shot.rgba,
    )
}

/// Maps a logical selection rectangle inside `full` to physical pixels on the
/// `shot_w × shot_h` desktop. Returns `None` if smaller than `MIN_SIDE_PX`.
pub fn selection_pixels(
    selection: Rect,
    full: Rect,
    shot_w: u32,
    shot_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    if full.width() <= 0.0 || full.height() <= 0.0 || shot_w == 0 || shot_h == 0 {
        return None;
    }
    let sx = f64::from(shot_w) / f64::from(full.width());
    let sy = f64::from(shot_h) / f64::from(full.height());
    let x0 = ((f64::from(selection.left() - full.left()) * sx).round() as i64)
        .clamp(0, i64::from(shot_w)) as u32;
    let y0 = ((f64::from(selection.top() - full.top()) * sy).round() as i64)
        .clamp(0, i64::from(shot_h)) as u32;
    let x1 = ((f64::from(selection.right() - full.left()) * sx).round() as i64)
        .clamp(0, i64::from(shot_w)) as u32;
    let y1 = ((f64::from(selection.bottom() - full.top()) * sy).round() as i64)
        .clamp(0, i64::from(shot_h)) as u32;
    let w = x1.saturating_sub(x0);
    let h = y1.saturating_sub(y0);
    (w >= MIN_SIDE_PX && h >= MIN_SIDE_PX).then_some((x0, y0, w, h))
}

fn paint_scrim_around(painter: &egui::Painter, full: Rect, hole: Rect, scrim: Color32) {
    let strips = [
        // Top
        Rect::from_min_max(full.min, Pos2::new(full.right(), hole.top())),
        // Bottom
        Rect::from_min_max(Pos2::new(full.left(), hole.bottom()), full.max),
        // Left
        Rect::from_min_max(
            Pos2::new(full.left(), hole.top()),
            Pos2::new(hole.left(), hole.bottom()),
        ),
        // Right
        Rect::from_min_max(
            Pos2::new(hole.right(), hole.top()),
            Pos2::new(full.right(), hole.bottom()),
        ),
    ];
    for strip in strips {
        if strip.width() > 0.0 && strip.height() > 0.0 {
            painter.rect_filled(strip, CornerRadius::ZERO, scrim);
        }
    }
}

fn badge_pos(sel: Rect, full: Rect) -> Pos2 {
    let y = if sel.bottom() + 28.0 <= full.bottom() {
        sel.bottom() + 18.0
    } else if sel.top() - 28.0 >= full.top() {
        sel.top() - 18.0
    } else {
        sel.top() + 18.0
    };
    let x = sel
        .center()
        .x
        .clamp(full.left() + 60.0, full.right() - 60.0);
    Pos2::new(x, y)
}

fn paint_badge(painter: &egui::Painter, text: &str, center: Pos2) {
    let galley = painter.layout_no_wrap(
        text.to_string(),
        FontId::proportional(13.0),
        Color32::from_rgb(240, 240, 244),
    );
    let pad = Vec2::new(10.0, 5.0);
    let rect = Rect::from_center_size(center, galley.size() + pad * 2.0);
    painter.rect(
        rect,
        CornerRadius::same(6),
        Color32::from_rgba_unmultiplied(22, 22, 26, 225),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 40)),
        StrokeKind::Inside,
    );
    painter.galley(
        Align2::CENTER_CENTER.anchor_size(center, galley.size()).min,
        galley,
        Color32::WHITE,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_maps_logical_points_to_physical_pixels() {
        let full = Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, 1080.0));
        let sel = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(200.0, 120.0));
        // 1x display
        assert_eq!(
            selection_pixels(sel, full, 1920, 1080),
            Some((100, 50, 200, 120))
        );
        // 2x HiDPI display: logical 1920x1080 maps to 3840x2160 physical pixels.
        assert_eq!(
            selection_pixels(sel, full, 3840, 2160),
            Some((200, 100, 400, 240))
        );
    }

    #[test]
    fn tiny_clicks_are_ignored() {
        let full = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0));
        let tiny = Rect::from_min_size(Pos2::new(10.0, 10.0), Vec2::new(2.0, 2.0));
        assert_eq!(selection_pixels(tiny, full, 1000, 800), None);
    }
}

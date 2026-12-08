//! The status pill: a small always-on-top window that never takes keyboard focus.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Ui};

use super::theme::{ERROR, OK};
use crate::engine::{NoticeKind, Phase, Reading, Role, Status, notice_is_fresh};

pub const SIZE: [f32; 2] = [380.0, 44.0];

pub enum PillAction {
    Cancel,
    PauseResume,
    PrevPart,
    NextPart,
    OpenPath(PathBuf),
    RevealPath(PathBuf),
}

pub struct PillResponse {
    pub action: Option<PillAction>,
    pub hovered: bool,
}

const BACKGROUND: Color32 = Color32::from_rgba_premultiplied(22, 24, 29, 240);
const TEXT: Color32 = Color32::from_rgb(236, 238, 242);
const RED: Color32 = Color32::from_rgb(240, 70, 80);
const BLUE: Color32 = Color32::from_rgb(90, 150, 255);

/// Bars kept; the pill shows the newest that fit.
const BARS: usize = 48;
/// Time each bar covers, so the waveform scrolls at a steady pace.
const STEP: Duration = Duration::from_millis(70);
const BAR_WIDTH: f32 = 3.0;
const BAR_GAP: f32 = 3.0;
const BAR_MAX_HEIGHT: f32 = 24.0;

/// How fast the noise floor may rise per bar; it falls at once.
const FLOOR_RISE: f32 = 1.01;
/// Levels up to this multiple of the noise floor draw as silence.
const FLOOR_MARGIN: f32 = 1.5;

/// Recent loudness while recording, one bar per `STEP`, newest last. Each bar
/// holds the loudest level of its step above the room's noise floor, so a
/// humming mic or a noisy room still shows speech rather than a full meter.
pub struct Waveform {
    bars: VecDeque<f32>,
    pending: f32,
    next: Option<Instant>,
    floor: Option<f32>,
}

impl Default for Waveform {
    fn default() -> Self {
        Self {
            bars: std::iter::repeat_n(0.0, BARS).collect(),
            pending: 0.0,
            next: None,
            floor: None,
        }
    }
}

impl Waveform {
    /// Adds a level reading taken at `now`, closing every step that ended.
    pub fn push(&mut self, level: f32, now: Instant) {
        self.pending = self.pending.max(level);
        let next = *self.next.get_or_insert(now + STEP);
        if now < next {
            return;
        }
        let steps = ((now - next).as_millis() / STEP.as_millis()) as u32 + 1;
        let peak = self.pending;
        let floor = match self.floor {
            Some(floor) => peak.min(floor.max(1e-4) * FLOOR_RISE),
            None => peak,
        };
        self.floor = Some(floor);
        let bar = (peak - floor * FLOOR_MARGIN).max(0.0);
        for _ in 0..(steps as usize).min(BARS) {
            self.bars.pop_front();
            self.bars.push_back(bar);
        }
        self.pending = 0.0;
        self.next = Some(next + STEP * steps);
    }

    /// The newest `count` bars as heights from 0 (silence) to 1, oldest first.
    fn heights(&self, count: usize) -> impl Iterator<Item = f32> + '_ {
        self.bars
            .iter()
            .skip(BARS.saturating_sub(count))
            .map(|&level| loudness(level))
    }
}

/// Speech RMS sits around 0.02 to 0.2; this spreads it over the bar height.
fn loudness(level: f32) -> f32 {
    (level * 6.0).clamp(0.0, 1.0).sqrt()
}

/// True when the Image or Polish window is already showing progress for the
/// current phase, so the status pill stays out of the way unless an independent
/// notice (such as a screenshot confirmation) needs to be shown.
pub fn window_handles_phase(status: &Status) -> bool {
    match status.phase {
        Phase::Uploading {
            role: Role::Image, ..
        }
        | Phase::Transcribing {
            role: Role::Image, ..
        }
        | Phase::Working {
            role: Role::Image, ..
        } => status.image.is_some(),
        Phase::Working {
            role: Role::Polish, ..
        } => status.polish.is_some(),
        _ => false,
    }
}

/// Whether the pill should be on screen for this status. `hold_notice` keeps a
/// notice visible while the pointer hovers over the pill (plus a brief grace).
pub fn visible(status: &Status, hold_notice: bool) -> bool {
    // The pill would sit in the screenshot the user is taking.
    if status.capturing_screenshot || matches!(status.phase, Phase::Capturing { .. }) {
        return false;
    }
    if window_handles_phase(status) {
        return active_notice(status, hold_notice);
    }
    match status.phase {
        Phase::Idle => {
            active_notice(status, hold_notice) || reading_shown(status, hold_notice).is_some()
        }
        _ => true,
    }
}

fn active_notice(status: &Status, hold_notice: bool) -> bool {
    status
        .notice
        .as_ref()
        .is_some_and(|n| hold_notice || notice_is_fresh(n))
}

/// The reading the pill shows: only when nothing else is in progress and no
/// active notice claims the pill.
fn reading_shown(status: &Status, hold_notice: bool) -> Option<&Reading> {
    match status.phase {
        Phase::Idle if !active_notice(status, hold_notice) => status.reading.as_ref(),
        _ => None,
    }
}

/// "Reading aloud", "Paused", with the piece number for long texts, or the
/// wait for the first piece.
fn reading_label(reading: &Reading) -> String {
    if reading.paused {
        if reading.parts > 1 && reading.part >= 1 {
            format!("Paused \u{b7} {}/{}", reading.part, reading.parts)
        } else {
            "Paused".into()
        }
    } else if reading.waiting && reading.part <= 1 {
        "Preparing speech…".into()
    } else if reading.parts > 1 && reading.part >= 1 {
        format!("Reading \u{b7} {}/{}", reading.part, reading.parts)
    } else {
        "Reading aloud".into()
    }
}

pub fn format_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Text and dot colour for a phase, if the phase has any.
fn describe(phase: &Phase) -> Option<(String, Color32)> {
    match phase {
        Phase::Idle | Phase::Capturing { .. } => None,
        Phase::Recording { since, .. } => Some((format_elapsed(since.elapsed()), RED)),
        Phase::Uploading { .. } => Some(("Uploading…".into(), BLUE)),
        Phase::Transcribing { .. } => Some(("Transcribing…".into(), BLUE)),
        Phase::Working { role, .. } => Some((format!("{}…", role.working_label()), BLUE)),
    }
}

/// Draws the pill; returns any clicked action and whether the pointer is over the pill.
pub fn show(ui: &mut Ui, status: &Status, waveform: &Waveform, hold_notice: bool) -> PillResponse {
    let mut action = None;
    let hovered = ui.input(|i| i.pointer.hover_pos().is_some());
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show(ui, |ui| {
            egui::Frame::new()
                .fill(BACKGROUND)
                .stroke(egui::Stroke::new(1.0, Color32::from_white_alpha(30)))
                .corner_radius(CornerRadius::same(22))
                .inner_margin(Margin::symmetric(15, 0))
                .show(ui, |ui| {
                    // The 1 px border is part of the window size.
                    let inner = egui::vec2(SIZE[0] - 32.0, SIZE[1] - 2.0);
                    ui.set_min_size(inner);
                    ui.set_max_size(inner);
                    ui.horizontal_centered(|ui| {
                        if window_handles_phase(status) {
                            action = notice_row(ui, status);
                            return;
                        }
                        match describe(&status.phase) {
                            Some((text, dot)) => {
                                if busy_row(ui, &text, dot, &status.phase, waveform) {
                                    action = Some(PillAction::Cancel);
                                }
                            }
                            None => match reading_shown(status, hold_notice) {
                                Some(reading) => action = reading_row(ui, reading),
                                None => action = notice_row(ui, status),
                            },
                        }
                    });
                });
        });
    let recording = matches!(status.phase, Phase::Recording { .. });
    ui.ctx().request_repaint_after(if recording {
        STEP / 2
    } else {
        Duration::from_millis(100)
    });
    PillResponse { action, hovered }
}

fn busy_row(ui: &mut Ui, text: &str, dot: Color32, phase: &Phase, waveform: &Waveform) -> bool {
    if matches!(phase, Phase::Recording { .. }) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 5.5, dot);
        // Room left after the elapsed time and the Cancel button.
        let width = (ui.available_width() - 120.0).max(BAR_WIDTH);
        let (area, _) =
            ui.allocate_exact_size(egui::vec2(width, BAR_MAX_HEIGHT), egui::Sense::hover());
        draw_waveform(ui, area, waveform);
    } else {
        ui.add(egui::Spinner::new().size(12.0).color(dot));
    }
    ui.label(RichText::new(text).color(TEXT).size(14.0));
    action_button(ui, "Cancel")
}

fn reading_row(ui: &mut Ui, reading: &Reading) -> Option<PillAction> {
    let mut action = None;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 14.0), egui::Sense::hover());
    draw_speaker(ui, rect, reading.paused);
    ui.label(RichText::new(reading_label(reading)).color(TEXT).size(13.5));
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        if pill_button(ui, "Stop", egui::vec2(46.0, 26.0), true) {
            action = Some(PillAction::Cancel);
        }
        let pause_label = if reading.paused { "Play" } else { "Pause" };
        if pill_button(ui, pause_label, egui::vec2(50.0, 26.0), true) {
            action = Some(PillAction::PauseResume);
        }
        if reading.parts > 1 {
            let next_enabled = reading.part < reading.parts;
            if ui
                .add_enabled_ui(next_enabled, |ui| {
                    pill_button(ui, "›", egui::vec2(24.0, 26.0), true)
                })
                .inner
            {
                action = Some(PillAction::NextPart);
            }
            if pill_button(ui, "‹", egui::vec2(24.0, 26.0), true) {
                action = Some(PillAction::PrevPart);
            }
        }
    });
    action
}

/// A translucent button on the dark status pill with hover/press feedback.
fn pill_button(ui: &mut Ui, label: &str, min_size: egui::Vec2, small: bool) -> bool {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.weak_bg_fill = Color32::from_white_alpha(22);
        w.inactive.bg_fill = Color32::from_white_alpha(22);
        w.inactive.bg_stroke = egui::Stroke::NONE;
        w.hovered.weak_bg_fill = Color32::from_white_alpha(40);
        w.hovered.bg_fill = Color32::from_white_alpha(40);
        w.hovered.bg_stroke = egui::Stroke::new(1.0, Color32::from_white_alpha(64));
        w.active.weak_bg_fill = Color32::from_white_alpha(56);
        w.active.bg_fill = Color32::from_white_alpha(56);
        w.active.bg_stroke = egui::Stroke::new(1.0, Color32::from_white_alpha(96));
        let text = if small {
            RichText::new(label).color(TEXT).small()
        } else {
            RichText::new(label).color(TEXT)
        };
        ui.add(
            egui::Button::new(text)
                .corner_radius(CornerRadius::same(12))
                .min_size(min_size),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    })
    .inner
}

/// The button on the pill's right edge; true when clicked.
fn action_button(ui: &mut Ui, label: &str) -> bool {
    let mut clicked = false;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        clicked = pill_button(ui, label, egui::vec2(64.0, 26.0), false);
    });
    clicked
}

/// A speaker: a small box, a cone opening to the right, and two sound arcs
/// (muted without arcs while paused).
fn draw_speaker(ui: &Ui, area: egui::Rect, paused: bool) {
    let painter = ui.painter();
    let c = area.center();
    let x = area.left();
    let color = if paused {
        Color32::from_rgb(156, 162, 174)
    } else {
        BLUE
    };
    painter.rect_filled(
        egui::Rect::from_min_max(egui::pos2(x, c.y - 2.5), egui::pos2(x + 3.0, c.y + 2.5)),
        CornerRadius::same(1),
        color,
    );
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(x + 3.0, c.y - 2.5),
            egui::pos2(x + 7.5, c.y - 6.0),
            egui::pos2(x + 7.5, c.y + 6.0),
            egui::pos2(x + 3.0, c.y + 2.5),
        ],
        color,
        egui::Stroke::NONE,
    ));
    if paused {
        return;
    }
    for (radius, alpha) in [(3.5_f32, 1.0), (6.5, 0.6)] {
        let points: Vec<egui::Pos2> = (-4..=4)
            .map(|i| {
                let angle = i as f32 * 0.17 * std::f32::consts::PI;
                egui::pos2(x + 8.0 + radius * angle.cos(), c.y + radius * angle.sin())
            })
            .collect();
        painter.add(egui::Shape::line(
            points,
            egui::Stroke::new(1.5, color.gamma_multiply(alpha)),
        ));
    }
}

/// Rounded bars from the right edge leftwards, newest on the right; silence
/// shows as dim dots.
fn draw_waveform(ui: &Ui, area: egui::Rect, waveform: &Waveform) {
    let count = ((area.width() + BAR_GAP) / (BAR_WIDTH + BAR_GAP)).floor() as usize;
    let painter = ui.painter();
    let mut x = area.right() - BAR_WIDTH * count as f32 - BAR_GAP * count.saturating_sub(1) as f32;
    for height in waveform.heights(count) {
        let h = BAR_WIDTH + (BAR_MAX_HEIGHT - BAR_WIDTH) * height;
        let bar = egui::Rect::from_center_size(
            egui::pos2(x + BAR_WIDTH / 2.0, area.center().y),
            egui::vec2(BAR_WIDTH, h),
        );
        let alpha = 0.45 + 0.55 * height;
        painter.rect_filled(bar, CornerRadius::same(2), TEXT.gamma_multiply(alpha));
        x += BAR_WIDTH + BAR_GAP;
    }
}

fn notice_row(ui: &mut Ui, status: &Status) -> Option<PillAction> {
    let notice = status.notice.as_ref()?;
    let mut action = None;
    let (dot, text_color, saved) = match &notice.kind {
        NoticeKind::Error => (ERROR, Color32::from_rgb(255, 130, 130), None),
        NoticeKind::Screenshot { saved } => (OK, TEXT, saved.as_deref()),
    };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.5, dot);
    if let Some(path) = saved {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if pill_button(ui, "Folder", egui::vec2(52.0, 26.0), true) {
                action = Some(PillAction::RevealPath(path.to_path_buf()));
            }
            if pill_button(ui, "Open", egui::vec2(52.0, 26.0), true) {
                action = Some(PillAction::OpenPath(path.to_path_buf()));
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(
                    egui::Label::new(RichText::new(&notice.text).color(text_color).size(13.5))
                        .truncate(),
                )
                .on_hover_text(&notice.text);
            });
        });
    } else {
        ui.add(
            egui::Label::new(RichText::new(&notice.text).color(text_color).size(13.5)).truncate(),
        )
        .on_hover_text(&notice.text);
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Notice;
    use std::time::Instant;

    fn status(phase: Phase, notice: Option<Notice>) -> Status {
        let mut status = crate::engine::Shared::new().status();
        status.phase = phase;
        status.notice = notice;
        status
    }

    #[test]
    fn elapsed_formatting() {
        assert_eq!(format_elapsed(Duration::from_secs(7)), "0:07");
        assert_eq!(format_elapsed(Duration::from_secs(75)), "1:15");
        assert_eq!(format_elapsed(Duration::from_millis(59_999)), "0:59");
    }

    #[test]
    fn visibility_follows_phase_and_notice_age() {
        assert!(!visible(&status(Phase::Idle, None), false));
        let now = Instant::now();
        assert!(visible(
            &status(
                Phase::Recording {
                    role: Role::Ask,
                    since: now
                },
                None
            ),
            false
        ));
        let fresh = Notice {
            text: "x".into(),
            at: now,
            kind: NoticeKind::Error,
        };
        assert!(visible(&status(Phase::Idle, Some(fresh)), false));
        if let Some(old) = now.checked_sub(Duration::from_secs(60)) {
            let stale = Notice {
                text: "x".into(),
                at: old,
                kind: NoticeKind::Screenshot { saved: None },
            };
            assert!(!visible(&status(Phase::Idle, Some(stale.clone())), false));
            assert!(
                visible(&status(Phase::Idle, Some(stale.clone())), true),
                "hovering holds the notice open past its timeout"
            );
            assert!(
                !visible(&status(Phase::Capturing { since: now }, Some(stale)), true),
                "capturing hides the pill even if it was hovered"
            );
        }
    }

    fn reading(part: usize, parts: usize, waiting: bool, paused: bool) -> Reading {
        Reading {
            part,
            parts,
            waiting,
            paused,
            since: Instant::now(),
        }
    }

    #[test]
    fn reading_aloud_shows_the_pill_unless_an_error_claims_it() {
        let mut idle = status(Phase::Idle, None);
        idle.reading = Some(reading(1, 1, false, false));
        assert!(visible(&idle, false));
        assert!(reading_shown(&idle, false).is_some());

        idle.notice = Some(Notice {
            text: "x".into(),
            at: Instant::now(),
            kind: NoticeKind::Error,
        });
        assert!(visible(&idle, false), "the error is shown");
        assert!(reading_shown(&idle, false).is_none(), "the error wins");

        let mut busy = status(
            Phase::Working {
                role: Role::Ask,
                since: Instant::now(),
            },
            None,
        );
        busy.reading = Some(reading(1, 1, false, false));
        assert!(
            reading_shown(&busy, false).is_none(),
            "the running job is shown"
        );
    }

    #[test]
    fn reading_labels() {
        assert_eq!(
            reading_label(&reading(0, 0, true, false)),
            "Preparing speech…"
        );
        assert_eq!(
            reading_label(&reading(1, 4, true, false)),
            "Preparing speech…"
        );
        assert_eq!(reading_label(&reading(1, 1, false, false)), "Reading aloud");
        assert_eq!(
            reading_label(&reading(2, 5, false, false)),
            "Reading \u{b7} 2/5"
        );
        assert_eq!(
            reading_label(&reading(3, 5, true, false)),
            "Reading \u{b7} 3/5",
            "waiting between later pieces keeps the count"
        );
        assert_eq!(reading_label(&reading(1, 1, false, true)), "Paused");
        assert_eq!(
            reading_label(&reading(2, 5, false, true)),
            "Paused \u{b7} 2/5"
        );
    }

    #[test]
    fn the_pill_stays_out_of_screenshots_and_the_image_window() {
        let now = Instant::now();
        assert!(!visible(
            &status(Phase::Capturing { since: now }, None),
            false
        ));
        let reading = Phase::Working {
            role: Role::Image,
            since: now,
        };
        assert!(
            visible(&status(reading, None), false),
            "without a picture in the window the pill shows the work"
        );
        let mut with_window = status(reading, None);
        with_window.image = Some(crate::engine::ImageSession {
            id: 1,
            picture: std::sync::Arc::new(crate::picture::from_rgba(1, 1, vec![0; 4]).unwrap()),
            turns: Vec::new(),
            pending: Some("Read the image".into()),
            error: None,
            history_image: None,
        });
        assert!(!visible(&with_window, false));
        with_window.notice = Some(Notice {
            text: "Screenshot copied".into(),
            at: now,
            kind: NoticeKind::Screenshot { saved: None },
        });
        assert!(
            visible(&with_window, false),
            "an independent screenshot confirmation still shows while the Image window works"
        );
        with_window.capturing_screenshot = true;
        assert!(
            !visible(&with_window, false),
            "the pill hides while an independent screenshot is being captured"
        );
        with_window.capturing_screenshot = false;
        with_window.notice = None;
        with_window.phase = Phase::Uploading {
            role: Role::Image,
            since: now,
        };
        assert!(!visible(&with_window, false));
        with_window.phase = Phase::Recording {
            role: Role::Ask,
            since: now,
        };
        assert!(
            visible(&with_window, false),
            "a spoken question still shows its waveform"
        );
    }

    #[test]
    fn phases_have_labels() {
        let now = Instant::now();
        let text = |p: Phase| describe(&p).map(|d| d.0);
        assert_eq!(text(Phase::Idle), None);
        assert_eq!(
            text(Phase::Uploading {
                role: Role::Dictation,
                since: now
            })
            .as_deref(),
            Some("Uploading…")
        );
        assert_eq!(
            text(Phase::Transcribing {
                role: Role::Dictation,
                since: now
            })
            .as_deref(),
            Some("Transcribing…")
        );
        assert_eq!(
            text(Phase::Working {
                role: Role::Translate,
                since: now
            })
            .as_deref(),
            Some("Translating…")
        );
        assert_eq!(
            text(Phase::Working {
                role: Role::Ask,
                since: now
            })
            .as_deref(),
            Some("Thinking…")
        );
        assert!(
            text(Phase::Recording {
                role: Role::Dictation,
                since: now
            })
            .is_some_and(|t| t.starts_with("0:0"))
        );
    }

    #[test]
    fn waveform_scrolls_one_bar_per_step_keeping_each_steps_peak() {
        let start = Instant::now();
        let mut wave = Waveform::default();
        let newest =
            |w: &Waveform, n: usize| w.bars.iter().rev().take(n).copied().collect::<Vec<_>>();
        let at = |steps: u32| start + STEP * steps;

        // The first, quiet step sets the noise floor.
        wave.push(0.0, start);
        wave.push(0.0, at(1));
        assert_eq!(newest(&wave, 1), [0.0]);

        wave.push(0.2, at(1) + STEP / 3);
        wave.push(0.05, at(1) + STEP * 2 / 3);
        assert_eq!(newest(&wave, 1), [0.0], "no bar before the step ends");
        wave.push(0.0, at(2));
        let bar = newest(&wave, 1)[0];
        assert!(
            (bar - 0.2).abs() < 1e-3,
            "the step keeps its loudest reading: {bar}"
        );

        // A stalled UI fills the gap with the pending peak, never more than BARS.
        wave.push(0.1, at(5));
        assert_eq!(newest(&wave, 3).len(), 3);
        assert!(newest(&wave, 3).iter().all(|&b| (b - 0.1).abs() < 1e-3));
        wave.push(0.3, at(400));
        assert_eq!(wave.bars.len(), BARS);
    }

    #[test]
    fn waveform_subtracts_the_noise_floor() {
        let start = Instant::now();
        let mut wave = Waveform::default();
        let mut step = 0;
        let mut push = |wave: &mut Waveform, level: f32| {
            step += 1;
            wave.push(level, start + STEP * step);
        };
        // A humming mic: a steady 0.3 with no speech stays silent.
        for _ in 0..BARS * 2 {
            push(&mut wave, 0.3);
        }
        assert!(wave.heights(BARS).all(|h| h == 0.0), "hum shows as bars");
        // Speech well above the floor shows.
        push(&mut wave, 0.3);
        push(&mut wave, 0.8);
        assert!(wave.heights(1).all(|h| h > 0.5));
        // The floor follows a quieter room down at once.
        push(&mut wave, 0.01);
        push(&mut wave, 0.01);
        push(&mut wave, 0.1);
        assert!(wave.heights(1).all(|h| h > 0.5));
    }

    #[test]
    fn waveform_heights_take_the_newest_bars_and_span_zero_to_one() {
        let mut wave = Waveform::default();
        let start = Instant::now();
        wave.push(0.0, start);
        wave.push(0.0, start + STEP);
        wave.push(1.0, start + STEP * 2);
        let heights: Vec<f32> = wave.heights(3).collect();
        assert_eq!(heights, [0.0, 0.0, 1.0]);
        assert_eq!(wave.heights(BARS * 2).count(), BARS);
    }
}

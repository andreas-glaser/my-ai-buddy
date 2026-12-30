//! The status pill: a small always-on-top window that never takes keyboard focus.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Ui};

use super::theme::{self, ERROR, OK, Tint};
use crate::engine::{NoticeKind, Phase, Reading, Role, Status, notice_is_fresh};
use crate::{i18n, languages};

pub const SIZE: [f32; 2] = [440.0, 44.0];
const CHIP_HEIGHT: f32 = 28.0;
const CHIP_RADIUS: u8 = 14;
const PILL_INSET_X: i8 = 7;
/// Wide enough for any two letters, so switching does not move the waveform.
const LANGUAGE_CHIP_WIDTH: f32 = 42.0;

pub enum PillAction {
    Cancel,
    PauseResume,
    PrevPart,
    NextPart,
    OpenPath(PathBuf),
    RevealPath(PathBuf),
    OpenInbox(String),
    Retry,
    /// Hear the running recording in the next language.
    SwitchLanguage,
    /// Speak this language from now on.
    Speak(String),
}

pub struct PillResponse {
    pub action: Option<PillAction>,
    pub hovered: bool,
}

const RED: Color32 = Color32::from_rgb(240, 70, 80);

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
        }
        | Phase::Uploading {
            role: Role::VoiceEdit,
            ..
        }
        | Phase::Transcribing {
            role: Role::VoiceEdit,
            ..
        }
        | Phase::Working {
            role: Role::VoiceEdit,
            ..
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

/// Secondary progress text beside the left Read aloud / Paused badge.
fn reading_detail(reading: &Reading) -> String {
    if reading.paused {
        if reading.parts > 1 && reading.part >= 1 {
            format!("{}/{}", reading.part, reading.parts)
        } else {
            String::new()
        }
    } else if reading.waiting && reading.part <= 1 {
        i18n::t("overlays.pill.preparing").into()
    } else if reading.parts > 1 && reading.part >= 1 {
        format!("{}/{}", reading.part, reading.parts)
    } else {
        String::new()
    }
}

pub fn format_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Short left-side pill badge label and semantic tint for each role.
fn role_badge(role: Role) -> (&'static str, Tint) {
    match role {
        Role::Dictation => (i18n::t("overlays.pill.badge.dictate"), Tint::Blue),
        Role::Translate => (i18n::t("common.tray.translate"), Tint::Purple),
        Role::SwitchLanguage => (i18n::t("overlays.pill.badge.language"), Tint::Blue),
        Role::Ask => (i18n::t("common.tray.ask"), Tint::Green),
        Role::VoiceCommand => (i18n::t("overlays.pill.badge.command"), Tint::Amber),
        Role::Polish => (i18n::t("overlays.pill.badge.polish"), Tint::Rose),
        Role::VoiceEdit => (i18n::t("common.actions.edit"), Tint::Rose),
        Role::InboxCapture | Role::Inbox => (i18n::t("overlays.pill.badge.inbox"), Tint::Amber),
        Role::Image | Role::ImageFull => (i18n::t("overlays.pill.badge.screen"), Tint::Amber),
        Role::ScreenshotArea | Role::ScreenshotFull => {
            (i18n::t("overlays.pill.badge.screenshot"), Tint::Teal)
        }
        Role::ReadAloud => (i18n::t("common.actions.read_aloud"), Tint::Blue),
        Role::Transcribe => (i18n::t("overlays.pill.badge.transcribe"), Tint::Purple),
        Role::Launcher | Role::Settings | Role::Shortcuts => {
            (i18n::t("common.tray.launcher"), Tint::Blue)
        }
    }
}

fn role_working_label(role: Role) -> &'static str {
    match role {
        Role::Dictation | Role::Polish => i18n::t("overlays.pill.working.polishing"),
        Role::VoiceEdit => i18n::t("overlays.pill.working.voice_edit"),
        Role::InboxCapture => i18n::t("overlays.pill.working.inbox_capture"),
        Role::Inbox => i18n::t("overlays.pill.working.inbox"),
        Role::Translate => i18n::t("overlays.pill.working.translate"),
        Role::SwitchLanguage => i18n::t("overlays.pill.working.switch_language"),
        Role::Ask => i18n::t("overlays.pill.working.ask"),
        Role::Image | Role::ImageFull => i18n::t("overlays.pill.working.image"),
        Role::ScreenshotArea | Role::ScreenshotFull => i18n::t("overlays.pill.working.screenshot"),
        Role::ReadAloud => i18n::t("overlays.pill.working.read_aloud"),
        Role::Transcribe => i18n::t("overlays.pill.working.transcribe"),
        Role::Launcher => i18n::t("overlays.pill.working.launcher"),
        Role::VoiceCommand => i18n::t("overlays.pill.working.voice_command"),
        Role::Settings => i18n::t("overlays.pill.working.settings"),
        Role::Shortcuts => i18n::t("overlays.pill.working.shortcuts"),
    }
}

fn phase_role(phase: &Phase) -> Option<Role> {
    match *phase {
        Phase::Recording { role, .. }
        | Phase::Uploading { role, .. }
        | Phase::Transcribing { role, .. }
        | Phase::Working { role, .. } => Some(role),
        Phase::Idle | Phase::Capturing { .. } => None,
    }
}

/// Text and dot colour for a phase, if the phase has any.
fn describe(phase: &Phase, accent: Color32) -> Option<(String, Color32)> {
    match phase {
        Phase::Idle | Phase::Capturing { .. } => None,
        Phase::Recording { since, .. } => Some((format_elapsed(since.elapsed()), RED)),
        Phase::Uploading { .. } => Some((i18n::t("overlays.pill.uploading").into(), accent)),
        Phase::Transcribing { .. } => Some((i18n::t("overlays.pill.transcribing").into(), accent)),
        Phase::Working { role, .. } => Some((role_working_label(*role).into(), accent)),
    }
}

/// A stage running this long may be a server that hangs.
const SLOW_AFTER: Duration = Duration::from_secs(15);

/// Whether to say that Cancel is safe: a stage takes long, and its recording
/// would be kept.
fn offers_safe_cancel(status: &Status) -> bool {
    match status.phase {
        Phase::Uploading { since, .. }
        | Phase::Transcribing { since, .. }
        | Phase::Working { since, .. } => status.cancel_keeps && since.elapsed() >= SLOW_AFTER,
        Phase::Idle | Phase::Capturing { .. } | Phase::Recording { .. } => false,
    }
}

/// Draws the pill; returns any clicked action and whether the pointer is over the pill.
pub fn show(ui: &mut Ui, status: &Status, waveform: &Waveform, hold_notice: bool) -> PillResponse {
    let mut action = None;
    let hovered = ui.input(|i| i.pointer.hover_pos().is_some());
    let p = theme::palette(ui);
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show(ui, |ui| {
            egui::Frame::new()
                .fill(p.overlay_bg)
                .stroke(egui::Stroke::new(1.0, p.overlay_border))
                .corner_radius(CornerRadius::same(22))
                .inner_margin(Margin::symmetric(PILL_INSET_X, 0))
                .show(ui, |ui| {
                    // 1 px border + 7 px inner margin on each side = 8 px concentric inset
                    // so 28 px chips (radius 14) sit concentrically inside the 44 px (radius 22) pill.
                    let inner =
                        egui::vec2(SIZE[0] - 2.0 - 2.0 * f32::from(PILL_INSET_X), SIZE[1] - 2.0);
                    ui.set_min_size(inner);
                    ui.set_max_size(inner);
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if window_handles_phase(status) {
                            action = notice_row(ui, status, &p);
                            return;
                        }
                        match describe(&status.phase, p.accent) {
                            Some((text, dot)) => {
                                let text = if offers_safe_cancel(status) {
                                    i18n::t("overlays.pill.slow").into()
                                } else {
                                    text
                                };
                                action = busy_row(ui, &text, dot, status, waveform, &p);
                            }
                            None => match reading_shown(status, hold_notice) {
                                Some(reading) => action = reading_row(ui, reading, &p),
                                None => action = notice_row(ui, status, &p),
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

enum BadgeLead {
    Dot(Color32),
    Spinner(Color32),
    Speaker { paused: bool },
}

/// Exact `28 px` tall concentric pill badge on the left edge (`radius = 14`),
/// matching the height, radius, font scale, and border weight of the right buttons.
fn draw_status_badge(
    ui: &mut Ui,
    label: &str,
    accent: Color32,
    lead: BadgeLead,
    p: &theme::Palette,
) {
    const PAD_LEFT: f32 = 10.0;
    const PAD_RIGHT: f32 = 11.0;
    const GAP: f32 = 6.0;
    let lead_w = match lead {
        BadgeLead::Dot(_) => 8.0,
        BadgeLead::Spinner(_) => 11.0,
        BadgeLead::Speaker { .. } => 14.0,
    };
    let font = egui::FontId::proportional(12.5);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, accent);
    let total_w = PAD_LEFT + lead_w + GAP + galley.size().x + PAD_RIGHT;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(total_w, CHIP_HEIGHT), egui::Sense::hover());

    let fill = accent.gamma_multiply(if p.is_dark { 0.16 } else { 0.11 });
    let border = accent.gamma_multiply(if p.is_dark { 0.32 } else { 0.24 });
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(CHIP_RADIUS), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(CHIP_RADIUS),
        egui::Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );

    let lead_center = egui::pos2(rect.left() + PAD_LEFT + lead_w / 2.0, rect.center().y);
    match lead {
        BadgeLead::Dot(color) => {
            painter.circle_filled(lead_center, 4.0, color);
        }
        BadgeLead::Spinner(color) => {
            let spin_rect = egui::Rect::from_center_size(lead_center, egui::vec2(11.0, 11.0));
            // Isolated child Ui so the spinner never rewinds the parent horizontal cursor.
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(spin_rect));
            child.add(egui::Spinner::new().size(11.0).color(color));
        }
        BadgeLead::Speaker { paused } => {
            let icon_rect = egui::Rect::from_center_size(lead_center, egui::vec2(14.0, 12.0));
            draw_speaker(ui, icon_rect, paused, p);
        }
    }

    let text_pos = egui::pos2(
        rect.left() + PAD_LEFT + lead_w + GAP,
        rect.center().y - galley.size().y / 2.0,
    );
    ui.painter().galley(text_pos, galley, accent);
}

/// Visual `28 px` tall concentric capsule (`radius = 14`) centered inside a
/// full-pill-height (`42 px`, effective `44 px` with outer frame) invisible
/// touch hit target, following Apple's macOS touchscreen guidance: keep desktop
/// visuals compact while expanding invisible tap zones to comfortable touch size.
fn pill_button(ui: &mut Ui, label: &str, min_width: f32, p: &theme::Palette) -> bool {
    pill_choice(ui, label, min_width, false, p)
}

/// A pill button that can also stand for the choice in effect (`selected`).
fn pill_choice(
    ui: &mut Ui,
    label: &str,
    min_width: f32,
    selected: bool,
    p: &theme::Palette,
) -> bool {
    const PAD_X: f32 = 12.0;
    const MIN_TOUCH_WIDTH: f32 = 38.0;
    let font = egui::FontId::proportional(12.5);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, p.text);
    let visual_w = (galley.size().x + 2.0 * PAD_X).max(min_width);
    let hit_w = visual_w.max(MIN_TOUCH_WIDTH);
    let hit_h = SIZE[1] - 2.0;
    let (hit_rect, response) =
        ui.allocate_exact_size(egui::vec2(hit_w, hit_h), egui::Sense::click());
    let visual_rect =
        egui::Rect::from_center_size(hit_rect.center(), egui::vec2(visual_w, CHIP_HEIGHT));

    let enabled = ui.is_enabled();
    let active = enabled && response.is_pointer_button_down_on();
    let hovered = enabled && (response.hovered() || response.has_focus());
    let (fill, stroke, text_color) = if !enabled {
        (
            p.pill_fill.gamma_multiply(0.5),
            egui::Stroke::new(1.0, p.overlay_border.gamma_multiply(0.5)),
            p.muted.gamma_multiply(0.6),
        )
    } else if active {
        (
            p.pill_active,
            egui::Stroke::new(1.0, p.accent.gamma_multiply(0.7)),
            p.text,
        )
    } else if selected {
        (
            p.accent.gamma_multiply(if p.is_dark { 0.22 } else { 0.14 }),
            egui::Stroke::new(1.0, p.accent.gamma_multiply(0.7)),
            p.text,
        )
    } else if hovered {
        (
            p.pill_hover,
            egui::Stroke::new(1.0, p.pill_hover_border),
            p.text,
        )
    } else {
        (
            p.pill_fill,
            egui::Stroke::new(1.0, p.overlay_border),
            p.text,
        )
    };

    let painter = ui.painter();
    painter.rect_filled(visual_rect, CornerRadius::same(CHIP_RADIUS), fill);
    painter.rect_stroke(
        visual_rect,
        CornerRadius::same(CHIP_RADIUS),
        stroke,
        egui::StrokeKind::Inside,
    );
    painter.galley(
        visual_rect.center() - galley.size() / 2.0,
        galley,
        text_color,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

fn busy_row(
    ui: &mut Ui,
    text: &str,
    dot: Color32,
    status: &Status,
    waveform: &Waveform,
    p: &theme::Palette,
) -> Option<PillAction> {
    let phase = &status.phase;
    let mut action = None;
    let role = phase_role(phase).unwrap_or(Role::Dictation);
    let (badge_label, tint) = role_badge(role);
    let badge_color = theme::tint(tint, p.is_dark);

    let cancel_label = i18n::t("common.actions.cancel");
    if matches!(phase, Phase::Recording { .. }) {
        draw_status_badge(ui, badge_label, badge_color, BadgeLead::Dot(dot), p);
        // The language can still be corrected: it is sent when recording ends.
        if status.spoken.can_switch()
            && pill_button(
                ui,
                &languages::spoken_tag(&status.spoken.current),
                LANGUAGE_CHIP_WIDTH,
                p,
            )
        {
            action = Some(PillAction::SwitchLanguage);
        }
        let cancel_w = (ui
            .painter()
            .layout_no_wrap(
                cancel_label.to_string(),
                egui::FontId::proportional(12.5),
                p.text,
            )
            .size()
            .x
            + 24.0)
            .max(64.0);
        // Room left after the elapsed time (36 px), Cancel button, and spacing.
        let width = (ui.available_width() - 58.0 - cancel_w).max(BAR_WIDTH);
        let (area, _) =
            ui.allocate_exact_size(egui::vec2(width, BAR_MAX_HEIGHT), egui::Sense::hover());
        draw_waveform(ui, area, waveform, p.text);
        ui.add_sized(
            egui::vec2(36.0, CHIP_HEIGHT),
            egui::Label::new(RichText::new(text).color(p.muted).size(12.5)),
        );
    } else {
        draw_status_badge(
            ui,
            badge_label,
            badge_color,
            BadgeLead::Spinner(badge_color),
            p,
        );
        let mut clicked = false;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            clicked = pill_button(ui, cancel_label, 64.0, p);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(text).color(p.text).size(13.0)).truncate())
                    .on_hover_text(text);
            });
        });
        return clicked.then_some(PillAction::Cancel);
    }
    if action_button(ui, cancel_label, p) {
        action = Some(PillAction::Cancel);
    }
    action
}

fn reading_row(ui: &mut Ui, reading: &Reading, p: &theme::Palette) -> Option<PillAction> {
    let mut action = None;
    let badge_color = if reading.paused {
        p.muted
    } else {
        theme::tint(Tint::Blue, p.is_dark)
    };
    let badge_label = if reading.paused {
        i18n::t("overlays.pill.paused")
    } else {
        i18n::t("common.actions.read_aloud")
    };
    draw_status_badge(
        ui,
        badge_label,
        badge_color,
        BadgeLead::Speaker {
            paused: reading.paused,
        },
        p,
    );
    let detail = reading_detail(reading);
    if !detail.is_empty() {
        ui.label(RichText::new(detail).color(p.muted).size(12.5));
    }
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if pill_button(ui, i18n::t("common.actions.stop"), 48.0, p) {
            action = Some(PillAction::Cancel);
        }
        let pause_label = if reading.paused {
            i18n::t("overlays.pill.play")
        } else {
            i18n::t("overlays.pill.pause")
        };
        if pill_button(ui, pause_label, 52.0, p) {
            action = Some(PillAction::PauseResume);
        }
        if reading.parts > 1 {
            let next_enabled = reading.part < reading.parts;
            if ui
                .add_enabled_ui(next_enabled, |ui| pill_button(ui, "›", 28.0, p))
                .inner
            {
                action = Some(PillAction::NextPart);
            }
            if pill_button(ui, "‹", 28.0, p) {
                action = Some(PillAction::PrevPart);
            }
        }
    });
    action
}

/// The button on the pill's right edge; true when clicked.
fn action_button(ui: &mut Ui, label: &str, p: &theme::Palette) -> bool {
    let mut clicked = false;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        clicked = pill_button(ui, label, 64.0, p);
    });
    clicked
}

/// A speaker: a small box, a cone opening to the right, and two sound arcs
/// (muted without arcs while paused).
fn draw_speaker(ui: &Ui, area: egui::Rect, paused: bool, p: &theme::Palette) {
    let painter = ui.painter();
    let c = area.center();
    let x = area.left();
    let color = if paused { p.muted } else { p.accent };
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
fn draw_waveform(ui: &Ui, area: egui::Rect, waveform: &Waveform, color: Color32) {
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
        painter.rect_filled(bar, CornerRadius::same(2), color.gamma_multiply(alpha));
        x += BAR_WIDTH + BAR_GAP;
    }
}

fn notice_row(ui: &mut Ui, status: &Status, p: &theme::Palette) -> Option<PillAction> {
    let notice = status.notice.as_ref()?;
    let mut action = None;
    let auto_tag = i18n::t("overlays.pill.auto_tag");
    let (badge_label, badge_color, text_color) = match &notice.kind {
        NoticeKind::Error | NoticeKind::Kept { failed: true } => {
            (i18n::t("overlays.pill.badge.error"), ERROR, p.error_text)
        }
        NoticeKind::Kept { failed: false } => {
            (i18n::t("overlays.pill.badge.cancelled"), p.muted, p.text)
        }
        NoticeKind::Info => (i18n::t("common.actions.done"), OK, p.text),
        NoticeKind::Language => (
            // "Détection automatique" would run into a full row of chips.
            if status.spoken.current.is_empty() {
                auto_tag
            } else {
                notice.text.as_str()
            },
            theme::tint(Tint::Blue, p.is_dark),
            p.text,
        ),
        NoticeKind::Screenshot { .. } => (
            i18n::t("overlays.pill.badge.screenshot"),
            theme::tint(Tint::Teal, p.is_dark),
            p.text,
        ),
        NoticeKind::Inbox { .. } => (
            i18n::t("overlays.pill.badge.inbox"),
            theme::tint(Tint::Amber, p.is_dark),
            p.text,
        ),
    };
    draw_status_badge(ui, badge_label, badge_color, BadgeLead::Dot(badge_color), p);
    match &notice.kind {
        // The badge names the language; the chips show where it is in the switch.
        NoticeKind::Language => {
            let spoken = &status.spoken;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for code in spoken.list.iter().rev() {
                    let tag = languages::spoken_tag(code);
                    let current = *code == spoken.current;
                    if pill_choice(ui, &tag, LANGUAGE_CHIP_WIDTH, current, p) {
                        action = Some(PillAction::Speak(code.clone()));
                    }
                }
            });
        }
        NoticeKind::Screenshot { saved: Some(path) } => {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                if pill_button(ui, i18n::t("overlays.pill.folder"), 54.0, p) {
                    action = Some(PillAction::RevealPath(path.to_path_buf()));
                }
                if pill_button(ui, i18n::t("common.actions.open"), 50.0, p) {
                    action = Some(PillAction::OpenPath(path.to_path_buf()));
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(&notice.text).color(text_color).size(13.0))
                            .truncate(),
                    )
                    .on_hover_text(&notice.text);
                });
            });
        }
        NoticeKind::Inbox { note_id } => {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                if pill_button(ui, i18n::t("common.actions.open"), 50.0, p) {
                    action = Some(PillAction::OpenInbox(note_id.clone()));
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(&notice.text).color(text_color).size(13.0))
                            .truncate(),
                    )
                    .on_hover_text(&notice.text);
                });
            });
        }
        NoticeKind::Kept { .. } => {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                if pill_button(ui, i18n::t("common.actions.retry"), 56.0, p) {
                    action = Some(PillAction::Retry);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(&notice.text).color(text_color).size(13.0))
                            .truncate(),
                    )
                    .on_hover_text(&notice.text);
                });
            });
        }
        _ => {
            ui.add(
                egui::Label::new(RichText::new(&notice.text).color(text_color).size(13.0))
                    .truncate(),
            )
            .on_hover_text(&notice.text);
        }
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

    /// Every text the pill draws, with where it is, after two frames.
    fn drawn_texts(
        status: &Status,
        events: Vec<egui::Event>,
    ) -> (Vec<(String, egui::Rect)>, Option<PillAction>) {
        fn visit(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(t) => {
                    out.push((t.galley.text().to_string(), t.visual_bounding_rect()));
                }
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| visit(s, out)),
                _ => {}
            }
        }
        let ctx = egui::Context::default();
        theme::apply(&ctx, crate::config::AppTheme::Dark);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, SIZE.into());
        let waveform = Waveform::default();
        let mut action = None;
        let mut texts = Vec::new();
        let frames = std::iter::once(Vec::new()).chain(events.into_iter().map(|e| vec![e]));
        for (i, events) in frames.enumerate() {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(i as f64 * 0.05),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let response = show(ui, status, &waveform, false);
                action = response.action.or(action.take());
            });
            output.textures_delta.clear();
            texts.clear();
            for clipped in &output.shapes {
                visit(&clipped.shape, &mut texts);
            }
        }
        (texts, action)
    }

    fn click(at: egui::Pos2) -> Vec<egui::Event> {
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        vec![egui::Event::PointerMoved(at), button(true), button(false)]
    }

    fn speaking(status: &mut Status, current: &str, list: &[&str]) {
        status.spoken = crate::engine::SpokenLanguages {
            list: list.iter().map(|c| (*c).to_string()).collect(),
            current: current.into(),
        };
    }

    fn rect_of(texts: &[(String, egui::Rect)], text: &str) -> Option<egui::Rect> {
        texts.iter().find(|(t, _)| t == text).map(|(_, r)| *r)
    }

    #[test]
    fn a_recording_shows_its_language_and_a_click_switches_it() {
        let phase = Phase::Recording {
            role: Role::Dictation,
            since: Instant::now(),
        };
        let mut recording = status(phase, None);
        speaking(&mut recording, "en", &["en"]);
        assert_eq!(
            rect_of(&drawn_texts(&recording, Vec::new()).0, "EN"),
            None,
            "one language needs no reminder"
        );
        speaking(&mut recording, "de", &["en", "de"]);
        let (texts, _) = drawn_texts(&recording, Vec::new());
        let chip = rect_of(&texts, "DE").expect("the language in use");
        let (_, action) = drawn_texts(&recording, click(chip.center()));
        assert!(matches!(action, Some(PillAction::SwitchLanguage)));
    }

    #[test]
    fn a_switch_names_the_language_and_offers_all_of_them() {
        let notice = Notice {
            text: "Vietnamese".into(),
            at: Instant::now(),
            kind: NoticeKind::Language,
        };
        let mut idle = status(Phase::Idle, Some(notice));
        // The most the switch holds, with one of the longest names.
        speaking(&mut idle, "vi", &["en", "de", "", "pt", "nl", "vi"]);
        let (texts, _) = drawn_texts(&idle, Vec::new());
        let name = rect_of(&texts, "Vietnamese").expect("the name");
        let mut left = name.right();
        for tag in ["EN", "DE", "Auto", "PT", "NL", "VI"] {
            let rect = rect_of(&texts, tag).expect(tag);
            assert!(rect.left() > left, "{tag} overlaps what is left of it");
            left = rect.right();
        }
        assert!(left < SIZE[0] - 8.0, "the chips fit on the pill");
        let german = rect_of(&texts, "DE").unwrap().center();
        idle.notice.as_mut().unwrap().text = "Détection automatique".into();
        speaking(&mut idle, "", &["en", "de", "", "pt", "nl", "vi"]);
        let (auto, _) = drawn_texts(&idle, Vec::new());
        assert!(rect_of(&auto, "Détection automatique").is_none());
        assert!(rect_of(&auto, "Auto").unwrap().right() < rect_of(&auto, "EN").unwrap().left());
        let (_, action) = drawn_texts(&idle, click(german));
        assert!(matches!(action, Some(PillAction::Speak(code)) if code == "de"));
    }

    #[test]
    fn elapsed_formatting() {
        assert_eq!(format_elapsed(Duration::from_secs(7)), "0:07");
        assert_eq!(format_elapsed(Duration::from_secs(75)), "1:15");
        assert_eq!(format_elapsed(Duration::from_millis(59_999)), "0:59");
    }

    #[test]
    fn a_slow_job_says_cancel_is_safe_only_when_the_recording_is_kept() {
        let Some(long_ago) = Instant::now().checked_sub(SLOW_AFTER) else {
            return;
        };
        let role = Role::Dictation;
        let waiting = |since, cancel_keeps| {
            let mut status = status(Phase::Transcribing { role, since }, None);
            status.cancel_keeps = cancel_keeps;
            status
        };
        assert!(offers_safe_cancel(&waiting(long_ago, true)));
        assert!(!offers_safe_cancel(&waiting(long_ago, false)));
        assert!(!offers_safe_cancel(&waiting(Instant::now(), true)));
        let since = long_ago;
        let mut recording = status(Phase::Recording { role, since }, None);
        recording.cancel_keeps = true;
        assert!(!offers_safe_cancel(&recording));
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
        assert_eq!(reading_detail(&reading(0, 0, true, false)), "Preparing…");
        assert_eq!(reading_detail(&reading(1, 4, true, false)), "Preparing…");
        assert_eq!(reading_detail(&reading(1, 1, false, false)), "");
        assert_eq!(reading_detail(&reading(2, 5, false, false)), "2/5");
        assert_eq!(
            reading_detail(&reading(3, 5, true, false)),
            "3/5",
            "waiting between later pieces keeps the count"
        );
        assert_eq!(reading_detail(&reading(1, 1, false, true)), "");
        assert_eq!(reading_detail(&reading(2, 5, false, true)), "2/5");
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
        let text = |p: Phase| describe(&p, Color32::BLUE).map(|d| d.0);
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
        assert_eq!(role_badge(Role::Dictation).0, "Dictate");
        assert_eq!(role_badge(Role::Translate).0, "Translate");
        assert_eq!(role_badge(Role::Ask).0, "Ask");
        assert_eq!(role_badge(Role::VoiceCommand).0, "Command");
        assert_eq!(role_badge(Role::Polish).0, "Polish");
        assert_eq!(
            phase_role(&Phase::Recording {
                role: Role::VoiceCommand,
                since: now
            }),
            Some(Role::VoiceCommand)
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

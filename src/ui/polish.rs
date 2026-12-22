//! The Polish window: before/after comparison, word-level diff, quick tone
//! chips, custom refinement instructions, and one-click Replace into the
//! focused app.

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Margin, RichText, Stroke, TextFormat, Ui, text::LayoutJob};

use super::languages;
use super::theme::{self, ERROR, OK, Tint};
use super::widgets::{self, HintPart};
use crate::engine::{Command, Phase, PolishSession, Role, Status};
use crate::{i18n, output};

pub const SIZE: [f32; 2] = [780.0, 560.0];
pub const MIN_SIZE: [f32; 2] = [560.0, 420.0];
const COPIED_SHOWN: Duration = Duration::from_millis(1500);
/// Cap for word-level LCS so huge pasted documents stay instant (falls back to line diff).
const MAX_LCS_TOKENS: usize = 1_200;

/// Settings hints the Polish window displays.
pub struct Hints {
    pub hotkey: String,
    pub translate_to: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ViewMode {
    #[default]
    Compare,
    Changes,
}

#[derive(Default)]
pub struct PolishState {
    pub open: bool,
    pub seen_seq: u64,
    pub focus: bool,
    /// Session id and revision count synced into `draft`.
    synced_session: u64,
    synced_revisions: usize,
    /// Which revision index is currently selected (0-based).
    active_revision: usize,
    /// Editable polished text (synced from the active revision, editable by hand).
    draft: String,
    /// Free-text original input used when the window is opened manually without a selection.
    manual_input: String,
    /// Follow-up refinement instruction typed by the user. Kept intact until a
    /// refinement succeeds so a timeout or error never loses what was typed.
    instruction: String,
    /// Last refinement instruction sent (from input or a quick chip), for Retry.
    last_request: Option<String>,
    mode: ViewMode,
    copied_at: Option<Instant>,
    copy_error: Option<String>,
}

impl PolishState {
    pub fn reopen(&mut self, seq: u64) {
        self.open = true;
        self.seen_seq = seq;
        self.focus = true;
        self.copied_at = None;
        self.copy_error = None;
    }

    pub fn open_empty(&mut self) {
        self.open = true;
        self.focus = true;
        self.copied_at = None;
        self.copy_error = None;
    }

    pub fn closed(&mut self) {
        self.open = false;
        self.synced_session = 0;
        self.synced_revisions = 0;
        self.active_revision = 0;
        self.draft.clear();
        self.manual_input.clear();
        self.instruction.clear();
        self.last_request = None;
        self.mode = ViewMode::Compare;
        self.copied_at = None;
        self.copy_error = None;
    }

    fn sync(&mut self, session: &PolishSession) {
        if self.synced_session != session.id {
            self.synced_session = session.id;
            self.synced_revisions = session.revisions.len();
            self.active_revision = session.revisions.len().saturating_sub(1);
            self.draft = session
                .revisions
                .get(self.active_revision)
                .map(|r| r.text.clone())
                .unwrap_or_default();
            self.instruction.clear();
            self.last_request = None;
            self.copied_at = None;
            self.copy_error = None;
        } else if self.synced_revisions != session.revisions.len() {
            let grew = session.revisions.len() > self.synced_revisions;
            self.synced_revisions = session.revisions.len();
            self.active_revision = session.revisions.len().saturating_sub(1);
            self.draft = session
                .revisions
                .get(self.active_revision)
                .map(|r| r.text.clone())
                .unwrap_or_default();
            if grew {
                self.instruction.clear();
                self.last_request = None;
            }
        }
    }

    fn select_revision(&mut self, session: &PolishSession, index: usize) {
        if let Some(rev) = session.revisions.get(index) {
            self.active_revision = index;
            self.draft = rev.text.clone();
        }
    }

    fn is_edited(&self, session: &PolishSession) -> bool {
        session
            .revisions
            .get(self.active_revision)
            .is_some_and(|r| r.text != self.draft)
    }
}

/// Draws the Polish window. Returns commands for the engine and whether the
/// window should close.
pub fn show(
    ui: &mut Ui,
    state: &mut PolishState,
    status: &Status,
    hints: &Hints,
) -> (Vec<Command>, bool) {
    let ctx = ui.ctx().clone();
    let mut commands = Vec::new();
    let mut close = super::close_requested(ui);
    let dark = theme::is_dark(ui);
    let fill = Color32::TRANSPARENT;

    if std::mem::take(&mut state.focus) {
        super::focus::activate(&ctx, super::polish_title());
    }

    let session = status.polish.as_ref();
    if let Some(session) = session {
        state.sync(session);
    }
    let busy = session.is_some_and(|s| s.pending.is_some());
    let recording_voice = matches!(
        status.phase,
        Phase::Recording {
            role: Role::VoiceEdit,
            ..
        }
    );
    let has_draft = session.is_some() && !state.draft.trim().is_empty();
    let reading = status.reading.is_some();

    let input_focused = ctx.memory(|m| m.focused().is_some());
    if ui.input(|i| i.key_pressed(egui::Key::Escape))
        && (!input_focused || state.instruction.is_empty())
    {
        close = true;
    }

    // Ctrl+Enter (or Cmd+Enter) applies the polished draft right away.
    let apply_shortcut = ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
    if apply_shortcut && !busy {
        if let Some(session) = session {
            if !state.draft.trim().is_empty() {
                commands.push(Command::PolishApply {
                    text: state.draft.clone(),
                    replace: true,
                });
                let _ = session;
                close = true;
            }
        } else if !state.manual_input.trim().is_empty() {
            commands.push(Command::PolishStart {
                text: state.manual_input.clone(),
                from_selection: false,
            });
        }
    }

    // Unified floating overlay shell: draggable header carries Compare/Changes
    // and revision pills beside the close button.
    widgets::overlay_shell(ui, |ui| {
        close |= widgets::overlay_header(ui, i18n::t("overlays.polish.title"), |ui| {
            if has_draft {
                if mode_pill(
                    ui,
                    i18n::t("overlays.polish.changes"),
                    state.mode == ViewMode::Changes,
                    dark,
                )
                .on_hover_text(i18n::t("overlays.polish.changes_tip"))
                .clicked()
                {
                    state.mode = ViewMode::Changes;
                }
                if mode_pill(
                    ui,
                    i18n::t("overlays.polish.compare"),
                    state.mode == ViewMode::Compare,
                    dark,
                )
                .on_hover_text(i18n::t("overlays.polish.compare_tip"))
                .clicked()
                {
                    state.mode = ViewMode::Compare;
                }
            }
            if let Some(session) = session
                && session.revisions.len() > 1
            {
                for (idx, rev) in session.revisions.iter().enumerate().rev() {
                    let active = idx == state.active_revision;
                    let label = format!("v{}", idx + 1);
                    let tip = rev
                        .instruction
                        .as_deref()
                        .unwrap_or(i18n::t("overlays.polish.initial_polish"))
                        .to_string();
                    if mode_pill(ui, &label, active, dark)
                        .on_hover_text(tip)
                        .clicked()
                    {
                        state.select_revision(session, idx);
                    }
                }
            }
            if !state.draft.is_empty()
                && let Some(pending) = session.and_then(|s| s.pending.as_deref())
            {
                ui.label(RichText::new(pending).small().color(theme::muted(ui)));
                ui.add(egui::Spinner::new().size(14.0));
            }
        });
        // Bottom bar: refinement chips + instruction input + primary action buttons.
        egui::Panel::bottom("polish-footer")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(fill)
                    .inner_margin(Margin::symmetric(18, 12)),
            )
            .show(ui, |ui| {
                if let Some(session) = session {
                    refinement_bar(
                        ui,
                        state,
                        session,
                        hints,
                        busy,
                        recording_voice,
                        &mut commands,
                    );
                    ui.add_space(10.0);
                }
                ui.horizontal(|ui| {
                    if let Some(session) = session {
                        let primary_label = if session.from_selection {
                            i18n::t("overlays.polish.replace")
                        } else {
                            i18n::t("overlays.polish.insert")
                        };
                        let apply_keys =
                            super::shortcut_text(&[super::CMD_LABEL, super::ENTER_LABEL]);
                        let primary_tip = if session.from_selection {
                            i18n::tf("overlays.polish.replace_tip", &[("keys", &apply_keys)])
                        } else {
                            i18n::tf("overlays.polish.insert_tip", &[("keys", &apply_keys)])
                        };
                        if ui
                            .add_enabled_ui(!busy && has_draft, |ui| {
                                widgets::icon_primary_button(
                                    ui,
                                    widgets::Icon::Check,
                                    primary_label,
                                )
                            })
                            .inner
                            .on_hover_text(primary_tip)
                            .clicked()
                        {
                            commands.push(Command::PolishApply {
                                text: state.draft.clone(),
                                replace: true,
                            });
                            close = true;
                        }
                        if ui
                            .add_enabled_ui(!busy && has_draft, |ui| {
                                widgets::icon_button_labeled(
                                    ui,
                                    widgets::Icon::Copy,
                                    i18n::t("common.actions.copy"),
                                )
                            })
                            .inner
                            .clicked()
                        {
                            match output::copy_text(&state.draft) {
                                Ok(()) => {
                                    state.copied_at = Some(Instant::now());
                                    state.copy_error = None;
                                    commands.push(Command::PolishApply {
                                        text: state.draft.clone(),
                                        replace: false,
                                    });
                                }
                                Err(e) => state.copy_error = Some(e),
                            }
                        }
                        if has_draft {
                            let (icon, read_label) = if reading {
                                (widgets::Icon::Stop, i18n::t("common.actions.stop"))
                            } else {
                                (widgets::Icon::Speaker, i18n::t("common.actions.read_aloud"))
                            };
                            if widgets::icon_button_labeled(ui, icon, read_label).clicked() {
                                commands.push(if reading {
                                    Command::StopReading
                                } else {
                                    Command::Read(state.draft.clone())
                                });
                            }
                        }
                    } else {
                        let can_start = !state.manual_input.trim().is_empty();
                        let polish_keys =
                            super::shortcut_text(&[super::CMD_LABEL, super::ENTER_LABEL]);
                        if ui
                            .add_enabled_ui(can_start, |ui| {
                                widgets::icon_primary_button(
                                    ui,
                                    widgets::Icon::Sparkle,
                                    i18n::t("overlays.polish.title"),
                                )
                            })
                            .inner
                            .on_hover_text(i18n::tf(
                                "overlays.polish.polish_tip",
                                &[("keys", &polish_keys)],
                            ))
                            .clicked()
                        {
                            commands.push(Command::PolishStart {
                                text: state.manual_input.clone(),
                                from_selection: false,
                            });
                        }
                    }
                    if let Some(at) = state.copied_at {
                        if at.elapsed() < COPIED_SHOWN {
                            ui.colored_label(OK, i18n::t("common.actions.copied"));
                            ui.ctx().request_repaint_after(COPIED_SHOWN);
                        } else {
                            state.copied_at = None;
                        }
                    }
                    if let Some(err) = &state.copy_error {
                        ui.colored_label(ERROR, err);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::icon_button_sized(
                            ui,
                            widgets::Icon::Close,
                            i18n::t("common.actions.cancel"),
                            80.0,
                        )
                        .clicked()
                        {
                            close = true;
                        }
                    });
                });
            });

        // Main content: empty prompt, side-by-side Before/After, or Changes diff.
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(fill)
                    .inner_margin(Margin::symmetric(18, 4)),
            )
            .show(ui, |ui| {
                if let Some(err) = session.and_then(|s| s.error.as_deref()) {
                    ui.horizontal(|ui| {
                        if !busy
                            && let Some(session) = session
                            && widgets::icon_button_labeled(
                                ui,
                                widgets::Icon::Refresh,
                                i18n::t("common.actions.retry"),
                            )
                            .clicked()
                        {
                            if session.revisions.is_empty() {
                                commands.push(Command::PolishStart {
                                    text: session.original.clone(),
                                    from_selection: session.from_selection,
                                });
                            } else {
                                let instruction = state
                                    .last_request
                                    .clone()
                                    .filter(|s| !s.trim().is_empty())
                                    .or_else(|| {
                                        let typed = state.instruction.trim();
                                        (!typed.is_empty()).then(|| typed.to_string())
                                    });
                                if let Some(instruction) = instruction {
                                    let edited =
                                        state.is_edited(session).then(|| state.draft.clone());
                                    commands.push(Command::PolishRefine {
                                        instruction,
                                        current_text: edited,
                                    });
                                }
                            }
                        }
                        ui.add(egui::Label::new(RichText::new(err).small().color(ERROR)).wrap());
                    });
                    ui.add_space(6.0);
                }
                match session {
                    None => empty_input(ui, state, hints, dark),
                    Some(session) => match state.mode {
                        ViewMode::Compare => compare_view(ui, state, session, busy, dark),
                        ViewMode::Changes => diff_view(ui, &session.original, &state.draft, dark),
                    },
                }
            });
    });

    (commands, close)
}

fn mode_pill(ui: &mut Ui, label: &str, active: bool, dark: bool) -> egui::Response {
    let accent = theme::accent(dark);
    let enabled = ui.is_enabled();
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        if active {
            let fill = accent.gamma_multiply(if dark { 0.20 } else { 0.14 });
            let hover_fill = accent.gamma_multiply(if dark { 0.28 } else { 0.20 });
            let stroke = Stroke::new(1.0, accent.gamma_multiply(0.55));
            w.inactive.weak_bg_fill = fill;
            w.inactive.bg_fill = fill;
            w.inactive.bg_stroke = stroke;
            w.hovered.weak_bg_fill = hover_fill;
            w.hovered.bg_fill = hover_fill;
            w.hovered.bg_stroke = Stroke::new(1.0, accent);
            w.active.weak_bg_fill = hover_fill;
            w.active.bg_fill = hover_fill;
            w.active.bg_stroke = Stroke::new(1.0, accent);
        } else {
            w.inactive.weak_bg_fill = Color32::TRANSPARENT;
            w.inactive.bg_fill = Color32::TRANSPARENT;
            w.inactive.bg_stroke = Stroke::new(1.0, theme::card_border(dark));
        }
        let text = if active {
            RichText::new(label).small().strong().color(accent)
        } else {
            RichText::new(label).small()
        };
        let resp = ui.add(
            egui::Button::new(text)
                .corner_radius(theme::RADIUS)
                .min_size(egui::vec2(0.0, 24.0)),
        );
        if enabled {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            resp
        }
    })
    .inner
}

fn refinement_bar(
    ui: &mut Ui,
    state: &mut PolishState,
    session: &PolishSession,
    hints: &Hints,
    busy: bool,
    recording_voice: bool,
    commands: &mut Vec<Command>,
) {
    let can_refine = !busy && !recording_voice && !session.revisions.is_empty();
    let edited = state.is_edited(session).then(|| state.draft.clone());

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        let presets: [(&str, &str); 4] = [
            (
                i18n::t("overlays.polish.chips.shorter"),
                "Make it more concise while keeping all key points.",
            ),
            (
                i18n::t("overlays.polish.chips.friendlier"),
                "Make the tone warmer and friendlier.",
            ),
            (
                i18n::t("overlays.polish.chips.more_formal"),
                "Make the tone more professional and formal.",
            ),
            (
                i18n::t("overlays.polish.chips.simpler"),
                "Use simpler, clearer wording.",
            ),
        ];
        for (label, prompt) in presets {
            if ui
                .add_enabled_ui(can_refine, |ui| widgets::chip_button(ui, label))
                .inner
                .clicked()
            {
                state.last_request = Some(prompt.to_string());
                commands.push(Command::PolishRefine {
                    instruction: prompt.to_string(),
                    current_text: edited.clone(),
                });
            }
        }
        let target = hints.translate_to.trim();
        if !target.is_empty() {
            let target_display = languages::display_name_for_english_name(target);
            if ui
                .add_enabled_ui(can_refine, |ui| {
                    widgets::chip_button(
                        ui,
                        &i18n::tf(
                            "overlays.polish.chips.translate",
                            &[("target", &target_display)],
                        ),
                    )
                })
                .inner
                .clicked()
            {
                let instruction = format!(
                    "Translate into {target} while keeping the same tone, meaning, and formatting."
                );
                state.last_request = Some(instruction.clone());
                commands.push(Command::PolishRefine {
                    instruction,
                    current_text: edited.clone(),
                });
            }
        }
    });

    ui.add_space(8.0);
    let mut submit = false;
    ui.horizontal(|ui| {
        let update_label = i18n::t("overlays.polish.update");
        let btn_w = if busy {
            72.0
        } else {
            (ui.painter()
                .layout_no_wrap(
                    update_label.to_string(),
                    egui::FontId::proportional(13.0),
                    ui.visuals().text_color(),
                )
                .size()
                .x
                + 24.0)
                .max(72.0)
        };
        let mic_w = theme::CONTROL_HEIGHT;
        let field_w = (ui.available_width() - btn_w - mic_w - 16.0).max(120.0);
        let response = ui.add_enabled(
            can_refine,
            egui::TextEdit::singleline(&mut state.instruction)
                .hint_text(i18n::t("overlays.polish.instruction_hint"))
                .margin(Margin::symmetric(8, 5))
                .desired_width(field_w),
        );
        let mic_tip = if recording_voice {
            i18n::t("overlays.polish.mic_stop_tip")
        } else {
            i18n::t("overlays.polish.mic_start_tip")
        };
        if widgets::mic_icon_button(ui, can_refine, recording_voice)
            .on_hover_text(mic_tip)
            .clicked()
        {
            commands.push(Command::PolishVoiceRefine {
                current_text: edited.clone(),
            });
        }
        if busy {
            if widgets::icon_button_sized(
                ui,
                widgets::Icon::Stop,
                i18n::t("common.actions.stop"),
                btn_w,
            )
            .clicked()
            {
                commands.push(Command::Cancel);
            }
        } else {
            let can_send = can_refine && !state.instruction.trim().is_empty();
            if ui
                .add_enabled(
                    can_send,
                    egui::Button::new(update_label)
                        .min_size(egui::vec2(btn_w, theme::CONTROL_HEIGHT)),
                )
                .clicked()
            {
                submit = true;
            }
        }
        if response.lost_focus()
            && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.command)
            && can_refine
            && !state.instruction.trim().is_empty()
        {
            submit = true;
        }
    });

    if submit {
        let instruction = state.instruction.trim().to_string();
        state.last_request = Some(instruction.clone());
        commands.push(Command::PolishRefine {
            instruction,
            current_text: edited,
        });
    }
}

fn empty_input(ui: &mut Ui, state: &mut PolishState, hints: &Hints, dark: bool) {
    if hints.hotkey.is_empty() {
        ui.label(
            RichText::new(i18n::t("overlays.polish.empty_no_hotkey"))
                .small()
                .color(theme::muted(ui)),
        );
    } else {
        widgets::hint_wrapped(
            ui,
            &[
                HintPart::Text(i18n::t("overlays.polish.empty_hint_before")),
                HintPart::Hotkey(&hints.hotkey),
                HintPart::Text(i18n::t("overlays.polish.empty_hint_after")),
            ],
        );
    }
    ui.add_space(8.0);
    let size = egui::vec2(ui.available_width(), ui.available_height().max(120.0));
    ui.push_id("polish-empty", |ui| {
        widgets::card_shell(ui, size, dark, |ui| {
            widgets::scroll_pane(ui, Margin::symmetric(14, 10), None, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut state.manual_input)
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY)
                        .desired_rows(8)
                        .hint_text(i18n::t("overlays.polish.manual_input_hint")),
                );
            });
        });
    });
}

fn compare_view(
    ui: &mut Ui,
    state: &mut PolishState,
    session: &PolishSession,
    busy: bool,
    dark: bool,
) {
    let gap = 12.0;
    let total_w = ui.available_width();
    let total_h = ui.available_height().max(160.0);
    let col_w = ((total_w - gap) / 2.0).max(160.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        // Left: Before (original selected text).
        ui.push_id("polish-before", |ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(col_w, total_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(i18n::t("overlays.polish.before"))
                                .small()
                                .strong()
                                .color(theme::muted(ui)),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(word_count_label(&session.original))
                                    .small()
                                    .color(theme::muted(ui)),
                            );
                        });
                    });
                    ui.add_space(4.0);
                    let card_size = egui::vec2(col_w, ui.available_height().max(100.0));
                    widgets::card_shell(ui, card_size, dark, |ui| {
                        widgets::scroll_pane(ui, Margin::symmetric(14, 10), None, |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(&session.original).size(14.5))
                                    .wrap()
                                    .selectable(true),
                            );
                        });
                    });
                },
            );
        });

        // Right: After (editable polished text).
        ui.push_id("polish-after", |ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(col_w, total_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    let edited = state.is_edited(session);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(i18n::t("overlays.polish.after"))
                                .small()
                                .strong()
                                .color(theme::accent(dark)),
                        );
                        if !busy && edited {
                            ui.label(
                                RichText::new(i18n::t("overlays.polish.edited"))
                                    .small()
                                    .color(theme::muted(ui)),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !state.draft.trim().is_empty() {
                                ui.label(
                                    RichText::new(word_count_label(&state.draft))
                                        .small()
                                        .color(theme::muted(ui)),
                                );
                            }
                            if edited && widgets::quiet_button(ui, i18n::t("common.actions.reset"))
                            {
                                state.select_revision(session, state.active_revision);
                            }
                        });
                    });
                    ui.add_space(4.0);
                    let card_size = egui::vec2(col_w, ui.available_height().max(100.0));
                    widgets::card_shell(ui, card_size, dark, |ui| {
                        widgets::scroll_pane(ui, Margin::symmetric(14, 10), None, |ui| {
                            if busy && state.draft.is_empty() {
                                ui.horizontal(|ui| {
                                    ui.add(egui::Spinner::new().size(15.0));
                                    ui.label(
                                        RichText::new(i18n::t("overlays.pill.working.polishing"))
                                            .size(14.5)
                                            .color(theme::muted(ui)),
                                    );
                                });
                            } else {
                                ui.add_enabled(
                                    !busy,
                                    egui::TextEdit::multiline(&mut state.draft)
                                        .frame(egui::Frame::NONE)
                                        .font(egui::FontId::proportional(14.5))
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(8),
                                );
                            }
                        });
                    });
                },
            );
        });
    });
}

fn diff_view(ui: &mut Ui, before: &str, after: &str, dark: bool) {
    let removed_color = theme::tint(Tint::Rose, dark);
    let added_color = theme::tint(Tint::Green, dark);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(i18n::t("overlays.polish.changes"))
                .small()
                .strong()
                .color(theme::muted(ui)),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(i18n::t("overlays.polish.added"))
                    .small()
                    .color(added_color),
            );
            ui.label(RichText::new("·").small().color(theme::muted(ui)));
            ui.label(
                RichText::new(i18n::t("overlays.polish.removed"))
                    .small()
                    .strikethrough()
                    .color(removed_color),
            );
        });
    });
    ui.add_space(4.0);
    let size = egui::vec2(ui.available_width(), ui.available_height().max(120.0));
    ui.push_id("polish-diff", |ui| {
        widgets::card_shell(ui, size, dark, |ui| {
            widgets::scroll_pane(ui, Margin::symmetric(14, 10), None, |ui| {
                let job = diff_layout(ui, before, after, dark);
                ui.add(egui::Label::new(job).wrap().selectable(true));
            });
        });
    });
}

fn word_count_label(text: &str) -> String {
    let count = text.split_whitespace().count() as u64;
    i18n::tp("overlays.common.word_count", count, &[])
}

// ---------------------------------------------------------------- word diff

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffKind {
    Same,
    Removed,
    Added,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSpan {
    pub kind: DiffKind,
    pub text: String,
}

/// Splits `text` into alternating non-whitespace words and whitespace runs so
/// reassembling spans reproduces exact original spacing and line breaks.
fn tokenize(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut in_ws = None;
    for (idx, ch) in text.char_indices() {
        let ws = ch.is_whitespace();
        if let Some(prev) = in_ws
            && prev != ws
        {
            tokens.push(&text[start..idx]);
            start = idx;
        }
        in_ws = Some(ws);
    }
    if start < text.len() {
        tokens.push(&text[start..]);
    }
    tokens
}

/// Computes a concise word-level diff between `before` and `after`, merging
/// adjacent spans of the same kind.
pub fn word_diff(before: &str, after: &str) -> Vec<DiffSpan> {
    if before == after {
        return if before.is_empty() {
            Vec::new()
        } else {
            vec![DiffSpan {
                kind: DiffKind::Same,
                text: before.to_string(),
            }]
        };
    }
    let a = tokenize(before);
    let b = tokenize(after);
    if a.len() + b.len() > MAX_LCS_TOKENS {
        return line_diff(before, after);
    }
    lcs_diff(&a, &b)
}

fn line_diff(before: &str, after: &str) -> Vec<DiffSpan> {
    let a: Vec<&str> = before.split_inclusive('\n').collect();
    let b: Vec<&str> = after.split_inclusive('\n').collect();
    if a.len() + b.len() > MAX_LCS_TOKENS {
        return vec![
            DiffSpan {
                kind: DiffKind::Removed,
                text: before.to_string(),
            },
            DiffSpan {
                kind: DiffKind::Added,
                text: after.to_string(),
            },
        ];
    }
    lcs_diff(&a, &b)
}

fn lcs_diff(a: &[&str], b: &[&str]) -> Vec<DiffSpan> {
    let m = a.len();
    let n = b.len();
    let stride = n + 1;
    let mut dp = vec![0u32; (m + 1) * stride];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * stride + j] = if a[i] == b[j] {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }
    let mut raw = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < m && j < n {
        if a[i] == b[j] {
            raw.push((DiffKind::Same, a[i]));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            raw.push((DiffKind::Removed, a[i]));
            i += 1;
        } else {
            raw.push((DiffKind::Added, b[j]));
            j += 1;
        }
    }
    while i < m {
        raw.push((DiffKind::Removed, a[i]));
        i += 1;
    }
    while j < n {
        raw.push((DiffKind::Added, b[j]));
        j += 1;
    }

    let mut merged: Vec<DiffSpan> = Vec::new();
    for (kind, piece) in raw {
        if let Some(last) = merged.last_mut()
            && last.kind == kind
        {
            last.text.push_str(piece);
        } else {
            merged.push(DiffSpan {
                kind,
                text: piece.to_string(),
            });
        }
    }
    merged
}

fn diff_layout(ui: &Ui, before: &str, after: &str, dark: bool) -> LayoutJob {
    let font = egui::FontId::proportional(14.5);
    let base_color = ui.visuals().text_color();
    let removed_fg = theme::tint(Tint::Rose, dark);
    let removed_bg = removed_fg.gamma_multiply(if dark { 0.22 } else { 0.14 });
    let added_fg = theme::tint(Tint::Green, dark);
    let added_bg = added_fg.gamma_multiply(if dark { 0.22 } else { 0.14 });

    let mut job = LayoutJob::default();
    for span in word_diff(before, after) {
        let format = match span.kind {
            DiffKind::Same => TextFormat::simple(font.clone(), base_color),
            DiffKind::Removed => TextFormat {
                font_id: font.clone(),
                color: removed_fg,
                background: removed_bg,
                strikethrough: Stroke::new(1.0, removed_fg),
                ..Default::default()
            },
            DiffKind::Added => TextFormat {
                font_id: font.clone(),
                color: added_fg,
                background: added_bg,
                ..Default::default()
            },
        };
        job.append(&span.text, 0.0, format);
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_diff_highlights_changes_and_preserves_text() {
        let spans = word_diff("i wil be late today", "I will be late today.");
        let rebuilt_before: String = spans
            .iter()
            .filter(|s| s.kind != DiffKind::Added)
            .map(|s| s.text.as_str())
            .collect();
        let rebuilt_after: String = spans
            .iter()
            .filter(|s| s.kind != DiffKind::Removed)
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(rebuilt_before, "i wil be late today");
        assert_eq!(rebuilt_after, "I will be late today.");
        assert!(spans.iter().any(|s| s.kind == DiffKind::Removed));
        assert!(spans.iter().any(|s| s.kind == DiffKind::Added));
        assert!(
            spans
                .iter()
                .any(|s| s.kind == DiffKind::Same && s.text.contains("be late"))
        );
    }

    #[test]
    fn identical_text_produces_a_single_unchanged_span() {
        assert_eq!(
            word_diff("All good.", "All good."),
            vec![DiffSpan {
                kind: DiffKind::Same,
                text: "All good.".into(),
            }]
        );
        assert!(word_diff("", "").is_empty());
    }

    #[test]
    fn typed_instruction_stays_on_error_and_clears_on_new_revision() {
        use crate::engine::PolishRevision;
        let mut state = PolishState::default();
        let mut session = PolishSession {
            id: 1,
            original: "hi".into(),
            revisions: vec![PolishRevision {
                instruction: None,
                text: "Hi!".into(),
            }],
            pending: None,
            error: None,
            from_selection: true,
            llm_model: None,
            llm_ms: 0,
            last_recorded: None,
        };
        state.sync(&session);
        state.instruction = "mention I am 10 min late".into();
        state.last_request = Some(state.instruction.clone());

        // Timeout / error does not add a revision: typed instruction stays intact.
        session.error = Some("timed out".into());
        state.sync(&session);
        assert_eq!(state.instruction, "mention I am 10 min late");
        assert_eq!(
            state.last_request.as_deref(),
            Some("mention I am 10 min late")
        );

        // Once retry succeeds and appends a revision, the instruction clears cleanly.
        session.error = None;
        session.revisions.push(PolishRevision {
            instruction: Some("mention I am 10 min late".into()),
            text: "Hi! I'll be 10 minutes late.".into(),
        });
        state.sync(&session);
        assert!(state.instruction.is_empty());
        assert!(state.last_request.is_none());
        assert_eq!(state.draft, "Hi! I'll be 10 minutes late.");
    }
}

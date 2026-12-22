//! The image window: the picture, what was read from it, and follow-ups.
//!
//! A picture arrives from the capture hotkey, Ctrl+V, a dropped file, or Open.
//! The engine owns the picture and the conversation (`Status::image`); this
//! window shows them and sends requests. Decoding a pasted or opened image runs
//! on a worker thread so a large file never stalls the frame.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Margin, RichText, Ui};

use super::languages;
use super::task::Task;
use super::theme::{self, ERROR, OK, Tint};
use super::widgets::{self, HintPart};
use crate::engine::{Command, ImageSession, ImageTurn, Phase, Role, Status};
use crate::hotkeys;
use crate::llm::{ImageRequest, ReplyKind};
use crate::picture::{self, Picture};
use crate::{audio_file, i18n, output, pick};

pub const SIZE: [f32; 2] = [760.0, 680.0];
const COPIED_SHOWN: Duration = Duration::from_millis(1500);
/// The picture's height in the window until it is clicked to show in full.
const PREVIEW_HEIGHT: f32 = 240.0;

/// What the window needs from the settings.
pub struct Hints {
    pub ask_hotkey: String,
    pub capture_hotkey: String,
    pub capture_full_hotkey: String,
    pub translate_to: String,
}

#[derive(Default)]
pub struct ImageState {
    pub open: bool,
    pub seen_seq: u64,
    /// The window should take focus on its next frame.
    pub focus: bool,
    /// The preview texture and the session it belongs to.
    preview: Option<(u64, egui::TextureHandle)>,
    expanded: bool,
    question: String,
    loading: Task<Result<Option<Picture>, String>>,
    picking: Task<Result<Option<PathBuf>, String>>,
    /// A problem with getting a picture in, which the engine never sees.
    error: Option<String>,
    copied: Option<(usize, Instant)>,
    /// Session id and turn count already shown, so new turns scroll into view
    /// once and typed questions stay intact until a turn actually succeeds.
    synced_session: u64,
    shown_turns: usize,
    /// Something is being read aloud, so the cards offer Stop.
    reading: bool,
    /// An audio file that arrived here; the Transcribe window takes it instead.
    audio: Option<PathBuf>,
}

impl ImageState {
    /// Opens the window (a new picture, the tray, or Settings) and brings it forward.
    pub fn reopen(&mut self, seq: u64) {
        self.open = true;
        self.seen_seq = seq;
        self.focus = true;
        self.error = None;
    }

    /// Forgets what belonged to the closed window.
    pub fn closed(&mut self) {
        self.open = false;
        self.preview = None;
        self.expanded = false;
        self.question.clear();
        self.error = None;
        self.copied = None;
        self.synced_session = 0;
        self.shown_turns = 0;
        self.audio = None;
    }

    /// Syncs `synced_session` and `shown_turns` with `session`. Returns true
    /// when a new turn arrived, and clears any typed question once a turn
    /// succeeds (or when switching to a new image) so errors never erase input.
    fn sync_session(&mut self, session_id: u64, turns: usize) -> bool {
        if self.synced_session != session_id {
            self.synced_session = session_id;
            self.shown_turns = turns;
            self.question.clear();
            self.copied = None;
            return turns > 0;
        }
        let grew = turns > self.shown_turns;
        if grew {
            self.shown_turns = turns;
            self.question.clear();
        }
        grew
    }

    /// The audio file that arrived in this window, for the Transcribe window.
    pub fn take_audio(&mut self) -> Option<PathBuf> {
        self.audio.take()
    }

    fn load(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce() -> Result<Option<Picture>, String> + Send + 'static,
    ) {
        self.error = None;
        self.loading.spawn(ctx, work);
    }
}

/// Draws the window. Returns the commands for the engine and whether the window
/// should close (Escape, Close, the window's close button, or Insert).
pub fn show(
    ui: &mut Ui,
    state: &mut ImageState,
    status: &Status,
    hints: &Hints,
) -> (Vec<Command>, bool) {
    let ctx = ui.ctx().clone();
    let mut commands = Vec::new();
    let mut close = super::close_requested(ui);
    state.reading = status.reading.is_some();
    let input_focused = ctx.memory(|m| m.focused().is_some());
    if ui.input(|i| i.key_pressed(egui::Key::Escape))
        && (!input_focused || state.question.is_empty())
    {
        close = true;
    }
    if std::mem::take(&mut state.focus) {
        super::focus::activate(&ctx, super::image_title());
    }

    take_input(&ctx, state, input_focused);
    if let Some(result) = state
        .picking
        .poll_or(|| Err(i18n::t("overlays.common.file_dialog_stopped").into()))
    {
        match result {
            Ok(Some(path)) if audio_file::is_audio_path(&path) => state.audio = Some(path),
            Ok(Some(path)) => state.load(&ctx, move || picture::from_path(&path).map(Some)),
            Ok(None) => {}
            Err(e) => state.error = Some(e),
        }
    }
    if let Some(result) = state
        .loading
        .poll_or(|| Err(i18n::t("overlays.image.read_error").into()))
    {
        match result {
            Ok(Some(picture)) => commands.push(Command::ImageNew(Arc::new(picture))),
            Ok(None) => state.error = Some(i18n::t("overlays.image.clipboard_no_image").into()),
            Err(e) => state.error = Some(e),
        }
    }

    let busy = !status.phase.is_idle();
    let session = status.image.as_ref();
    let dark = theme::is_dark(ui);
    let fill = Color32::TRANSPARENT;
    let header_title = match session {
        Some(s) => i18n::tf(
            "overlays.image.title_size",
            &[
                ("width", &s.picture.source_width.to_string()),
                ("height", &s.picture.source_height.to_string()),
            ],
        ),
        None => i18n::t("overlays.image.title_empty").to_string(),
    };

    widgets::overlay_shell(ui, |ui| {
        close |= widgets::overlay_header(ui, &header_title, |ui| {
            let loading = state.loading.running() || state.picking.running();
            if ui
                .add_enabled_ui(!loading, |ui| {
                    widgets::icon_button_labeled(
                        ui,
                        widgets::Icon::Folder,
                        i18n::t("overlays.common.open_ellipsis"),
                    )
                })
                .inner
                .clicked()
            {
                state.error = None;
                state.picking.spawn(&ctx, pick::image_file);
            }
            if ui
                .add_enabled_ui(!loading, |ui| {
                    widgets::icon_button_labeled(
                        ui,
                        widgets::Icon::Paste,
                        i18n::t("overlays.common.paste"),
                    )
                })
                .inner
                .on_hover_text(super::shortcut_text(&[super::CMD_LABEL, "V"]))
                .clicked()
            {
                state.load(&ctx, picture::from_clipboard);
            }
            let full_label = hotkeys::label(&hints.capture_full_hotkey);
            let capture_full = ui
                .add_enabled_ui(!busy, |ui| {
                    widgets::icon_button_labeled(
                        ui,
                        widgets::Icon::Camera,
                        i18n::t("overlays.image.full_screen"),
                    )
                })
                .inner
                .on_hover_text(if full_label.is_empty() {
                    i18n::t("overlays.image.full_screen_tip").to_string()
                } else {
                    i18n::tf(
                        "overlays.image.full_screen_tip_key",
                        &[("keys", &full_label)],
                    )
                });
            if capture_full.clicked() {
                commands.push(Command::Toggle(Role::ImageFull));
            }
            let area_label = hotkeys::label(&hints.capture_hotkey);
            let capture = ui
                .add_enabled_ui(!busy, |ui| {
                    widgets::icon_button_labeled(
                        ui,
                        widgets::Icon::Camera,
                        i18n::t("overlays.image.capture_area"),
                    )
                })
                .inner
                .on_hover_text(if area_label.is_empty() {
                    i18n::t("overlays.image.capture_area_tip").to_string()
                } else {
                    i18n::tf(
                        "overlays.image.capture_area_tip_key",
                        &[("keys", &area_label)],
                    )
                });
            if capture.clicked() {
                commands.push(Command::Toggle(Role::Image));
            }
            if loading {
                ui.label(RichText::new(i18n::t("overlays.image.loading")).color(theme::muted(ui)));
                ui.add(egui::Spinner::new().size(13.0));
            }
        });
        if let Some(error) = &state.error {
            egui::Panel::top("image-error")
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .fill(fill)
                        .inner_margin(Margin::symmetric(18, 6)),
                )
                .show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(error).color(ERROR)).wrap());
                });
        }

        if let Some(session) = session {
            let new_turn = state.sync_session(session.id, session.turns.len());
            egui::Panel::bottom("image-actions")
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .fill(fill)
                        .inner_margin(Margin::symmetric(18, 12)),
                )
                .show(ui, |ui| {
                    let recording_ask = matches!(
                        status.phase,
                        crate::engine::Phase::Recording {
                            role: crate::engine::Role::Ask,
                            ..
                        }
                    );
                    let (request, speak_clicked, close_clicked) =
                        action_bar(ui, state, busy, recording_ask, hints);
                    commands.extend(request.map(Command::ImageAsk));
                    if speak_clicked {
                        commands.push(Command::Toggle(crate::engine::Role::Ask));
                    }
                    close |= close_clicked;
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(fill).inner_margin(Margin::ZERO))
                .show(ui, |ui| {
                    if let Some(command) =
                        conversation(ui, state, session, status, new_turn, dark, &mut close)
                    {
                        commands.push(command);
                    }
                });
        } else {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(fill).inner_margin(Margin::ZERO))
                .show(ui, |ui| {
                    egui::Frame::new()
                        .inner_margin(Margin::symmetric(18, 12))
                        .show(ui, |ui| drop_zone(ui, state, &ctx, dark, hints));
                });
        }
    });

    (commands, close)
}

/// Pasted images, pasted file references, and dropped files.
fn take_input(ctx: &egui::Context, state: &mut ImageState, input_focused: bool) {
    let (pasted, text, dropped) = ctx.input(|i| {
        let mut pasted = None;
        let mut text = None;
        for event in &i.events {
            match event {
                egui::Event::PasteImage(image) => pasted = Some(Arc::clone(image)),
                egui::Event::Paste(t) if !input_focused => text = Some(t.clone()),
                _ => {}
            }
        }
        let dropped = i.raw.dropped_files.first().map(|f| f.path().to_path_buf());
        (pasted, text, dropped)
    });
    if let Some(image) = pasted {
        let [width, height] = image.resolution();
        let rgba: Vec<u8> = image
            .pixels()
            .iter()
            .flat_map(|c| c.to_srgba_unmultiplied())
            .collect();
        state.load(ctx, move || {
            picture::from_rgba(width as u32, height as u32, rgba).map(Some)
        });
    } else if let Some(path) = text.as_deref().and_then(pick::path_from_text) {
        if audio_file::is_audio_path(&path) {
            state.audio = Some(path);
        } else if picture::is_image_path(&path) {
            state.load(ctx, move || picture::from_path(&path).map(Some));
        }
    } else if text.is_some() {
        // On macOS, copying a file in Finder puts only its filename in plain
        // text while the actual file URL is in the clipboard file list.
        state.load(ctx, || {
            if let Some(path) = output::clipboard_file()
                && picture::is_image_path(&path)
            {
                return picture::from_path(&path).map(Some);
            }
            Err(i18n::t("overlays.image.clipboard_has_text").into())
        });
    }
    if let Some(path) = dropped {
        if audio_file::is_audio_path(&path) {
            state.audio = Some(path);
        } else {
            state.load(ctx, move || picture::from_path(&path).map(Some));
        }
    }
}

fn drop_zone(ui: &mut Ui, state: &mut ImageState, ctx: &egui::Context, dark: bool, hints: &Hints) {
    let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
    let border = if hovering {
        theme::accent(dark)
    } else {
        theme::card_border(dark)
    };
    egui::Frame::new()
        .fill(theme::card_fill(dark))
        .stroke(egui::Stroke::new(if hovering { 2.0 } else { 1.0 }, border))
        .corner_radius(theme::CARD_RADIUS)
        .inner_margin(Margin::same(24))
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() / 2.0 - 70.0).max(0.0));
                ui.label(
                    RichText::new(i18n::t("overlays.image.drop_title"))
                        .size(18.0)
                        .strong(),
                );
                ui.add_space(6.0);
                widgets::hint_centered(
                    ui,
                    &[
                        HintPart::Text(i18n::t("overlays.image.drop_before")),
                        HintPart::Keys(&[super::CMD_LABEL, "V"]),
                        HintPart::Text(i18n::t("overlays.image.drop_after")),
                    ],
                );
                let has_area = !hotkeys::parts(&hints.capture_hotkey).is_empty();
                let has_full = !hotkeys::parts(&hints.capture_full_hotkey).is_empty();
                if has_area || has_full {
                    ui.add_space(6.0);
                    match (has_area, has_full) {
                        (true, true) => widgets::hint_centered(
                            ui,
                            &[
                                HintPart::Hotkey(&hints.capture_hotkey),
                                HintPart::Text(i18n::t("overlays.image.hint_capture_area")),
                                HintPart::Sep,
                                HintPart::Hotkey(&hints.capture_full_hotkey),
                                HintPart::Text(i18n::t("overlays.image.hint_capture_full")),
                            ],
                        ),
                        (true, false) => widgets::hint_centered(
                            ui,
                            &[
                                HintPart::Hotkey(&hints.capture_hotkey),
                                HintPart::Text(i18n::t("overlays.image.hint_capture_anywhere")),
                            ],
                        ),
                        (false, true) => widgets::hint_centered(
                            ui,
                            &[
                                HintPart::Hotkey(&hints.capture_full_hotkey),
                                HintPart::Text(i18n::t("overlays.image.hint_capture_full")),
                            ],
                        ),
                        (false, false) => {}
                    }
                }
                if let Some(error) = &state.error {
                    ui.add_space(10.0);
                    ui.colored_label(ERROR, error);
                }
            });
        });
}

/// Quick actions, the question field, and Close (returned as the second value).
fn action_bar(
    ui: &mut Ui,
    state: &mut ImageState,
    busy: bool,
    recording_ask: bool,
    hints: &Hints,
) -> (Option<ImageRequest>, bool, bool) {
    let mut request = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        let actions = [
            (
                ImageRequest::Read,
                i18n::t("overlays.image.chips.read"),
                i18n::t("overlays.image.chips.read_tip"),
            ),
            (
                ImageRequest::Text,
                i18n::t("overlays.image.chips.text"),
                i18n::t("overlays.image.chips.text_tip"),
            ),
            (
                ImageRequest::Describe,
                i18n::t("overlays.image.chips.describe"),
                i18n::t("overlays.image.chips.describe_tip"),
            ),
            (
                ImageRequest::Translate(hints.translate_to.clone()),
                "",
                i18n::t("overlays.image.chips.translate_tip"),
            ),
        ];
        for (action, label, help) in actions {
            let label = match &action {
                ImageRequest::Translate(language) => {
                    let display = languages::display_name_for_english_name(language);
                    i18n::tf("overlays.common.translate_to", &[("language", &display)])
                }
                _ => label.to_string(),
            };
            if ui
                .add_enabled_ui(!busy, |ui| widgets::chip_button(ui, &label))
                .inner
                .on_hover_text(help)
                .clicked()
            {
                request = Some(action);
            }
        }
    });
    ui.add_space(8.0);
    let mut speak_clicked = false;
    ui.horizontal(|ui| {
        let ask_width = 64.0;
        let mic_width = theme::CONTROL_HEIGHT;
        let field = ui
            .add_enabled_ui(!busy && !recording_ask, |ui| {
                ui.add_sized(
                    [
                        (ui.available_width() - ask_width - mic_width - 16.0).max(120.0),
                        theme::CONTROL_HEIGHT,
                    ],
                    egui::TextEdit::singleline(&mut state.question)
                        .hint_text(i18n::t("overlays.image.question_hint"))
                        .margin(Margin::symmetric(8, 5)),
                )
            })
            .inner;
        let mic_tip = if recording_ask {
            i18n::t("overlays.image.mic_stop_tip")
        } else {
            i18n::t("overlays.image.mic_start_tip")
        };
        if widgets::mic_icon_button(ui, !busy, recording_ask)
            .on_hover_text(mic_tip)
            .clicked()
        {
            speak_clicked = true;
        }
        let submitted = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let ready = !busy && !recording_ask && !state.question.trim().is_empty();
        let clicked = ui
            .add_enabled_ui(ready, |ui| {
                widgets::primary_button_sized(
                    ui,
                    i18n::t("common.tray.ask"),
                    egui::vec2(ask_width, theme::CONTROL_HEIGHT),
                )
            })
            .inner
            .clicked();
        if ready && (submitted || clicked) {
            request = Some(ImageRequest::Question(state.question.trim().to_string()));
            field.request_focus();
        }
    });
    let mut close = false;
    ui.horizontal(|ui| {
        if hotkeys::parts(&hints.ask_hotkey).is_empty() {
            widgets::hint_line(
                ui,
                &[
                    HintPart::Keys(&[super::ENTER_LABEL]),
                    HintPart::Text(i18n::t("overlays.image.hint_asks")),
                    HintPart::Sep,
                    HintPart::Text(i18n::t("overlays.image.hint_follow_ups")),
                ],
            );
        } else {
            widgets::hint_line(
                ui,
                &[
                    HintPart::Keys(&[super::ENTER_LABEL]),
                    HintPart::Text(i18n::t("overlays.image.hint_asks")),
                    HintPart::Sep,
                    HintPart::Hotkey(&hints.ask_hotkey),
                    HintPart::Text(i18n::t("overlays.image.hint_asks_voice")),
                    HintPart::Sep,
                    HintPart::Text(i18n::t("overlays.image.hint_follow_ups")),
                ],
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            close = widgets::icon_button_sized(
                ui,
                widgets::Icon::Close,
                i18n::t("common.actions.close"),
                76.0,
            )
            .clicked();
        });
    });
    (request, speak_clicked, close)
}

/// The picture, then every request and its result, then what is in progress.
fn conversation(
    ui: &mut Ui,
    state: &mut ImageState,
    session: &ImageSession,
    status: &Status,
    new_turn: bool,
    dark: bool,
    close: &mut bool,
) -> Option<Command> {
    let mut command = None;
    widgets::scroll_pane(ui, Margin::symmetric(18, 6), None, |ui| {
        ui.add_space(6.0);
        preview(ui, state, session);
        for (index, turn) in session.turns.iter().enumerate() {
            ui.add_space(10.0);
            let response = turn_card(ui, state, index, turn, dark, &mut command, close);
            if new_turn && index + 1 == session.turns.len() {
                response.scroll_to_me(Some(egui::Align::TOP));
            }
        }
        if let Some(pending) = &session.pending {
            ui.add_space(10.0);
            let response = pending_card(ui, pending, &status.phase, dark, &mut command);
            response.scroll_to_me(Some(egui::Align::BOTTOM));
        }
        if let Some(error) = &session.error {
            ui.add_space(10.0);
            ui.add(egui::Label::new(RichText::new(error).color(ERROR)).wrap());
        }
        if session.turns.is_empty() && session.pending.is_none() && session.error.is_none() {
            ui.add_space(10.0);
            ui.label(RichText::new(i18n::t("overlays.image.empty_prompt")).color(theme::muted(ui)));
        }
        ui.add_space(6.0);
    });
    command
}

fn preview(ui: &mut Ui, state: &mut ImageState, session: &ImageSession) {
    let stale = state
        .preview
        .as_ref()
        .is_none_or(|(id, _)| *id != session.id);
    if stale {
        let p = &session.picture.preview;
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [p.width as usize, p.height as usize],
            &p.rgba,
        );
        let texture = ui
            .ctx()
            .load_texture("image-preview", image, egui::TextureOptions::LINEAR);
        state.preview = Some((session.id, texture));
        state.expanded = false;
    }
    let Some((_, texture)) = &state.preview else {
        return;
    };
    let size = texture.resolution_vec2();
    let max_width = ui.available_width();
    let max_height = if state.expanded {
        f32::INFINITY
    } else {
        PREVIEW_HEIGHT
    };
    let scale = (max_width / size.x).min(max_height / size.y).min(1.0);
    let dark = theme::is_dark(ui);
    let response = ui
        .vertical_centered(|ui| {
            ui.add(
                egui::Image::new(texture)
                    .fit_to_exact_size(size * scale)
                    .corner_radius(theme::RADIUS)
                    .sense(egui::Sense::click()),
            )
        })
        .inner;
    ui.painter().rect_stroke(
        response.rect,
        theme::RADIUS,
        egui::Stroke::new(1.0, theme::card_border(dark)),
        egui::StrokeKind::Outside,
    );
    let fits = scale >= 1.0 && !state.expanded;
    if !fits {
        let hint = if state.expanded {
            i18n::t("overlays.image.shrink_tip")
        } else {
            i18n::t("overlays.image.expand_tip")
        };
        if response
            .on_hover_text(hint)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            state.expanded = !state.expanded;
        }
    }
}

fn kind_color(kind: Option<ReplyKind>, dark: bool) -> Color32 {
    let tint = match kind {
        Some(ReplyKind::Text) | None => Tint::Blue,
        Some(ReplyKind::Table) => Tint::Purple,
        Some(ReplyKind::Answer) => Tint::Green,
        Some(ReplyKind::Description) => Tint::Amber,
    };
    theme::tint(tint, dark)
}

/// Code and other text whose indentation carries meaning reads in monospace.
fn looks_indented(text: &str) -> bool {
    text.lines()
        .any(|line| line.starts_with('\t') || line.starts_with("  "))
}

fn reply_kind_label(kind: Option<ReplyKind>) -> &'static str {
    match kind {
        None => i18n::t("overlays.image.kind.result"),
        Some(ReplyKind::Text) => i18n::t("overlays.image.kind.text"),
        Some(ReplyKind::Table) => i18n::t("overlays.image.kind.table"),
        Some(ReplyKind::Description) => i18n::t("overlays.image.kind.description"),
        Some(ReplyKind::Answer) => i18n::t("overlays.image.kind.answer"),
    }
}

/// Subtitle shown beside the result badge; omits the default `"Read the image"`
/// summary so the card header stays uncluttered.
fn turn_subtitle(turn: &ImageTurn) -> Option<String> {
    if turn.spoken {
        return Some(i18n::tf(
            "overlays.image.you_said",
            &[("text", &turn.request)],
        ));
    }
    let trimmed = turn.request.trim();
    if trimmed.is_empty() || trimmed == "Read the image" {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn turn_card(
    ui: &mut Ui,
    state: &mut ImageState,
    index: usize,
    turn: &ImageTurn,
    dark: bool,
    command: &mut Option<Command>,
    close: &mut bool,
) -> egui::Response {
    let kind = turn.reply.kind;
    let color = kind_color(kind, dark);
    egui::Frame::new()
        .fill(theme::card_fill(dark))
        .stroke(egui::Stroke::new(1.0, theme::card_border(dark)))
        .corner_radius(theme::CARD_RADIUS)
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                widgets::badge(ui, reply_kind_label(kind), color);
                let asked = turn_subtitle(turn);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::icon_button_labeled(
                        ui,
                        widgets::Icon::Check,
                        i18n::t("overlays.polish.insert"),
                    )
                    .on_hover_text(i18n::t("overlays.image.insert_tip"))
                    .clicked()
                    {
                        *command = Some(Command::Insert(turn.reply.text.clone()));
                        *close = true;
                    }
                    let (icon, read) = if state.reading {
                        (widgets::Icon::Stop, i18n::t("common.actions.stop"))
                    } else {
                        (widgets::Icon::Speaker, i18n::t("common.actions.read_aloud"))
                    };
                    if widgets::icon_button_labeled(ui, icon, read).clicked() {
                        *command = Some(if state.reading {
                            Command::StopReading
                        } else {
                            Command::Read(turn.reply.text.clone())
                        });
                    }
                    if widgets::icon_primary_button(
                        ui,
                        widgets::Icon::Copy,
                        i18n::t("common.actions.copy"),
                    )
                    .clicked()
                    {
                        match output::copy_text(&turn.reply.text) {
                            Ok(()) => state.copied = Some((index, Instant::now())),
                            Err(e) => state.error = Some(e),
                        }
                    }
                    let copied_now = state
                        .copied
                        .is_some_and(|(i, at)| i == index && at.elapsed() < COPIED_SHOWN);
                    if copied_now {
                        ui.colored_label(OK, i18n::t("common.actions.copied"));
                        ui.ctx().request_repaint_after(COPIED_SHOWN);
                    } else if turn.copied && index + 1 == state.shown_turns {
                        ui.label(
                            RichText::new(i18n::t("overlays.image.on_clipboard"))
                                .small()
                                .color(theme::muted(ui)),
                        );
                    }
                    if let Some(asked) = asked {
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(asked).small().color(theme::muted(ui)),
                                )
                                .truncate(),
                            );
                        });
                    }
                });
            });
            ui.add_space(6.0);
            if kind == Some(ReplyKind::Table) {
                table(ui, index, &turn.reply.text);
            } else {
                let text = RichText::new(&turn.reply.text);
                let text = if looks_indented(&turn.reply.text) {
                    text.monospace()
                } else {
                    text.size(15.0)
                };
                ui.add(egui::Label::new(text).wrap().selectable(true));
            }
        })
        .response
}

/// Tab-separated rows as a grid: the first row is the header.
fn table(ui: &mut Ui, index: usize, text: &str) {
    egui::ScrollArea::horizontal()
        .id_salt(("image-table", index))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            egui::Grid::new(("image-grid", index))
                .striped(true)
                .spacing([18.0, 6.0])
                .show(ui, |ui| {
                    for (row, line) in text.lines().enumerate() {
                        for cell in line.split('\t') {
                            let cell = RichText::new(cell.trim());
                            let cell = if row == 0 { cell.strong() } else { cell };
                            ui.add(egui::Label::new(cell).selectable(true));
                        }
                        ui.end_row();
                    }
                });
        });
}

/// Detail text shown beside the stage label in the pending card, omitting
/// labels that only repeat the stage itself (like `"Read the image"` beside
/// `"Reading…"`).
fn pending_detail<'a>(doing: &str, pending: &'a str) -> Option<&'a str> {
    let trimmed = pending.trim();
    if trimmed.is_empty() {
        return None;
    }
    match (doing, trimmed) {
        ("Uploading" | "Reading", "Read the image") => None,
        ("Uploading", "Uploading your question…") => {
            Some(i18n::t("overlays.image.voice_question"))
        }
        ("Transcribing", "Transcribing your question…") => {
            Some(i18n::t("overlays.image.voice_question"))
        }
        _ => Some(trimmed),
    }
}

fn pending_card(
    ui: &mut Ui,
    pending: &str,
    phase: &Phase,
    dark: bool,
    command: &mut Option<Command>,
) -> egui::Response {
    let since = match phase {
        Phase::Uploading { since, .. }
        | Phase::Transcribing { since, .. }
        | Phase::Working { since, .. } => Some(*since),
        _ => None,
    };
    let (doing, doing_label) = match phase {
        Phase::Uploading { .. } => ("Uploading", i18n::t("overlays.image.stage.uploading")),
        Phase::Transcribing { .. } => {
            ("Transcribing", i18n::t("overlays.image.stage.transcribing"))
        }
        _ => ("Reading", i18n::t("overlays.image.stage.reading")),
    };
    let detail = pending_detail(doing, pending);
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, theme::card_border(dark)))
        .corner_radius(theme::CARD_RADIUS)
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label(RichText::new(doing_label).color(theme::accent(dark)));
                if let Some(since) = since {
                    ui.label(
                        RichText::new(format!("{} s", since.elapsed().as_secs()))
                            .color(theme::muted(ui)),
                    );
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                }
                if let Some(detail) = detail {
                    if since.is_some() {
                        ui.label(RichText::new("·").color(theme::muted(ui)));
                    }
                    ui.add(
                        egui::Label::new(RichText::new(detail).color(theme::muted(ui))).truncate(),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::icon_button_labeled(
                        ui,
                        widgets::Icon::Stop,
                        i18n::t("common.actions.stop"),
                    )
                    .clicked()
                    {
                        *command = Some(Command::Cancel);
                    }
                });
            });
        })
        .response
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn only_image_files_are_taken_from_pasted_paths() {
        assert!(picture::is_image_path(Path::new("/tmp/Shot.PNG")));
        assert!(picture::is_image_path(Path::new("/tmp/a.jpeg")));
        assert!(!picture::is_image_path(Path::new("/tmp/notes.txt")));
        assert!(!picture::is_image_path(Path::new("/tmp/noext")));
    }

    #[test]
    fn audio_files_are_never_decoded_as_pictures() {
        for name in ["/tmp/a.mp3", "/tmp/a.M4A", "/tmp/a.webm", "/tmp/a.mp4"] {
            assert!(audio_file::is_audio_path(Path::new(name)), "{name}");
            assert!(!picture::is_image_path(Path::new(name)), "{name}");
        }
        assert!(!audio_file::is_audio_path(Path::new("/tmp/a.png")));
    }

    #[test]
    fn indented_text_is_shown_as_code() {
        assert!(looks_indented("def f():\n    pass"));
        assert!(looks_indented("func f() {\n\treturn\n}"));
        assert!(!looks_indented("Plain sentence.\nAnother one."));
    }

    #[test]
    fn closing_forgets_the_window_state() {
        let mut state = ImageState::default();
        state.reopen(3);
        state.question = "what is this".into();
        state.error = Some("x".into());
        state.closed();
        assert!(!state.open);
        assert!(state.question.is_empty());
        assert!(state.error.is_none());
        assert_eq!(
            state.seen_seq, 3,
            "a seen picture does not reopen the window"
        );
    }

    #[test]
    fn question_is_kept_until_a_turn_succeeds() {
        let mut state = ImageState::default();
        assert!(!state.sync_session(1, 0));
        state.question = "summarize the chart".into();
        // A failed or timed-out request leaves turn count unchanged: keep the typed question.
        assert!(!state.sync_session(1, 0));
        assert_eq!(state.question, "summarize the chart");
        // Once a turn succeeds, clear the input and scroll to the new turn.
        assert!(state.sync_session(1, 1));
        assert!(state.question.is_empty());
        // Switching to a new image clears any leftover draft.
        state.question = "next question".into();
        assert!(!state.sync_session(2, 0));
        assert!(state.question.is_empty());
    }

    #[test]
    fn pending_detail_omits_redundant_stage_text() {
        assert_eq!(pending_detail("Reading", "Read the image"), None);
        assert_eq!(pending_detail("Uploading", "Read the image"), None);
        assert_eq!(
            pending_detail("Uploading", "Uploading your question…"),
            Some("Voice question")
        );
        assert_eq!(
            pending_detail("Transcribing", "Transcribing your question…"),
            Some("Voice question")
        );
        assert_eq!(
            pending_detail("Reading", "Extract the text"),
            Some("Extract the text")
        );
        assert_eq!(
            pending_detail("Reading", "Reading comprehension question 2"),
            Some("Reading comprehension question 2")
        );
    }

    #[test]
    fn turn_subtitle_omits_default_read_and_keeps_questions() {
        let make = |request: &str, spoken: bool| ImageTurn {
            request: request.into(),
            instruction: request.into(),
            spoken,
            reply: crate::llm::ImageReply {
                kind: Some(ReplyKind::Text),
                text: "x".into(),
            },
            copied: false,
            history_image: None,
        };
        assert_eq!(turn_subtitle(&make("Read the image", false)), None);
        assert_eq!(
            turn_subtitle(&make("Extract the text", false)).as_deref(),
            Some("Extract the text")
        );
        assert_eq!(
            turn_subtitle(&make("What is the total?", true)).as_deref(),
            Some("You said: What is the total?")
        );
    }
}

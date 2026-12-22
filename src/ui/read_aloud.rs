//! The Read aloud window: paste or type text, pick the voice, speed, and
//! volume, control playback (pause, resume, skip parts), or save it as a WAV file.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui::{self, Margin, RichText, Ui};

use super::settings::Settings;
use super::task::Task;
use super::theme::{self, ERROR, OK};
use super::widgets;
use crate::config::Config;
use crate::engine::{Command, NoticeKind, Reading, Shared, Status};
use crate::hotkeys::Hotkeys;
use crate::{history, i18n, output, pick, reader, speech_text, stats};

pub const SIZE: [f32; 2] = [620.0, 560.0];
/// Typical spoken reading rate at 1.0x speed, for the listening time estimate.
const WORDS_PER_MINUTE: f32 = 155.0;

#[derive(Default)]
pub struct ReadWindow {
    pub open: bool,
    pub focus: bool,
    text: String,
    save: Task<Result<Option<PathBuf>, String>>,
    save_cancel: Arc<AtomicBool>,
    /// The last save's outcome, or why something failed.
    message: Option<(String, bool)>,
}

impl ReadWindow {
    pub fn show_window(&mut self) {
        self.open = true;
        self.focus = true;
    }

    /// Forgets the text when the window closes, and stops a running save.
    pub fn closed(&mut self) {
        self.open = false;
        self.focus = false;
        self.text.clear();
        self.message = None;
        self.save_cancel.store(true, Ordering::Relaxed);
    }
}

/// What the status line says about a reading.
fn reading_text(reading: &Reading) -> String {
    if reading.paused {
        if reading.parts > 1 && reading.part >= 1 {
            i18n::tf(
                "overlays.read_aloud.paused_part",
                &[
                    ("part", &reading.part.to_string()),
                    ("parts", &reading.parts.to_string()),
                ],
            )
        } else {
            i18n::t("overlays.pill.paused").into()
        }
    } else if reading.waiting && reading.part <= 1 {
        i18n::t("overlays.read_aloud.preparing_speech").into()
    } else if reading.waiting {
        i18n::tf(
            "overlays.read_aloud.preparing_part",
            &[
                ("part", &reading.part.to_string()),
                ("parts", &reading.parts.to_string()),
            ],
        )
    } else if reading.parts > 1 {
        i18n::tf(
            "overlays.read_aloud.reading_part",
            &[
                ("part", &reading.part.to_string()),
                ("parts", &reading.parts.to_string()),
            ],
        )
    } else {
        i18n::t("overlays.read_aloud.reading").into()
    }
}

/// Word count and estimated listening time adjusted for reading speed.
fn text_summary(text: &str, speed: f32) -> Option<String> {
    let words = speech_text::word_count(text);
    if words == 0 {
        return None;
    }
    let wpm = WORDS_PER_MINUTE * speed.clamp(0.25, 4.0);
    let secs = ((words as f32 / wpm) * 60.0).round().max(1.0) as u64;
    let time = if secs < 60 {
        format!("~{secs} s")
    } else {
        format!("~{}:{:02}", secs / 60, secs % 60)
    };
    let words_label = i18n::tp("overlays.common.word_count", words as u64, &[]);
    Some(format!("{words_label} \u{b7} {time}"))
}

/// Renders the whole text with the applied voice and writes it where the user
/// chooses. Blocks: runs on a task thread.
fn save_audio(text: &str, config: &Config, cancel: &AtomicBool) -> Result<Option<PathBuf>, String> {
    let voice = reader::Voice::from_config(config, reader::stored_key(config))?;
    let Some(path) = pick::save_audio_file()? else {
        return Ok(None);
    };
    let clip = reader::render_all(text, &voice, cancel)?;
    std::fs::write(&path, reader::to_wav(&clip)).map_err(|e| {
        i18n::tf(
            "overlays.read_aloud.save_error",
            &[
                ("path", &path.display().to_string()),
                ("error", &e.to_string()),
            ],
        )
    })?;
    let words: u64 = speech_text::split_pieces(text, config.tts.clean_text)
        .iter()
        .map(|piece| speech_text::word_count(&piece.text) as u64)
        .sum();
    let saved = stats::SavedAudio {
        words,
        duration_ms: (clip.seconds() * 1000.0) as u64,
        model: &config.tts.model,
    };
    if stats::Store::open()
        .and_then(|store| store.record_saved_audio(&saved, history::unix_now()))
        .is_err()
    {
        log::warn!("stats write failed");
    }
    Ok(Some(path))
}

/// Draws a thin progress bar for multi-part readings.
fn progress_bar(ui: &mut Ui, reading: &Reading, dark: bool) {
    if reading.parts <= 1 {
        return;
    }
    let frac = (reading.part as f32 / reading.parts as f32).clamp(0.0, 1.0);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 3.0), egui::Sense::hover());
    let bg = if dark {
        egui::Color32::from_rgb(54, 54, 62)
    } else {
        egui::Color32::from_rgb(220, 220, 228)
    };
    let fill = if reading.paused {
        theme::muted(ui)
    } else {
        theme::accent(dark)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 1.5, bg);
    if frac > 0.0 {
        let filled = egui::Rect::from_min_max(
            rect.min,
            egui::pos2(rect.left() + rect.width() * frac, rect.bottom()),
        );
        painter.rect_filled(filled, 1.5, fill);
    }
}

/// Draws the window; returns true when it should close.
pub fn show(
    ui: &mut Ui,
    window: &mut ReadWindow,
    status: &Status,
    settings: &mut Settings,
    shared: &Shared,
    hotkeys: &mut Option<Hotkeys>,
) -> bool {
    let ctx = ui.ctx().clone();
    if std::mem::take(&mut window.focus) {
        super::focus::activate(&ctx, super::read_title());
    }
    let typing = ctx.memory(|m| m.focused().is_some());
    let mut close = super::close_requested(ui)
        || ui.input(|i| (!typing || window.text.is_empty()) && i.key_pressed(egui::Key::Escape));
    if let Some(result) = window
        .save
        .poll_or(|| Err(i18n::t("overlays.read_aloud.save_stopped").into()))
    {
        window.message = match result {
            Ok(Some(path)) => {
                shared.bump_data_rev();
                Some((
                    i18n::tf(
                        "overlays.read_aloud.saved",
                        &[("path", &path.display().to_string())],
                    ),
                    false,
                ))
            }
            Ok(None) => None,
            Err(e) if e == "Cancelled" => None,
            Err(e) => Some((e, true)),
        };
    }
    let fill = egui::Color32::TRANSPARENT;
    let dark = theme::is_dark(ui);
    let reading = status.reading;
    let has_text = !window.text.trim().is_empty();
    let saving = window.save.running();

    if reading.is_none()
        && has_text
        && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter))
    {
        window.message = None;
        shared.send(Command::Read(window.text.clone()));
    } else if let Some(active) = reading {
        if ui.input(|i| {
            (i.modifiers.command || i.modifiers.ctrl || !typing) && i.key_pressed(egui::Key::Space)
        }) {
            shared.send(Command::TogglePauseReading);
        }
        if active.parts > 1 {
            if ui.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::ArrowLeft)) {
                shared.send(Command::SeekReading(reader::Seek::Prev));
            } else if active.part < active.parts
                && ui.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::ArrowRight))
            {
                shared.send(Command::SeekReading(reader::Seek::Next));
            }
        }
    }

    widgets::overlay_shell(ui, |ui| {
        close |= widgets::overlay_header(ui, i18n::t("common.actions.read_aloud"), |_| {});
        egui::Panel::bottom("read-actions")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(fill)
                    .inner_margin(Margin::symmetric(18, 12)),
            )
            .show(ui, |ui| {
                if let Some(active) = &reading
                    && active.parts > 1
                {
                    progress_bar(ui, active, dark);
                    ui.add_space(8.0);
                }
                ui.horizontal(|ui| {
                    if let Some(active) = reading {
                        let (pause_icon, pause_label) = if active.paused {
                            (widgets::Icon::Play, i18n::t("overlays.read_aloud.resume"))
                        } else {
                            (widgets::Icon::Pause, i18n::t("overlays.pill.pause"))
                        };
                        let pause_keys = super::shortcut_text(&[super::CTRL_LABEL, "Space"]);
                        if widgets::icon_primary_button(ui, pause_icon, pause_label)
                            .on_hover_text(i18n::tf(
                                "overlays.read_aloud.pause_tip",
                                &[("keys", &pause_keys)],
                            ))
                            .clicked()
                        {
                            shared.send(Command::TogglePauseReading);
                        }
                        if active.parts > 1 {
                            let prev_keys =
                                super::shortcut_text(&[super::ALT_LABEL, super::LEFT_LABEL]);
                            if ui
                                .add(
                                    egui::Button::new("‹")
                                        .min_size(egui::vec2(28.0, theme::CONTROL_HEIGHT)),
                                )
                                .on_hover_text(i18n::tf(
                                    "overlays.read_aloud.prev_part_tip",
                                    &[("keys", &prev_keys)],
                                ))
                                .clicked()
                            {
                                shared.send(Command::SeekReading(reader::Seek::Prev));
                            }
                            let next_keys =
                                super::shortcut_text(&[super::ALT_LABEL, super::RIGHT_LABEL]);
                            if ui
                                .add_enabled(
                                    active.part < active.parts,
                                    egui::Button::new("›")
                                        .min_size(egui::vec2(28.0, theme::CONTROL_HEIGHT)),
                                )
                                .on_hover_text(i18n::tf(
                                    "overlays.read_aloud.next_part_tip",
                                    &[("keys", &next_keys)],
                                ))
                                .clicked()
                            {
                                shared.send(Command::SeekReading(reader::Seek::Next));
                            }
                        }
                        if widgets::icon_button_labeled(
                            ui,
                            widgets::Icon::Stop,
                            i18n::t("common.actions.stop"),
                        )
                        .clicked()
                        {
                            shared.send(Command::StopReading);
                        }
                    } else if ui
                        .add_enabled_ui(has_text, |ui| {
                            widgets::icon_primary_button(
                                ui,
                                widgets::Icon::Speaker,
                                i18n::t("common.actions.read_aloud"),
                            )
                        })
                        .inner
                        .on_hover_text({
                            let keys =
                                super::shortcut_text(&[super::CMD_LABEL, super::ENTER_LABEL]);
                            i18n::tf("overlays.read_aloud.read_tip", &[("keys", &keys)])
                        })
                        .clicked()
                    {
                        window.message = None;
                        shared.send(Command::Read(window.text.clone()));
                    }
                    if saving {
                        if widgets::icon_button_labeled(
                            ui,
                            widgets::Icon::Close,
                            i18n::t("overlays.read_aloud.cancel_saving"),
                        )
                        .clicked()
                        {
                            window.save_cancel.store(true, Ordering::Relaxed);
                        }
                    } else if ui
                        .add_enabled_ui(has_text, |ui| {
                            widgets::icon_button_labeled(
                                ui,
                                widgets::Icon::Download,
                                i18n::t("common.actions.save_audio"),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        window.message = None;
                        window.save_cancel = Arc::new(AtomicBool::new(false));
                        let (text, config, cancel) = (
                            window.text.clone(),
                            settings.applied().clone(),
                            Arc::clone(&window.save_cancel),
                        );
                        window
                            .save
                            .spawn(&ctx, move || save_audio(&text, &config, &cancel));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::icon_button_sized(
                            ui,
                            widgets::Icon::Close,
                            i18n::t("common.actions.close"),
                            76.0,
                        )
                        .clicked()
                        {
                            close = true;
                        }
                        let line = if saving {
                            Some((
                                i18n::t("overlays.read_aloud.rendering").to_string(),
                                false,
                                false,
                                true,
                            ))
                        } else if let Some(reading) = &reading {
                            Some((
                                reading_text(reading),
                                false,
                                false,
                                reading.waiting && !reading.paused,
                            ))
                        } else if let Some((text, error)) = &window.message {
                            Some((text.clone(), *error, !*error, false))
                        } else {
                            // A reading that failed (no voice model, the server, the
                            // speakers) says why here too, not only in the pill.
                            status
                                .notice
                                .as_ref()
                                .filter(|n| {
                                    matches!(n.kind, NoticeKind::Error)
                                        && crate::engine::notice_is_fresh(n)
                                })
                                .map(|n| (n.text.clone(), true, false, false))
                        };
                        if let Some((text, error, done, spinning)) = line {
                            let color = if error {
                                ERROR
                            } else if done {
                                OK
                            } else {
                                theme::muted(ui)
                            };
                            ui.add(egui::Label::new(RichText::new(text).color(color)).truncate());
                            if spinning {
                                ui.add(egui::Spinner::new().size(13.0));
                            }
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(fill)
                    .inner_margin(Margin::symmetric(18, 14)),
            )
            .show(ui, |ui| {
                let mut changed = false;
                widgets::group(ui, None, |rows| {
                    changed = settings.voice_rows(rows, shared);
                });
                if changed {
                    settings.apply_now(shared, hotkeys);
                }
                let summary = text_summary(&window.text, settings.applied().tts.speed);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(i18n::t("overlays.read_aloud.text_label"))
                            .small()
                            .strong()
                            .color(theme::muted(ui)),
                    );
                    if let Some(summary) = summary {
                        ui.label(RichText::new(summary).small().color(theme::muted(ui)));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if has_text && widgets::quiet_button(ui, i18n::t("common.actions.clear")) {
                            window.text.clear();
                        }
                        if widgets::quiet_button(ui, i18n::t("overlays.common.paste")) {
                            match output::clipboard_text() {
                                Some(text) => window.text = text,
                                None => {
                                    window.message = Some((
                                        i18n::t("overlays.read_aloud.clipboard_no_text").into(),
                                        true,
                                    ));
                                }
                            }
                        }
                    });
                });
                ui.add_space(4.0);
                let card_size = egui::vec2(ui.available_width(), ui.available_height().max(120.0));
                ui.push_id("read-aloud-text", |ui| {
                    widgets::card_shell(ui, card_size, dark, |ui| {
                        widgets::scroll_pane(ui, Margin::symmetric(14, 10), None, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut window.text)
                                    .frame(egui::Frame::NONE)
                                    .font(egui::FontId::proportional(14.5))
                                    .hint_text(i18n::t("overlays.read_aloud.text_hint"))
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(8),
                            );
                        });
                    });
                });
            });
    });
    settings.refresh_voices(&ctx, false);
    close
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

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
    fn the_status_line_follows_the_reading() {
        assert_eq!(
            reading_text(&reading(0, 0, true, false)),
            "Preparing speech…"
        );
        assert_eq!(
            reading_text(&reading(1, 3, true, false)),
            "Preparing speech…"
        );
        assert_eq!(
            reading_text(&reading(2, 3, true, false)),
            "Preparing part 2 of 3…"
        );
        assert_eq!(
            reading_text(&reading(2, 3, false, false)),
            "Reading part 2 of 3"
        );
        assert_eq!(reading_text(&reading(1, 1, false, false)), "Reading");
        assert_eq!(reading_text(&reading(1, 1, false, true)), "Paused");
        assert_eq!(
            reading_text(&reading(2, 3, false, true)),
            "Paused \u{b7} part 2 of 3"
        );
    }

    #[test]
    fn text_summary_estimates_words_and_time() {
        assert_eq!(text_summary("   ", 1.0), None);
        assert_eq!(
            text_summary("hello", 1.0).as_deref(),
            Some("1 word \u{b7} ~1 s")
        );
        let long = vec!["word"; 155].join(" ");
        assert_eq!(
            text_summary(&long, 1.0).as_deref(),
            Some("155 words \u{b7} ~1:00")
        );
        assert_eq!(
            text_summary(&long, 2.0).as_deref(),
            Some("155 words \u{b7} ~30 s")
        );
    }

    #[test]
    fn closing_forgets_the_text_and_stops_saving() {
        let mut window = ReadWindow {
            open: true,
            text: "private words".into(),
            ..ReadWindow::default()
        };
        let cancel = Arc::clone(&window.save_cancel);
        window.closed();
        assert!(!window.open);
        assert!(window.text.is_empty());
        assert!(cancel.load(Ordering::Relaxed));
    }
}

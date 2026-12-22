//! The Ask window: the question, a readable selectable answer, Copy, Escape to close.

use std::time::{Duration, Instant};

use eframe::egui::{self, RichText, Ui};

use super::theme::{self, ERROR, OK};
use super::widgets;
use crate::engine::{AskContent, Command, Shared};
use crate::{i18n, output};

pub const SIZE: [f32; 2] = [540.0, 380.0];
const COPIED_SHOWN: Duration = Duration::from_millis(1500);

#[derive(Default)]
pub struct AskState {
    pub open: bool,
    pub focus: bool,
    pub seen_seq: u64,
    copied_at: Option<Instant>,
    copy_error: Option<String>,
}

impl AskState {
    pub fn reopen(&mut self, seq: u64) {
        self.open = true;
        self.focus = true;
        self.seen_seq = seq;
        self.copied_at = None;
        self.copy_error = None;
    }
}

/// Draws the window; returns true when it should close. `reading` is whether
/// something is read aloud, so the button offers Stop.
pub fn show(
    ui: &mut Ui,
    state: &mut AskState,
    content: &AskContent,
    reading: bool,
    shared: &Shared,
) -> bool {
    if std::mem::take(&mut state.focus) {
        super::focus::activate(ui.ctx(), super::ask_title());
    }
    let mut close = super::close_requested(ui) || ui.input(|i| i.key_pressed(egui::Key::Escape));
    let fill = egui::Color32::TRANSPARENT;
    let dark = theme::is_dark(ui);

    widgets::overlay_shell(ui, |ui| {
        close |= widgets::overlay_header(ui, i18n::t("common.tray.ask"), |_| {});
        egui::Panel::bottom("ask-actions")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(fill)
                    .inner_margin(egui::Margin::symmetric(18, 12)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if let Ok(answer) = &content.answer
                        && widgets::icon_primary_button(
                            ui,
                            widgets::Icon::Copy,
                            i18n::t("common.actions.copy"),
                        )
                        .clicked()
                    {
                        match output::copy_text(answer) {
                            Ok(()) => {
                                state.copied_at = Some(Instant::now());
                                state.copy_error = None;
                            }
                            Err(e) => state.copy_error = Some(e),
                        }
                    }
                    if let Ok(answer) = &content.answer {
                        let (icon, label) = if reading {
                            (widgets::Icon::Stop, i18n::t("common.actions.stop"))
                        } else {
                            (widgets::Icon::Speaker, i18n::t("common.actions.read_aloud"))
                        };
                        if widgets::icon_button_labeled(ui, icon, label).clicked() {
                            shared.send(if reading {
                                Command::StopReading
                            } else {
                                Command::Read(answer.clone())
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
                    if let Some(e) = &state.copy_error {
                        ui.colored_label(ERROR, e);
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
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(fill)
                    .inner_margin(egui::Margin::symmetric(18, 14)),
            )
            .show(ui, |ui| {
                if let Some(question) = &content.question {
                    ui.label(
                        RichText::new(i18n::t("overlays.ask.you_asked"))
                            .small()
                            .color(theme::muted(ui)),
                    );
                    ui.add(egui::Label::new(RichText::new(question).strong()).wrap());
                    ui.add_space(10.0);
                }
                let card_size = ui.available_size();
                widgets::card_shell(ui, card_size, dark, |ui| {
                    widgets::scroll_pane(ui, egui::Margin::symmetric(14, 10), None, |ui| {
                        match &content.answer {
                            Ok(answer) => {
                                ui.add(
                                    egui::Label::new(RichText::new(answer).size(15.0))
                                        .wrap()
                                        .selectable(true),
                                );
                            }
                            Err(message) => {
                                ui.colored_label(ERROR, message);
                            }
                        }
                    });
                });
            });
    });
    close
}

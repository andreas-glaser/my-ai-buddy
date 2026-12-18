//! Floating keyboard-shortcuts cheat sheet overlay.
//!
//! Shows every configured MyAIBuddy hotkey in a balanced two-column glass card
//! so users can glance at what is available and dismiss it with `Esc` or the
//! same hotkey.

use eframe::egui::{self, Align, Layout, Margin, RichText, Sense, Stroke, Ui, Vec2};

use super::theme::{self, Palette};
use super::widgets;
use crate::config::{HotkeyConfig, HotkeyMode};
use crate::engine::{Role, Shared, UiRequest};
use crate::hotkeys;

pub const SIZE: [f32; 2] = [780.0, 560.0];
pub const MIN_SIZE: [f32; 2] = [640.0, 440.0];

/// Left column groups (8 shortcuts).
pub const LEFT_GROUPS: &[(&str, &[Role])] = &[
    ("Launcher", &[Role::Launcher, Role::VoiceCommand]),
    ("Voice", &[Role::Dictation, Role::Translate, Role::Ask]),
    (
        "Selected text",
        &[Role::Polish, Role::VoiceEdit, Role::ReadAloud],
    ),
];

/// Right column groups (9 shortcuts).
pub const RIGHT_GROUPS: &[(&str, &[Role])] = &[
    ("Voice Inbox", &[Role::InboxCapture, Role::Inbox]),
    ("Read screen (AI)", &[Role::ImageFull, Role::Image]),
    ("Screenshots", &[Role::ScreenshotFull, Role::ScreenshotArea]),
    ("Audio files", &[Role::Transcribe]),
    ("App", &[Role::Settings, Role::Shortcuts]),
];

/// State for the floating shortcuts cheat sheet window.
#[derive(Default)]
pub struct ShortcutsWindow {
    pub open: bool,
    just_opened: bool,
}

impl ShortcutsWindow {
    pub fn toggle(&mut self) {
        if self.open {
            self.open = false;
            self.just_opened = false;
        } else {
            self.open = true;
            self.just_opened = true;
        }
    }

    pub fn closed(&mut self) {
        self.open = false;
        self.just_opened = false;
    }
}

/// Renders the shortcuts cheat sheet viewport. Returns `true` when it should close.
pub fn show(
    ui: &mut Ui,
    state: &mut ShortcutsWindow,
    hotkeys: &HotkeyConfig,
    shared: &Shared,
) -> bool {
    let ctx = ui.ctx().clone();
    if std::mem::take(&mut state.just_opened) {
        super::focus::activate(&ctx, super::SHORTCUTS_TITLE);
    }
    let mut close = ctx.input(|i| {
        i.viewport().close_requested()
            || i.key_pressed(egui::Key::Escape)
            || (i.modifiers.command && i.key_pressed(egui::Key::W))
    });

    let p = theme::palette(ui);
    let mut open_settings = false;

    widgets::overlay_shell(ui, |ui| {
        if widgets::overlay_header(ui, "Keyboard shortcuts", |ui| {
            if widgets::overlay_button(ui, "Edit hotkeys", Vec2::new(88.0, 26.0), true) {
                open_settings = true;
            }
        }) {
            close = true;
        }

        // Bottom footer strip matching the Launcher's compact hint bar.
        egui::Panel::bottom("shortcuts-footer")
            .show_separator_line(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let row_w = ui.available_width();
                let (_, div) = ui.allocate_space(Vec2::new(row_w, 1.0));
                ui.painter().rect_filled(div, 0.0, p.divider);
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(16, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(mode_summary(hotkeys.mode))
                                    .size(11.5)
                                    .color(p.muted),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let toggle_key = hotkeys::label(hotkeys.active(Role::Shortcuts));
                                let hint = if toggle_key.is_empty() {
                                    "Esc Close".to_string()
                                } else {
                                    format!("{toggle_key} Toggle  ·  Esc Close")
                                };
                                ui.label(RichText::new(hint).size(11.5).color(p.muted));
                            });
                        });
                    });
            });

        // Two-column scrollable body: scroll edge-to-edge so the overlay
        // scrollbar stays in the right gutter instead of over the cards.
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                widgets::scroll_pane(ui, Margin::symmetric(16, 12), None, |ui| {
                    let gap = 12.0;
                    let col_w = ((ui.available_width() - gap) / 2.0).max(240.0);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        ui.allocate_ui_with_layout(
                            Vec2::new(col_w, 0.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(col_w);
                                for (idx, (title, roles)) in LEFT_GROUPS.iter().enumerate() {
                                    if idx > 0 {
                                        ui.add_space(10.0);
                                    }
                                    shortcut_card(ui, title, roles, hotkeys, &p);
                                }
                            },
                        );
                        ui.allocate_ui_with_layout(
                            Vec2::new(col_w, 0.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(col_w);
                                for (idx, (title, roles)) in RIGHT_GROUPS.iter().enumerate() {
                                    if idx > 0 {
                                        ui.add_space(10.0);
                                    }
                                    shortcut_card(ui, title, roles, hotkeys, &p);
                                }
                            },
                        );
                    });
                });
            });
    });

    if open_settings {
        shared.request_ui(UiRequest::ShowHotkeysSettings);
        close = true;
    }

    close
}

fn shortcut_card(ui: &mut Ui, title: &str, roles: &[Role], hotkeys: &HotkeyConfig, p: &Palette) {
    ui.label(
        RichText::new(title.to_uppercase())
            .size(10.5)
            .strong()
            .color(p.muted),
    );
    ui.add_space(4.0);
    egui::Frame::new()
        .fill(p.overlay_card_bg)
        .stroke(Stroke::new(1.0, p.overlay_border))
        .corner_radius(egui::CornerRadius::same(11))
        .inner_margin(Margin::symmetric(12, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (i, &role) in roles.iter().enumerate() {
                if i > 0 {
                    let (_, line) = ui.allocate_space(Vec2::new(ui.available_width(), 1.0));
                    ui.painter().rect_filled(line, 0.0, p.divider);
                }
                shortcut_row(ui, role, hotkeys, p);
            }
        });
}

fn shortcut_row(ui: &mut Ui, role: Role, hotkeys: &HotkeyConfig, p: &Palette) {
    let on = hotkeys.is_on(role);
    let label = hotkeys::label(hotkeys.keys(role));
    let parts = if on && !label.is_empty() {
        widgets::key_parts(&label)
    } else {
        Vec::new()
    };

    egui::Frame::new()
        .inner_margin(Margin::symmetric(0, 6))
        .show(ui, |ui| {
            let row_w = ui.available_width();
            // Right-to-left first so keycap chips never clip on narrow widths,
            // leaving the remaining width on the left for the title and hint.
            ui.allocate_ui_with_layout(
                Vec2::new(row_w, 34.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                    if parts.is_empty() {
                        draw_chip(ui, "Off", false, p);
                    } else {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for part in parts.iter().rev() {
                            draw_chip(ui, part, true, p);
                        }
                    }
                    ui.add_space(6.0);
                    let left_w = ui.available_width().max(80.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(left_w, 34.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.add(
                                egui::Label::new(
                                    RichText::new(role.label()).size(13.0).color(if on {
                                        p.text
                                    } else {
                                        p.muted
                                    }),
                                )
                                .truncate(),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(role_hint(role)).size(11.0).color(p.muted),
                                )
                                .truncate(),
                            );
                        },
                    );
                },
            );
        });
}

fn draw_chip(ui: &mut Ui, text: &str, active: bool, p: &Palette) {
    const HEIGHT: f32 = 22.0;
    const PAD_X: f32 = 7.0;
    let font = egui::FontId::proportional(11.5);
    let text_color = if active { p.text } else { p.muted };
    let fill = if active {
        p.pill_fill
    } else {
        p.pill_fill.gamma_multiply(0.55)
    };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font, text_color);
    let width = (galley.size().x + 2.0 * PAD_X).max(HEIGHT);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, HEIGHT), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::same(6), fill);
    if active {
        painter.rect_stroke(
            rect,
            egui::CornerRadius::same(6),
            Stroke::new(1.0, p.overlay_border),
            egui::StrokeKind::Inside,
        );
    }
    painter.galley(rect.center() - galley.size() / 2.0, galley, text_color);
}

fn role_hint(role: Role) -> &'static str {
    match role {
        Role::Launcher => "Apps, OS commands, + note, or ? AI",
        Role::VoiceCommand => "Speak an app or OS command directly",
        Role::Dictation => "Speak and paste polished text",
        Role::Translate => "Speak and paste a translation",
        Role::Ask => "Speak a question for a quick answer",
        Role::InboxCapture => "Speak a quick note into Voice Inbox",
        Role::Inbox => "Open or toggle the Voice Inbox window",
        Role::Polish => "Review and improve selected text",
        Role::VoiceEdit => "Speak an edit instruction for selected text",
        Role::ReadAloud => "Speak selected or copied text",
        Role::ImageFull => "Read or describe the full screen",
        Role::Image => "Read or describe a screen region",
        Role::ScreenshotFull => "Save or copy the full screen",
        Role::ScreenshotArea => "Save or copy a screen region",
        Role::Transcribe => "Transcribe an audio file",
        Role::Settings => "Open MyAIBuddy Settings",
        Role::Shortcuts => "Toggle this shortcuts cheat sheet",
    }
}

fn mode_summary(mode: HotkeyMode) -> &'static str {
    match mode {
        HotkeyMode::Auto => "Voice keys: Auto (tap to toggle, or hold while speaking)",
        HotkeyMode::Toggle => "Voice keys: Toggle (press once to start, again to stop)",
        HotkeyMode::Hold => "Voice keys: Hold (hold while speaking, release to send)",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_rects(
        shapes: &[egui::epaint::ClippedShape],
        out: &mut Vec<(egui::Rect, egui::Color32)>,
    ) {
        fn visit(shape: &egui::Shape, out: &mut Vec<(egui::Rect, egui::Color32)>) {
            match shape {
                egui::Shape::Rect(r) => out.push((r.rect, r.fill)),
                egui::Shape::Vec(v) => {
                    for s in v {
                        visit(s, out);
                    }
                }
                _ => {}
            }
        }
        for clipped in shapes {
            visit(&clipped.shape, out);
        }
    }

    #[test]
    fn scrollbar_sits_in_right_gutter_outside_cards() {
        let ctx = egui::Context::default();
        theme::apply(&ctx, crate::config::AppTheme::Dark);
        let mut state = ShortcutsWindow::default();
        let hotkeys = HotkeyConfig::default();
        let shared = Shared::new();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), Vec2::from(SIZE));

        // Run two frames so ScrollArea has measured content overflow and paints its scrollbar.
        let mut last_shapes = Vec::new();
        for frame in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(frame as f64 * 0.1),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                show(ui, &mut state, &hotkeys, &shared);
            });
            output.textures_delta.clear();
            last_shapes = output.shapes;
        }

        let mut rects = Vec::new();
        collect_rects(&last_shapes, &mut rects);

        let palette = Palette::for_resolved(theme::ResolvedTheme::Dark);
        let (cards_left, cards_right) = rects
            .iter()
            .filter(|(r, fill)| *fill == palette.overlay_card_bg && r.width() > 200.0)
            .fold(
                (f32::INFINITY, f32::NEG_INFINITY),
                |(min_l, max_r), (r, _)| (min_l.min(r.left()), max_r.max(r.right())),
            );
        assert!(
            cards_left.is_finite() && cards_right.is_finite(),
            "expected shortcut cards to be painted"
        );
        // Columns stay symmetrically aligned with the 16 px header/footer inset.
        let left_inset = cards_left;
        let right_inset = SIZE[0] - cards_right;
        assert!(
            (left_inset - right_inset).abs() <= 2.0,
            "columns should have symmetric horizontal margins (left={left_inset}, right={right_inset})"
        );

        let Some(scrollbar) = rects
            .iter()
            .map(|(r, _)| *r)
            .find(|r| r.width() < 20.0 && r.height() > 40.0 && r.right() > SIZE[0] * 0.5)
        else {
            panic!("expected a vertical scrollbar handle to be painted");
        };

        assert!(
            scrollbar.left() > cards_right,
            "scrollbar ({scrollbar:?}) must sit outside the right-column cards (cards_right={cards_right})"
        );
        assert!(
            (SIZE[0] - scrollbar.right()) <= 6.0,
            "scrollbar ({scrollbar:?}) should sit flush near the window's right edge ({})",
            SIZE[0]
        );
    }

    #[test]
    fn cheat_sheet_groups_cover_every_role_once() {
        let grouped: Vec<Role> = LEFT_GROUPS
            .iter()
            .chain(RIGHT_GROUPS.iter())
            .flat_map(|(_, roles)| roles.iter().copied())
            .collect();
        assert_eq!(grouped.len(), Role::ALL.len());
        for role in Role::ALL {
            assert_eq!(
                grouped.iter().filter(|&&r| r == role).count(),
                1,
                "{role:?} should appear once in the shortcuts cheat sheet",
            );
        }
    }
}

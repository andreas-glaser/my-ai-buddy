//! Building blocks shared by the settings sections: boxed groups with aligned
//! rows, keycap chips, a switch, dropdowns, an editable combobox, and the
//! sidebar entry, and the logo.

use eframe::egui::{
    self, Align, Color32, ComboBox, Layout, Margin, Popup, RichText, Sense, Stroke, StrokeKind,
    TextEdit, Ui, Vec2,
};

use super::theme::{self, CONTROL_HEIGHT, ERROR, OK};

// Reuse(ui, logo, image): draw the app logo for the current theme
/// The logo for the current theme, `side` points square, rasterized at the
/// screen's pixel density once per variant and size.
pub fn logo(ui: &mut Ui, side: f32) -> egui::Response {
    let dark = theme::is_dark(ui);
    let px = (side * ui.ctx().pixels_per_point()).ceil() as u32;
    let id = egui::Id::unique(("logo", dark, px));
    let texture = ui
        .ctx()
        .memory_mut(|m| m.data.get_temp::<egui::TextureHandle>(id));
    let texture = texture.unwrap_or_else(|| {
        let image = egui::ColorImage::from_rgba_premultiplied(
            [px as usize, px as usize],
            &crate::icon::logo_premultiplied(dark, px),
        );
        let texture = ui
            .ctx()
            .load_texture("logo", image, egui::TextureOptions::LINEAR);
        ui.ctx()
            .memory_mut(|m| m.data.insert_temp(id, texture.clone()));
        texture
    });
    ui.add(egui::Image::new((texture.id(), Vec2::splat(side))))
}

/// The widest the page content gets.
pub const COLUMN_WIDTH: f32 = 560.0;
/// Outer padding around Settings page content, applied inside scroll areas so
/// scrollbars stay flush with the window's right edge.
pub const PAGE_PAD_X: i8 = 24;
pub const PAGE_PAD_Y: i8 = 20;
/// Dropdowns and short inputs.
pub const CONTROL_WIDTH: f32 = 220.0;
/// URL and model inputs.
pub const WIDE_WIDTH: f32 = 300.0;

// Reuse(ui, scroll): edge-to-edge vertical scroll area with inner padding and optional column cap
/// A vertical scroll area that fills its container so the scrollbar stays flush
/// with the right edge, while padding `add` inside by `margin` (and capping its
/// width to `max_width` when given).
pub fn scroll_pane<R>(
    ui: &mut Ui,
    margin: Margin,
    max_width: Option<f32>,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(margin)
                .show(ui, |ui| {
                    if let Some(width) = max_width {
                        ui.set_max_width(width);
                    }
                    add(ui)
                })
                .inner
        })
        .inner
}

// Reuse(ui, layout): padded Settings page column capped to COLUMN_WIDTH
/// A padded Settings column capped to `COLUMN_WIDTH`, keeping pinned headers
/// and virtualized lists aligned with `scroll_pane`.
pub fn page_column<R>(ui: &mut Ui, margin: Margin, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .inner_margin(margin)
        .show(ui, |ui| {
            ui.set_max_width(COLUMN_WIDTH);
            add(ui)
        })
        .inner
}

const ROW_PAD_X: i8 = 14;
const ROW_PAD_Y: i8 = 8;
/// Content height of a row; with the padding a row is 44 px (52 px with a sublabel).
const ROW_BODY: f32 = 28.0;
const ROW_BODY_TWO_LINES: f32 = 36.0;
const NAV_ITEM_HEIGHT: f32 = 32.0;

/// How a status reads: the color of its dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Bad,
    Busy,
    Idle,
}

impl Tone {
    pub fn color(self, ui: &Ui) -> Color32 {
        match self {
            Tone::Good => OK,
            Tone::Bad => ERROR,
            Tone::Busy => theme::accent(theme::is_dark(ui)),
            Tone::Idle => theme::muted(ui),
        }
    }
}

pub fn status_dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

/// The rows of one boxed group; rows are separated by inset hairlines.
pub struct Rows<'a> {
    ui: &'a mut Ui,
    count: usize,
}

/// A rounded box with an optional small title above it.
pub fn group<R>(ui: &mut Ui, title: Option<&str>, add: impl FnOnce(&mut Rows<'_>) -> R) -> R {
    if let Some(title) = title {
        ui.add_space(2.0);
        ui.label(RichText::new(title).small().color(theme::muted(ui)));
        ui.add_space(4.0);
    }
    group_frame(ui, add)
}

/// A rounded box with a small title on the left and an inline header action on the right.
pub fn group_with_header<R>(
    ui: &mut Ui,
    title: &str,
    header_right: impl FnOnce(&mut Ui),
    add: impl FnOnce(&mut Rows<'_>) -> R,
) -> R {
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).small().color(theme::muted(ui)));
        ui.with_layout(Layout::right_to_left(Align::Center), header_right);
    });
    ui.add_space(4.0);
    group_frame(ui, add)
}

fn group_frame<R>(ui: &mut Ui, add: impl FnOnce(&mut Rows<'_>) -> R) -> R {
    let dark = theme::is_dark(ui);
    let result = egui::Frame::new()
        .fill(theme::card_fill(dark))
        .stroke(Stroke::new(1.0, theme::card_border(dark)))
        .corner_radius(theme::CARD_RADIUS)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            add(&mut Rows { ui, count: 0 })
        })
        .inner;
    ui.add_space(18.0);
    result
}

impl Rows<'_> {
    /// A label (and optional muted sublabel) on the left; the controls go on the
    /// right. They are added right to left: the first one added is rightmost.
    pub fn row(&mut self, label: &str, sub: Option<&str>, controls: impl FnOnce(&mut Ui)) {
        self.row_with(
            sub.is_some(),
            |ui| {
                let Some(sub) = sub else {
                    ui.label(label);
                    return;
                };
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(label);
                    ui.label(RichText::new(sub).small().color(theme::muted(ui)));
                });
            },
            controls,
        );
    }

    /// A row whose left side is free-form, such as a status dot and its words.
    pub fn row_with(
        &mut self,
        two_lines: bool,
        left: impl FnOnce(&mut Ui),
        controls: impl FnOnce(&mut Ui),
    ) {
        let body = if two_lines {
            ROW_BODY_TWO_LINES
        } else {
            ROW_BODY
        };
        let rect = egui::Frame::new()
            .inner_margin(Margin::symmetric(ROW_PAD_X, ROW_PAD_Y))
            .show(self.ui, |ui| {
                let width = ui.available_width();
                ui.allocate_ui_with_layout(
                    Vec2::new(width, body),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        controls(ui);
                        ui.with_layout(Layout::left_to_right(Align::Center), left);
                    },
                );
            })
            .response
            .rect;
        self.separator_above(rect);
        self.count += 1;
    }

    /// A clickable two-line row inside a group, highlighted when `selected`.
    /// Returns true when clicked.
    pub fn selectable_row(
        &mut self,
        id: &str,
        label: &str,
        sub: &str,
        selected: bool,
        right: impl FnOnce(&mut Ui),
    ) -> bool {
        let dark = theme::is_dark(self.ui);
        let accent = theme::accent(dark);
        let bg = self.ui.painter().add(egui::Shape::Noop);
        let rect = egui::Frame::new()
            .inner_margin(Margin::symmetric(ROW_PAD_X, ROW_PAD_Y))
            .show(self.ui, |ui| {
                let width = ui.available_width();
                ui.allocate_ui_with_layout(
                    Vec2::new(width, ROW_BODY_TWO_LINES),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        right(ui);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                let title = if selected {
                                    RichText::new(label).color(accent).strong()
                                } else {
                                    RichText::new(label)
                                };
                                ui.label(title);
                                ui.label(RichText::new(sub).small().color(theme::muted(ui)));
                            });
                        });
                    },
                );
            })
            .response
            .rect;
        let response = self
            .ui
            .interact(rect, self.ui.make_persistent_id(id), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let fill = if selected {
            accent.gamma_multiply(if dark { 0.16 } else { 0.10 })
        } else if response.hovered() {
            theme::hover_fill(dark)
        } else {
            Color32::TRANSPARENT
        };
        if fill != Color32::TRANSPARENT {
            let pill = rect.shrink2(Vec2::new(4.0, 3.0));
            self.ui.painter().set(
                bg,
                egui::epaint::RectShape::filled(pill, theme::RADIUS, fill),
            );
        }
        self.separator_above(rect);
        self.count += 1;
        response.clicked()
    }

    /// Padded free-form content spanning the whole group.
    pub fn block(&mut self, add: impl FnOnce(&mut Ui)) {
        let rect = egui::Frame::new()
            .inner_margin(Margin::symmetric(ROW_PAD_X, ROW_PAD_Y))
            .show(self.ui, |ui| {
                ui.set_width(ui.available_width());
                add(ui);
            })
            .response
            .rect;
        self.separator_above(rect);
        self.count += 1;
    }

    /// A small line under the row above it: a hint, or a red error.
    pub fn note(&mut self, text: &str, error: bool) {
        egui::Frame::new()
            .inner_margin(Margin {
                left: ROW_PAD_X,
                right: ROW_PAD_X,
                top: 0,
                bottom: ROW_PAD_Y,
            })
            .show(self.ui, |ui| {
                ui.set_width(ui.available_width());
                let color = if error { ERROR } else { theme::muted(ui) };
                ui.add(egui::Label::new(RichText::new(text).small().color(color)).wrap());
            });
    }

    /// A small spinner beside muted status text under the row above it.
    pub fn busy_note(&mut self, text: &str) {
        egui::Frame::new()
            .inner_margin(Margin {
                left: ROW_PAD_X,
                right: ROW_PAD_X,
                top: 0,
                bottom: ROW_PAD_Y,
            })
            .show(self.ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.add(
                        egui::Label::new(RichText::new(text).small().color(theme::muted(ui)))
                            .wrap(),
                    );
                });
            });
    }

    fn separator_above(&mut self, rect: egui::Rect) {
        if self.count == 0 {
            return;
        }
        let dark = theme::is_dark(self.ui);
        let inset = f32::from(ROW_PAD_X);
        self.ui.painter().hline(
            rect.left() + inset..=rect.right() - inset,
            rect.top(),
            Stroke::new(1.0, theme::card_border(dark)),
        );
    }
}

// Reuse(ui, card): rounded card shell for scrollable text panes in Ask, Polish, and Read aloud
/// A fixed-size rounded card shell with zero inner margin so a `scroll_pane`
/// inside it keeps its scrollbar flush with the card's right edge.
pub fn card_shell(ui: &mut Ui, size: Vec2, dark: bool, body: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(theme::card_fill(dark))
        .stroke(Stroke::new(1.0, theme::card_border(dark)))
        .corner_radius(theme::CARD_RADIUS)
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.set_min_size(size);
            ui.set_max_size(size);
            body(ui);
        });
}

/// A small spinner beside muted status text.
pub fn busy_label(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.add(egui::Spinner::new().size(13.0));
        ui.label(RichText::new(text).color(theme::muted(ui)));
    });
}

/// A small spinner beside small muted status text.
pub fn busy_small(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.add(egui::Spinner::new().size(12.0));
        ui.label(RichText::new(text).small().color(theme::muted(ui)));
    });
}

pub fn error(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).small().color(ERROR)).wrap());
}

/// A single-line field of the wide control width. Returns true when the user
/// finished editing (Enter or focus loss).
pub fn text(ui: &mut Ui, value: &mut String, invalid: bool) -> bool {
    short_text(ui, value, WIDE_WIDTH, invalid)
}

/// A single-line field of a given width, for codes and short values.
pub fn short_text(ui: &mut Ui, value: &mut String, width: f32, invalid: bool) -> bool {
    let response = ui.add(TextEdit::singleline(value).desired_width(width));
    if invalid {
        outline_error(ui, response.rect);
    }
    response.lost_focus()
}

fn outline_error(ui: &Ui, rect: egui::Rect) {
    ui.painter().rect_stroke(
        rect,
        theme::RADIUS,
        Stroke::new(1.0, ERROR),
        StrokeKind::Outside,
    );
}

/// A dropdown over a fixed set of values; returns true when the choice changed.
pub fn choice<T: PartialEq + Clone>(
    ui: &mut Ui,
    id: &str,
    current: &mut T,
    options: &[(T, String)],
) -> bool {
    choice_width(ui, id, current, options, CONTROL_WIDTH)
}

pub fn choice_width<T: PartialEq + Clone>(
    ui: &mut Ui,
    id: &str,
    current: &mut T,
    options: &[(T, String)],
    width: f32,
) -> bool {
    let selected = options
        .iter()
        .find(|(value, _)| value == current)
        .map_or("", |(_, label)| label.as_str());
    let before = current.clone();
    ComboBox::from_id_salt(id)
        .width(width)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for (value, label) in options {
                ui.selectable_value(current, value.clone(), label.as_str());
            }
        });
    *current != before
}

/// Builds options from static labels.
pub fn options<T: Clone>(items: &[(T, &str)]) -> Vec<(T, String)> {
    items
        .iter()
        .map(|(value, label)| (value.clone(), (*label).to_string()))
        .collect()
}

/// One text field with a dropdown of suggestions: a single control for a value
/// that can be typed or picked. Returns true when the value should be applied
/// (a suggestion was picked, or typing finished). Added right to left.
pub fn editable_combo(
    ui: &mut Ui,
    id: &str,
    value: &mut String,
    suggestions: &[String],
    width: f32,
) -> bool {
    let mut commit = false;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let enabled = !suggestions.is_empty();
        let response = icon_button(ui, enabled, |painter, rect, color| {
            let c = rect.center();
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + Vec2::new(-5.0, -2.5),
                    c + Vec2::new(5.0, -2.5),
                    c + Vec2::new(0.0, 3.5),
                ],
                color,
                Stroke::NONE,
            ));
        });
        if enabled {
            Popup::menu(&response).show(|ui| {
                ui.set_min_width(width);
                egui::ScrollArea::vertical()
                    .max_height(240.0)
                    .show(ui, |ui| {
                        for suggestion in suggestions {
                            let picked = ui
                                .selectable_label(*value == *suggestion, suggestion.as_str())
                                .clicked();
                            if picked {
                                value.clone_from(suggestion);
                                commit = true;
                            }
                        }
                    });
            });
        }
        let edit = ui.add(
            TextEdit::singleline(value)
                .id_salt(id)
                .desired_width(width - CONTROL_HEIGHT - 2.0),
        );
        commit |= edit.lost_focus();
    });
    commit
}

// Reuse(ui, button, icon): a framed square button with a painted icon
/// A framed square button, control-height, whose icon `paint` draws in the
/// given color inside the given rect.
fn icon_button(
    ui: &mut Ui,
    enabled: bool,
    paint: impl FnOnce(&egui::Painter, egui::Rect, Color32),
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(CONTROL_HEIGHT), sense);
    let visuals = ui.style().interact(&response);
    let color = if enabled {
        visuals.fg_stroke.color
    } else {
        theme::muted(ui).gamma_multiply(0.6)
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        theme::RADIUS,
        visuals.weak_bg_fill,
        visuals.bg_stroke,
        StrokeKind::Inside,
    );
    paint(painter, rect, color);
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// A square button with a circular arrow, for "fetch again". Returns true when clicked.
pub fn refresh_button(ui: &mut Ui, enabled: bool) -> bool {
    icon_button(ui, enabled, |painter, rect, color| {
        let (center, radius) = (rect.center(), 5.5);
        let stroke = Stroke::new(1.5, color);
        // Three quarters of a circle, then an arrowhead where it ends.
        let at = |deg: f32| {
            let rad = deg.to_radians();
            center + Vec2::new(rad.cos(), -rad.sin()) * radius
        };
        let points: Vec<egui::Pos2> = (0..=17).map(|i| at(60.0 + i as f32 * 15.0)).collect();
        painter.add(egui::Shape::line(points, stroke));
        let end = 315.0_f32;
        let base = at(end);
        // The arc runs counter-clockwise: a filled head points along its tangent.
        let rad = end.to_radians();
        let forward = Vec2::new(-rad.sin(), -rad.cos());
        let side = Vec2::new(-forward.y, forward.x);
        painter.add(egui::Shape::convex_polygon(
            vec![base + forward * 4.5, base + side * 3.5, base - side * 3.5],
            color,
            Stroke::NONE,
        ));
    })
    .clicked()
}

// Reuse(ui, icon, vector): shared crisp vector icons for buttons across all screens
/// Recognizable everyday action icons painted natively with egui's vector painter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Mic,
    Copy,
    Paste,
    Check,
    Close,
    Stop,
    Speaker,
    Play,
    Pause,
    Folder,
    Trash,
    Pin,
    Edit,
    Sparkle,
    Plus,
    Download,
    Refresh,
    Camera,
}

/// Paints a crisp ~13 px vector icon centered at `center` in `color`.
pub fn paint_icon(painter: &egui::Painter, center: egui::Pos2, icon: Icon, color: Color32) {
    let stroke = Stroke::new(1.35, color);
    let cx = center.x;
    let cy = center.y;
    match icon {
        Icon::Mic => draw_mic_icon(painter, center, color),
        Icon::Stop => draw_stop_square(painter, center, color),
        Icon::Copy => {
            // Two overlapping document sheets (universal copy/clipboard icon).
            let front =
                egui::Rect::from_min_size(egui::pos2(cx - 5.0, cy - 2.5), Vec2::new(7.5, 8.5));
            painter.rect_stroke(
                front,
                egui::CornerRadius::same(2),
                stroke,
                StrokeKind::Inside,
            );
            // Back sheet top + right edge peeking out cleanly.
            let pts = vec![
                egui::pos2(cx - 2.0, cy - 3.0),
                egui::pos2(cx - 2.0, cy - 5.5),
                egui::pos2(cx + 5.0, cy - 5.5),
                egui::pos2(cx + 5.0, cy + 2.5),
                egui::pos2(cx + 3.0, cy + 2.5),
            ];
            painter.add(egui::Shape::line(pts, stroke));
        }
        Icon::Paste => {
            // Clipboard board with top clip bar.
            let board =
                egui::Rect::from_min_size(egui::pos2(cx - 4.8, cy - 4.0), Vec2::new(9.6, 10.2));
            painter.rect_stroke(
                board,
                egui::CornerRadius::same(2),
                stroke,
                StrokeKind::Inside,
            );
            let clip = egui::Rect::from_center_size(egui::pos2(cx, cy - 4.4), Vec2::new(4.6, 2.4));
            painter.rect_filled(clip, egui::CornerRadius::same(1), color);
            // Two small text lines inside clipboard.
            painter.line_segment(
                [
                    egui::pos2(cx - 2.2, cy + 0.5),
                    egui::pos2(cx + 2.2, cy + 0.5),
                ],
                Stroke::new(1.2, color),
            );
            painter.line_segment(
                [
                    egui::pos2(cx - 2.2, cy + 3.0),
                    egui::pos2(cx + 1.2, cy + 3.0),
                ],
                Stroke::new(1.2, color),
            );
        }
        Icon::Check => {
            let pts = vec![
                egui::pos2(cx - 4.8, cy + 0.2),
                egui::pos2(cx - 1.4, cy + 3.8),
                egui::pos2(cx + 5.0, cy - 3.6),
            ];
            painter.add(egui::Shape::line(pts, Stroke::new(1.6, color)));
        }
        Icon::Close => {
            let r = 3.8;
            let s = Stroke::new(1.5, color);
            painter.line_segment([egui::pos2(cx - r, cy - r), egui::pos2(cx + r, cy + r)], s);
            painter.line_segment([egui::pos2(cx + r, cy - r), egui::pos2(cx - r, cy + r)], s);
        }
        Icon::Speaker => {
            let x = cx - 5.5;
            painter.rect_filled(
                egui::Rect::from_min_max(egui::pos2(x, cy - 2.2), egui::pos2(x + 2.6, cy + 2.2)),
                egui::CornerRadius::same(1),
                color,
            );
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(x + 2.4, cy - 2.2),
                    egui::pos2(x + 6.2, cy - 5.0),
                    egui::pos2(x + 6.2, cy + 5.0),
                    egui::pos2(x + 2.4, cy + 2.2),
                ],
                color,
                Stroke::NONE,
            ));
            for (rad, alpha) in [(2.8_f32, 1.0), (5.2, 0.65)] {
                let arc: Vec<egui::Pos2> = (-3..=3)
                    .map(|i| {
                        let a = i as f32 * 0.21 * std::f32::consts::PI;
                        egui::pos2(x + 6.6 + rad * a.cos(), cy + rad * a.sin())
                    })
                    .collect();
                painter.add(egui::Shape::line(
                    arc,
                    Stroke::new(1.25, color.gamma_multiply(alpha)),
                ));
            }
        }
        Icon::Play => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(cx - 3.2, cy - 4.6),
                    egui::pos2(cx + 4.8, cy),
                    egui::pos2(cx - 3.2, cy + 4.6),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Pause => {
            let left = egui::Rect::from_center_size(egui::pos2(cx - 2.6, cy), Vec2::new(2.6, 8.8));
            let right = egui::Rect::from_center_size(egui::pos2(cx + 2.6, cy), Vec2::new(2.6, 8.8));
            painter.rect_filled(left, egui::CornerRadius::same(1), color);
            painter.rect_filled(right, egui::CornerRadius::same(1), color);
        }
        Icon::Folder => {
            let pts = vec![
                egui::pos2(cx - 5.5, cy - 4.2),
                egui::pos2(cx - 1.5, cy - 4.2),
                egui::pos2(cx - 0.2, cy - 2.4),
                egui::pos2(cx + 5.5, cy - 2.4),
                egui::pos2(cx + 5.5, cy + 4.4),
                egui::pos2(cx - 5.5, cy + 4.4),
                egui::pos2(cx - 5.5, cy - 4.2),
            ];
            painter.add(egui::Shape::line(pts, stroke));
        }
        Icon::Trash => {
            // Lid + handle.
            painter.line_segment(
                [
                    egui::pos2(cx - 5.0, cy - 3.4),
                    egui::pos2(cx + 5.0, cy - 3.4),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(cx - 2.0, cy - 5.2),
                    egui::pos2(cx + 2.0, cy - 5.2),
                ],
                stroke,
            );
            // Bin body.
            let body = vec![
                egui::pos2(cx - 3.8, cy - 3.4),
                egui::pos2(cx - 3.2, cy + 5.0),
                egui::pos2(cx + 3.2, cy + 5.0),
                egui::pos2(cx + 3.8, cy - 3.4),
            ];
            painter.add(egui::Shape::line(body, stroke));
            // Inner ribs.
            let rib = Stroke::new(1.1, color);
            painter.line_segment(
                [
                    egui::pos2(cx - 1.2, cy - 1.0),
                    egui::pos2(cx - 1.2, cy + 3.2),
                ],
                rib,
            );
            painter.line_segment(
                [
                    egui::pos2(cx + 1.2, cy - 1.0),
                    egui::pos2(cx + 1.2, cy + 3.2),
                ],
                rib,
            );
        }
        Icon::Pin => {
            // Angled thumbtack.
            let head = vec![
                egui::pos2(cx - 1.2, cy - 5.2),
                egui::pos2(cx + 4.8, cy + 0.8),
                egui::pos2(cx + 2.4, cy + 2.0),
                egui::pos2(cx - 2.4, cy - 2.8),
                egui::pos2(cx - 1.2, cy - 5.2),
            ];
            painter.add(egui::Shape::line(head, stroke));
            painter.line_segment(
                [
                    egui::pos2(cx - 0.6, cy + 0.6),
                    egui::pos2(cx - 4.8, cy + 4.8),
                ],
                Stroke::new(1.5, color),
            );
        }
        Icon::Edit => {
            // Diagonal pencil.
            let s = Stroke::new(1.35, color);
            let pts = vec![
                egui::pos2(cx - 4.6, cy + 4.6),
                egui::pos2(cx - 4.0, cy + 1.6),
                egui::pos2(cx + 2.2, cy - 4.6),
                egui::pos2(cx + 4.6, cy - 2.2),
                egui::pos2(cx - 1.6, cy + 4.0),
                egui::pos2(cx - 4.6, cy + 4.6),
            ];
            painter.add(egui::Shape::line(pts, s));
        }
        Icon::Sparkle => {
            // Crisp 4-point star.
            let outer = 5.4;
            let inner = 1.6;
            let pts = [
                egui::pos2(cx, cy - outer),
                egui::pos2(cx + inner, cy - inner),
                egui::pos2(cx + outer, cy),
                egui::pos2(cx + inner, cy + inner),
                egui::pos2(cx, cy + outer),
                egui::pos2(cx - inner, cy + inner),
                egui::pos2(cx - outer, cy),
                egui::pos2(cx - inner, cy - inner),
            ];
            painter.add(egui::Shape::convex_polygon(
                vec![pts[0], pts[1], pts[4], pts[5]],
                color,
                Stroke::NONE,
            ));
            painter.add(egui::Shape::convex_polygon(
                vec![pts[2], pts[3], pts[6], pts[7]],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Plus => {
            let r = 4.4;
            let s = Stroke::new(1.55, color);
            painter.line_segment([egui::pos2(cx - r, cy), egui::pos2(cx + r, cy)], s);
            painter.line_segment([egui::pos2(cx, cy - r), egui::pos2(cx, cy + r)], s);
        }
        Icon::Download => {
            let s = Stroke::new(1.4, color);
            // Down arrow.
            painter.line_segment([egui::pos2(cx, cy - 5.0), egui::pos2(cx, cy + 1.8)], s);
            painter.add(egui::Shape::line(
                vec![
                    egui::pos2(cx - 3.0, cy - 0.8),
                    egui::pos2(cx, cy + 2.2),
                    egui::pos2(cx + 3.0, cy - 0.8),
                ],
                s,
            ));
            // Tray.
            painter.add(egui::Shape::line(
                vec![
                    egui::pos2(cx - 4.8, cy + 2.4),
                    egui::pos2(cx - 4.8, cy + 4.8),
                    egui::pos2(cx + 4.8, cy + 4.8),
                    egui::pos2(cx + 4.8, cy + 2.4),
                ],
                s,
            ));
        }
        Icon::Refresh => {
            let radius = 4.5;
            let at = |deg: f32| {
                let rad = deg.to_radians();
                center + Vec2::new(rad.cos(), -rad.sin()) * radius
            };
            let pts: Vec<egui::Pos2> = (0..=14).map(|i| at(55.0 + i as f32 * 18.0)).collect();
            painter.add(egui::Shape::line(pts, stroke));
            let end = 310.0_f32;
            let base = at(end);
            let rad = end.to_radians();
            let fwd = Vec2::new(-rad.sin(), -rad.cos());
            let side = Vec2::new(-fwd.y, fwd.x);
            painter.add(egui::Shape::convex_polygon(
                vec![base + fwd * 3.6, base + side * 2.8, base - side * 2.8],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Camera => {
            let body =
                egui::Rect::from_min_size(egui::pos2(cx - 5.5, cy - 3.0), Vec2::new(11.0, 7.8));
            painter.rect_stroke(
                body,
                egui::CornerRadius::same(2),
                stroke,
                StrokeKind::Inside,
            );
            painter.line_segment(
                [
                    egui::pos2(cx - 2.2, cy - 4.5),
                    egui::pos2(cx + 2.2, cy - 4.5),
                ],
                stroke,
            );
            painter.circle_stroke(egui::pos2(cx, cy + 0.9), 2.1, Stroke::new(1.2, color));
        }
    }
}

/// Visual variant for shared icon+label buttons.
#[derive(Clone, Copy)]
enum ButtonStyle {
    Standard,
    Primary,
    Danger,
    Chip,
    Overlay { small: bool },
}

fn styled_icon_button(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    style: ButtonStyle,
    min_width: f32,
    height: f32,
) -> egui::Response {
    let dark = theme::is_dark(ui);
    let p = theme::palette(ui);
    let enabled = ui.is_enabled();
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let small_text = matches!(
        style,
        ButtonStyle::Chip | ButtonStyle::Overlay { small: true }
    );
    let font = if small_text {
        egui::TextStyle::Small.resolve(ui.style())
    } else {
        egui::TextStyle::Button.resolve(ui.style())
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), Color32::PLACEHOLDER);
    let icon_w = if small_text { 12.0 } else { 13.0 };
    let gap = if small_text { 5.0 } else { 6.0 };
    let pad_x = if small_text { 8.0 } else { 10.0 };
    let content_w = icon_w + gap + galley.size().x;
    let width = (content_w + pad_x * 2.0).max(min_width);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    let visuals = ui.style().interact(&response);
    let radius = match style {
        ButtonStyle::Overlay { .. } => egui::CornerRadius::same(12),
        _ => egui::CornerRadius::same(theme::RADIUS),
    };
    let (fill, stroke, fg) = match style {
        ButtonStyle::Primary => {
            let bg = if !enabled {
                theme::accent(dark).gamma_multiply(0.45)
            } else if response.is_pointer_button_down_on() {
                theme::accent_active(dark)
            } else if response.hovered() {
                theme::accent_hover(dark)
            } else {
                theme::accent(dark)
            };
            let fg = if enabled {
                Color32::WHITE
            } else {
                Color32::WHITE.gamma_multiply(0.75)
            };
            (bg, Stroke::NONE, fg)
        }
        ButtonStyle::Danger => {
            if !enabled {
                (
                    visuals.weak_bg_fill,
                    visuals.bg_stroke,
                    ERROR.gamma_multiply(0.45),
                )
            } else if response.is_pointer_button_down_on() {
                (
                    ERROR.gamma_multiply(if dark { 0.24 } else { 0.14 }),
                    Stroke::new(1.0, ERROR),
                    ERROR,
                )
            } else if response.hovered() {
                (
                    ERROR.gamma_multiply(if dark { 0.16 } else { 0.08 }),
                    Stroke::new(1.0, ERROR.gamma_multiply(0.75)),
                    ERROR,
                )
            } else {
                (visuals.weak_bg_fill, visuals.bg_stroke, ERROR)
            }
        }
        ButtonStyle::Chip => {
            let fg = if enabled {
                visuals.fg_stroke.color
            } else {
                theme::muted(ui).gamma_multiply(0.55)
            };
            let (fill, stroke) =
                if !enabled || (!response.hovered() && !response.is_pointer_button_down_on()) {
                    (
                        theme::card_fill(dark),
                        Stroke::new(1.0, theme::card_border(dark)),
                    )
                } else {
                    (visuals.weak_bg_fill, visuals.bg_stroke)
                };
            (fill, stroke, fg)
        }
        ButtonStyle::Overlay { .. } => {
            if !enabled {
                (
                    p.pill_fill.gamma_multiply(0.6),
                    Stroke::new(1.0, p.overlay_border.gamma_multiply(0.6)),
                    p.muted.gamma_multiply(0.6),
                )
            } else if response.is_pointer_button_down_on() {
                (
                    p.pill_active,
                    Stroke::new(1.0, p.accent.gamma_multiply(0.7)),
                    p.text,
                )
            } else if response.hovered() {
                (p.pill_hover, Stroke::new(1.0, p.pill_hover_border), p.text)
            } else {
                (p.pill_fill, Stroke::new(1.0, p.overlay_border), p.text)
            }
        }
        ButtonStyle::Standard => {
            let fg = if enabled {
                visuals.fg_stroke.color
            } else {
                theme::muted(ui).gamma_multiply(0.55)
            };
            (visuals.weak_bg_fill, visuals.bg_stroke, fg)
        }
    };
    let painter = ui.painter();
    painter.rect(rect, radius, fill, stroke, StrokeKind::Inside);
    let content_left = rect.center().x - content_w / 2.0;
    let icon_center = egui::pos2(content_left + icon_w / 2.0, rect.center().y);
    paint_icon(painter, icon_center, icon, fg);
    let text_pos = egui::pos2(content_left + icon_w + gap, rect.center().y);
    painter.text(text_pos, egui::Align2::LEFT_CENTER, label, font, fg);
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// Standard framed button with a leading vector icon.
pub fn icon_button_labeled(ui: &mut Ui, icon: Icon, label: &str) -> egui::Response {
    styled_icon_button(ui, icon, label, ButtonStyle::Standard, 0.0, CONTROL_HEIGHT)
}

/// Standard framed button with a leading vector icon and explicit minimum width.
pub fn icon_button_sized(ui: &mut Ui, icon: Icon, label: &str, min_width: f32) -> egui::Response {
    styled_icon_button(
        ui,
        icon,
        label,
        ButtonStyle::Standard,
        min_width,
        CONTROL_HEIGHT,
    )
}

/// Accent-filled primary button with a leading vector icon.
pub fn icon_primary_button(ui: &mut Ui, icon: Icon, label: &str) -> egui::Response {
    styled_icon_button(ui, icon, label, ButtonStyle::Primary, 76.0, CONTROL_HEIGHT)
}

/// Red-accented destructive button with a leading vector icon.
pub fn icon_danger_button(ui: &mut Ui, icon: Icon, label: &str) -> egui::Response {
    styled_icon_button(ui, icon, label, ButtonStyle::Danger, 0.0, CONTROL_HEIGHT)
}

/// Compact rounded action chip with a leading vector icon.
pub fn icon_chip_button(ui: &mut Ui, icon: Icon, label: &str) -> egui::Response {
    styled_icon_button(ui, icon, label, ButtonStyle::Chip, 0.0, 24.0)
}

/// Translucent glass pill button with a leading vector icon (for overlay headers & footers).
pub fn icon_overlay_button(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    height: f32,
    small: bool,
) -> egui::Response {
    styled_icon_button(ui, icon, label, ButtonStyle::Overlay { small }, 0.0, height)
}

/// Quiet inline action button with a leading vector icon (hover reveals a subtle pill).
pub fn icon_quiet_button(ui: &mut Ui, icon: Icon, text: &str) -> bool {
    let font = egui::TextStyle::Small.resolve(ui.style());
    let dark = theme::is_dark(ui);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), Color32::PLACEHOLDER);
    let icon_w = 12.0;
    let gap = 4.0;
    let pad_x = 6.0;
    let size = Vec2::new(
        pad_x + icon_w + gap + galley.size().x + pad_x,
        galley.size().y + 4.0,
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let active = response.is_pointer_button_down_on();
    let hovered = response.hovered() || response.has_focus();
    let (fill, text_color) = if active {
        let accent = theme::accent(dark);
        (
            accent.gamma_multiply(if dark { 0.22 } else { 0.14 }),
            accent,
        )
    } else if hovered {
        let fg = ui.visuals().text_color();
        (fg.gamma_multiply(if dark { 0.10 } else { 0.07 }), fg)
    } else {
        (Color32::TRANSPARENT, theme::muted(ui))
    };
    if fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(theme::RADIUS), fill);
    }
    let icon_center = egui::pos2(rect.left() + pad_x + icon_w / 2.0, rect.center().y);
    paint_icon(ui.painter(), icon_center, icon, text_color);
    let text_pos = egui::pos2(rect.left() + pad_x + icon_w + gap, rect.center().y);
    ui.painter()
        .text(text_pos, egui::Align2::LEFT_CENTER, text, font, text_color);
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

// Reuse(ui, icon, microphone): paint a crisp vector microphone silhouette
/// Paints a clean 14 px vector microphone icon centered at `center`.
pub fn draw_mic_icon(painter: &egui::Painter, center: egui::Pos2, color: Color32) {
    let stroke = Stroke::new(1.4, color);
    // Capsule head.
    let head =
        egui::Rect::from_center_size(egui::pos2(center.x, center.y - 2.4), Vec2::new(4.8, 7.6));
    painter.rect_filled(head, egui::CornerRadius::same(3), color);
    // U-shaped cradle around the bottom half of the capsule.
    let arc_center = egui::pos2(center.x, center.y - 0.8);
    let radius = 4.6;
    let arc: Vec<egui::Pos2> = (0..=12)
        .map(|i| {
            let angle = std::f32::consts::PI * (i as f32 / 12.0);
            egui::pos2(
                arc_center.x + radius * angle.cos(),
                arc_center.y + radius * angle.sin(),
            )
        })
        .collect();
    painter.add(egui::Shape::line(arc, stroke));
    // Vertical stem + base bar.
    let stem_top = arc_center.y + radius;
    let base_y = center.y + 6.4;
    painter.line_segment(
        [egui::pos2(center.x, stem_top), egui::pos2(center.x, base_y)],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(center.x - 2.6, base_y),
            egui::pos2(center.x + 2.6, base_y),
        ],
        stroke,
    );
}

fn draw_stop_square(painter: &egui::Painter, center: egui::Pos2, color: Color32) {
    let rect = egui::Rect::from_center_size(center, Vec2::splat(7.5));
    painter.rect_filled(rect, egui::CornerRadius::same(2), color);
}

// Reuse(ui, button, microphone): square microphone toggle button beside input fields
/// A control-height square button showing a vector microphone (or a red stop square while recording).
pub fn mic_icon_button(ui: &mut Ui, enabled: bool, recording: bool) -> egui::Response {
    let dark = theme::is_dark(ui);
    let clickable = enabled || recording;
    let sense = if clickable {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(CONTROL_HEIGHT), sense);
    let visuals = ui.style().interact(&response);
    let (fill, stroke, icon_color) = if recording {
        let base_alpha = if response.hovered() { 0.30 } else { 0.20 };
        (
            theme::ERROR.gamma_multiply(if dark { base_alpha } else { base_alpha * 0.75 }),
            Stroke::new(1.0, theme::ERROR.gamma_multiply(0.85)),
            theme::ERROR,
        )
    } else if enabled {
        (
            visuals.weak_bg_fill,
            visuals.bg_stroke,
            visuals.fg_stroke.color,
        )
    } else {
        (
            visuals.weak_bg_fill,
            visuals.bg_stroke,
            theme::muted(ui).gamma_multiply(0.6),
        )
    };
    let painter = ui.painter();
    painter.rect(rect, theme::RADIUS, fill, stroke, StrokeKind::Inside);
    let icon = if recording { Icon::Stop } else { Icon::Mic };
    paint_icon(painter, rect.center(), icon, icon_color);
    if clickable {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

// Reuse(ui, button, microphone): labeled pill/button with a vector microphone icon
/// A labeled button with a vector microphone icon on the left (or a red stop icon + "Stop" while recording).
pub fn mic_pill_button(
    ui: &mut Ui,
    label: &str,
    enabled: bool,
    recording: bool,
    height: f32,
) -> egui::Response {
    let dark = theme::is_dark(ui);
    let p = theme::palette(ui);
    let clickable = enabled || recording;
    let sense = if clickable {
        Sense::click()
    } else {
        Sense::hover()
    };
    let text = if recording { "Stop" } else { label };
    let font = if height <= 26.0 {
        egui::FontId::proportional(12.0)
    } else {
        egui::TextStyle::Button.resolve(ui.style())
    };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), Color32::PLACEHOLDER);
    let icon_w = 14.0;
    let gap = 5.0;
    let pad_x = 10.0;
    let width = pad_x + icon_w + gap + galley.size().x + pad_x;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    let radius = if height <= 26.0 {
        egui::CornerRadius::same((height / 2.0) as u8)
    } else {
        egui::CornerRadius::same(theme::RADIUS)
    };
    let (fill, stroke, fg) = if recording {
        let base_alpha = if response.hovered() { 0.30 } else { 0.20 };
        (
            theme::ERROR.gamma_multiply(if dark { base_alpha } else { base_alpha * 0.75 }),
            Stroke::new(1.0, theme::ERROR.gamma_multiply(0.85)),
            theme::ERROR,
        )
    } else if !enabled {
        (
            p.pill_fill.gamma_multiply(0.6),
            Stroke::new(1.0, p.overlay_border.gamma_multiply(0.6)),
            p.muted.gamma_multiply(0.6),
        )
    } else if response.is_pointer_button_down_on() {
        (
            p.pill_active,
            Stroke::new(1.0, p.accent.gamma_multiply(0.7)),
            p.text,
        )
    } else if response.hovered() {
        (p.pill_hover, Stroke::new(1.0, p.pill_hover_border), p.text)
    } else {
        (p.pill_fill, Stroke::new(1.0, p.overlay_border), p.text)
    };
    let painter = ui.painter();
    painter.rect(rect, radius, fill, stroke, StrokeKind::Inside);
    let icon_center = egui::pos2(rect.left() + pad_x + icon_w / 2.0, rect.center().y);
    let icon = if recording { Icon::Stop } else { Icon::Mic };
    paint_icon(painter, icon_center, icon, fg);
    let text_pos = egui::pos2(rect.left() + pad_x + icon_w + gap, rect.center().y);
    painter.text(text_pos, egui::Align2::LEFT_CENTER, text, font, fg);
    if clickable {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// An on/off switch. Keeps compact `34 x 20 px` desktop visuals inside an
/// expanded `44 x 28 px` touch hit target. Returns true when it was toggled.
pub fn switch(ui: &mut Ui, on: &mut bool) -> bool {
    let hit_size = Vec2::new(44.0, CONTROL_HEIGHT);
    let visual_size = Vec2::new(34.0, 20.0);
    let (hit_rect, response) = ui.allocate_exact_size(hit_size, Sense::click());
    // Align visual track flush with the right edge of its row slot while
    // expanding the tap area cleanly into the padding on the left and top/bottom.
    let rect = egui::Rect::from_min_size(
        egui::pos2(
            hit_rect.right() - visual_size.x,
            hit_rect.center().y - visual_size.y / 2.0,
        ),
        visual_size,
    );
    let toggled = response.clicked();
    if toggled {
        *on = !*on;
    }
    let dark = theme::is_dark(ui);
    let enabled = ui.is_enabled();
    let hovered = enabled && (response.hovered() || response.has_focus());
    let active = enabled && response.is_pointer_button_down_on();
    let track = if *on {
        if active {
            theme::accent_active(dark)
        } else if hovered {
            theme::accent_hover(dark)
        } else {
            theme::accent(dark)
        }
    } else if dark {
        if active {
            Color32::from_rgb(108, 108, 116)
        } else if hovered {
            Color32::from_rgb(98, 98, 106)
        } else {
            Color32::from_rgb(84, 84, 90)
        }
    } else if active {
        Color32::from_rgb(164, 164, 174)
    } else if hovered {
        Color32::from_rgb(176, 176, 185)
    } else {
        Color32::from_rgb(190, 190, 197)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, visual_size.y / 2.0, track);
    let knob_x = if *on {
        rect.right() - visual_size.y / 2.0
    } else {
        rect.left() + visual_size.y / 2.0
    };
    painter.circle_filled(
        egui::pos2(knob_x, rect.center().y),
        visual_size.y / 2.0 - 2.5,
        Color32::WHITE,
    );
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, true, *on, "switch"));
    if enabled {
        let _ = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    toggled
}

/// The keys of a hotkey label as separate chips: "Ctrl+Shift+/" gives
/// `["Ctrl", "Shift", "/"]`, a name such as "Copilot key" stays one chip, and a
/// trailing `+` is the plus key.
pub fn key_parts(label: &str) -> Vec<String> {
    if label.is_empty() {
        return Vec::new();
    }
    let (mods, key) = match label.strip_suffix('+') {
        Some(rest) => (rest.strip_suffix('+').unwrap_or(rest), "+"),
        None => match label.rsplit_once('+') {
            Some((mods, key)) => (mods, key),
            None => ("", label),
        },
    };
    mods.split('+')
        .filter(|m| !m.is_empty())
        .chain(std::iter::once(key))
        .map(str::to_string)
        .collect()
}

/// Keycap chips for a hotkey label: flat filled chips, borderless so keys never
/// read as clickable, as tall as the buttons beside them. For use inside a
/// right-to-left row, where the chips come out in reading order. Muted when
/// the hotkey is switched off.
pub fn keycaps(ui: &mut Ui, label: &str, on: bool) {
    const HEIGHT: f32 = CONTROL_HEIGHT;
    const PAD_X: f32 = 10.0;
    let dark = theme::is_dark(ui);
    let fill = if dark {
        Color32::from_rgb(58, 58, 64)
    } else {
        Color32::from_rgb(234, 234, 239)
    };
    let (fill, text_color) = if on {
        (fill, ui.visuals().text_color())
    } else {
        (fill.gamma_multiply(0.6), theme::muted(ui))
    };
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for part in key_parts(label).iter().rev() {
            let galley = ui.painter().layout_no_wrap(
                part.clone(),
                egui::TextStyle::Body.resolve(ui.style()),
                text_color,
            );
            let width = (galley.size().x + 2.0 * PAD_X).max(HEIGHT);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(width, HEIGHT), Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, theme::RADIUS, fill);
            painter.galley(rect.center() - galley.size() / 2.0, galley, text_color);
        }
    });
}

/// A secondary button whose action destroys something: red text, no red fill.
// Reuse(ui, badge): a small label on a faint fill of its own color
pub fn badge(ui: &mut Ui, text: &str, color: Color32) {
    let dark = theme::is_dark(ui);
    egui::Frame::new()
        .fill(color.gamma_multiply(if dark { 0.22 } else { 0.13 }))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().color(color));
        });
}

// Reuse(ui, button, primary): accent-filled primary button with hover and press feedback
/// A primary (accent-filled) button with an explicit minimum size.
pub fn primary_button_sized(ui: &mut Ui, text: &str, min_size: Vec2) -> egui::Response {
    let dark = theme::is_dark(ui);
    let base = theme::accent(dark);
    let hover = theme::accent_hover(dark);
    let active = theme::accent_active(dark);
    let enabled = ui.is_enabled();
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.weak_bg_fill = base;
        w.inactive.bg_fill = base;
        w.inactive.bg_stroke = Stroke::NONE;
        w.hovered.weak_bg_fill = hover;
        w.hovered.bg_fill = hover;
        w.hovered.bg_stroke = Stroke::NONE;
        w.active.weak_bg_fill = active;
        w.active.bg_fill = active;
        w.active.bg_stroke = Stroke::NONE;
        let response =
            ui.add(egui::Button::new(RichText::new(text).color(Color32::WHITE)).min_size(min_size));
        if enabled {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        }
    })
    .inner
}

/// A secondary button whose action destroys something: red text with a subtle
/// red hover tint and red border on hover/press.
pub fn danger_button(ui: &mut Ui, text: &str) -> egui::Response {
    let dark = theme::is_dark(ui);
    let enabled = ui.is_enabled();
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.hovered.weak_bg_fill = ERROR.gamma_multiply(if dark { 0.16 } else { 0.08 });
        w.hovered.bg_fill = w.hovered.weak_bg_fill;
        w.hovered.bg_stroke = Stroke::new(1.0, ERROR.gamma_multiply(0.75));
        w.active.weak_bg_fill = ERROR.gamma_multiply(if dark { 0.24 } else { 0.14 });
        w.active.bg_fill = w.active.weak_bg_fill;
        w.active.bg_stroke = Stroke::new(1.0, ERROR);
        let response = ui.add(egui::Button::new(RichText::new(text).color(ERROR)));
        if enabled {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        }
    })
    .inner
}

// Reuse(ui, button, chip): compact rounded action chip shared by Image and Polish
/// A compact quick-action chip (e.g. Read, Text only, Shorter, Friendlier)
/// with subtle card resting fill and standard hover/press feedback.
pub fn chip_button(ui: &mut Ui, label: &str) -> egui::Response {
    let dark = theme::is_dark(ui);
    let enabled = ui.is_enabled();
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.weak_bg_fill = theme::card_fill(dark);
        w.inactive.bg_fill = theme::card_fill(dark);
        w.inactive.bg_stroke = Stroke::new(1.0, theme::card_border(dark));
        let response = ui.add(
            egui::Button::new(RichText::new(label).small())
                .corner_radius(theme::RADIUS)
                .min_size(Vec2::new(0.0, 24.0)),
        );
        if enabled {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        }
    })
    .inner
}

// Reuse(ui, quiet_button): subtle text action button with clear hover/press pill feedback
/// A quiet inline text action (e.g. Copy, Open, Folder, Hide, Reset) that stays
/// understated at rest and shows a subtle rounded hover pill and full-contrast
/// text on hover/press.
pub fn quiet_button(ui: &mut Ui, text: &str) -> bool {
    let font = egui::TextStyle::Small.resolve(ui.style());
    let dark = theme::is_dark(ui);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE);
    let size = galley.size() + Vec2::new(10.0, 4.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let active = response.is_pointer_button_down_on();
    let hovered = response.hovered() || response.has_focus();
    let (fill, text_color) = if active {
        let accent = theme::accent(dark);
        (
            accent.gamma_multiply(if dark { 0.22 } else { 0.14 }),
            accent,
        )
    } else if hovered {
        (theme::hover_fill(dark), ui.visuals().strong_text_color())
    } else {
        (Color32::TRANSPARENT, theme::muted(ui))
    };
    if fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(5), fill);
    }
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        font,
        text_color,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// Outcome of a single frame of [`volume_slider`].
#[derive(Debug, Clone, Copy, Default)]
pub struct VolumeSlider {
    /// Value moved this frame (apply to live audio immediately).
    pub changed: bool,
    /// Pointer is actively dragging (defer disk save until release).
    pub dragging: bool,
    /// Interaction finished and should be persisted.
    pub committed: bool,
}

// Reuse(ui, slider, volume): 0-300% volume/boost slider with 100% unity notch and double-click reset
/// A volume slider spanning 0% to 300% (with a notch at 100% unity). Designed
/// for `Rows::row` right-to-left control layout: readout on the right, track on
/// the left, totalling `CONTROL_WIDTH`.
pub fn volume_slider(ui: &mut Ui, value: &mut f32) -> VolumeSlider {
    const MAX: f32 = 3.0;
    const STEP: f32 = 0.05;
    const READOUT_W: f32 = 44.0;
    const TRACK_H: f32 = 4.0;
    const KNOB_R: f32 = 7.0;

    let mut out = VolumeSlider::default();
    let dark = theme::is_dark(ui);
    let accent = theme::accent(dark);
    let pct = (*value * 100.0).round().clamp(0.0, 300.0) as u32;
    let boosted = pct > 100;
    let muted = pct == 0;

    // Rightmost: percentage readout (clicking resets to 100% when changed).
    let readout_color = if boosted {
        accent
    } else if muted {
        theme::muted(ui)
    } else {
        ui.visuals().text_color()
    };
    let (label_rect, label_resp) =
        ui.allocate_exact_size(Vec2::new(READOUT_W, CONTROL_HEIGHT), Sense::click());
    ui.painter().text(
        egui::pos2(label_rect.right(), label_rect.center().y),
        egui::Align2::RIGHT_CENTER,
        format!("{pct}%"),
        egui::TextStyle::Body.resolve(ui.style()),
        readout_color,
    );
    let label_resp = if pct != 100 {
        label_resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Click to reset to 100%")
    } else {
        label_resp.on_hover_text("100% (unity)")
    };
    if label_resp.clicked() && pct != 100 {
        *value = 1.0;
        out.changed = true;
        out.committed = true;
    }

    // Track + knob.
    let track_w = (CONTROL_WIDTH - READOUT_W - 6.0).max(80.0);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(track_w, CONTROL_HEIGHT), Sense::click_and_drag());
    let left = rect.left() + KNOB_R;
    let right = rect.right() - KNOB_R;
    let span = (right - left).max(1.0);

    if response.double_clicked() {
        if (*value - 1.0).abs() > 1e-4 {
            *value = 1.0;
            out.changed = true;
        }
        out.committed = true;
    } else if (response.dragged() || response.clicked())
        && let Some(pos) = response.interact_pointer_pos()
    {
        let frac = ((pos.x - left) / span).clamp(0.0, 1.0);
        let stepped = ((frac * MAX) / STEP).round() * STEP;
        let next = stepped.clamp(0.0, MAX);
        if (next - *value).abs() > 1e-4 {
            *value = next;
            out.changed = true;
        }
        out.dragging = response.dragged();
        if response.clicked() {
            out.committed = true;
        }
    }
    if response.drag_stopped() {
        out.committed = true;
    }

    let frac = (*value / MAX).clamp(0.0, 1.0);
    let unity_x = left + span * (1.0 / MAX);
    let knob_x = left + span * frac;
    let cy = rect.center().y;
    let painter = ui.painter();

    // Base track.
    let track_bg = if dark {
        Color32::from_rgb(72, 72, 78)
    } else {
        Color32::from_rgb(206, 206, 214)
    };
    let track_rect = egui::Rect::from_min_max(
        egui::pos2(left, cy - TRACK_H / 2.0),
        egui::pos2(right, cy + TRACK_H / 2.0),
    );
    painter.rect_filled(track_rect, TRACK_H / 2.0, track_bg);

    // Subtle 100% unity tick.
    let tick_color = if dark {
        Color32::from_rgb(130, 130, 140)
    } else {
        Color32::from_rgb(156, 156, 166)
    };
    painter.vline(
        unity_x,
        (cy - 6.0)..=(cy + 6.0),
        Stroke::new(1.0, tick_color),
    );

    // Active fill.
    if knob_x > left {
        let fill_color = if response.dragged() {
            theme::accent_active(dark)
        } else if response.hovered() {
            theme::accent_hover(dark)
        } else {
            accent
        };
        let active_rect = egui::Rect::from_min_max(
            egui::pos2(left, cy - TRACK_H / 2.0),
            egui::pos2(knob_x, cy + TRACK_H / 2.0),
        );
        painter.rect_filled(active_rect, TRACK_H / 2.0, fill_color);
    }

    // Knob.
    let knob_center = egui::pos2(knob_x, cy);
    let knob_stroke = if dark {
        Stroke::new(1.0, Color32::from_black_alpha(90))
    } else {
        Stroke::new(1.0, Color32::from_black_alpha(45))
    };
    painter.circle(knob_center, KNOB_R, Color32::WHITE, knob_stroke);

    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Drag to adjust volume (up to 300% boost); double-click for 100%");
    out
}

/// A muted group heading inside the Settings sidebar, aligned with `nav_item` labels.
pub fn nav_group_label(ui: &mut Ui, title: &str) {
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(
            RichText::new(title)
                .size(11.0)
                .strong()
                .color(theme::muted(ui)),
        );
    });
}

/// A sidebar entry: full width, a subtle accent fill when selected.
pub fn nav_item(ui: &mut Ui, label: &str, selected: bool) -> egui::Response {
    let size = Vec2::new(ui.available_width(), NAV_ITEM_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let dark = theme::is_dark(ui);
    let accent = theme::accent(dark);
    let fill = if selected {
        accent.gamma_multiply(if dark { 0.20 } else { 0.14 })
    } else if response.hovered() {
        theme::hover_fill(dark)
    } else {
        Color32::TRANSPARENT
    };
    let text_color = if selected {
        accent
    } else {
        ui.visuals().widgets.inactive.fg_stroke.color
    };
    let painter = ui.painter();
    painter.rect_filled(rect, theme::RADIUS, fill);
    painter.text(
        egui::pos2(rect.left() + 10.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::TextStyle::Body.resolve(ui.style()),
        text_color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// Reuse(ui, overlay, logo): render the app logo matched to an overlay's dark or light surface
/// Rasterizes the app logo for a dark or light surface at the screen's pixel density.
pub fn overlay_logo(ui: &mut Ui, side: f32, dark: bool) {
    let px = (side * ui.ctx().pixels_per_point()).ceil() as u32;
    let id = egui::Id::unique(("overlay-logo", dark, px));
    let texture = ui
        .ctx()
        .memory_mut(|m| m.data.get_temp::<egui::TextureHandle>(id));
    let texture = texture.unwrap_or_else(|| {
        let image = egui::ColorImage::from_rgba_premultiplied(
            [px as usize, px as usize],
            &crate::icon::logo_premultiplied(dark, px),
        );
        let texture = ui
            .ctx()
            .load_texture("overlay-logo", image, egui::TextureOptions::LINEAR);
        ui.ctx()
            .memory_mut(|m| m.data.insert_temp(id, texture.clone()));
        texture
    });
    ui.add(egui::Image::new((texture.id(), Vec2::splat(side))));
}

// Reuse(ui, overlay, button): translucent pill button styled from the active theme palette
/// Translucent pill button matching the status pill and launcher across Light, Dark, and Dead Dark.
pub fn overlay_button_resp(
    ui: &mut Ui,
    label: &str,
    min_size: Vec2,
    small: bool,
) -> egui::Response {
    let p = theme::palette(ui);
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.weak_bg_fill = p.pill_fill;
        w.inactive.bg_fill = p.pill_fill;
        w.inactive.bg_stroke = Stroke::new(1.0, p.overlay_border);
        w.hovered.weak_bg_fill = p.pill_hover;
        w.hovered.bg_fill = p.pill_hover;
        w.hovered.bg_stroke = Stroke::new(1.0, p.pill_hover_border);
        w.active.weak_bg_fill = p.pill_active;
        w.active.bg_fill = p.pill_active;
        w.active.bg_stroke = Stroke::new(1.0, p.accent.gamma_multiply(0.7));
        let text = if small {
            RichText::new(label).color(p.text).small()
        } else {
            RichText::new(label).color(p.text)
        };
        ui.add(
            egui::Button::new(text)
                .corner_radius(egui::CornerRadius::same(12))
                .min_size(min_size),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
    })
    .inner
}

pub fn overlay_button(ui: &mut Ui, label: &str, min_size: Vec2, small: bool) -> bool {
    overlay_button_resp(ui, label, min_size, small).clicked()
}

// Reuse(ui, overlay, window): unified borderless floating glass shell with draggable header and close button
/// Wraps a quick-tool viewport in the shared rounded floating glass shell
/// matching the Launcher and Status Pill across Light, Dark, and Dead Dark.
pub fn overlay_shell(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    let p = theme::palette(ui);
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show(ui, |ui| {
            let full = ui.available_size();
            egui::Frame::new()
                .fill(p.overlay_bg)
                .stroke(Stroke::new(1.0, p.overlay_border))
                .corner_radius(egui::CornerRadius::same(16))
                .inner_margin(Margin::ZERO)
                .show(ui, |ui| {
                    let inner = Vec2::new((full.x - 2.0).max(1.0), (full.y - 2.0).max(1.0));
                    ui.set_min_size(inner);
                    ui.set_max_size(inner);
                    body(ui);
                });
        });
}

/// Draggable `44 px` top header bar inside [`overlay_shell`] with logo, title,
/// optional right-aligned controls, close `×` button, and bottom hairline.
/// Returns `true` when the close button is clicked.
pub fn overlay_header(ui: &mut Ui, title: &str, right: impl FnOnce(&mut Ui)) -> bool {
    let p = theme::palette(ui);
    let mut close_clicked = false;
    egui::Panel::top("overlay-header")
        .show_separator_line(false)
        .frame(egui::Frame::NONE)
        .show(ui, |ui| {
            let row_w = ui.available_width();
            let (bar_rect, drag_resp) =
                ui.allocate_exact_size(Vec2::new(row_w, 44.0), Sense::click_and_drag());
            if drag_resp.drag_started() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            let content_rect = bar_rect.shrink2(Vec2::new(16.0, 0.0));
            let mut hdr = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(content_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            overlay_logo(&mut hdr, 20.0, p.is_dark);
            hdr.add_space(6.0);
            hdr.label(RichText::new(title).color(p.text).size(14.5).strong());
            hdr.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if overlay_close_button(ui, &p) {
                    close_clicked = true;
                }
                right(ui);
            });
            let (_, div) = ui.allocate_space(Vec2::new(row_w, 1.0));
            ui.painter().rect_filled(div, 0.0, p.divider);
        });
    close_clicked
}

/// Compact `28 x 28 px` visual close button inside a `40 x 44 px` touch hit
/// target spanning the full overlay header height.
fn overlay_close_button(ui: &mut Ui, p: &theme::Palette) -> bool {
    let (hit_rect, response) = ui.allocate_exact_size(Vec2::new(40.0, 44.0), Sense::click());
    let visual_rect = egui::Rect::from_center_size(
        egui::pos2(hit_rect.right() - 14.0, hit_rect.center().y),
        Vec2::splat(28.0),
    );
    let active = response.is_pointer_button_down_on();
    let hovered = response.hovered() || response.has_focus();
    let (fill, stroke) = if active {
        (
            p.pill_active,
            Stroke::new(1.0, p.accent.gamma_multiply(0.7)),
        )
    } else if hovered {
        (p.pill_hover, Stroke::new(1.0, p.pill_hover_border))
    } else {
        (p.pill_fill, Stroke::new(1.0, p.overlay_border))
    };
    let painter = ui.painter();
    painter.rect_filled(visual_rect, egui::CornerRadius::same(14), fill);
    painter.rect_stroke(
        visual_rect,
        egui::CornerRadius::same(14),
        stroke,
        StrokeKind::Inside,
    );
    let galley = painter.layout_no_wrap("×".to_string(), egui::FontId::proportional(14.5), p.text);
    painter.galley(visual_rect.center() - galley.size() / 2.0, galley, p.text);
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_split_into_chips() {
        assert_eq!(key_parts("Ctrl+Shift+/"), ["Ctrl", "Shift", "/"]);
        assert_eq!(key_parts("Ctrl+/"), ["Ctrl", "/"]);
        assert_eq!(key_parts("Copilot key"), ["Copilot key"]);
        assert_eq!(key_parts("F23"), ["F23"]);
        assert_eq!(key_parts("Ctrl++"), ["Ctrl", "+"]);
        assert_eq!(key_parts("+"), ["+"]);
        assert!(key_parts("").is_empty());
    }
}

//! Building blocks shared by the settings sections: boxed groups with aligned
//! rows, keycap chips, a switch, dropdowns, an editable combobox, and the
//! sidebar entry, and the logo.

use eframe::egui::{
    self, Align, Color32, ComboBox, Layout, Margin, Popup, RichText, Sense, Stroke, StrokeKind,
    TextEdit, Ui, Vec2,
};

use super::theme::{self, CONTROL_HEIGHT, ERROR, OK};
use crate::i18n;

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

    /// A label on the left with custom sublabel content (such as inline keycap
    /// chips) that wraps cleanly within the space left of `controls`.
    pub fn row_sub(
        &mut self,
        label: &str,
        sub: impl FnOnce(&mut Ui),
        controls: impl FnOnce(&mut Ui),
    ) {
        self.row_with(
            true,
            |ui| {
                let max_w = ui.available_width();
                ui.vertical(|ui| {
                    ui.set_max_width(max_w);
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.label(label);
                    sub(ui);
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
        self.note_with(|ui| {
            let color = if error { ERROR } else { theme::muted(ui) };
            ui.add(egui::Label::new(RichText::new(text).small().color(color)).wrap());
        });
    }

    /// Custom muted note content (such as an inline keycap hint) under the row above it.
    pub fn note_with(&mut self, add: impl FnOnce(&mut Ui)) {
        egui::Frame::new()
            .inner_margin(Margin {
                left: ROW_PAD_X,
                right: ROW_PAD_X,
                top: 0,
                bottom: ROW_PAD_Y,
            })
            .show(self.ui, |ui| {
                ui.set_width(ui.available_width());
                add(ui);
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

// Reuse(ui, form, text field): a single-line text field with centred text
/// A single-line text field. Build every one from this: egui's own default
/// puts the text at the top of a field that is taller than its line.
#[expect(clippy::disallowed_methods, reason = "the one place that centres it")]
pub fn line_edit(value: &mut String) -> TextEdit<'_> {
    TextEdit::singleline(value).align(egui::Align2::LEFT_CENTER)
}

/// A single-line field of the wide control width. Returns true when the user
/// finished editing (Enter or focus loss).
pub fn text(ui: &mut Ui, value: &mut String, invalid: bool) -> bool {
    short_text(ui, value, WIDE_WIDTH, invalid)
}

/// A single-line field of a given width, for codes and short values.
pub fn short_text(ui: &mut Ui, value: &mut String, width: f32, invalid: bool) -> bool {
    let response = ui.add(line_edit(value).desired_width(width));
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
    let at = options.iter().position(|(value, _)| value == current);
    let picked = dropdown(ui, id, selected, at, options, width).filter(|&i| Some(i) != at);
    if let Some(picked) = picked {
        *current = options[picked].0.clone();
    }
    picked.is_some()
}

// Reuse(ui, dropdown, action): a dropdown that adds or runs what is picked, keeping no choice
/// A dropdown without a current value: it always shows `prompt`, and returns
/// what was picked.
pub fn pick_from<T: Clone>(
    ui: &mut Ui,
    id: &str,
    prompt: &str,
    options: &[(T, String)],
) -> Option<T> {
    dropdown(ui, id, prompt, None, options, CONTROL_WIDTH).map(|i| options[i].0.clone())
}

/// The dropdown behind `choice` and `pick_from`; returns the entry picked.
fn dropdown<T>(
    ui: &mut Ui,
    id: &str,
    shown: &str,
    at: Option<usize>,
    options: &[(T, String)],
    width: f32,
) -> Option<usize> {
    let labels: Vec<&str> = options.iter().map(|(_, label)| label.as_str()).collect();
    ComboBox::from_id_salt(id)
        .width(width)
        .selected_text(shown)
        .show_ui(ui, |ui| pick_list(ui, at, &labels))
        .inner
        .flatten()
}

/// Letters typed within this many seconds of each other form one search.
const TYPE_AHEAD_SECS: f64 = 1.0;

/// What was typed into an open dropdown, and which entry the keyboard is on.
#[derive(Clone, Default)]
struct ListKeys {
    typed: String,
    typed_at: f64,
    at: usize,
    opened_at: f64,
    /// The last pass that showed the list, to notice when it opens again.
    pass: u64,
}

/// The entry `typed` leads to, starting from `at`. One letter (or the same one
/// repeated) steps through the entries starting with it; more letters narrow down.
fn type_ahead(labels: &[&str], at: usize, typed: &str) -> Option<usize> {
    let typed = i18n::fold(typed);
    let first = typed.chars().next()?;
    let same = typed.chars().all(|c| c == first);
    let (prefix, skip) = if same {
        (first.to_string(), 1)
    } else {
        (typed, 0)
    };
    (0..labels.len())
        .map(|step| (at + skip + step) % labels.len())
        .find(|&i| i18n::fold(labels[i]).starts_with(&prefix))
}

// Reuse(ui, dropdown, keyboard): the entries of an open dropdown, with type-to-select
/// The entries of an open dropdown. Typing jumps to a match, the arrow keys
/// step, Enter picks, and Escape closes. Returns the entry picked.
fn pick_list(ui: &mut Ui, selected: Option<usize>, labels: &[&str]) -> Option<usize> {
    let id = ui.scope_id().with("list-keys");
    let ctx = ui.ctx().clone();
    let pass = ctx.cumulative_pass_nr();
    let now = ui.input(|i| i.time);
    let open: Option<ListKeys> = ctx
        .data(|d| d.get_temp(id))
        .filter(|keys: &ListKeys| pass <= keys.pass + 1);
    let mut moved = open.is_none();
    let mut keys = open.unwrap_or_else(|| ListKeys {
        at: selected.unwrap_or(0),
        opened_at: now,
        ..ListKeys::default()
    });
    keys.pass = pass;
    let mut picked = None;
    // The key press that opened the list is not meant for it.
    let (text, up, down, enter) = ui.input_mut(|i| {
        if i.time <= keys.opened_at {
            return Default::default();
        }
        let mut text = String::new();
        i.events.retain(|event| match event {
            egui::Event::Text(t) => {
                text.push_str(t.trim());
                false
            }
            _ => true,
        });
        let up = i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
        let down = i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
        let enter = i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
        (text, up, down, enter)
    });
    if !text.is_empty() {
        if now - keys.typed_at > TYPE_AHEAD_SECS {
            keys.typed.clear();
        }
        keys.typed.push_str(&text);
        keys.typed_at = now;
        if let Some(found) = type_ahead(labels, keys.at, &keys.typed) {
            keys.at = found;
            moved = true;
        }
    }
    if up + down > 0 {
        let last = labels.len().saturating_sub(1);
        keys.at = (keys.at + down).min(last).saturating_sub(up);
        moved = true;
    }
    if enter && keys.at < labels.len() {
        picked = Some(keys.at);
    }
    for (i, label) in labels.iter().enumerate() {
        let response = ui.selectable_label(selected == Some(i), *label);
        if i == keys.at {
            // Every pass: egui's own arrow handling may have moved the focus on.
            response.request_focus();
            if moved {
                response.scroll_to_me(None);
            }
        }
        if response.clicked() {
            picked = Some(i);
        }
    }
    if picked.is_some() {
        // A pick by keyboard is no click, which is what closes the list.
        ui.close();
    }
    ctx.data_mut(|d| d.insert_temp(id, keys));
    picked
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
                        let at = suggestions.iter().position(|s| s == value);
                        let labels: Vec<&str> = suggestions.iter().map(String::as_str).collect();
                        if let Some(picked) = pick_list(ui, at, &labels) {
                            value.clone_from(&suggestions[picked]);
                            commit = true;
                        }
                    });
            });
        }
        let edit = ui.add(
            line_edit(value)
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
    /// Danger as a square with only the icon.
    DangerIcon,
    Chip,
    Overlay {
        small: bool,
    },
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
    let icon_only = matches!(style, ButtonStyle::DangerIcon);
    let (content_w, width) = if icon_only {
        (icon_w, height)
    } else {
        let content_w = icon_w + gap + galley.size().x;
        (content_w, (content_w + pad_x * 2.0).max(min_width))
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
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
        ButtonStyle::Danger | ButtonStyle::DangerIcon => {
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
    if !icon_only {
        let text_pos = egui::pos2(content_left + icon_w + gap, rect.center().y);
        painter.text(text_pos, egui::Align2::LEFT_CENTER, label, font, fg);
    }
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

// Reuse(ui, button, icon, delete): square icon-only destructive button for list rows
/// Square destructive button with only an icon; `label` is its tooltip and its name
/// for screen readers.
pub fn icon_only_danger_button(ui: &mut Ui, icon: Icon, label: &str) -> egui::Response {
    styled_icon_button(
        ui,
        icon,
        label,
        ButtonStyle::DangerIcon,
        0.0,
        CONTROL_HEIGHT,
    )
    .on_hover_text(label)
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
    let text = if recording {
        i18n::t("common.actions.stop")
    } else {
        label
    };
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
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::Switch,
            true,
            *on,
            i18n::t("engine.widgets.switch"),
        )
    });
    if enabled {
        let _ = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    toggled
}

/// Visual size scale for [`keycap`] chips across the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeycapSize {
    /// Settings -> Hotkeys rows (26 px tall, matches control rows).
    Regular,
    /// Floating Shortcuts cheat sheet rows (22 px tall).
    Compact,
    /// Inline inside sublabels, footers, empty states, and buttons (18 px tall).
    Inline,
}

impl KeycapSize {
    fn metrics(self) -> (f32, f32, f32, u8, f32, f32, f32) {
        // (height, font_size, pad_x, radius, gap, symbol_scale, symbol_stroke)
        match self {
            KeycapSize::Regular => (26.0, 12.5, 8.0, 6, 4.0, 5.4, 1.5),
            KeycapSize::Compact => (22.0, 12.0, 6.5, 5, 3.5, 4.7, 1.4),
            KeycapSize::Inline => (18.0, 11.5, 5.0, 4, 3.0, 4.0, 1.3),
        }
    }

    pub fn gap(self) -> f32 {
        self.metrics().4
    }
}

fn keycap_colors_for(
    resolved: theme::ResolvedTheme,
    active: bool,
) -> (Color32, Color32, Color32, Color32) {
    let p = theme::Palette::for_resolved(resolved);
    match (resolved, active) {
        (theme::ResolvedTheme::Light, true) => (
            Color32::from_rgb(247, 248, 251),
            Color32::from_rgb(194, 198, 210),
            Color32::from_rgb(172, 177, 192),
            p.text,
        ),
        (theme::ResolvedTheme::Light, false) => (
            Color32::from_rgb(239, 240, 244),
            Color32::from_rgb(216, 219, 226),
            Color32::TRANSPARENT,
            p.muted,
        ),
        (theme::ResolvedTheme::Dark, true) => (
            Color32::from_rgb(48, 52, 62),
            Color32::from_rgb(80, 86, 100),
            Color32::from_rgb(18, 20, 26),
            p.text,
        ),
        (theme::ResolvedTheme::Dark, false) => (
            Color32::from_rgb(38, 41, 49),
            Color32::from_rgb(56, 60, 70),
            Color32::TRANSPARENT,
            p.muted,
        ),
        (theme::ResolvedTheme::DeadDark, true) => (
            Color32::from_rgb(26, 29, 36),
            Color32::from_rgb(62, 66, 78),
            Color32::from_rgb(8, 9, 12),
            p.text,
        ),
        (theme::ResolvedTheme::DeadDark, false) => (
            Color32::from_rgb(18, 20, 25),
            Color32::from_rgb(40, 43, 52),
            Color32::TRANSPARENT,
            p.muted,
        ),
    }
}

fn keycap_colors(ui: &Ui, active: bool) -> (Color32, Color32, Color32, Color32) {
    keycap_colors_for(theme::resolved(ui), active)
}

fn is_vector_key_symbol(text: &str) -> bool {
    matches!(text, "⌃" | "⌥" | "⇧")
}

fn is_centered_glyph(text: &str) -> bool {
    matches!(
        text,
        "⌘" | "↩"
            | "⌫"
            | "⌦"
            | "⇥"
            | "⎋"
            | "↑"
            | "↓"
            | "←"
            | "→"
            | "⇞"
            | "⇟"
            | "↖"
            | "↘"
            | "/"
            | "+"
            | "-"
    )
}

fn is_low_punctuation(text: &str) -> bool {
    matches!(text, "." | ",")
}

/// Paints uniform-weight vector modifier symbols (`⌃`, `⌥`, `⇧`) centered in a
/// keycap so they never render as thin or top-floating font glyphs.
fn paint_key_symbol(
    painter: &egui::Painter,
    center: egui::Pos2,
    text: &str,
    scale: f32,
    stroke_w: f32,
    color: Color32,
) -> bool {
    let cx = center.x;
    let cy = center.y;
    let stroke = Stroke::new(stroke_w, color);
    match text {
        "⌃" => {
            let pts = vec![
                egui::pos2(cx - scale * 0.85, cy + scale * 0.42),
                egui::pos2(cx, cy - scale * 0.52),
                egui::pos2(cx + scale * 0.85, cy + scale * 0.42),
            ];
            painter.add(egui::Shape::line(pts, stroke));
            true
        }
        "⌥" => {
            let top = cy - scale * 0.62;
            let bot = cy + scale * 0.62;
            let main = vec![
                egui::pos2(cx - scale * 0.95, top),
                egui::pos2(cx - scale * 0.35, top),
                egui::pos2(cx + scale * 0.35, bot),
                egui::pos2(cx + scale * 0.95, bot),
            ];
            painter.add(egui::Shape::line(main, stroke));
            painter.line_segment(
                [
                    egui::pos2(cx + scale * 0.15, top),
                    egui::pos2(cx + scale * 0.95, top),
                ],
                stroke,
            );
            true
        }
        "⇧" => {
            let pts = vec![
                egui::pos2(cx, cy - scale * 0.85),
                egui::pos2(cx + scale * 0.85, cy + scale * 0.05),
                egui::pos2(cx + scale * 0.36, cy + scale * 0.05),
                egui::pos2(cx + scale * 0.36, cy + scale * 0.80),
                egui::pos2(cx - scale * 0.36, cy + scale * 0.80),
                egui::pos2(cx - scale * 0.36, cy + scale * 0.05),
                egui::pos2(cx - scale * 0.85, cy + scale * 0.05),
                egui::pos2(cx, cy - scale * 0.85),
            ];
            painter.add(egui::Shape::line(pts, stroke));
            true
        }
        _ => false,
    }
}

fn keycap_font_size(text: &str, base: f32) -> f32 {
    if is_low_punctuation(text) {
        base + 2.5
    } else if is_centered_glyph(text) {
        base + 1.0
    } else {
        base
    }
}

fn measure_keycap_width(ui: &Ui, text: &str, size: KeycapSize) -> f32 {
    let (height, base_font, pad_x, _, _, _, _) = size.metrics();
    if is_vector_key_symbol(text) {
        return height;
    }
    let font = egui::FontId::proportional(keycap_font_size(text, base_font));
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font, Color32::PLACEHOLDER);
    (galley.size().x + 2.0 * pad_x).max(height)
}

// Reuse(ui, hotkey, keycap): unified tactile keycap chip for all shortcuts across every screen
/// Paints a single tactile `<kbd>`-style keycap chip inside `rect` (or allocates
/// its own rect via [`keycap`]).
pub fn paint_keycap(ui: &Ui, rect: egui::Rect, text: &str, size: KeycapSize, active: bool) {
    let (height, base_font, _, radius, _, scale, stroke_w) = size.metrics();
    let (fill, border, lip, text_color) = keycap_colors(ui, active);
    let corner = egui::CornerRadius::same(radius);
    let painter = ui.painter();

    if lip != Color32::TRANSPARENT {
        painter.rect_filled(rect.translate(Vec2::new(0.0, 1.0)), corner, lip);
    }
    painter.rect(
        rect,
        corner,
        fill,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );

    if paint_key_symbol(painter, rect.center(), text, scale, stroke_w, text_color) {
        return;
    }

    let font = egui::FontId::proportional(keycap_font_size(text, base_font));
    let galley = painter.layout_no_wrap(text.to_string(), font, text_color);
    let pos = if is_low_punctuation(text) && galley.mesh_bounds.is_finite() {
        let mb = galley.mesh_bounds;
        egui::pos2(
            rect.center().x - mb.center().x,
            rect.center().y + height * 0.12 - mb.center().y,
        )
    } else if is_centered_glyph(text) && galley.mesh_bounds.is_finite() {
        rect.center() - galley.mesh_bounds.center().to_vec2()
    } else {
        rect.center() - galley.size() / 2.0
    };
    painter.galley(pos, galley, text_color);
}

/// Renders one tactile `<kbd>` keycap chip at `size`.
pub fn keycap(ui: &mut Ui, text: &str, size: KeycapSize, active: bool) -> egui::Response {
    let (height, _, _, _, _, _, _) = size.metrics();
    let width = measure_keycap_width(ui, text, size);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    paint_keycap(ui, rect, text, size, active);
    response
}

/// Renders a configured hotkey string inside a right-to-left layout so the
/// chips appear in reading order.
pub fn hotkey_chips_rtl(ui: &mut Ui, hotkey: &str, size: KeycapSize, active: bool) {
    let parts = crate::hotkeys::parts(hotkey);
    if parts.is_empty() {
        return;
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = size.gap();
        for part in parts.iter().rev() {
            keycap(ui, part, size, active);
        }
    });
}

/// Regular-sized keycap chips for a configured hotkey inside a right-to-left
/// Settings row, muted when the hotkey is switched off.
pub fn keycaps(ui: &mut Ui, hotkey: &str, on: bool) {
    hotkey_chips_rtl(ui, hotkey, KeycapSize::Regular, on);
}

// Reuse(ui, hotkey, hint): render inline muted copy mixed with crisp keycap chips
/// One segment of an inline shortcut hint line.
#[derive(Clone, Copy)]
pub enum HintPart<'a> {
    /// Muted prose text, wrapped word-by-word in [`hint_wrapped`].
    Text(&'a str),
    /// A configured hotkey string (e.g. `"Ctrl+Alt+4"`), rendered as platform keycaps.
    Hotkey(&'a str),
    /// Explicit key labels (e.g. `&[CMD_LABEL, "V"]`, `&["Esc"]`), rendered as keycaps.
    Keys(&'a [&'a str]),
    /// Muted middle-dot separator (`·`) with balanced spacing.
    Sep,
}

fn split_leading_punct(text: &str) -> (&str, &str) {
    let trimmed = text.trim_start();
    let Some(first) = trimmed.chars().next() else {
        return ("", "");
    };
    if matches!(first, ',' | '.' | ';' | ':' | ')' | '?' | '!') {
        let idx = first.len_utf8();
        (&trimmed[..idx], trimmed[idx..].trim_start())
    } else {
        ("", trimmed)
    }
}

enum HintItem {
    Word(String),
    Combo {
        keys: Vec<String>,
        punct: Option<String>,
    },
    Sep,
}

fn expand_hint_parts(parts: &[HintPart<'_>]) -> Vec<HintItem> {
    let mut items: Vec<HintItem> = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        match parts[i] {
            HintPart::Text(text) => {
                for word in text.split_whitespace() {
                    items.push(HintItem::Word(word.to_string()));
                }
            }
            HintPart::Hotkey(raw) => {
                let keys = crate::hotkeys::parts(raw);
                if !keys.is_empty() {
                    items.push(HintItem::Combo { keys, punct: None });
                }
            }
            HintPart::Keys(keys) => {
                let keys: Vec<String> = keys
                    .iter()
                    .filter(|k| !k.is_empty())
                    .map(|k| (*k).to_string())
                    .collect();
                if !keys.is_empty() {
                    items.push(HintItem::Combo { keys, punct: None });
                }
            }
            HintPart::Sep => {
                items.push(HintItem::Sep);
            }
        }
        // Keep leading punctuation from an immediately following Text segment
        // attached flush to its preceding keycap combo so it never gets a stray
        // gap or wraps onto a new line alone.
        if matches!(items.last(), Some(HintItem::Combo { .. }))
            && let Some(&HintPart::Text(next)) = parts.get(i + 1)
        {
            let (punct, rest) = split_leading_punct(next);
            if !punct.is_empty() {
                if let Some(HintItem::Combo { punct: slot, .. }) = items.last_mut() {
                    *slot = Some(punct.to_string());
                }
                for word in rest.split_whitespace() {
                    items.push(HintItem::Word(word.to_string()));
                }
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    items
}

fn measure_hint_item_width(ui: &Ui, item: &HintItem) -> f32 {
    let font = egui::TextStyle::Small.resolve(ui.style());
    let key_gap = KeycapSize::Inline.gap();
    match item {
        HintItem::Word(word) => {
            ui.painter()
                .layout_no_wrap(word.clone(), font, Color32::PLACEHOLDER)
                .size()
                .x
        }
        HintItem::Combo { keys, punct } => {
            let mut w = 0.0;
            for (k_idx, key) in keys.iter().enumerate() {
                if k_idx > 0 {
                    w += key_gap;
                }
                w += measure_keycap_width(ui, key, KeycapSize::Inline);
            }
            if let Some(p) = punct {
                w += 1.5
                    + ui.painter()
                        .layout_no_wrap(p.clone(), font, Color32::PLACEHOLDER)
                        .size()
                        .x;
            }
            w
        }
        HintItem::Sep => {
            4.0 + ui
                .painter()
                .layout_no_wrap("\u{b7}".to_string(), font, Color32::PLACEHOLDER)
                .size()
                .x
        }
    }
}

fn render_hint_items(ui: &mut Ui, items: &[HintItem], color: Color32) {
    let font = egui::TextStyle::Small.resolve(ui.style());
    let row_h = KeycapSize::Inline.metrics().0;
    let key_gap = KeycapSize::Inline.gap();
    for item in items {
        let item_w = measure_hint_item_width(ui, item);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(item_w, row_h), Sense::hover());
        match item {
            HintItem::Word(word) => {
                ui.painter().text(
                    egui::pos2(rect.left(), rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    word,
                    font.clone(),
                    color,
                );
            }
            HintItem::Combo { keys, punct } => {
                let mut x = rect.left();
                for (idx, key) in keys.iter().enumerate() {
                    if idx > 0 {
                        x += key_gap;
                    }
                    let w = measure_keycap_width(ui, key, KeycapSize::Inline);
                    let chip_rect = egui::Rect::from_min_size(
                        egui::pos2(x, rect.center().y - row_h / 2.0),
                        Vec2::new(w, row_h),
                    );
                    paint_keycap(ui, chip_rect, key, KeycapSize::Inline, true);
                    x += w;
                }
                if let Some(p) = punct {
                    ui.painter().text(
                        egui::pos2(x + 1.5, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        p,
                        font.clone(),
                        color,
                    );
                }
            }
            HintItem::Sep => {
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "\u{b7}",
                    font.clone(),
                    color,
                );
            }
        }
    }
}

fn measure_hint_width(ui: &Ui, items: &[HintItem]) -> f32 {
    let gap = 4.0;
    let mut total = 0.0;
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            total += gap;
        }
        total += measure_hint_item_width(ui, item);
    }
    total
}

fn render_hint_line_items(ui: &mut Ui, items: &[HintItem]) {
    let color = theme::muted(ui);
    let row_h = KeycapSize::Inline.metrics().0;
    let width = measure_hint_width(ui, items);
    ui.allocate_ui_with_layout(
        Vec2::new(width, row_h),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().interact_size.y = row_h;
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);
            render_hint_items(ui, items, color);
        },
    );
}

/// Renders a single-line hint of muted text and crisp inline keycaps.
/// Allocates its exact width so it also right-aligns cleanly inside a
/// right-to-left layout (such as a footer bar).
pub fn hint_line(ui: &mut Ui, parts: &[HintPart<'_>]) {
    let items = expand_hint_parts(parts);
    render_hint_line_items(ui, &items);
}

/// Renders a wrapping hint of muted text and crisp inline keycaps aligned cleanly
/// along each line's vertical center.
pub fn hint_wrapped(ui: &mut Ui, parts: &[HintPart<'_>]) {
    let items = expand_hint_parts(parts);
    let color = theme::muted(ui);
    let row_h = KeycapSize::Inline.metrics().0;
    ui.with_layout(
        Layout::left_to_right(Align::Center).with_main_wrap(true),
        |ui| {
            ui.spacing_mut().interact_size.y = row_h;
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);
            render_hint_items(ui, &items, color);
        },
    );
}

/// Renders a centered hint of muted text and inline keycaps (for empty states
/// and drop zones), wrapping cleanly when narrower than the line.
pub fn hint_centered(ui: &mut Ui, parts: &[HintPart<'_>]) {
    let items = expand_hint_parts(parts);
    if measure_hint_width(ui, &items) <= ui.available_width() {
        ui.vertical_centered(|ui| render_hint_line_items(ui, &items));
    } else {
        let color = theme::muted(ui);
        let row_h = KeycapSize::Inline.metrics().0;
        ui.with_layout(
            Layout::left_to_right(Align::Center).with_main_wrap(true),
            |ui| {
                ui.spacing_mut().interact_size.y = row_h;
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);
                render_hint_items(ui, &items, color);
            },
        );
    }
}

/// Renders an Area / Full screen hotkey pair with crisp inline keycaps, falling
/// back to `fallback` when both hotkeys are off.
pub fn shortcut_pair_hint(ui: &mut Ui, area: &str, full: &str, fallback: &str) {
    let has_area = !crate::hotkeys::parts(area).is_empty();
    let has_full = !crate::hotkeys::parts(full).is_empty();
    match (has_area, has_full) {
        (true, true) => hint_wrapped(
            ui,
            &[
                HintPart::Hotkey(area),
                HintPart::Text(i18n::t("engine.widgets.area")),
                HintPart::Sep,
                HintPart::Hotkey(full),
                HintPart::Text(i18n::t("engine.widgets.full_screen")),
            ],
        ),
        (true, false) => hint_wrapped(
            ui,
            &[
                HintPart::Hotkey(area),
                HintPart::Text(i18n::t("engine.widgets.area")),
            ],
        ),
        (false, true) => hint_wrapped(
            ui,
            &[
                HintPart::Hotkey(full),
                HintPart::Text(i18n::t("engine.widgets.full_screen")),
            ],
        ),
        (false, false) => {
            ui.label(RichText::new(fallback).small().color(theme::muted(ui)));
        }
    }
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
            .on_hover_text(i18n::t("engine.widgets.volume_reset_tooltip"))
    } else {
        label_resp.on_hover_text(i18n::t("engine.widgets.volume_unity_tooltip"))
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
        .on_hover_text(i18n::t("engine.widgets.volume_slider_tooltip"));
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

// Reuse(ui, overlay, button, hotkey): translucent pill button with icon, label, and inline keycaps
/// A translucent overlay pill button showing a leading vector icon, label, and
/// optional inline keycap chips for its configured hotkey.
pub fn overlay_hotkey_button(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    hotkey: &str,
    height: f32,
) -> egui::Response {
    let p = theme::palette(ui);
    let font = egui::TextStyle::Small.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), p.text);
    let parts = crate::hotkeys::parts(hotkey);
    let key_gap = KeycapSize::Inline.gap();
    let chip_h = KeycapSize::Inline.metrics().0;
    let chip_widths: Vec<f32> = parts
        .iter()
        .map(|k| measure_keycap_width(ui, k, KeycapSize::Inline))
        .collect();
    let chips_total: f32 =
        chip_widths.iter().sum::<f32>() + key_gap * chip_widths.len().saturating_sub(1) as f32;

    let pad_left = 10.0;
    let pad_right = if parts.is_empty() { 10.0 } else { 6.0 };
    let icon_w = 12.0;
    let icon_gap = 5.0;
    let chips_gap = if parts.is_empty() { 0.0 } else { 7.0 };
    let width =
        pad_left + icon_w + icon_gap + galley.size().x + chips_gap + chips_total + pad_right;

    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let (fill, stroke) = if response.is_pointer_button_down_on() {
        (
            p.pill_active,
            Stroke::new(1.0, p.accent.gamma_multiply(0.7)),
        )
    } else if response.hovered() {
        (p.pill_hover, Stroke::new(1.0, p.pill_hover_border))
    } else {
        (p.pill_fill, Stroke::new(1.0, p.overlay_border))
    };
    let radius = egui::CornerRadius::same((height / 2.0).round() as u8);
    let painter = ui.painter();
    painter.rect(rect, radius, fill, stroke, StrokeKind::Inside);

    let mut x = rect.left() + pad_left;
    paint_icon(
        painter,
        egui::pos2(x + icon_w / 2.0, rect.center().y),
        icon,
        p.text,
    );
    x += icon_w + icon_gap;
    painter.text(
        egui::pos2(x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font,
        p.text,
    );
    x += galley.size().x + chips_gap;
    for (part, w) in parts.iter().zip(chip_widths.iter()) {
        let chip_rect = egui::Rect::from_min_size(
            egui::pos2(x, rect.center().y - chip_h / 2.0),
            Vec2::new(*w, chip_h),
        );
        paint_keycap(ui, chip_rect, part, KeycapSize::Inline, true);
        x += *w + key_gap;
    }

    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_parts_attach_leading_punctuation_to_keycap_combo() {
        let items = expand_hint_parts(&[
            HintPart::Text("Paste"),
            HintPart::Keys(&["⌘", "V"]),
            HintPart::Text(", drop, or open a picture;"),
            HintPart::Hotkey("Ctrl+."),
            HintPart::Text("asks by voice."),
        ]);
        assert!(matches!(&items[0], HintItem::Word(w) if w == "Paste"));
        assert!(matches!(
            &items[1],
            HintItem::Combo { keys, punct }
                if keys == &["⌘", "V"] && punct.as_deref() == Some(",")
        ));
        assert!(matches!(&items[2], HintItem::Word(w) if w == "drop,"));
        assert!(items.iter().any(|item| matches!(
            item,
            HintItem::Combo { keys, punct } if keys.len() == 2 && punct.is_none()
        )));
    }

    #[test]
    fn keycap_palettes_have_distinct_surfaces_and_lips_in_every_theme() {
        for mode in [
            theme::ResolvedTheme::Light,
            theme::ResolvedTheme::Dark,
            theme::ResolvedTheme::DeadDark,
        ] {
            let (fill, border, lip, text) = keycap_colors_for(mode, true);
            let (off_fill, _, off_lip, off_text) = keycap_colors_for(mode, false);
            assert_ne!(
                fill, border,
                "{mode:?} active keycap needs a visible border"
            );
            assert_ne!(
                lip,
                Color32::TRANSPARENT,
                "{mode:?} active keycap should draw a subtle bottom lip"
            );
            assert_ne!(fill, text, "{mode:?} active keycap text must contrast fill");
            assert_eq!(
                off_lip,
                Color32::TRANSPARENT,
                "{mode:?} inactive keycap should stay flat"
            );
            assert_ne!(fill, off_fill);
            assert_ne!(text, off_text);
        }
    }

    #[test]
    fn keycaps_and_row_sub_render_within_column_bounds() {
        let ctx = egui::Context::default();
        let screen =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), Vec2::new(COLUMN_WIDTH, 500.0));
        let mut group_rect = egui::Rect::NOTHING;
        let mut left_rects = Vec::new();
        let mut right_rects = Vec::new();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.set_max_width(COLUMN_WIDTH);
                    group(ui, Some("Read screen with AI"), |rows| {
                        rows.row_sub(
                            "Read now",
                            |ui| {
                                shortcut_pair_hint(ui, "Ctrl+Alt+4", "Ctrl+Alt+3", "Fallback");
                                left_rects.push(ui.min_rect());
                            },
                            |ui| {
                                let r1 = ui.button("Full screen").rect;
                                let r2 = ui.button("Area").rect;
                                right_rects.push(r1.union(r2));
                            },
                        );
                        rows.row_sub(
                            "Image window",
                            |ui| {
                                hint_wrapped(
                                    ui,
                                    &[
                                        HintPart::Text("Paste"),
                                        HintPart::Keys(&["⌘", "V"]),
                                        HintPart::Text(", drop, or open a picture;"),
                                        HintPart::Hotkey("Ctrl+."),
                                        HintPart::Text("asks about it by voice."),
                                    ],
                                );
                                left_rects.push(ui.min_rect());
                            },
                            |ui| {
                                right_rects.push(ui.button("Open").rect);
                            },
                        );
                        rows.row_sub(
                            "Replace directly on voice edit",
                            |ui| {
                                hint_wrapped(
                                    ui,
                                    &[
                                        HintPart::Text("Select text, press"),
                                        HintPart::Hotkey("Ctrl+Alt+E"),
                                        HintPart::Text(
                                            ", and speak an edit. Off reviews in Polish first; On replaces right away.",
                                        ),
                                    ],
                                );
                                left_rects.push(ui.min_rect());
                            },
                            |ui| {
                                let mut on = false;
                                switch(ui, &mut on);
                                right_rects.push(ui.min_rect());
                            },
                        );
                        rows.row_sub(
                            "After wrapped row",
                            |ui| {
                                hint_wrapped(ui, &[HintPart::Text("Next row sublabel")]);
                                left_rects.push(ui.min_rect());
                            },
                            |ui| {
                                right_rects.push(ui.button("Open").rect);
                            },
                        );
                    });
                    group_rect = ui.min_rect();
                });
            },
        );
        output.textures_delta.clear();
        assert!(
            group_rect.height() >= 180.0 && group_rect.width() <= COLUMN_WIDTH + 1.0,
            "expected keycap rows to render within column width, got {group_rect:?}"
        );
        for (idx, (left, right)) in left_rects.iter().zip(right_rects.iter()).enumerate() {
            assert!(
                left.right() <= right.left() + 1.0,
                "row {idx}: left sublabel ({left:?}) must not overlap right controls ({right:?})"
            );
            if idx > 0 {
                assert!(
                    left.top() >= left_rects[idx - 1].bottom() + f32::from(ROW_PAD_Y),
                    "row {idx} ({left:?}) crowded or overlapped row {} ({:?})",
                    idx - 1,
                    left_rects[idx - 1]
                );
            }
        }
    }

    #[test]
    fn text_sits_in_the_middle_of_a_single_line_field() {
        let ctx = egui::Context::default();
        theme::apply(&ctx, crate::config::AppTheme::System);
        for typed in ["", "typed"] {
            let mut value = typed.to_string();
            let mut field = egui::Rect::NOTHING;
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                field = ui.add(line_edit(&mut value).hint_text("hint")).rect;
            });
            output.textures_delta.clear();
            let line = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if !t.galley.is_empty() => {
                        Some(t.galley.rect.translate(t.pos.to_vec2()))
                    }
                    _ => None,
                })
                .expect("the field paints its text");
            let off = line.center().y - field.center().y;
            assert!(off.abs() <= 0.5, "{typed:?} is {off} px off the middle");
        }
    }

    #[test]
    fn hint_line_hugs_right_edge_in_rtl_footer() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), Vec2::new(600.0, 60.0));
        let mut rtl_hint_rect = egui::Rect::NOTHING;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let before = ui.cursor();
                            hint_line(
                                ui,
                                &[
                                    HintPart::Hotkey("Ctrl+Alt+/"),
                                    HintPart::Text("Toggle"),
                                    HintPart::Sep,
                                    HintPart::Keys(&["Esc"]),
                                    HintPart::Text("Close"),
                                ],
                            );
                            rtl_hint_rect = egui::Rect::from_min_max(
                                egui::pos2(ui.min_rect().left(), before.top()),
                                egui::pos2(before.right(), ui.min_rect().bottom()),
                            );
                        });
                    });
            },
        );
        output.textures_delta.clear();
        assert!(
            (600.0 - rtl_hint_rect.right()).abs() <= 1.0,
            "RTL hint_line should hug the right edge, got {rtl_hint_rect:?}"
        );
        assert!(
            rtl_hint_rect.left() > 350.0,
            "RTL hint_line should allocate only its measured width, got {rtl_hint_rect:?}"
        );
    }

    #[test]
    fn icon_only_buttons_are_square_whatever_they_are_called() {
        let ctx = egui::Context::default();
        let mut sizes = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            sizes = ["Remove German", "Remove Auto-detect"]
                .map(|label| icon_only_danger_button(ui, Icon::Trash, label).rect.size())
                .to_vec();
        });
        output.textures_delta.clear();
        assert_eq!(sizes, [Vec2::splat(CONTROL_HEIGHT); 2]);
    }

    #[test]
    fn typing_in_a_list_finds_entries_by_their_first_letters() {
        let labels = [
            "Choose…",
            "Finnish",
            "French",
            "German",
            "Greek",
            "Österreich",
        ];
        assert_eq!(type_ahead(&labels, 0, "g"), Some(3));
        assert_eq!(type_ahead(&labels, 3, "gg"), Some(4), "again: the next one");
        assert_eq!(type_ahead(&labels, 4, "g"), Some(3), "and around");
        assert_eq!(type_ahead(&labels, 3, "gr"), Some(4), "more letters narrow");
        assert_eq!(type_ahead(&labels, 3, "ge"), Some(3), "a match stays");
        assert_eq!(type_ahead(&labels, 0, "ö"), Some(5));
        assert_eq!(
            type_ahead(&labels, 0, "os"),
            Some(5),
            "accents are optional"
        );
        assert_eq!(type_ahead(&labels, 2, "x"), None);
        assert_eq!(type_ahead(&[], 0, "a"), None);
    }

    /// Runs an open dropdown list, one event batch per frame, and returns the
    /// entry picked.
    fn press_in_list(frames: Vec<Vec<egui::Event>>) -> Option<usize> {
        let ctx = egui::Context::default();
        let mut picked = None;
        for (i, events) in std::iter::once(Vec::new()).chain(frames).enumerate() {
            let input = egui::RawInput {
                time: Some(i as f64 * 0.1),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let labels = ["Choose…", "French", "German", "Greek"];
                picked = pick_list(ui, Some(0), &labels).or(picked);
            });
            output.textures_delta.clear();
        }
        picked
    }

    #[test]
    fn a_list_is_picked_from_with_the_keyboard() {
        let text = |t: &str| vec![egui::Event::Text(t.into())];
        let key = |key| {
            vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        let enter = || key(egui::Key::Enter);
        let down = || key(egui::Key::ArrowDown);
        assert_eq!(press_in_list(vec![text("g"), Vec::new()]), None);
        assert_eq!(press_in_list(vec![text("g"), enter()]), Some(2));
        assert_eq!(press_in_list(vec![text("g"), text("r"), enter()]), Some(3));
        assert_eq!(press_in_list(vec![down(), down(), enter()]), Some(2));
        assert_eq!(
            press_in_list(vec![text("g"), key(egui::Key::ArrowUp), enter()]),
            Some(1)
        );
        assert_eq!(
            press_in_list(vec![down(), down(), down(), down(), down(), enter()]),
            Some(3),
            "the arrows stop at the end"
        );
    }
}

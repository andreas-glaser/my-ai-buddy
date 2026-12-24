//! The History section: a switch, a size limit, search and kind filter, and the
//! stored entries. Entries are read from disk only while the section is open.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, FontId, Layout, Margin, RichText, Sense, Stroke, Ui, text::LayoutJob,
};

use super::languages;
use super::task::Task;
use super::theme::{self, Tint};
use super::widgets::{self, HintPart};
use crate::audio_file;
use crate::config::HistoryConfig;
use crate::engine::Shared;
use crate::folder;
use crate::history::{Entry, Kind, Store, Timings, unix_now};
use crate::i18n;
use crate::output;
use crate::picture::{self, Picture};

const COPIED_SHOWN: Duration = Duration::from_millis(1500);
const LIMITS: [u32; 4] = [100, 500, 1000, 5000];
const PAGE_SIZE: usize = 25;
/// Height of a collapsed card.
const CARD_HEIGHT: f32 = 76.0;
const CARD_GAP: f32 = 8.0;
/// Preview height inside an expanded History card until clicked to expand.
const PREVIEW_HEIGHT: f32 = 180.0;

type Loaded = Result<Vec<Entry>, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindFilter {
    All,
    Only(Kind),
}

impl KindFilter {
    fn matches(self, kind: Kind) -> bool {
        match self {
            KindFilter::All => true,
            KindFilter::Only(only) => only == kind,
        }
    }
}

pub struct HistoryView {
    entries: Vec<Entry>,
    /// Bumped whenever `entries` is replaced, so the filtered list is rebuilt.
    generation: u64,
    error: Option<String>,
    query: String,
    kind: KindFilter,
    visible: Vec<usize>,
    visible_for: Option<(String, KindFilter, u64, usize)>,
    /// Zero-based page index into `visible`.
    page: usize,
    scroll_to_top: bool,
    expanded: Option<usize>,
    /// Cap from the settings; the file is only trimmed on the next append.
    cap: usize,
    /// History revision the shown entries were loaded at; `None` while closed.
    loaded_rev: Option<u64>,
    /// Latest revision seen from the engine.
    current_rev: u64,
    /// Revision current when the running load started.
    load_rev: u64,
    confirm_clear: bool,
    /// (entry, block, when): the block that was just copied.
    copied: Option<(usize, u8, Instant)>,
    load: Task<Loaded>,
    reload_pending: bool,
    clear: Task<Result<(), String>>,
    /// Saved picture loaded for the currently expanded image entry only.
    preview_for: Option<String>,
    preview_load: Task<Result<Arc<Picture>, String>>,
    preview_picture: Option<Arc<Picture>>,
    preview_texture: Option<egui::TextureHandle>,
    preview_expanded: bool,
    copy_image: Task<Result<(), String>>,
}

/// What the user changed in the section this frame.
#[derive(Default)]
pub struct Changes {
    pub enabled: Option<bool>,
    pub max_entries: Option<u32>,
    pub reopen_image: Option<Arc<Picture>>,
    pub reopen_polish: Option<(String, String)>,
    pub reopen_inbox: Option<String>,
}

enum Reopen {
    Image(Arc<Picture>),
    Polish(String, String),
    Inbox(String),
}

enum RowAction {
    Toggle,
    Copy(u8, String),
    CopyImage,
    OpenFile(PathBuf),
    RevealFile(PathBuf),
    Reopen,
    ReopenPolish,
    ReopenInbox,
    TogglePreview,
}

impl HistoryView {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            generation: 0,
            error: None,
            query: String::new(),
            kind: KindFilter::All,
            visible: Vec::new(),
            visible_for: None,
            page: 0,
            scroll_to_top: false,
            expanded: None,
            cap: usize::MAX,
            loaded_rev: None,
            current_rev: 0,
            load_rev: 0,
            confirm_clear: false,
            copied: None,
            load: Task::idle(),
            reload_pending: false,
            clear: Task::idle(),
            preview_for: None,
            preview_load: Task::idle(),
            preview_picture: None,
            preview_texture: None,
            preview_expanded: false,
            copy_image: Task::idle(),
        }
    }

    fn clear_preview(&mut self) {
        self.preview_for = None;
        self.preview_picture = None;
        self.preview_texture = None;
        self.preview_expanded = false;
    }

    fn set_entries(&mut self, entries: Vec<Entry>) {
        self.entries = entries;
        self.generation += 1;
        self.page = 0;
        self.scroll_to_top = true;
        self.expanded = None;
        self.copied = None;
        self.clear_preview();
    }

    /// Swaps in freshly loaded entries, keeping the open entry and copied mark.
    fn replace_entries(&mut self, new: Vec<Entry>) {
        let old = &self.entries;
        let expanded = self.expanded.and_then(|i| remap_index(old, i, &new));
        let copied = self
            .copied
            .and_then(|(i, block, at)| remap_index(old, i, &new).map(|n| (n, block, at)));
        self.expanded = expanded;
        self.copied = copied;
        self.entries = new;
        self.generation += 1;
    }

    pub fn reload(&mut self, ctx: &egui::Context) {
        if self.load.running() {
            self.reload_pending = true;
            return;
        }
        self.load_rev = self.current_rev;
        self.load
            .spawn(ctx, || Store::open().and_then(|s| s.load()));
    }

    /// Forget everything held in memory (the file stays as it is).
    pub fn release(&mut self) {
        self.set_entries(Vec::new());
        self.loaded_rev = None;
        self.reload_pending = false;
        self.confirm_clear = false;
        self.query.clear();
        self.kind = KindFilter::All;
    }

    pub fn poll(&mut self, ctx: &egui::Context, shared: &Shared) {
        self.current_rev = shared.data_rev();
        if let Some(result) = self
            .load
            .poll_or(|| Err(i18n::t("history.errors.load_stopped").into()))
        {
            match result {
                Ok(entries) => {
                    if self.loaded_rev.is_some() {
                        self.replace_entries(entries);
                    } else {
                        self.set_entries(entries);
                    }
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
            // Also after an error, so a failing read is not retried every frame.
            self.loaded_rev = Some(self.load_rev);
            if std::mem::take(&mut self.reload_pending) {
                self.reload(ctx);
            }
        }
        if let Some(result) = self
            .clear
            .poll_or(|| Err(i18n::t("history.errors.clear_stopped").into()))
        {
            if let Err(e) = result {
                self.error = Some(e);
            }
            // The file changed, so other views must reload too.
            shared.bump_data_rev();
            self.current_rev = shared.data_rev();
        }
        if let Some(result) = self
            .preview_load
            .poll_or(|| Err(i18n::t("history.errors.load_image_stopped").into()))
        {
            match result {
                Ok(picture) => {
                    self.preview_picture = Some(picture);
                    self.preview_texture = None;
                }
                Err(_) => {
                    self.preview_picture = None;
                    self.preview_texture = None;
                }
            }
        }
        if let Some(result) = self
            .copy_image
            .poll_or(|| Err(i18n::t("history.errors.copy_screenshot_stopped").into()))
            && let Err(e) = result
        {
            self.copied = None;
            self.error = Some(e);
        }
        if !self.load.running() && needs_reload(self.loaded_rev, self.current_rev) {
            self.reload(ctx);
        }
    }

    fn sync_preview(&mut self, ctx: &egui::Context) {
        let wanted = self
            .expanded
            .and_then(|i| self.entries.get(i))
            .and_then(|e| e.image.clone());
        if wanted == self.preview_for {
            if let Some(picture) = &self.preview_picture
                && self.preview_texture.is_none()
            {
                let p = &picture.preview;
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [p.width as usize, p.height as usize],
                    &p.rgba,
                );
                self.preview_texture =
                    Some(ctx.load_texture("history-preview", image, egui::TextureOptions::LINEAR));
            }
            return;
        }
        self.clear_preview();
        if let Some(name) = wanted {
            self.preview_for = Some(name.clone());
            self.preview_load.spawn(ctx, move || {
                let store = Store::open()?;
                let path = store
                    .image_path(&name)
                    .ok_or_else(|| i18n::t("history.errors.invalid_image_name").to_string())?;
                picture::from_path(&path).map(Arc::new)
            });
        }
    }

    fn refresh_visible(&mut self) {
        let key = (self.query.clone(), self.kind, self.generation, self.cap);
        if self.visible_for.as_ref() != Some(&key) {
            let filter_changed = self
                .visible_for
                .as_ref()
                .is_some_and(|(q, k, _, _)| q != &self.query || *k != self.kind);
            let capped = &self.entries[..self.cap.min(self.entries.len())];
            self.visible = filter_indices(capped, &self.query, self.kind);
            self.visible_for = Some(key);
            if filter_changed {
                self.page = 0;
                self.scroll_to_top = true;
            }
            let pages = page_count(self.visible.len(), PAGE_SIZE);
            if pages == 0 {
                self.page = 0;
            } else if self.page >= pages {
                self.page = pages - 1;
            }
            self.expanded = self.expanded.filter(|e| self.visible.contains(e));
        }
    }

    /// `dictation_hotkey` is the readable label of the Dictation hotkey, for the empty state.
    pub fn show(&mut self, ui: &mut Ui, config: &HistoryConfig, dictation_hotkey: &str) -> Changes {
        let mut changes = Changes::default();
        let pad_sides = Margin::symmetric(widgets::PAGE_PAD_X, 0);
        let mut list_ready = false;
        widgets::page_column(ui, pad_sides, |ui| {
            let mut enabled = config.enabled;
            let mut limit = config.max_entries;
            let limit_options: Vec<(u32, String)> = limit_values(limit)
                .into_iter()
                .map(|n| (n, i18n::tp("history.limit_entries", u64::from(n), &[])))
                .collect();
            widgets::group(ui, None, |rows| {
                rows.row(
                    i18n::t("history.settings.keep"),
                    Some(i18n::t("history.settings.local_only")),
                    |ui| {
                        if widgets::switch(ui, &mut enabled) {
                            changes.enabled = Some(enabled);
                        }
                    },
                );
                if config.enabled {
                    rows.row(i18n::t("history.settings.max_entries"), None, |ui| {
                        if widgets::choice(ui, "history-limit", &mut limit, &limit_options) {
                            changes.max_entries = Some(limit);
                        }
                    });
                }
            });
            if !config.enabled {
                return;
            }
            self.cap = config.max_entries as usize;
            self.refresh_visible();
            let total = self.entries.len().min(self.cap);
            let range = page_range(self.visible.len(), self.page, PAGE_SIZE);
            ui.label(
                RichText::new(summary_text(self.visible.len(), total, range))
                    .small()
                    .color(theme::muted(ui)),
            );
            ui.add_space(6.0);
            let toolbar = egui::vec2(ui.available_width(), theme::CONTROL_HEIGHT);
            ui.allocate_ui_with_layout(toolbar, Layout::right_to_left(Align::Center), |ui| {
                self.clear_controls(ui);
                let kinds = [
                    (
                        KindFilter::All,
                        i18n::t("history.filter.all_kinds").to_string(),
                    ),
                    (
                        KindFilter::Only(Kind::Launcher),
                        kind_label(Kind::Launcher).to_string(),
                    ),
                    (
                        KindFilter::Only(Kind::VoiceCommand),
                        kind_label(Kind::VoiceCommand).to_string(),
                    ),
                    (
                        KindFilter::Only(Kind::Dictation),
                        kind_label(Kind::Dictation).to_string(),
                    ),
                    (
                        KindFilter::Only(Kind::Translate),
                        kind_label(Kind::Translate).to_string(),
                    ),
                    (
                        KindFilter::Only(Kind::Ask),
                        kind_label(Kind::Ask).to_string(),
                    ),
                    (
                        KindFilter::Only(Kind::Polish),
                        kind_label(Kind::Polish).to_string(),
                    ),
                    (
                        KindFilter::Only(Kind::Inbox),
                        kind_label(Kind::Inbox).to_string(),
                    ),
                    (
                        KindFilter::Only(Kind::Image),
                        kind_label(Kind::Image).to_string(),
                    ),
                    (
                        KindFilter::Only(Kind::Screenshot),
                        kind_label(Kind::Screenshot).to_string(),
                    ),
                    (
                        KindFilter::Only(Kind::Transcribe),
                        kind_label(Kind::Transcribe).to_string(),
                    ),
                ];
                widgets::choice_width(ui, "history-kind", &mut self.kind, &kinds, 156.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text(i18n::t("history.filter.search_hint"))
                        .desired_width(ui.available_width()),
                );
            });
            if let Some(error) = &self.error {
                widgets::error(ui, error);
            }
            ui.add_space(8.0);

            if self.load.running() && self.entries.is_empty() {
                widgets::busy_small(ui, i18n::t("history.loading"));
                return;
            }
            self.refresh_visible();
            if self.entries.is_empty() {
                if dictation_hotkey.is_empty() {
                    empty_state(ui, i18n::t("history.empty.no_hotkey"));
                } else {
                    ui.add_space(48.0);
                    widgets::hint_centered(
                        ui,
                        &[
                            HintPart::Text(i18n::t("history.empty.with_hotkey_prefix")),
                            HintPart::Hotkey(dictation_hotkey),
                            HintPart::Text(i18n::t("history.empty.with_hotkey_suffix")),
                        ],
                    );
                }
            } else if self.visible.is_empty() {
                empty_state(ui, i18n::t("history.empty.no_matches"));
            } else {
                list_ready = true;
            }
        });
        if list_ready {
            self.sync_preview(ui.ctx());
            let pages = page_count(self.visible.len(), PAGE_SIZE);
            if pages > 1 {
                self.pagination_bar(ui, pages);
            }
            match self.list(ui) {
                Some(Reopen::Image(picture)) => changes.reopen_image = Some(picture),
                Some(Reopen::Polish(original, polished)) => {
                    changes.reopen_polish = Some((original, polished));
                }
                Some(Reopen::Inbox(note_id)) => changes.reopen_inbox = Some(note_id),
                None => {}
            }
        }
        changes
    }

    fn pagination_bar(&mut self, ui: &mut Ui, total_pages: usize) {
        let dark = theme::is_dark(ui);
        let fill = ui.visuals().panel_fill;
        let accent = theme::accent(dark);
        let current = self.page.min(total_pages.saturating_sub(1));
        let mut next_page = None;
        egui::Panel::bottom("history-pagination")
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(fill).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                let top = ui.max_rect().top();
                ui.painter().hline(
                    ui.max_rect().x_range(),
                    top,
                    Stroke::new(1.0, theme::card_border(dark)),
                );
                widgets::page_column(ui, Margin::symmetric(widgets::PAGE_PAD_X, 10), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(i18n::tf(
                                "history.pagination.page_of",
                                &[
                                    ("current", &i18n::format_number((current + 1) as u64)),
                                    ("total", &i18n::format_number(total_pages as u64)),
                                ],
                            ))
                            .small()
                            .color(theme::muted(ui)),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if ui
                                .add_enabled(
                                    current + 1 < total_pages,
                                    egui::Button::new(i18n::t("history.pagination.next"))
                                        .min_size(egui::vec2(0.0, 24.0)),
                                )
                                .clicked()
                            {
                                next_page = Some(current + 1);
                            }
                            for item in page_items(current, total_pages).into_iter().rev() {
                                match item {
                                    PageItem::Ellipsis => {
                                        ui.label(
                                            RichText::new("…").small().color(theme::muted(ui)),
                                        );
                                    }
                                    PageItem::Page(p) => {
                                        let selected = p == current;
                                        let label = (p + 1).to_string();
                                        let clicked = ui
                                            .scope(|ui| {
                                                if selected {
                                                    let w = &mut ui.visuals_mut().widgets;
                                                    let tint = accent.gamma_multiply(if dark {
                                                        0.22
                                                    } else {
                                                        0.14
                                                    });
                                                    w.inactive.weak_bg_fill = tint;
                                                    w.inactive.bg_fill = tint;
                                                    w.inactive.bg_stroke = Stroke::new(
                                                        1.0,
                                                        accent.gamma_multiply(0.5),
                                                    );
                                                    w.hovered.weak_bg_fill = tint;
                                                    w.hovered.bg_fill = tint;
                                                    w.hovered.bg_stroke = Stroke::new(1.0, accent);
                                                }
                                                let text = if selected {
                                                    RichText::new(label)
                                                        .small()
                                                        .strong()
                                                        .color(accent)
                                                } else {
                                                    RichText::new(label).small()
                                                };
                                                ui.add(
                                                    egui::Button::new(text)
                                                        .min_size(egui::vec2(26.0, 24.0)),
                                                )
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .clicked()
                                            })
                                            .inner;
                                        if clicked && !selected {
                                            next_page = Some(p);
                                        }
                                    }
                                }
                            }
                            if ui
                                .add_enabled(
                                    current > 0,
                                    egui::Button::new(i18n::t("history.pagination.prev"))
                                        .min_size(egui::vec2(0.0, 24.0)),
                                )
                                .clicked()
                            {
                                next_page = Some(current - 1);
                            }
                        });
                    });
                });
            });
        if let Some(page) = next_page {
            self.page = page;
            self.scroll_to_top = true;
            self.expanded = None;
            self.clear_preview();
        }
    }

    fn clear_controls(&mut self, ui: &mut Ui) {
        if self.confirm_clear {
            if ui.button(i18n::t("history.confirm.no")).clicked() {
                self.confirm_clear = false;
            }
            if widgets::danger_button(ui, i18n::t("history.confirm.yes_clear")).clicked() {
                self.confirm_clear = false;
                self.set_entries(Vec::new());
                let ctx = ui.ctx().clone();
                self.clear
                    .spawn(&ctx, || Store::open().and_then(|s| s.clear()));
            }
            ui.label(i18n::t("history.confirm.clear_all"));
        } else if ui
            .add_enabled_ui(!self.clear.running() && !self.entries.is_empty(), |ui| {
                widgets::icon_danger_button(
                    ui,
                    widgets::Icon::Trash,
                    i18n::t("history.actions.clear_history"),
                )
            })
            .inner
            .clicked()
        {
            self.confirm_clear = true;
        }
    }

    /// Renders the current page of matching entries at their natural height.
    /// Returns a picture or polish session to reopen when clicked.
    fn list(&mut self, ui: &mut Ui) -> Option<Reopen> {
        let now = unix_now();
        let range = page_range(self.visible.len(), self.page, PAGE_SIZE);
        let mut action: Option<(usize, RowAction)> = None;
        let preview = ExpandedPreview {
            texture: self.preview_texture.as_ref(),
            loading: self.preview_load.running(),
            expanded: self.preview_expanded,
        };
        let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_top) {
            area = area.vertical_scroll_offset(0.0);
        }
        area.show(ui, |ui| {
            widgets::page_column(
                ui,
                Margin {
                    left: widgets::PAGE_PAD_X,
                    right: widgets::PAGE_PAD_X,
                    top: 0,
                    bottom: widgets::PAGE_PAD_Y,
                },
                |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for &index in &self.visible[range] {
                        let entry = &self.entries[index];
                        let copied = self
                            .copied
                            .filter(|(i, _, at)| *i == index && at.elapsed() < COPIED_SHOWN)
                            .map(|(_, block, _)| block);
                        let row_action = if self.expanded == Some(index) {
                            expanded_row(ui, entry, now, copied, &preview)
                        } else {
                            collapsed_row(ui, entry, now, copied)
                        };
                        if let Some(a) = row_action {
                            action = Some((index, a));
                        }
                    }
                },
            );
        });

        match action {
            Some((index, RowAction::Toggle)) => {
                self.expanded = if self.expanded == Some(index) {
                    None
                } else {
                    Some(index)
                };
                None
            }
            Some((index, RowAction::Copy(block, text))) => {
                ui.ctx().copy_text(text);
                self.copied = Some((index, block, Instant::now()));
                ui.ctx().request_repaint_after(COPIED_SHOWN);
                None
            }
            Some((index, RowAction::CopyImage)) => {
                if let Some(entry) = self.entries.get(index) {
                    let file = entry.file.clone().map(PathBuf::from);
                    let image = entry.image.clone();
                    self.error = None;
                    self.copied = Some((index, 0, Instant::now()));
                    ui.ctx().request_repaint_after(COPIED_SHOWN);
                    self.copy_image
                        .spawn(ui.ctx(), move || copy_entry_image(file, image));
                }
                None
            }
            Some((_, RowAction::OpenFile(path))) => {
                if let Err(e) = folder::open_path(&path) {
                    self.error = Some(e);
                }
                None
            }
            Some((_, RowAction::RevealFile(path))) => {
                if let Err(e) = folder::reveal(&path) {
                    self.error = Some(e);
                }
                None
            }
            Some((_, RowAction::Reopen)) => self.preview_picture.clone().map(Reopen::Image),
            Some((index, RowAction::ReopenPolish)) => self
                .entries
                .get(index)
                .map(|e| Reopen::Polish(e.transcript.clone(), e.output.clone())),
            Some((index, RowAction::ReopenInbox)) => self
                .entries
                .get(index)
                .and_then(|e| e.file.clone())
                .map(Reopen::Inbox),
            Some((_, RowAction::TogglePreview)) => {
                self.preview_expanded = !self.preview_expanded;
                None
            }
            None => None,
        }
    }
}

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Dictation => i18n::t("history.kinds.dictation"),
        Kind::Ask => i18n::t("history.kinds.ask"),
        Kind::Translate => i18n::t("history.kinds.translate"),
        Kind::Polish => i18n::t("history.kinds.polish"),
        Kind::Inbox => i18n::t("history.kinds.inbox"),
        Kind::Image => i18n::t("history.kinds.image"),
        Kind::Screenshot => i18n::t("history.kinds.screenshot"),
        Kind::Transcribe => i18n::t("history.kinds.transcribe"),
        Kind::Launcher => i18n::t("history.kinds.launcher"),
        Kind::VoiceCommand => i18n::t("history.kinds.voice_command"),
    }
}

fn badge_text(entry: &Entry) -> String {
    match (entry.kind, &entry.target_language) {
        (Kind::Translate, Some(language)) if !language.is_empty() => {
            let localized = languages::display_name_for_english_name(language);
            i18n::tf("history.badge.translate_to", &[("language", &localized)])
        }
        (kind, _) => kind_label(kind).to_string(),
    }
}

/// The base color of a kind's badge.
pub fn kind_color(kind: Kind, dark: bool) -> Color32 {
    let tint = match kind {
        Kind::Dictation => Tint::Blue,
        Kind::Translate => Tint::Purple,
        Kind::Ask => Tint::Green,
        Kind::Polish => Tint::Rose,
        Kind::Inbox => Tint::Amber,
        Kind::Image => Tint::Amber,
        Kind::Screenshot => Tint::Teal,
        Kind::Transcribe => Tint::Purple,
        Kind::Launcher => Tint::Blue,
        Kind::VoiceCommand => Tint::Green,
    };
    theme::tint(tint, dark)
}

/// "0:07" for a recording length; whole seconds, rounded down.
pub fn format_clock(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// "0.9 s" under a minute, "1:05" above; `decimals` is for the seconds form.
pub fn format_duration(ms: u64, decimals: usize) -> String {
    if ms >= 60_000 {
        format_clock(ms)
    } else {
        let value = i18n::format_decimal(ms as f64 / 1000.0, decimals);
        i18n::tf("history.units.seconds", &[("value", &value)])
    }
}

/// Whether the job started from speech; an image read from a button did not.
fn had_speech(timings: &Timings) -> bool {
    timings.audio_ms > 0 || timings.transcribe_ms > 0
}

/// The muted header metadata: "0:07 · 0.9 s" (recording length, processing
/// time), or only the processing time when nothing was recorded.
pub fn meta_text(timings: &Timings) -> String {
    if timings.audio_ms == 0 {
        return format_duration(timings.total_ms, 1);
    }
    format!(
        "{} \u{b7} {}",
        format_clock(timings.audio_ms),
        format_duration(timings.total_ms, 1)
    )
}

/// "Recording 7.0 s (WAV, 219 KB) · Transcription 0.30 s (whisper) · Polish 0.62 s (qwen) ·
/// Total 0.95 s", naming each step's model when the entry recorded it.
pub fn timing_breakdown(entry: &Entry, timings: &Timings) -> String {
    let step = |label: &str, ms: u64, model: &Option<String>| {
        let duration = format_duration(ms, 2);
        match model {
            Some(model) => i18n::tf(
                "history.timing.step_with_model",
                &[("label", label), ("duration", &duration), ("model", model)],
            ),
            None => i18n::tf(
                "history.timing.step",
                &[("label", label), ("duration", &duration)],
            ),
        }
    };
    let mut parts = Vec::new();
    if had_speech(timings) {
        // A transcribed file has no recording: only the request's time.
        if timings.audio_ms > 0 {
            let duration = format_duration(timings.audio_ms, 1);
            let label = i18n::t("history.timing.recording");
            parts.push(match &entry.upload {
                Some(upload) => i18n::tf(
                    "history.timing.recording_with_file",
                    &[
                        ("label", label),
                        ("duration", &duration),
                        ("format", upload.format.label()),
                        ("size", &audio_file::format_size(upload.bytes)),
                    ],
                ),
                None => i18n::tf(
                    "history.timing.step",
                    &[("label", label), ("duration", &duration)],
                ),
            });
        }
        parts.push(step(
            i18n::t("history.timing.transcription"),
            timings.transcribe_ms,
            &entry.stt_model,
        ));
    }
    if let Some(llm) = timings.llm_ms {
        let label = match entry.kind {
            Kind::Dictation | Kind::Polish => i18n::t("history.timing.polish"),
            Kind::Inbox => i18n::t("history.timing.organize"),
            Kind::Translate => i18n::t("history.timing.translation"),
            Kind::Ask => i18n::t("history.timing.answer"),
            Kind::Image => i18n::t("history.timing.reading"),
            Kind::Screenshot => i18n::t("history.timing.screenshot"),
            Kind::Transcribe => i18n::t("history.timing.result"),
            Kind::Launcher => i18n::t("history.timing.action"),
            Kind::VoiceCommand => i18n::t("history.timing.intent"),
        };
        parts.push(step(label, llm, &entry.llm_model));
    }
    let total_duration = format_duration(timings.total_ms, 2);
    parts.push(i18n::tf(
        "history.timing.step",
        &[
            ("label", i18n::t("history.timing.total")),
            ("duration", &total_duration),
        ],
    ));
    parts.join(" \u{b7} ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageItem {
    Page(usize),
    Ellipsis,
}

fn page_count(total: usize, page_size: usize) -> usize {
    if total == 0 || page_size == 0 {
        0
    } else {
        total.div_ceil(page_size)
    }
}

fn page_range(total: usize, page: usize, page_size: usize) -> std::ops::Range<usize> {
    let pages = page_count(total, page_size);
    if pages == 0 {
        return 0..0;
    }
    let start = page.min(pages - 1) * page_size;
    let end = (start + page_size).min(total);
    start..end
}

/// Page numbers and ellipses to show in the pagination bar (at most 7 slots).
fn page_items(current: usize, total_pages: usize) -> Vec<PageItem> {
    if total_pages <= 7 {
        return (0..total_pages).map(PageItem::Page).collect();
    }
    let last = total_pages - 1;
    let current = current.min(last);
    if current <= 2 {
        vec![
            PageItem::Page(0),
            PageItem::Page(1),
            PageItem::Page(2),
            PageItem::Page(3),
            PageItem::Ellipsis,
            PageItem::Page(last),
        ]
    } else if current + 3 >= total_pages {
        vec![
            PageItem::Page(0),
            PageItem::Ellipsis,
            PageItem::Page(last - 3),
            PageItem::Page(last - 2),
            PageItem::Page(last - 1),
            PageItem::Page(last),
        ]
    } else {
        vec![
            PageItem::Page(0),
            PageItem::Ellipsis,
            PageItem::Page(current - 1),
            PageItem::Page(current),
            PageItem::Page(current + 1),
            PageItem::Ellipsis,
            PageItem::Page(last),
        ]
    }
}

fn summary_text(shown_total: usize, total: usize, range: std::ops::Range<usize>) -> String {
    if shown_total == total {
        if range.is_empty() || range.len() == shown_total {
            i18n::tp("history.summary.total", total as u64, &[])
        } else {
            let start = i18n::format_number((range.start + 1) as u64);
            let end = i18n::format_number(range.end as u64);
            i18n::tp(
                "history.summary.showing_range",
                total as u64,
                &[("start", &start), ("end", &end)],
            )
        }
    } else if range.is_empty() || range.len() == shown_total {
        let shown = i18n::format_number(shown_total as u64);
        i18n::tp(
            "history.summary.filtered_count",
            total as u64,
            &[("shown", &shown)],
        )
    } else {
        let start = i18n::format_number((range.start + 1) as u64);
        let end = i18n::format_number(range.end as u64);
        let shown = i18n::format_number(shown_total as u64);
        let total_s = i18n::format_number(total as u64);
        i18n::tf(
            "history.summary.showing_filtered_range",
            &[
                ("start", &start),
                ("end", &end),
                ("shown", &shown),
                ("total", &total_s),
            ],
        )
    }
}

fn empty_state(ui: &mut Ui, text: &str) {
    ui.add_space(48.0);
    ui.vertical_centered(|ui| {
        ui.add(egui::Label::new(RichText::new(text).color(theme::muted(ui))).wrap());
    });
}

/// Copies a screenshot entry's image back to the clipboard, preferring the full
/// saved PNG on disk and falling back to the stored history preview JPEG.
fn copy_entry_image(file: Option<PathBuf>, image: Option<String>) -> Result<(), String> {
    let path = match file.filter(|p| p.is_file()) {
        Some(path) => path,
        None => {
            let name = image.ok_or_else(|| i18n::t("history.errors.no_screenshot_to_copy"))?;
            let store = Store::open()?;
            store
                .image_path(&name)
                .ok_or_else(|| i18n::t("history.errors.no_screenshot_to_copy"))?
        }
    };
    let decoded = image::open(&path)
        .map_err(|_| i18n::t("history.errors.read_screenshot_failed").to_string())?
        .to_rgba8();
    let (width, height) = decoded.dimensions();
    output::copy_image(width as usize, height as usize, &decoded.into_raw())
}

/// The labeled text blocks of an expanded entry, each copied on its own.
fn blocks(entry: &Entry) -> Vec<(String, &str)> {
    if entry.kind == Kind::Screenshot {
        return Vec::new();
    }
    let said = entry.transcript.as_str();
    let result = entry.output.as_str();
    if !entry.has_distinct_output() {
        return vec![(i18n::t("history.blocks.text").into(), result)];
    }
    let (first, second) = match entry.kind {
        Kind::Dictation => (
            i18n::t("history.blocks.you_said").to_string(),
            i18n::t("history.blocks.polished").to_string(),
        ),
        Kind::Translate => (
            i18n::t("history.blocks.you_said").to_string(),
            match &entry.target_language {
                Some(language) if !language.is_empty() => {
                    let localized = languages::display_name_for_english_name(language);
                    i18n::tf(
                        "history.blocks.translation_lang",
                        &[("language", &localized)],
                    )
                }
                _ => i18n::t("history.blocks.translation").to_string(),
            },
        ),
        Kind::Ask => (
            i18n::t("history.blocks.question").to_string(),
            i18n::t("history.blocks.answer").to_string(),
        ),
        Kind::Polish => (
            i18n::t("history.blocks.original").to_string(),
            i18n::t("history.blocks.polished").to_string(),
        ),
        Kind::Inbox => (
            i18n::t("history.blocks.you_said").to_string(),
            i18n::t("history.blocks.saved_note").to_string(),
        ),
        Kind::Image => (
            i18n::t("history.blocks.request").to_string(),
            i18n::t("history.blocks.result").to_string(),
        ),
        // A follow-up (Summary, a question, ...) ran the language model.
        Kind::Transcribe if entry.timings.is_some_and(|t| t.llm_ms.is_some()) => (
            i18n::t("history.blocks.request").to_string(),
            i18n::t("history.blocks.result").to_string(),
        ),
        Kind::Transcribe => (
            i18n::t("history.blocks.file").to_string(),
            i18n::t("history.blocks.transcript").to_string(),
        ),
        Kind::Launcher => (
            i18n::t("history.blocks.command").to_string(),
            i18n::t("history.blocks.result").to_string(),
        ),
        Kind::VoiceCommand => (
            i18n::t("history.blocks.you_said").to_string(),
            i18n::t("history.blocks.action").to_string(),
        ),
        Kind::Screenshot => return Vec::new(),
    };
    if said.trim().is_empty() {
        vec![(second, result)]
    } else {
        vec![(first, said), (second, result)]
    }
}

/// The kind badge and the relative time, left to right.
fn header_left(ui: &mut Ui, entry: &Entry, now: u64) {
    let dark = theme::is_dark(ui);
    widgets::badge(ui, &badge_text(entry), kind_color(entry.kind, dark));
    ui.label(
        RichText::new(relative_time(now, entry.at))
            .small()
            .color(theme::muted(ui)),
    );
}

/// A quiet text button; "Copied" replaces it briefly after a copy.
fn quiet_button(ui: &mut Ui, text: &str) -> bool {
    widgets::quiet_button(ui, text)
}

fn copy_button(ui: &mut Ui, copied: bool) -> bool {
    if copied {
        ui.label(
            RichText::new(i18n::t("common.actions.copied"))
                .small()
                .color(theme::OK),
        );
        false
    } else {
        widgets::icon_quiet_button(ui, widgets::Icon::Copy, i18n::t("common.actions.copy"))
    }
}

fn card_frame(ui: &Ui, hovered: bool) -> (Color32, Stroke) {
    let dark = theme::is_dark(ui);
    let border = if hovered {
        theme::accent(dark).gamma_multiply(0.6)
    } else {
        theme::card_border(dark)
    };
    (theme::card_fill(dark), Stroke::new(1.0, border))
}

fn collapsed_row(ui: &mut Ui, entry: &Entry, now: u64, copied: Option<u8>) -> Option<RowAction> {
    let mut action = None;
    let size = egui::vec2(ui.available_width(), CARD_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let (fill, stroke) = card_frame(ui, response.contains_pointer());
    ui.painter().rect(
        rect,
        theme::CARD_RADIUS,
        fill,
        stroke,
        egui::StrokeKind::Inside,
    );
    // A child that does not move the parent's cursor: the card's size is fixed above.
    let mut inner = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(12.0, 8.0)))
            .layout(Layout::top_down(Align::Min)),
    );
    {
        let ui = &mut inner;
        {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.spacing_mut().interact_size.y = 18.0;
            ui.horizontal(|ui| {
                header_left(ui, entry, now);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if entry.kind == Kind::Screenshot {
                        if (entry.image.is_some() || entry.file.is_some())
                            && copy_button(ui, copied == Some(0))
                        {
                            action = Some(RowAction::CopyImage);
                        }
                    } else if copy_button(ui, copied == Some(0)) {
                        action = Some(RowAction::Copy(0, entry.output.clone()));
                    }
                    if let Some(timings) = &entry.timings {
                        ui.label(
                            RichText::new(meta_text(timings))
                                .small()
                                .color(theme::muted(ui)),
                        );
                    }
                });
            });
            let job = clamped(ui, &entry.output, 2);
            ui.add(
                egui::Label::new(job)
                    .wrap()
                    .selectable(false)
                    .show_tooltip_when_elided(false),
            );
        }
    }
    ui.add_space(CARD_GAP);
    if action.is_none()
        && response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    {
        action = Some(RowAction::Toggle);
    }
    action
}

struct ExpandedPreview<'a> {
    texture: Option<&'a egui::TextureHandle>,
    loading: bool,
    expanded: bool,
}

fn expanded_row(
    ui: &mut Ui,
    entry: &Entry,
    now: u64,
    copied: Option<u8>,
    preview: &ExpandedPreview<'_>,
) -> Option<RowAction> {
    let mut action = None;
    let (fill, stroke) = card_frame(ui, false);
    egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(theme::CARD_RADIUS)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.spacing_mut().interact_size.y = 18.0;
            ui.horizontal(|ui| {
                header_left(ui, entry, now);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if quiet_button(ui, i18n::t("history.actions.hide")) {
                        action = Some(RowAction::Toggle);
                    }
                    if entry.kind == Kind::Screenshot {
                        if (entry.image.is_some() || entry.file.is_some())
                            && copy_button(ui, copied == Some(0))
                        {
                            action = Some(RowAction::CopyImage);
                        }
                        if let Some(file) = entry.file.as_deref()
                            && Path::new(file).is_file()
                        {
                            if widgets::icon_quiet_button(
                                ui,
                                widgets::Icon::Folder,
                                i18n::t("history.actions.folder"),
                            ) {
                                action = Some(RowAction::RevealFile(PathBuf::from(file)));
                            }
                            if quiet_button(ui, i18n::t("common.actions.open")) {
                                action = Some(RowAction::OpenFile(PathBuf::from(file)));
                            }
                        }
                        if entry.image.is_some()
                            && preview.texture.is_some()
                            && quiet_button(ui, i18n::t("history.actions.ask_ai"))
                        {
                            action = Some(RowAction::Reopen);
                        }
                    } else if entry.kind == Kind::Polish {
                        if quiet_button(ui, i18n::t("history.actions.reopen")) {
                            action = Some(RowAction::ReopenPolish);
                        }
                    } else if entry.kind == Kind::Inbox && entry.file.is_some() {
                        if quiet_button(ui, i18n::t("history.actions.open_in_inbox")) {
                            action = Some(RowAction::ReopenInbox);
                        }
                    } else if entry.image.is_some()
                        && preview.texture.is_some()
                        && quiet_button(ui, i18n::t("history.actions.reopen"))
                    {
                        action = Some(RowAction::Reopen);
                    }
                    if let Some(timings) = &entry.timings {
                        ui.label(
                            RichText::new(meta_text(timings))
                                .small()
                                .color(theme::muted(ui)),
                        );
                    }
                });
            });
            if entry.image.is_some() {
                if let Some(texture) = preview.texture {
                    ui.add_space(4.0);
                    let size = texture.resolution_vec2();
                    let max_width = ui.available_width();
                    let max_height = if preview.expanded {
                        f32::INFINITY
                    } else {
                        PREVIEW_HEIGHT
                    };
                    let scale = (max_width / size.x).min(max_height / size.y).min(1.0);
                    let response = ui.add(
                        egui::Image::new(texture)
                            .fit_to_exact_size(size * scale)
                            .corner_radius(theme::RADIUS)
                            .sense(Sense::click()),
                    );
                    ui.painter().rect_stroke(
                        response.rect,
                        theme::RADIUS,
                        egui::Stroke::new(1.0, theme::card_border(theme::is_dark(ui))),
                        egui::StrokeKind::Outside,
                    );
                    let fits = scale >= 1.0 && !preview.expanded;
                    if !fits {
                        let hint = if preview.expanded {
                            i18n::t("history.preview.shrink_hint")
                        } else {
                            i18n::t("history.preview.expand_hint")
                        };
                        if response
                            .on_hover_text(hint)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            action = Some(RowAction::TogglePreview);
                        }
                    }
                } else if preview.loading {
                    ui.add_space(4.0);
                    widgets::busy_small(ui, i18n::t("history.preview.loading"));
                }
            }
            if entry.kind == Kind::Screenshot {
                ui.add_space(4.0);
                let label = ui.add(
                    egui::Label::new(RichText::new(&entry.output).small().color(theme::muted(ui)))
                        .wrap(),
                );
                if let Some(file) = &entry.file {
                    label.on_hover_text(file);
                }
            }
            for (id, (title, text)) in blocks(entry).into_iter().enumerate() {
                let id = id as u8 + 1;
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(title).small().color(theme::muted(ui)));
                    if copy_button(ui, copied == Some(id)) {
                        action = Some(RowAction::Copy(id, text.to_string()));
                    }
                });
                ui.add(egui::Label::new(text).wrap().selectable(true));
            }
            if let Some(timings) = &entry.timings {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(timing_breakdown(entry, timings))
                        .small()
                        .color(theme::muted(ui)),
                );
            }
        });
    ui.add_space(CARD_GAP);
    action
}

fn clamped(ui: &Ui, text: &str, rows: usize) -> LayoutJob {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let color = ui.visuals().widgets.inactive.fg_stroke.color;
    let mut job = LayoutJob::simple(
        text.to_string(),
        FontId::new(font.size, font.family),
        color,
        0.0,
    );
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = false;
    job
}

/// Whether shown entries are stale: loaded at an older revision than the engine's.
/// Never loaded (`None`) is left to the caller, so a closed page stays unread.
fn needs_reload(loaded: Option<u64>, current: u64) -> bool {
    loaded.is_some_and(|rev| rev != current)
}

/// Where the entry at `index` of `old` sits in `new`, if it is still there.
fn remap_index(old: &[Entry], index: usize, new: &[Entry]) -> Option<usize> {
    let wanted = old.get(index)?;
    new.iter().position(|e| e == wanted)
}

/// The listed limits, plus the configured value when it was set by hand.
fn limit_values(current: u32) -> Vec<u32> {
    let mut values = LIMITS.to_vec();
    if !values.contains(&current) {
        values.push(current);
        values.sort_unstable();
    }
    values
}

/// "just now", "5 min ago", "3 h ago", "2 d ago".
pub fn relative_time(now: u64, at: u64) -> String {
    let secs = now.saturating_sub(at);
    match secs {
        0..=59 => i18n::t("history.time.just_now").into(),
        60..=3599 => i18n::tp("history.time.minutes_ago", secs / 60, &[]),
        3600..=86399 => i18n::tp("history.time.hours_ago", secs / 3600, &[]),
        _ => i18n::tp("history.time.days_ago", secs / 86400, &[]),
    }
}

/// Indices of entries of the chosen kind whose transcript, output, or model
/// names contain the query (any case), so typing a model name compares models.
pub fn filter_indices(entries: &[Entry], query: &str, kind: KindFilter) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    entries
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            kind.matches(e.kind)
                && (query.is_empty()
                    || e.output.to_lowercase().contains(&query)
                    || e.transcript.to_lowercase().contains(&query)
                    || [&e.stt_model, &e.llm_model, &e.file]
                        .into_iter()
                        .flatten()
                        .any(|m| m.to_lowercase().contains(&query)))
        })
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: Kind, transcript: &str, output: &str) -> Entry {
        Entry::now(kind, transcript.into(), output.into())
    }

    #[test]
    fn relative_time_buckets() {
        assert_eq!(relative_time(1000, 1000), "just now");
        assert_eq!(relative_time(1000, 2000), "just now");
        assert_eq!(relative_time(1059, 1000), "just now");
        assert_eq!(relative_time(1300, 1000), "5 min ago");
        assert_eq!(relative_time(1000 + 3 * 3600 + 5, 1000), "3 h ago");
        assert_eq!(relative_time(1000 + 2 * 86400, 1000), "2 d ago");
        assert_eq!(relative_time(1000 + 86399, 1000), "23 h ago");
    }

    #[test]
    fn search_matches_transcript_or_output_ignoring_case() {
        let entries = vec![
            entry(Kind::Dictation, "hello world", "Hello, World."),
            entry(Kind::Dictation, "meeting at noon", "Meeting at 12:00."),
            entry(Kind::Ask, "", "Something else"),
        ];
        let all = KindFilter::All;
        assert_eq!(filter_indices(&entries, "", all), vec![0, 1, 2]);
        assert_eq!(filter_indices(&entries, "  ", all), vec![0, 1, 2]);
        assert_eq!(filter_indices(&entries, "WORLD", all), vec![0]);
        assert_eq!(filter_indices(&entries, "noon", all), vec![1]);
        assert_eq!(filter_indices(&entries, "12:00", all), vec![1]);
        assert!(filter_indices(&entries, "absent", all).is_empty());
    }

    #[test]
    fn kind_filter_combines_with_search() {
        let entries = vec![
            entry(Kind::Dictation, "good morning", "Good morning."),
            entry(Kind::Translate, "good morning", "Guten Morgen."),
            entry(Kind::Ask, "what is rust", "A language."),
        ];
        let only = |k| KindFilter::Only(k);
        assert_eq!(filter_indices(&entries, "", only(Kind::Translate)), vec![1]);
        assert_eq!(
            filter_indices(&entries, "morning", only(Kind::Dictation)),
            vec![0]
        );
        assert_eq!(
            filter_indices(&entries, "morning", KindFilter::All),
            vec![0, 1]
        );
        assert!(filter_indices(&entries, "rust", only(Kind::Dictation)).is_empty());
        assert_eq!(
            filter_indices(&entries, "language", only(Kind::Ask)),
            vec![2]
        );
    }

    #[test]
    fn search_finds_entries_by_model() {
        let entries = vec![
            entry(Kind::Dictation, "a", "a")
                .with_models("whisper-large-v3", Some("Qwen/Qwen3-27B")),
            entry(Kind::Dictation, "b", "b").with_models("whisper-large-v3", None),
            entry(Kind::Dictation, "c", "c"),
        ];
        assert_eq!(filter_indices(&entries, "qwen", KindFilter::All), vec![0]);
        assert_eq!(
            filter_indices(&entries, "WHISPER", KindFilter::All),
            vec![0, 1]
        );
    }

    #[test]
    fn expanded_blocks_are_labeled_by_kind() {
        let polished = entry(Kind::Dictation, "um hello", "Hello.");
        let titles = |e: &Entry| blocks(e).into_iter().map(|(t, _)| t).collect::<Vec<_>>();
        assert_eq!(titles(&polished), ["You said", "Polished"]);

        let same = entry(Kind::Dictation, "Hello.", "Hello.");
        assert_eq!(titles(&same), ["Text"]);

        let translated = entry(Kind::Translate, "good morning", "Guten Morgen.")
            .with_target_language("German".into());
        assert_eq!(titles(&translated), ["You said", "Translation (German)"]);
        assert_eq!(badge_text(&translated), "Translate to German");

        let ask = entry(Kind::Ask, "why?", "Because.");
        assert_eq!(titles(&ask), ["Question", "Answer"]);
        assert_eq!(badge_text(&ask), "Ask");

        let timings = |llm_ms| Timings {
            audio_ms: 0,
            transcribe_ms: 0,
            llm_ms,
            total_ms: 900,
        };
        let file = entry(Kind::Transcribe, "MP3 file, 4.2 MB", "hello").with_timings(timings(None));
        assert_eq!(titles(&file), ["File", "Transcript"]);
        let summary = entry(Kind::Transcribe, "Summary of MP3 file, 4.2 MB", "- hi")
            .with_timings(timings(Some(900)));
        assert_eq!(titles(&summary), ["Request", "Result"]);

        let launched = entry(Kind::Launcher, "Firefox", "Started Firefox");
        assert_eq!(titles(&launched), ["Command", "Result"]);
        assert_eq!(badge_text(&launched), "Launcher");

        let voice = entry(Kind::VoiceCommand, "lower volume by 10%", "Volume: 40%");
        assert_eq!(titles(&voice), ["You said", "Action"]);
        assert_eq!(badge_text(&voice), "Voice command");
    }

    #[test]
    fn durations_read_as_clock_and_seconds() {
        assert_eq!(format_clock(7_000), "0:07");
        assert_eq!(format_clock(7_999), "0:07");
        assert_eq!(format_clock(75_000), "1:15");
        assert_eq!(format_clock(0), "0:00");
        assert_eq!(format_duration(900, 1), "0.9 s");
        assert_eq!(format_duration(300, 2), "0.30 s");
        assert_eq!(format_duration(7_000, 1), "7.0 s");
        assert_eq!(format_duration(59_900, 1), "59.9 s");
        assert_eq!(format_duration(65_000, 1), "1:05");
    }

    #[test]
    fn timing_text_matches_the_entry() {
        let timings = Timings {
            audio_ms: 7_000,
            transcribe_ms: 300,
            llm_ms: Some(620),
            total_ms: 950,
        };
        assert_eq!(meta_text(&timings), "0:07 \u{b7} 0.9 s");
        let entry = |kind| Entry::now(kind, "a".into(), "b".into());
        assert_eq!(
            timing_breakdown(&entry(Kind::Dictation), &timings),
            "Recording 7.0 s \u{b7} Transcription 0.30 s \u{b7} Polish 0.62 s \u{b7} Total 0.95 s",
            "older entries name no models"
        );
        assert!(timing_breakdown(&entry(Kind::Translate), &timings).contains("Translation 0.62 s"));
        assert!(timing_breakdown(&entry(Kind::Ask), &timings).contains("Answer 0.62 s"));
        assert!(timing_breakdown(&entry(Kind::VoiceCommand), &timings).contains("Intent 0.62 s"));
        let with_models = entry(Kind::Dictation).with_models("whisper", Some("qwen"));
        assert_eq!(
            timing_breakdown(&with_models, &timings),
            "Recording 7.0 s \u{b7} Transcription 0.30 s (whisper) \u{b7} Polish 0.62 s (qwen) \u{b7} Total 0.95 s"
        );
        let sent = entry(Kind::Dictation).with_upload(Some(crate::history::Upload {
            format: crate::config::UploadFormat::Flac,
            bytes: 143_360,
        }));
        assert!(
            timing_breakdown(&sent, &timings)
                .starts_with("Recording 7.0 s (FLAC, 140 KB) \u{b7} Transcription"),
        );
        let no_llm = Timings {
            llm_ms: None,
            ..timings
        };
        assert_eq!(
            timing_breakdown(&with_models, &no_llm),
            "Recording 7.0 s \u{b7} Transcription 0.30 s (whisper) \u{b7} Total 0.95 s"
        );
    }

    #[test]
    fn kinds_have_distinct_tints_in_both_themes() {
        for dark in [false, true] {
            let colors = [Kind::Dictation, Kind::Translate, Kind::Ask, Kind::Image]
                .map(|k| kind_color(k, dark));
            for (i, a) in colors.iter().enumerate() {
                assert!(colors[i + 1..].iter().all(|b| a != b));
            }
        }
    }

    #[test]
    fn summary_counts_entries() {
        assert_eq!(summary_text(1, 1, 0..1), "1 entry");
        assert_eq!(summary_text(12, 12, 0..12), "12 entries");
        assert_eq!(
            summary_text(399, 399, 0..25),
            "Showing 1\u{2013}25 of 399 entries"
        );
        assert_eq!(
            summary_text(399, 399, 25..50),
            "Showing 26\u{2013}50 of 399 entries"
        );
        assert_eq!(summary_text(14, 399, 0..14), "14 of 399 entries");
        assert_eq!(
            summary_text(60, 399, 25..50),
            "Showing 26\u{2013}50 of 60 matching (399 total)"
        );
    }

    #[test]
    fn pagination_ranges_and_buttons_cover_edges_and_middle() {
        assert_eq!(page_count(0, 25), 0);
        assert_eq!(page_count(1, 25), 1);
        assert_eq!(page_count(25, 25), 1);
        assert_eq!(page_count(26, 25), 2);
        assert_eq!(page_count(399, 25), 16);

        assert_eq!(page_range(0, 0, 25), 0..0);
        assert_eq!(page_range(399, 0, 25), 0..25);
        assert_eq!(page_range(399, 15, 25), 375..399);
        assert_eq!(
            page_range(399, 99, 25),
            375..399,
            "out-of-range page clamps"
        );

        assert_eq!(
            page_items(0, 5),
            vec![
                PageItem::Page(0),
                PageItem::Page(1),
                PageItem::Page(2),
                PageItem::Page(3),
                PageItem::Page(4),
            ]
        );
        assert_eq!(
            page_items(0, 16),
            vec![
                PageItem::Page(0),
                PageItem::Page(1),
                PageItem::Page(2),
                PageItem::Page(3),
                PageItem::Ellipsis,
                PageItem::Page(15),
            ]
        );
        assert_eq!(
            page_items(5, 16),
            vec![
                PageItem::Page(0),
                PageItem::Ellipsis,
                PageItem::Page(4),
                PageItem::Page(5),
                PageItem::Page(6),
                PageItem::Ellipsis,
                PageItem::Page(15),
            ]
        );
        assert_eq!(
            page_items(15, 16),
            vec![
                PageItem::Page(0),
                PageItem::Ellipsis,
                PageItem::Page(12),
                PageItem::Page(13),
                PageItem::Page(14),
                PageItem::Page(15),
            ]
        );
    }

    #[test]
    fn reload_is_needed_only_for_a_loaded_older_revision() {
        assert!(!needs_reload(None, 5));
        assert!(!needs_reload(Some(5), 5));
        assert!(needs_reload(Some(4), 5));
    }

    #[test]
    fn expanded_entry_keeps_identity_when_an_entry_is_prepended() {
        let mut older = entry(Kind::Dictation, "a", "A");
        older.at = 100;
        let mut oldest = entry(Kind::Ask, "q", "R");
        oldest.at = 50;
        let mut newest = entry(Kind::Dictation, "b", "B");
        newest.at = 200;
        let before = vec![older.clone(), oldest.clone()];
        let after = vec![newest, older, oldest];
        assert_eq!(remap_index(&before, 0, &after), Some(1));
        assert_eq!(remap_index(&before, 1, &after), Some(2));
        assert_eq!(remap_index(&before, 0, &[]), None);
        assert_eq!(remap_index(&before, 9, &after), None);
    }

    #[test]
    fn limits_include_a_hand_set_value_in_order() {
        assert_eq!(limit_values(1000), vec![100, 500, 1000, 5000]);
        assert_eq!(limit_values(250), vec![100, 250, 500, 1000, 5000]);
    }
}

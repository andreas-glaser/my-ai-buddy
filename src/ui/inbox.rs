//! The floating Voice Inbox window: zero-friction voice/typed note triage backed
//! by plain Markdown files on disk.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke, Ui, Vec2,
};

use super::task::Task;
use super::theme::{self, OK, Tint};
use super::widgets::{self, HintPart};
use crate::config::{Config, LlmApi};
use crate::engine::{Command, Phase, Role, Shared, Status};
use crate::history::unix_now;
use crate::http::Timeouts;
use crate::inbox::{
    self, Counts, NewNote, Note, NoteSource, NoteStatus, RevisionKind, Store, checkbox_state,
    checkbox_text, count_notes, parse_tags_csv, toggle_checkbox,
};
use crate::secrets::{self, Account};
use crate::{folder, i18n, llm, output};

pub const SIZE: [f32; 2] = [780.0, 600.0];
pub const MIN_SIZE: [f32; 2] = [560.0, 420.0];
const COPIED_SHOWN: Duration = Duration::from_millis(1600);
const UNDO_SHOWN: Duration = Duration::from_secs(6);
const FOLDER_POLL_INTERVAL: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum FilterTab {
    #[default]
    Inbox,
    Tasks,
    Pinned,
    Archived,
}

struct EditDraft {
    note_id: String,
    title: String,
    body: String,
    tags: String,
}

enum UndoKind {
    Status(NoteStatus),
    Snapshot(Box<Note>),
}

struct UndoAction {
    note_id: String,
    kind: UndoKind,
    label: String,
    at: Instant,
}

struct PromptDraft {
    note_id: String,
    instruction: String,
    focus: bool,
}

pub struct InboxState {
    pub open: bool,
    focus: bool,
    loaded_rev: Option<u64>,
    loaded_dir: Option<String>,
    folder_fingerprint: Option<u64>,
    last_folder_poll: Option<Instant>,
    notes: Vec<Note>,
    load: Task<Result<Vec<Note>, String>>,
    digest_task: Task<Result<String, String>>,
    digest_text: Option<String>,
    /// Inline AI prompt bar open on a specific note card.
    prompting: Option<PromptDraft>,
    /// Background typed AI note edit in flight (`(note_id, snapshot_before)`).
    ai_edit_target: Option<(String, Note)>,
    ai_edit_task: Task<Result<Note, String>>,
    /// Pre-edit snapshot saved right before a voice edit begins, for Undo.
    voice_edit_snapshot: Option<Note>,
    error: Option<String>,
    tab: FilterTab,
    search: String,
    focus_search: bool,
    active_tag: Option<String>,
    selected_id: Option<String>,
    /// Expanded "History & transcript" disclosures by note id.
    expanded_transcripts: BTreeSet<String>,
    /// Quick typed note composer at the top of the list.
    composing: bool,
    focus_composer: bool,
    compose_body: String,
    /// Inline note editor.
    editing: Option<EditDraft>,
    /// Note id awaiting delete confirmation.
    confirm_delete: Option<String>,
    /// Brief "Copied" feedback (note id or `"digest"`).
    copied: Option<(String, Instant)>,
    /// Brief Undo bar after archiving, restoring, or AI-editing.
    undo: Option<UndoAction>,
}

impl Default for InboxState {
    fn default() -> Self {
        Self {
            open: false,
            focus: false,
            loaded_rev: None,
            loaded_dir: None,
            folder_fingerprint: None,
            last_folder_poll: None,
            notes: Vec::new(),
            load: Task::idle(),
            digest_task: Task::idle(),
            digest_text: None,
            prompting: None,
            ai_edit_target: None,
            ai_edit_task: Task::idle(),
            voice_edit_snapshot: None,
            error: None,
            tab: FilterTab::Inbox,
            search: String::new(),
            focus_search: false,
            active_tag: None,
            selected_id: None,
            expanded_transcripts: BTreeSet::new(),
            composing: false,
            focus_composer: false,
            compose_body: String::new(),
            editing: None,
            confirm_delete: None,
            copied: None,
            undo: None,
        }
    }
}

impl InboxState {
    pub fn toggle(&mut self) {
        if self.open {
            self.closed();
        } else {
            self.open_note(None);
        }
    }

    pub fn open_note(&mut self, note_id: Option<String>) {
        self.open = true;
        self.focus = true;
        self.loaded_rev = None;
        if let Some(id) = note_id {
            self.tab = FilterTab::Inbox;
            self.active_tag = None;
            self.search.clear();
            self.selected_id = Some(id);
        }
    }

    pub fn closed(&mut self) {
        self.open = false;
        self.focus = false;
        self.composing = false;
        self.compose_body.clear();
        self.editing = None;
        self.prompting = None;
        self.confirm_delete = None;
    }

    fn reload(&mut self, ctx: &egui::Context, config: &Config, rev: u64) {
        self.loaded_rev = Some(rev);
        self.loaded_dir = Some(config.inbox.dir.clone());
        self.folder_fingerprint = Store::open(config).ok().map(|s| s.fingerprint());
        self.last_folder_poll = Some(Instant::now());
        let cfg = config.clone();
        self.load
            .spawn(ctx, move || Store::open(&cfg).and_then(|s| s.list()));
    }

    fn poll(&mut self, config: &Config, shared: &Shared, status: &Status) {
        if let Some(result) = self
            .load
            .poll_or(|| Err(i18n::t("inbox.errors.load_stopped").into()))
        {
            match result {
                Ok(notes) => {
                    self.notes = notes;
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(result) = self
            .digest_task
            .poll_or(|| Err(i18n::t("inbox.errors.digest_stopped").into()))
        {
            match result {
                Ok(text) => {
                    self.digest_text = Some(text);
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(result) = self
            .ai_edit_task
            .poll_or(|| Err(i18n::t("inbox.errors.update_stopped").into()))
        {
            let target = self.ai_edit_target.take();
            match result {
                Ok(updated) => {
                    if let Ok(store) = Store::open(config) {
                        match store.save(&updated) {
                            Ok(()) => {
                                let title = updated.title.clone();
                                if let Some(slot) =
                                    self.notes.iter_mut().find(|n| n.id == updated.id)
                                {
                                    *slot = updated.clone();
                                }
                                if let Some((_, snapshot)) = target {
                                    self.undo = Some(UndoAction {
                                        note_id: updated.id,
                                        kind: UndoKind::Snapshot(Box::new(snapshot)),
                                        label: i18n::tf("inbox.undo.updated", &[("title", &title)]),
                                        at: Instant::now(),
                                    });
                                }
                                self.prompting = None;
                                self.error = None;
                                shared.bump_data_rev();
                            }
                            Err(e) => self.error = Some(e),
                        }
                    }
                }
                Err(e) => self.error = Some(e),
            }
        }
        // When an engine voice-edit finishes for a note, surface Undo with the saved snapshot.
        if status.inbox_editing_note.is_none()
            && let Some(snapshot) = self.voice_edit_snapshot.take()
            && let Some(current) = self.notes.iter().find(|n| n.id == snapshot.id)
            && (current.title != snapshot.title
                || current.body != snapshot.body
                || current.tags != snapshot.tags)
        {
            self.undo = Some(UndoAction {
                note_id: snapshot.id.clone(),
                kind: UndoKind::Snapshot(Box::new(snapshot)),
                label: i18n::tf("inbox.undo.updated", &[("title", &current.title)]),
                at: Instant::now(),
            });
            self.prompting = None;
        }
        if let Some(undo) = &self.undo
            && undo.at.elapsed() >= UNDO_SHOWN
        {
            self.undo = None;
        }
        if let Some((_, at)) = &self.copied
            && at.elapsed() >= COPIED_SHOWN
        {
            self.copied = None;
        }
    }
}

/// Draws the Voice Inbox floating overlay. Returns engine commands and whether the window should close.
pub fn show(
    ui: &mut Ui,
    state: &mut InboxState,
    status: &Status,
    config: &Config,
    shared: &Shared,
) -> (Vec<Command>, bool) {
    let ctx = ui.ctx().clone();
    let mut commands = Vec::new();
    let mut close = super::close_requested(ui);
    let dark = theme::is_dark(ui);
    let p = theme::palette(ui);

    if std::mem::take(&mut state.focus) {
        super::focus::activate(&ctx, super::inbox_title());
    }

    state.poll(config, shared, status);
    let rev = shared.data_rev();
    let folder_changed = state
        .last_folder_poll
        .is_none_or(|at| at.elapsed() >= FOLDER_POLL_INTERVAL)
        && {
            state.last_folder_poll = Some(Instant::now());
            let fp = Store::open(config).ok().map(|s| s.fingerprint());
            fp.is_some() && fp != state.folder_fingerprint
        };
    if !state.load.running()
        && (state.loaded_rev != Some(rev)
            || state.loaded_dir.as_deref() != Some(&config.inbox.dir)
            || folder_changed)
    {
        state.reload(&ctx, config, rev);
    }
    ctx.request_repaint_after(FOLDER_POLL_INTERVAL);

    let recording = matches!(
        status.phase,
        Phase::Recording {
            role: Role::InboxCapture,
            ..
        }
    );
    let capturing_busy = matches!(
        status.phase,
        Phase::Uploading {
            role: Role::InboxCapture,
            ..
        } | Phase::Transcribing {
            role: Role::InboxCapture,
            ..
        } | Phase::Working {
            role: Role::InboxCapture,
            ..
        }
    );
    let reading = status.reading.is_some();

    let counts = count_notes(&state.notes);
    let visible_indices =
        filter_note_indices(&state.notes, state.tab, &state.search, &state.active_tag);

    if let Some(sel) = &state.selected_id
        && let Some(matched) = state
            .notes
            .iter()
            .find(|n| n.id == *sel || n.file.to_string_lossy() == *sel)
        && matched.id != *sel
    {
        state.selected_id = Some(matched.id.clone());
    }
    // Ensure selected_id stays valid for keyboard navigation.
    if let Some(sel) = &state.selected_id {
        if !visible_indices
            .iter()
            .any(|&idx| state.notes[idx].id == *sel)
        {
            state.selected_id = visible_indices
                .first()
                .map(|&idx| state.notes[idx].id.clone());
        }
    } else if let Some(&first) = visible_indices.first() {
        state.selected_id = Some(state.notes[first].id.clone());
    }

    // Keyboard shortcuts (Esc always works; single-letter triage keys only when no text box is focused).
    let text_focused = ctx.egui_wants_keyboard_input();
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        if state.editing.is_some() {
            state.editing = None;
        } else if state.prompting.is_some() {
            state.prompting = None;
        } else if state.composing {
            state.composing = false;
            state.compose_body.clear();
        } else if !state.search.is_empty() {
            state.search.clear();
        } else if state.active_tag.is_some() {
            state.active_tag = None;
        } else {
            close = true;
        }
    } else if !text_focused {
        handle_keyboard_triage(ui, state, &visible_indices, config, shared, &mut commands);
    }

    let now = unix_now();
    let amber = theme::tint(Tint::Amber, dark);
    let can_digest = !state.digest_task.running()
        && counts.open >= 2
        && !config.llm_base_url().trim().is_empty()
        && !config.llm.model.trim().is_empty();

    widgets::overlay_shell(ui, |ui| {
        // Header bar.
        let folder_tip = config
            .inbox_dir()
            .map(|d| {
                let path = d.display().to_string();
                i18n::tf("inbox.header.open_folder_tooltip_path", &[("path", &path)])
            })
            .unwrap_or_else(|| i18n::t("inbox.header.open_folder_tooltip").into());
        if widgets::overlay_header(ui, i18n::t("inbox.header.title"), |ui| {
            if widgets::icon_overlay_button(
                ui,
                widgets::Icon::Folder,
                i18n::t("inbox.header.folder"),
                26.0,
                true,
            )
            .on_hover_text(&folder_tip)
            .clicked()
                && let Some(dir) = config.inbox_dir()
            {
                let _ = std::fs::create_dir_all(&dir);
                if let Err(e) = folder::open(&dir) {
                    state.error = Some(e);
                }
            }
            if widgets::icon_overlay_button(
                ui,
                widgets::Icon::Plus,
                i18n::t("inbox.header.note"),
                26.0,
                true,
            )
            .clicked()
            {
                state.composing = !state.composing;
                if state.composing {
                    state.focus_composer = true;
                }
            }
            if capturing_busy {
                ui.add(egui::Spinner::new().size(14.0));
            } else {
                let tip = if recording {
                    i18n::t("inbox.header.speak_stop_tooltip")
                } else {
                    i18n::t("inbox.header.speak_start_tooltip")
                };
                if widgets::mic_pill_button(
                    ui,
                    i18n::t("inbox.header.speak"),
                    true,
                    recording,
                    26.0,
                )
                .on_hover_text(tip)
                .clicked()
                {
                    commands.push(Command::Toggle(Role::InboxCapture));
                }
            }
        }) {
            close = true;
        }

        // Bottom footer strip.
        egui::Panel::bottom("inbox-footer")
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
                            let capture_key = config.hotkeys.active(Role::InboxCapture);
                            if capture_key.is_empty() {
                                let open_label =
                                    i18n::tp("inbox.footer.open_count", counts.open as u64, &[]);
                                widgets::hint_line(
                                    ui,
                                    &[
                                        HintPart::Text(&open_label),
                                        HintPart::Sep,
                                        HintPart::Keys(&["A"]),
                                        HintPart::Text(i18n::t("inbox.footer.prompt")),
                                        HintPart::Sep,
                                        HintPart::Keys(&["E"]),
                                        HintPart::Text(i18n::t("common.actions.done")),
                                        HintPart::Sep,
                                        HintPart::Keys(&["P"]),
                                        HintPart::Text(i18n::t("inbox.footer.pin")),
                                        HintPart::Sep,
                                        HintPart::Keys(&["N"]),
                                        HintPart::Text(i18n::t("inbox.footer.new")),
                                    ],
                                );
                            } else {
                                widgets::hint_line(
                                    ui,
                                    &[
                                        HintPart::Hotkey(capture_key),
                                        HintPart::Text(i18n::t("inbox.footer.capture")),
                                        HintPart::Sep,
                                        HintPart::Keys(&["A"]),
                                        HintPart::Text(i18n::t("inbox.footer.prompt")),
                                        HintPart::Sep,
                                        HintPart::Keys(&["E"]),
                                        HintPart::Text(i18n::t("common.actions.done")),
                                        HintPart::Sep,
                                        HintPart::Keys(&["P"]),
                                        HintPart::Text(i18n::t("inbox.footer.pin")),
                                        HintPart::Sep,
                                        HintPart::Keys(&["N"]),
                                        HintPart::Text(i18n::t("inbox.footer.new")),
                                    ],
                                );
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if state.digest_task.running() {
                                    widgets::busy_small(ui, i18n::t("inbox.digest.working"));
                                } else if counts.open >= 2 {
                                    let resp = ui
                                        .add_enabled_ui(can_digest, |ui| {
                                            widgets::icon_overlay_button(
                                                ui,
                                                widgets::Icon::Sparkle,
                                                i18n::t("inbox.digest.button"),
                                                24.0,
                                                true,
                                            )
                                        })
                                        .inner
                                        .on_hover_text(if can_digest {
                                            i18n::t("inbox.digest.tooltip")
                                        } else {
                                            i18n::t("inbox.digest.tooltip_no_llm")
                                        });
                                    if resp.clicked() {
                                        start_digest(&ctx, state, config);
                                    }
                                }
                            });
                        });
                    });
            });

        // Pinned filter/search/banner controls sit above the feed so the note
        // list scrolls edge-to-edge with its scrollbar in the right gutter.
        egui::Panel::top("inbox-controls")
            .show_separator_line(false)
            .frame(egui::Frame::new().inner_margin(Margin {
                left: 16,
                right: 16,
                top: 12,
                bottom: 0,
            }))
            .show(ui, |ui| {
                // Filter tabs + Search bar.
                filter_and_search_bar(ui, state, counts, dark);
                ui.add_space(6.0);

                // Tag filter strip.
                let all_tags = collect_tags(&state.notes, state.tab);
                if !all_tags.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
                        for tag in &all_tags {
                            let active = state.active_tag.as_deref() == Some(tag.as_str());
                            if tag_pill(ui, &format!("#{tag}"), active, amber, dark).clicked() {
                                state.active_tag = if active { None } else { Some(tag.clone()) };
                            }
                        }
                    });
                    ui.add_space(8.0);
                }

                if let Some(error) = &state.error {
                    widgets::error(ui, error);
                    ui.add_space(8.0);
                }

                // Brief Undo banner after archiving/restoring.
                if let Some(undo_label) = state.undo.as_ref().map(|u| u.label.clone()) {
                    undo_banner(ui, &undo_label, dark, state, config, shared);
                    ui.add_space(8.0);
                    ctx.request_repaint_after(Duration::from_millis(400));
                }

                // Inline quick-add typed note composer.
                if state.composing {
                    quick_composer(ui, state, config, shared, dark);
                    ui.add_space(10.0);
                }

                // AI Inbox Digest card.
                if state.digest_text.is_some() {
                    digest_card(ui, state, config, shared, dark, amber);
                    ui.add_space(10.0);
                }
            });

        // Main scrollable note feed.
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                widgets::scroll_pane(
                    ui,
                    Margin {
                        left: 16,
                        right: 16,
                        top: 0,
                        bottom: 12,
                    },
                    None,
                    |ui| {
                        if state.load.running() && state.notes.is_empty() {
                            widgets::busy_label(ui, i18n::t("inbox.feed.loading"));
                            return;
                        }
                        if visible_indices.is_empty() {
                            empty_state(ui, state, config, counts, &p, &mut commands);
                            return;
                        }
                        let mut mutated = false;
                        let mut last_group: Option<&'static str> = None;
                        let show_groups = visible_indices.len() > 1
                            && state.search.trim().is_empty()
                            && state.tab != FilterTab::Pinned;
                        for idx in visible_indices {
                            let Some(note) = state.notes.get(idx).cloned() else {
                                continue;
                            };
                            if show_groups {
                                let group = note_group_label(&note, now);
                                if last_group != Some(group) {
                                    if last_group.is_some() {
                                        ui.add_space(4.0);
                                    }
                                    ui.label(
                                        RichText::new(group)
                                            .small()
                                            .strong()
                                            .color(theme::muted(ui)),
                                    );
                                    ui.add_space(4.0);
                                    last_group = Some(group);
                                }
                            }
                            let selected = state.selected_id.as_deref() == Some(note.id.as_str());
                            let card_mutated = note_card(
                                ui,
                                &ctx,
                                &note,
                                selected,
                                now,
                                dark,
                                amber,
                                reading,
                                status,
                                state,
                                config,
                                shared,
                                &mut commands,
                            );
                            if card_mutated {
                                mutated = true;
                            }
                            ui.add_space(8.0);
                        }
                        if mutated {
                            state.loaded_rev = None;
                        }
                    },
                );
            });
    });

    if state.copied.is_some() {
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    (commands, close)
}

fn filter_note_indices(
    notes: &[Note],
    tab: FilterTab,
    search: &str,
    active_tag: &Option<String>,
) -> Vec<usize> {
    let query = search.trim().to_ascii_lowercase();
    let tag_filter = active_tag.as_deref();
    notes
        .iter()
        .enumerate()
        .filter(|(_, n)| match tab {
            FilterTab::Inbox => n.status == NoteStatus::Inbox,
            FilterTab::Tasks => n.status == NoteStatus::Inbox && n.task_counts().0 > 0,
            FilterTab::Pinned => n.status == NoteStatus::Inbox && n.pinned,
            FilterTab::Archived => n.status == NoteStatus::Archived,
        })
        .filter(|(_, n)| {
            tag_filter.is_none_or(|t| n.tags.iter().any(|nt| nt.eq_ignore_ascii_case(t)))
        })
        .filter(|(_, n)| {
            if query.is_empty() {
                return true;
            }
            n.title.to_ascii_lowercase().contains(&query)
                || n.body.to_ascii_lowercase().contains(&query)
                || n.tags
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(&query))
                || n.transcript
                    .as_deref()
                    .is_some_and(|tr| tr.to_ascii_lowercase().contains(&query))
        })
        .map(|(i, _)| i)
        .collect()
}

fn collect_tags(notes: &[Note], tab: FilterTab) -> Vec<String> {
    let mut set = BTreeSet::new();
    for n in notes {
        let in_tab = match tab {
            FilterTab::Inbox => n.status == NoteStatus::Inbox,
            FilterTab::Tasks => n.status == NoteStatus::Inbox && n.task_counts().0 > 0,
            FilterTab::Pinned => n.status == NoteStatus::Inbox && n.pinned,
            FilterTab::Archived => n.status == NoteStatus::Archived,
        };
        if in_tab {
            for tag in &n.tags {
                set.insert(tag.clone());
            }
        }
    }
    set.into_iter().collect()
}

fn filter_and_search_bar(ui: &mut Ui, state: &mut InboxState, counts: Counts, dark: bool) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let open_count = i18n::format_number(counts.open as u64);
        let tasks_count = i18n::format_number(counts.tasks as u64);
        let pinned_count = i18n::format_number(counts.pinned as u64);
        let archived_count = i18n::format_number(counts.archived as u64);
        let tabs = [
            (
                FilterTab::Inbox,
                i18n::tf("inbox.tabs.inbox", &[("count", &open_count)]),
            ),
            (
                FilterTab::Tasks,
                i18n::tf("inbox.tabs.tasks", &[("count", &tasks_count)]),
            ),
            (
                FilterTab::Pinned,
                i18n::tf("inbox.tabs.pinned", &[("count", &pinned_count)]),
            ),
            (
                FilterTab::Archived,
                i18n::tf("inbox.tabs.archived", &[("count", &archived_count)]),
            ),
        ];
        for (tab, label) in tabs {
            let active = state.tab == tab;
            if tab_pill(ui, &label, active, dark).clicked() {
                state.tab = tab;
                state.active_tag = None;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if !state.search.is_empty()
                && widgets::quiet_button(ui, i18n::t("common.actions.clear"))
            {
                state.search.clear();
            }
            let search_w = ui.available_width().clamp(140.0, 240.0);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut state.search)
                    .hint_text(i18n::t("inbox.search.placeholder"))
                    .margin(Margin::symmetric(8, 4))
                    .desired_width(search_w),
            );
            if std::mem::take(&mut state.focus_search) {
                resp.request_focus();
            }
        });
    });
}

fn tab_pill(ui: &mut Ui, label: &str, active: bool, dark: bool) -> egui::Response {
    let accent = theme::accent(dark);
    ui.scope(|ui| {
        let w = &mut ui.style_mut().visuals.widgets;
        if active {
            let fill = accent.gamma_multiply(if dark { 0.22 } else { 0.14 });
            w.inactive.weak_bg_fill = fill;
            w.inactive.bg_fill = fill;
            w.inactive.bg_stroke = Stroke::new(1.0, accent);
            w.hovered.weak_bg_fill = fill;
            w.hovered.bg_fill = fill;
            w.hovered.bg_stroke = Stroke::new(1.0, accent);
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
        ui.add(
            egui::Button::new(text)
                .corner_radius(theme::RADIUS)
                .min_size(Vec2::new(0.0, 24.0)),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
    })
    .inner
}

fn tag_pill(ui: &mut Ui, label: &str, active: bool, color: Color32, dark: bool) -> egui::Response {
    ui.scope(|ui| {
        let w = &mut ui.style_mut().visuals.widgets;
        let fill = if active {
            color.gamma_multiply(if dark { 0.28 } else { 0.18 })
        } else {
            color.gamma_multiply(if dark { 0.10 } else { 0.08 })
        };
        let stroke = if active {
            Stroke::new(1.0, color)
        } else {
            Stroke::new(1.0, color.gamma_multiply(0.28))
        };
        w.inactive.weak_bg_fill = fill;
        w.inactive.bg_fill = fill;
        w.inactive.bg_stroke = stroke;
        w.hovered.weak_bg_fill = color.gamma_multiply(if dark { 0.24 } else { 0.16 });
        w.hovered.bg_fill = w.hovered.weak_bg_fill;
        w.hovered.bg_stroke = Stroke::new(1.0, color);
        ui.add(
            egui::Button::new(RichText::new(label).size(11.0).color(color))
                .corner_radius(CornerRadius::same(10))
                .min_size(Vec2::new(0.0, 20.0)),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
    })
    .inner
}

fn undo_banner(
    ui: &mut Ui,
    label: &str,
    dark: bool,
    state: &mut InboxState,
    config: &Config,
    shared: &Shared,
) {
    let accent = theme::accent(dark);
    egui::Frame::new()
        .fill(accent.gamma_multiply(if dark { 0.16 } else { 0.10 }))
        .stroke(Stroke::new(1.0, accent.gamma_multiply(0.4)))
        .corner_radius(theme::RADIUS)
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).small());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::quiet_button(ui, i18n::t("inbox.actions.dismiss")) {
                        state.undo = None;
                    }
                    if ui
                        .small_button(
                            RichText::new(i18n::t("common.actions.undo"))
                                .strong()
                                .color(accent),
                        )
                        .clicked()
                        && let Some(undo) = state.undo.take()
                        && let Some(note) = state.notes.iter_mut().find(|n| n.id == undo.note_id)
                    {
                        match undo.kind {
                            UndoKind::Status(prev) => note.status = prev,
                            UndoKind::Snapshot(snapshot) => {
                                note.title = snapshot.title;
                                note.body = snapshot.body;
                                note.tags = snapshot.tags;
                            }
                        }
                        if let Ok(store) = Store::open(config) {
                            let _ = store.save(note);
                            shared.bump_data_rev();
                        }
                    }
                });
            });
        });
}

fn quick_composer(
    ui: &mut Ui,
    state: &mut InboxState,
    config: &Config,
    shared: &Shared,
    dark: bool,
) {
    let mut save_now = false;
    egui::Frame::new()
        .fill(theme::card_fill(dark))
        .stroke(Stroke::new(1.0, theme::accent(dark).gamma_multiply(0.6)))
        .corner_radius(theme::CARD_RADIUS)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            let resp = ui.add(
                egui::TextEdit::multiline(&mut state.compose_body)
                    .hint_text(i18n::t("inbox.composer.placeholder"))
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .frame(egui::Frame::NONE),
            );
            if std::mem::take(&mut state.focus_composer) {
                resp.request_focus();
            }
            if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter))
                && !state.compose_body.trim().is_empty()
            {
                save_now = true;
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                widgets::hint_line(
                    ui,
                    &[
                        HintPart::Keys(&[super::CMD_LABEL, super::ENTER_LABEL]),
                        HintPart::Text(i18n::t("inbox.hints.to_save")),
                        HintPart::Sep,
                        HintPart::Keys(&["Esc"]),
                        HintPart::Text(i18n::t("inbox.hints.to_cancel")),
                    ],
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can_save = !state.compose_body.trim().is_empty();
                    if ui
                        .add_enabled_ui(can_save, |ui| {
                            widgets::icon_primary_button(
                                ui,
                                widgets::Icon::Check,
                                i18n::t("inbox.composer.save"),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        save_now = true;
                    }
                    if widgets::icon_quiet_button(
                        ui,
                        widgets::Icon::Close,
                        i18n::t("common.actions.cancel"),
                    ) {
                        state.composing = false;
                        state.compose_body.clear();
                    }
                });
            });
        });
    if save_now {
        let text = state.compose_body.trim().to_string();
        if !text.is_empty() {
            match Store::open(config).and_then(|store| {
                store.create(NewNote {
                    title: String::new(),
                    body: text.clone(),
                    transcript: None,
                    tags: Vec::new(),
                    source: NoteSource::Typed,
                    created: unix_now(),
                })
            }) {
                Ok(note) => {
                    let event = crate::stats::InboxNoteEvent {
                        voice: false,
                        note_words: note.body.split_whitespace().count() as u64,
                        spoken_words: 0,
                        uploaded_bytes: 0,
                        timings: crate::history::Timings {
                            audio_ms: 0,
                            transcribe_ms: 0,
                            llm_ms: None,
                            total_ms: 0,
                        },
                        usage: llm::Usage::default(),
                        stt_model: None,
                        llm_model: None,
                    };
                    let _ = crate::stats::Store::open()
                        .and_then(|s| s.record_inbox_note(&event, unix_now()));
                    state.selected_id = Some(note.id.clone());
                    state.notes.insert(0, note);
                    state.composing = false;
                    state.compose_body.clear();
                    state.tab = FilterTab::Inbox;
                    state.error = None;
                    shared.bump_data_rev();
                }
                Err(e) => state.error = Some(e),
            }
        }
    }
}

fn digest_card(
    ui: &mut Ui,
    state: &mut InboxState,
    config: &Config,
    shared: &Shared,
    dark: bool,
    amber: Color32,
) {
    let Some(digest) = state.digest_text.clone() else {
        return;
    };
    let mut dismiss = false;
    let mut save_as_note = false;
    egui::Frame::new()
        .fill(amber.gamma_multiply(if dark { 0.12 } else { 0.08 }))
        .stroke(Stroke::new(1.0, amber.gamma_multiply(0.45)))
        .corner_radius(theme::CARD_RADIUS)
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                widgets::badge(ui, i18n::t("inbox.digest.badge"), amber);
                ui.label(RichText::new(i18n::t("inbox.digest.title")).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::icon_quiet_button(
                        ui,
                        widgets::Icon::Close,
                        i18n::t("inbox.actions.dismiss"),
                    ) {
                        dismiss = true;
                    }
                    if widgets::icon_quiet_button(
                        ui,
                        widgets::Icon::Plus,
                        i18n::t("inbox.digest.save_as_note"),
                    ) {
                        save_as_note = true;
                    }
                    let copied = state.copied.as_ref().is_some_and(|(id, _)| id == "digest");
                    if copied {
                        ui.colored_label(
                            OK,
                            RichText::new(i18n::t("common.actions.copied")).small(),
                        );
                    } else if widgets::icon_quiet_button(
                        ui,
                        widgets::Icon::Copy,
                        i18n::t("common.actions.copy"),
                    ) && output::copy_text(&digest).is_ok()
                    {
                        state.copied = Some(("digest".into(), Instant::now()));
                    }
                });
            });
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(RichText::new(&digest).size(13.0))
                    .wrap()
                    .selectable(true),
            );
        });
    if save_as_note {
        if let Ok(store) = Store::open(config)
            && let Ok(note) = store.create(NewNote {
                title: i18n::t("inbox.digest.note_title").into(),
                body: digest,
                transcript: None,
                tags: vec!["digest".into()],
                source: NoteSource::Typed,
                created: unix_now(),
            })
        {
            state.selected_id = Some(note.id.clone());
            state.notes.insert(0, note);
            state.digest_text = None;
            shared.bump_data_rev();
        }
    } else if dismiss {
        state.digest_text = None;
    }
}

#[allow(clippy::too_many_arguments)]
fn note_card(
    ui: &mut Ui,
    ctx: &egui::Context,
    note: &Note,
    selected: bool,
    now: u64,
    dark: bool,
    amber: Color32,
    reading: bool,
    status: &Status,
    state: &mut InboxState,
    config: &Config,
    shared: &Shared,
    commands: &mut Vec<Command>,
) -> bool {
    let mut mutated = false;
    let is_editing = state.editing.as_ref().is_some_and(|e| e.note_id == note.id);
    let is_prompting = state
        .prompting
        .as_ref()
        .is_some_and(|pr| pr.note_id == note.id);
    let voice_recording_this = status.inbox_editing_note.as_deref() == Some(note.id.as_str())
        && matches!(
            status.phase,
            Phase::Recording {
                role: Role::InboxCapture,
                ..
            }
        );
    let voice_busy_this = status.inbox_editing_note.as_deref() == Some(note.id.as_str())
        && matches!(
            status.phase,
            Phase::Uploading {
                role: Role::InboxCapture,
                ..
            } | Phase::Transcribing {
                role: Role::InboxCapture,
                ..
            } | Phase::Working {
                role: Role::InboxCapture,
                ..
            }
        );
    let ai_busy_this = state.ai_edit_task.running()
        && state
            .ai_edit_target
            .as_ref()
            .is_some_and(|(id, _)| id == &note.id);
    let card_busy = voice_busy_this || ai_busy_this;

    let border = if selected {
        amber.gamma_multiply(if dark { 0.65 } else { 0.75 })
    } else {
        theme::card_border(dark)
    };

    let card_resp = egui::Frame::new()
        .fill(theme::card_fill(dark))
        .stroke(Stroke::new(1.0, border))
        .corner_radius(theme::CARD_RADIUS)
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            if is_editing {
                mutated |= inline_editor(ui, note, state, config, shared);
                return;
            }

            // Card header row: title + pin + source + tasks + relative time.
            ui.horizontal(|ui| {
                if note.pinned {
                    widgets::badge(ui, i18n::t("inbox.card.pinned"), amber);
                }
                ui.add(
                    egui::Label::new(RichText::new(&note.title).strong().size(14.5))
                        .wrap()
                        .selectable(true),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format_relative(now, note.created))
                            .small()
                            .color(theme::muted(ui)),
                    );
                    let source_label = match note.source {
                        NoteSource::Voice => i18n::t("inbox.card.source_voice"),
                        NoteSource::Typed => i18n::t("inbox.card.source_typed"),
                    };
                    ui.label(
                        RichText::new(source_label)
                            .size(11.0)
                            .color(theme::muted(ui)),
                    );
                    let (open_tasks, done_tasks) = note.task_counts();
                    let total_tasks = open_tasks + done_tasks;
                    if total_tasks > 0 {
                        let color = if open_tasks == 0 { OK } else { amber };
                        widgets::badge(ui, &format!("{done_tasks}/{total_tasks}"), color);
                    }
                });
            });

            if !note.body.trim().is_empty() {
                ui.add_space(6.0);
                mutated |= render_body_with_checkboxes(ui, note, config, shared, &mut state.notes);
            }

            if !note.tags.is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
                    for tag in &note.tags {
                        let active = state.active_tag.as_deref() == Some(tag.as_str());
                        if tag_pill(ui, &format!("#{tag}"), active, amber, dark).clicked() {
                            state.active_tag = if active { None } else { Some(tag.clone()) };
                        }
                    }
                });
            }

            // Collapsible history & raw transcript disclosure.
            let has_history = note.transcript.is_some() || !note.revisions.is_empty();
            if has_history {
                ui.add_space(6.0);
                let expanded = state.expanded_transcripts.contains(&note.id);
                let rev_count = note.revisions.len();
                let toggle_label = match (expanded, rev_count, note.transcript.is_some()) {
                    (true, 0, true) => format!("▾ {}", i18n::t("inbox.history.raw_transcript")),
                    (false, 0, true) => format!("▸ {}", i18n::t("inbox.history.raw_transcript")),
                    (true, n, true) => format!(
                        "▾ {}",
                        i18n::tp("inbox.history.history_and_transcript", n as u64, &[])
                    ),
                    (false, n, true) => format!(
                        "▸ {}",
                        i18n::tp("inbox.history.history_and_transcript", n as u64, &[])
                    ),
                    (true, n, false) => format!(
                        "▾ {}",
                        i18n::tp("inbox.history.edit_history", n as u64, &[])
                    ),
                    (false, n, false) => format!(
                        "▸ {}",
                        i18n::tp("inbox.history.edit_history", n as u64, &[])
                    ),
                };
                if widgets::quiet_button(ui, &toggle_label) {
                    if expanded {
                        state.expanded_transcripts.remove(&note.id);
                    } else {
                        state.expanded_transcripts.insert(note.id.clone());
                    }
                }
                if expanded {
                    ui.add_space(4.0);
                    let mut restore_idx = None;
                    egui::Frame::new()
                        .fill(theme::palette(ui).pill_fill)
                        .corner_radius(theme::RADIUS)
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for (idx, rev) in note.revisions.iter().enumerate().rev() {
                                let (badge_color, rev_label) = match rev.kind {
                                    RevisionKind::VoiceEdit => (
                                        theme::tint(Tint::Rose, dark),
                                        i18n::t("inbox.revision.voice_edit"),
                                    ),
                                    RevisionKind::Prompt => (
                                        theme::tint(Tint::Purple, dark),
                                        i18n::t("inbox.revision.prompt"),
                                    ),
                                    RevisionKind::Manual => (
                                        theme::tint(Tint::Blue, dark),
                                        i18n::t("inbox.revision.manual"),
                                    ),
                                    RevisionKind::Restore => (
                                        theme::tint(Tint::Teal, dark),
                                        i18n::t("inbox.revision.restore"),
                                    ),
                                };
                                ui.horizontal(|ui| {
                                    widgets::badge(ui, rev_label, badge_color);
                                    ui.label(
                                        RichText::new(format_relative(now, rev.at))
                                            .small()
                                            .color(theme::muted(ui)),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if widgets::icon_quiet_button(
                                            ui,
                                            widgets::Icon::Refresh,
                                            i18n::t("common.actions.restore"),
                                        ) {
                                            restore_idx = Some(idx);
                                        }
                                    });
                                });
                                if let Some(inst) = &rev.instruction {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(i18n::tf(
                                                "inbox.history.quoted_instruction",
                                                &[("instruction", inst)],
                                            ))
                                            .small()
                                            .italics(),
                                        )
                                        .wrap()
                                        .selectable(true),
                                    );
                                }
                                let preview = rev
                                    .previous_body
                                    .lines()
                                    .take(2)
                                    .collect::<Vec<_>>()
                                    .join("  ·  ");
                                if !preview.trim().is_empty() {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(i18n::tf(
                                                "inbox.history.before",
                                                &[("preview", &preview)],
                                            ))
                                            .small()
                                            .color(theme::muted(ui)),
                                        )
                                        .truncate(),
                                    );
                                }
                                ui.add_space(6.0);
                            }
                            if let Some(transcript) = &note.transcript {
                                if !note.revisions.is_empty() {
                                    ui.label(
                                        RichText::new(i18n::t("inbox.history.original_transcript"))
                                            .size(11.0)
                                            .strong()
                                            .color(theme::muted(ui)),
                                    );
                                }
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(transcript).small().color(theme::muted(ui)),
                                    )
                                    .wrap()
                                    .selectable(true),
                                );
                            }
                        });
                    if let Some(idx) = restore_idx
                        && let Some(target) = state.notes.iter_mut().find(|n| n.id == note.id)
                        && target.restore_revision(idx, unix_now())
                        && let Ok(store) = Store::open(config)
                    {
                        match store.save(target) {
                            Ok(()) => {
                                state.error = None;
                                shared.bump_data_rev();
                                mutated = true;
                            }
                            Err(e) => state.error = Some(e),
                        }
                    }
                }
            }

            // Inline AI prompt bar when open on this card (or while updating).
            if card_busy {
                ui.add_space(8.0);
                widgets::busy_small(ui, i18n::t("inbox.prompt.updating"));
            } else if is_prompting {
                ui.add_space(8.0);
                let mut submit_prompt = None;
                let mut start_voice = false;
                let can_llm =
                    !config.llm_base_url().trim().is_empty() && !config.llm.model.trim().is_empty();
                egui::Frame::new()
                    .fill(theme::palette(ui).pill_fill)
                    .stroke(Stroke::new(1.0, amber.gamma_multiply(0.45)))
                    .corner_radius(theme::RADIUS)
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let btn_w = 70.0;
                            let mic_w = theme::CONTROL_HEIGHT;
                            let field_w = (ui.available_width() - btn_w - mic_w - 14.0).max(120.0);
                            if let Some(draft) = &mut state.prompting {
                                let resp = ui.add_enabled(
                                    !voice_recording_this && !state.ai_edit_task.running(),
                                    egui::TextEdit::singleline(&mut draft.instruction)
                                        .hint_text(i18n::t("inbox.prompt.placeholder"))
                                        .margin(Margin::symmetric(8, 5))
                                        .desired_width(field_w),
                                );
                                if std::mem::take(&mut draft.focus) {
                                    resp.request_focus();
                                }
                                if resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                    && can_llm
                                    && !draft.instruction.trim().is_empty()
                                {
                                    submit_prompt = Some(draft.instruction.trim().to_string());
                                }
                                let mic_tip = if voice_recording_this {
                                    i18n::t("inbox.prompt.mic_stop_tooltip")
                                } else {
                                    i18n::t("inbox.prompt.mic_start_tooltip")
                                };
                                if widgets::mic_icon_button(
                                    ui,
                                    !state.ai_edit_task.running(),
                                    voice_recording_this,
                                )
                                .on_hover_text(mic_tip)
                                .clicked()
                                {
                                    start_voice = true;
                                }
                                let can_send = can_llm
                                    && !voice_recording_this
                                    && !state.ai_edit_task.running()
                                    && !draft.instruction.trim().is_empty();
                                if ui
                                    .add_enabled_ui(can_send, |ui| {
                                        widgets::primary_button_sized(
                                            ui,
                                            i18n::t("inbox.prompt.update"),
                                            Vec2::new(btn_w, theme::CONTROL_HEIGHT),
                                        )
                                    })
                                    .inner
                                    .on_hover_text(if can_llm {
                                        i18n::tf(
                                            "inbox.prompt.update_tooltip",
                                            &[("key", super::ENTER_LABEL)],
                                        )
                                    } else {
                                        i18n::t("inbox.prompt.update_tooltip_no_llm").to_string()
                                    })
                                    .clicked()
                                {
                                    submit_prompt = Some(draft.instruction.trim().to_string());
                                }
                            }
                        });
                    });
                if start_voice {
                    state.voice_edit_snapshot = Some(note.clone());
                    commands.push(Command::InboxVoiceEdit {
                        note_id: note.id.clone(),
                    });
                } else if let Some(instruction) = submit_prompt {
                    start_note_ai_edit(ctx, state, config, note.clone(), instruction);
                }
            }

            // Quiet triage action bar.
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                let (archive_icon, archive_label) = match note.status {
                    NoteStatus::Inbox => (widgets::Icon::Check, i18n::t("common.actions.done")),
                    NoteStatus::Archived => {
                        (widgets::Icon::Refresh, i18n::t("common.actions.restore"))
                    }
                };
                if widgets::icon_chip_button(ui, archive_icon, archive_label).clicked() {
                    toggle_archive_note(note, state, config, shared, commands);
                    mutated = true;
                }
                let pin_label = if note.pinned {
                    i18n::t("inbox.card.unpin")
                } else {
                    i18n::t("inbox.card.pin")
                };
                if widgets::icon_chip_button(ui, widgets::Icon::Pin, pin_label).clicked() {
                    toggle_pin_note(note, state, config, shared);
                    mutated = true;
                }
                if widgets::icon_chip_button(
                    ui,
                    widgets::Icon::Edit,
                    i18n::t("common.actions.edit"),
                )
                .clicked()
                {
                    state.prompting = None;
                    state.editing = Some(EditDraft {
                        note_id: note.id.clone(),
                        title: note.title.clone(),
                        body: note.body.clone(),
                        tags: note.tags.join(", "),
                    });
                }
                // 1-click voice edit right on the note card.
                if voice_recording_this {
                    if widgets::mic_pill_button(ui, i18n::t("inbox.card.voice"), true, true, 24.0)
                        .on_hover_text(i18n::t("inbox.card.voice_edit_stop_tooltip"))
                        .clicked()
                    {
                        commands.push(Command::InboxVoiceEdit {
                            note_id: note.id.clone(),
                        });
                    }
                } else if ui
                    .add_enabled_ui(!card_busy && !state.ai_edit_task.running(), |ui| {
                        widgets::icon_chip_button(
                            ui,
                            widgets::Icon::Mic,
                            i18n::t("inbox.card.voice_edit"),
                        )
                    })
                    .inner
                    .on_hover_text(i18n::t("inbox.card.voice_edit_tooltip"))
                    .clicked()
                {
                    state.voice_edit_snapshot = Some(note.clone());
                    commands.push(Command::InboxVoiceEdit {
                        note_id: note.id.clone(),
                    });
                }
                // Inline typed/spoken AI prompt toggle.
                if widgets::icon_chip_button(
                    ui,
                    widgets::Icon::Sparkle,
                    i18n::t("inbox.card.prompt"),
                )
                .on_hover_text(i18n::t("inbox.card.prompt_tooltip"))
                .clicked()
                {
                    if is_prompting {
                        state.prompting = None;
                    } else {
                        state.editing = None;
                        state.prompting = Some(PromptDraft {
                            note_id: note.id.clone(),
                            instruction: String::new(),
                            focus: true,
                        });
                    }
                }
                let copied = state.copied.as_ref().is_some_and(|(id, _)| id == &note.id);
                if copied {
                    ui.colored_label(OK, RichText::new(i18n::t("common.actions.copied")).small());
                } else if widgets::icon_chip_button(
                    ui,
                    widgets::Icon::Copy,
                    i18n::t("common.actions.copy"),
                )
                .clicked()
                    && output::copy_text(&note.plain_markdown()).is_ok()
                {
                    state.copied = Some((note.id.clone(), Instant::now()));
                }
                if widgets::icon_chip_button(
                    ui,
                    widgets::Icon::Sparkle,
                    i18n::t("inbox.card.polish"),
                )
                .on_hover_text(i18n::t("inbox.card.polish_tooltip"))
                .clicked()
                {
                    commands.push(Command::PolishStart {
                        text: note.plain_markdown(),
                        from_selection: false,
                    });
                }
                let (read_icon, read_label) = if reading {
                    (widgets::Icon::Stop, i18n::t("common.actions.stop"))
                } else {
                    (widgets::Icon::Speaker, i18n::t("inbox.card.read"))
                };
                if widgets::icon_chip_button(ui, read_icon, read_label).clicked() {
                    commands.push(if reading {
                        Command::StopReading
                    } else {
                        Command::Read(note.plain_markdown())
                    });
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let confirming = state.confirm_delete.as_deref() == Some(note.id.as_str());
                    if confirming {
                        if widgets::quiet_button(ui, i18n::t("inbox.card.confirm_no")) {
                            state.confirm_delete = None;
                        }
                        if widgets::icon_danger_button(
                            ui,
                            widgets::Icon::Trash,
                            i18n::t("common.actions.delete"),
                        )
                        .clicked()
                            && let Ok(store) = Store::open(config)
                        {
                            match store.delete(note) {
                                Ok(()) => {
                                    state.notes.retain(|n| n.id != note.id);
                                    state.confirm_delete = None;
                                    shared.bump_data_rev();
                                    mutated = true;
                                }
                                Err(e) => state.error = Some(e),
                            }
                        }
                        ui.label(
                            RichText::new(i18n::t("inbox.card.confirm_delete"))
                                .small()
                                .color(theme::muted(ui)),
                        );
                    } else if widgets::icon_quiet_button(
                        ui,
                        widgets::Icon::Trash,
                        i18n::t("common.actions.delete"),
                    ) {
                        state.confirm_delete = Some(note.id.clone());
                    }
                });
            });
        })
        .response;

    if card_resp.clicked() {
        state.selected_id = Some(note.id.clone());
    }
    mutated
}

fn render_body_with_checkboxes(
    ui: &mut Ui,
    note: &Note,
    config: &Config,
    shared: &Shared,
    notes: &mut [Note],
) -> bool {
    let mut toggled_line = None;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        for (line_idx, line) in note.body.lines().enumerate() {
            if let Some(checked) = checkbox_state(line) {
                let mut value = checked;
                let text = checkbox_text(line).unwrap_or("");
                let label = if checked {
                    RichText::new(text).strikethrough().color(theme::muted(ui))
                } else {
                    RichText::new(text)
                };
                ui.horizontal_wrapped(|ui| {
                    if ui.checkbox(&mut value, label).changed() {
                        toggled_line = Some(line_idx);
                    }
                });
            } else if line.trim().is_empty() {
                ui.add_space(4.0);
            } else {
                ui.add(egui::Label::new(line).wrap().selectable(true));
            }
        }
    });
    if let Some(line_idx) = toggled_line {
        let updated_body = toggle_checkbox(&note.body, line_idx);
        if let Some(target) = notes.iter_mut().find(|n| n.id == note.id) {
            target.body = updated_body;
            if let Ok(store) = Store::open(config) {
                let _ = store.save(target);
                shared.bump_data_rev();
            }
        }
        return true;
    }
    false
}

fn inline_editor(
    ui: &mut Ui,
    note: &Note,
    state: &mut InboxState,
    config: &Config,
    shared: &Shared,
) -> bool {
    let mut save_now = false;
    let mut cancel = false;
    if let Some(draft) = &mut state.editing {
        ui.add(
            egui::TextEdit::singleline(&mut draft.title)
                .hint_text(i18n::t("inbox.editor.title_placeholder"))
                .desired_width(f32::INFINITY),
        );
        ui.add_space(6.0);
        ui.add(
            egui::TextEdit::multiline(&mut draft.body)
                .hint_text(i18n::t("inbox.editor.body_placeholder"))
                .desired_rows(5)
                .desired_width(f32::INFINITY),
        );
        ui.add_space(6.0);
        ui.add(
            egui::TextEdit::singleline(&mut draft.tags)
                .hint_text(i18n::t("inbox.editor.tags_placeholder"))
                .desired_width(f32::INFINITY),
        );
        if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter)) {
            save_now = true;
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            widgets::hint_line(
                ui,
                &[
                    HintPart::Keys(&[super::CMD_LABEL, super::ENTER_LABEL]),
                    HintPart::Text(i18n::t("inbox.hints.to_save")),
                    HintPart::Sep,
                    HintPart::Keys(&["Esc"]),
                    HintPart::Text(i18n::t("inbox.hints.to_cancel")),
                ],
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::icon_primary_button(
                    ui,
                    widgets::Icon::Check,
                    i18n::t("common.actions.save"),
                )
                .clicked()
                {
                    save_now = true;
                }
                if widgets::icon_quiet_button(
                    ui,
                    widgets::Icon::Close,
                    i18n::t("common.actions.cancel"),
                ) {
                    cancel = true;
                }
            });
        });
    }
    if save_now {
        if let Some(draft) = state.editing.take()
            && let Some(target) = state.notes.iter_mut().find(|n| n.id == note.id)
        {
            let new_title = inbox::derive_title(&draft.title, &draft.body);
            let new_body = draft.body.trim().to_string();
            let new_tags = parse_tags_csv(&draft.tags);
            if new_title != target.title || new_body != target.body || new_tags != target.tags {
                target.push_revision(RevisionKind::Manual, None, unix_now());
            }
            target.title = new_title;
            target.body = new_body;
            target.tags = new_tags;
            if let Ok(store) = Store::open(config) {
                match store.save(target) {
                    Ok(()) => {
                        state.error = None;
                        shared.bump_data_rev();
                        return true;
                    }
                    Err(e) => state.error = Some(e),
                }
            }
        }
    } else if cancel {
        state.editing = None;
    }
    false
}

fn toggle_archive_note(
    note: &Note,
    state: &mut InboxState,
    config: &Config,
    shared: &Shared,
    commands: &mut Vec<Command>,
) {
    let previous = note.status;
    let next = match previous {
        NoteStatus::Inbox => NoteStatus::Archived,
        NoteStatus::Archived => NoteStatus::Inbox,
    };
    if let Some(target) = state.notes.iter_mut().find(|n| n.id == note.id) {
        target.status = next;
        if next == NoteStatus::Archived {
            target.pinned = false;
        }
        if let Ok(store) = Store::open(config) {
            match store.save(target) {
                Ok(()) => {
                    if next == NoteStatus::Archived {
                        commands.push(Command::RecordInboxArchived);
                    }
                    state.undo = Some(UndoAction {
                        note_id: note.id.clone(),
                        kind: UndoKind::Status(previous),
                        label: if next == NoteStatus::Archived {
                            i18n::tf("inbox.undo.archived", &[("title", &note.title)])
                        } else {
                            i18n::tf("inbox.undo.restored", &[("title", &note.title)])
                        },
                        at: Instant::now(),
                    });
                    shared.bump_data_rev();
                }
                Err(e) => state.error = Some(e),
            }
        }
    }
}

fn toggle_pin_note(note: &Note, state: &mut InboxState, config: &Config, shared: &Shared) {
    if let Some(target) = state.notes.iter_mut().find(|n| n.id == note.id) {
        target.pinned = !target.pinned;
        if target.pinned {
            target.status = NoteStatus::Inbox;
        }
        if let Ok(store) = Store::open(config) {
            match store.save(target) {
                Ok(()) => shared.bump_data_rev(),
                Err(e) => state.error = Some(e),
            }
        }
    }
}

fn handle_keyboard_triage(
    ui: &Ui,
    state: &mut InboxState,
    visible_indices: &[usize],
    config: &Config,
    shared: &Shared,
    commands: &mut Vec<Command>,
) {
    let down = ui.input(|i| i.key_pressed(egui::Key::ArrowDown) || i.key_pressed(egui::Key::J));
    let up = ui.input(|i| i.key_pressed(egui::Key::ArrowUp) || i.key_pressed(egui::Key::K));
    if (down || up) && !visible_indices.is_empty() {
        let cur_pos = state
            .selected_id
            .as_deref()
            .and_then(|sel| {
                visible_indices
                    .iter()
                    .position(|&idx| state.notes[idx].id == sel)
            })
            .unwrap_or(0);
        let next_pos = if down {
            (cur_pos + 1).min(visible_indices.len() - 1)
        } else {
            cur_pos.saturating_sub(1)
        };
        state.selected_id = Some(state.notes[visible_indices[next_pos]].id.clone());
    }
    if ui.input(|i| i.key_pressed(egui::Key::Slash)) {
        state.focus_search = true;
    } else if ui.input(|i| i.key_pressed(egui::Key::N)) {
        state.composing = true;
        state.focus_composer = true;
    } else if let Some(sel) = state
        .selected_id
        .as_deref()
        .and_then(|id| state.notes.iter().find(|n| n.id == id))
        .cloned()
    {
        if ui.input(|i| i.key_pressed(egui::Key::A)) {
            state.editing = None;
            state.prompting = Some(PromptDraft {
                note_id: sel.id.clone(),
                instruction: String::new(),
                focus: true,
            });
        } else if ui.input(|i| i.key_pressed(egui::Key::E)) {
            toggle_archive_note(&sel, state, config, shared, commands);
        } else if ui.input(|i| i.key_pressed(egui::Key::P)) {
            toggle_pin_note(&sel, state, config, shared);
        } else if ui.input(|i| i.key_pressed(egui::Key::C) && !i.modifiers.command)
            && output::copy_text(&sel.plain_markdown()).is_ok()
        {
            state.copied = Some((sel.id.clone(), Instant::now()));
        }
    }
}

fn empty_state(
    ui: &mut Ui,
    state: &mut InboxState,
    config: &Config,
    counts: Counts,
    p: &theme::Palette,
    commands: &mut Vec<Command>,
) {
    ui.add_space(36.0);
    ui.vertical_centered(|ui| {
        let filtered = !state.search.trim().is_empty() || state.active_tag.is_some();
        if !filtered && state.tab == FilterTab::Inbox {
            let key = config.hotkeys.active(Role::InboxCapture);
            let heading = if counts.archived > 0 {
                i18n::t("inbox.empty.inbox_zero_title")
            } else {
                i18n::t("inbox.empty.inbox_empty_title")
            };
            ui.label(RichText::new(heading).strong().size(15.0));
            ui.add_space(6.0);
            if key.is_empty() {
                let body = if counts.archived > 0 {
                    i18n::t("inbox.empty.inbox_zero_no_hotkey")
                } else {
                    i18n::t("inbox.empty.inbox_empty_no_hotkey")
                };
                ui.add(egui::Label::new(RichText::new(body).color(p.muted)).wrap());
            } else if counts.archived > 0 {
                widgets::hint_centered(
                    ui,
                    &[
                        HintPart::Text(i18n::t("inbox.empty.inbox_zero_hotkey_prefix")),
                        HintPart::Hotkey(key),
                        HintPart::Text(i18n::t("inbox.empty.inbox_hotkey_suffix")),
                    ],
                );
            } else {
                widgets::hint_centered(
                    ui,
                    &[
                        HintPart::Text(i18n::t("inbox.empty.inbox_empty_hotkey_prefix")),
                        HintPart::Hotkey(key),
                        HintPart::Text(i18n::t("inbox.empty.inbox_hotkey_suffix")),
                    ],
                );
            }
        } else {
            let (heading, body) = if filtered {
                (
                    i18n::t("inbox.empty.no_matches_title"),
                    i18n::t("inbox.empty.no_matches_body"),
                )
            } else {
                match state.tab {
                    FilterTab::Tasks => (
                        i18n::t("inbox.empty.tasks_title"),
                        i18n::t("inbox.empty.tasks_body"),
                    ),
                    FilterTab::Pinned => (
                        i18n::t("inbox.empty.pinned_title"),
                        i18n::t("inbox.empty.pinned_body"),
                    ),
                    FilterTab::Archived => (
                        i18n::t("inbox.empty.archived_title"),
                        i18n::t("inbox.empty.archived_body"),
                    ),
                    FilterTab::Inbox => unreachable!(),
                }
            };
            ui.label(RichText::new(heading).strong().size(15.0));
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(body).color(p.muted)).wrap());
        }
        if state.tab == FilterTab::Inbox && state.search.trim().is_empty() {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if widgets::mic_pill_button(
                    ui,
                    i18n::t("inbox.empty.speak_note"),
                    true,
                    false,
                    theme::CONTROL_HEIGHT,
                )
                .clicked()
                {
                    commands.push(Command::Toggle(Role::InboxCapture));
                }
                if widgets::icon_button_labeled(
                    ui,
                    widgets::Icon::Plus,
                    i18n::t("inbox.empty.type_note"),
                )
                .clicked()
                {
                    state.composing = true;
                    state.focus_composer = true;
                }
            });
        }
    });
}

fn start_note_ai_edit(
    ctx: &egui::Context,
    state: &mut InboxState,
    config: &Config,
    note: Note,
    instruction: String,
) {
    let api = if config.llm_shares_stt_server() {
        LlmApi::Openai
    } else {
        config.llm.api
    };
    let base_url = config.llm_base_url().to_string();
    let model = config.llm.model.clone();
    let style = config.inbox.prompt.clone();
    let account = if config.llm_shares_stt_server() {
        Account::Stt
    } else {
        Account::Llm
    };
    let history_enabled = config.history.enabled;
    let history_max = config.history.max_entries as usize;
    state.error = None;
    state.ai_edit_target = Some((note.id.clone(), note.clone()));
    state.ai_edit_task.spawn(ctx, move || {
        let key = secrets::get(account).ok().flatten();
        let server = llm::Server {
            api,
            base_url: &base_url,
            model: &model,
            api_key: key.as_deref(),
        };
        let system = llm::inbox_edit_system_prompt(&style);
        let prompt =
            llm::inbox_edit_user_message(&note.title, &note.tags, &note.body, &instruction);
        let started = Instant::now();
        let completion = llm::complete(&server, &system, &prompt, Timeouts::LLM)?;
        let llm_ms = started.elapsed().as_millis() as u64;
        let parsed = llm::parse_organized_note(&completion.text, &note.body);
        let now = unix_now();
        let mut updated = note;
        updated.push_revision(RevisionKind::Prompt, Some(instruction.clone()), now);
        updated.title = parsed.title;
        updated.body = parsed.body;
        if !parsed.tags.is_empty() || completion.text.contains("TAGS:") {
            updated.tags = parsed.tags;
        }
        if history_enabled {
            let entry = crate::history::Entry::now(
                crate::history::Kind::Inbox,
                format!("Prompt: {instruction}"),
                updated.plain_markdown(),
            )
            .with_models("", Some(model.as_str()))
            .with_timings(crate::history::Timings {
                audio_ms: 0,
                transcribe_ms: 0,
                llm_ms: Some(llm_ms),
                total_ms: llm_ms,
            })
            .with_file(&updated.file);
            let _ = crate::history::Store::open().and_then(|s| s.append(&entry, history_max));
        }
        Ok(updated)
    });
}

fn start_digest(ctx: &egui::Context, state: &mut InboxState, config: &Config) {
    let notes: Vec<(String, String)> = state
        .notes
        .iter()
        .filter(|n| n.status == NoteStatus::Inbox)
        .take(30)
        .map(|n| (n.title.clone(), n.body.clone()))
        .collect();
    if notes.len() < 2 {
        return;
    }
    let api = if config.llm_shares_stt_server() {
        LlmApi::Openai
    } else {
        config.llm.api
    };
    let base_url = config.llm_base_url().to_string();
    let model = config.llm.model.clone();
    let account = if config.llm_shares_stt_server() {
        Account::Stt
    } else {
        Account::Llm
    };
    state.error = None;
    state.digest_task.spawn(ctx, move || {
        let key = secrets::get(account).ok().flatten();
        let server = llm::Server {
            api,
            base_url: &base_url,
            model: &model,
            api_key: key.as_deref(),
        };
        let prompt = llm::inbox_digest_user_message(&notes);
        llm::complete(
            &server,
            llm::inbox_digest_system_prompt(),
            &prompt,
            Timeouts::LLM,
        )
        .map(|c| c.text)
    });
}

/// Section header label for grouping notes cleanly by pin state and age.
fn note_group_label(note: &Note, now: u64) -> &'static str {
    if note.pinned && note.status == NoteStatus::Inbox {
        return i18n::t("inbox.groups.pinned");
    }
    let age = now.saturating_sub(note.created);
    match age {
        0..86_400 => i18n::t("inbox.groups.today"),
        86_400..172_800 => i18n::t("inbox.groups.yesterday"),
        172_800..604_800 => i18n::t("inbox.groups.this_week"),
        _ => i18n::t("inbox.groups.older"),
    }
}

/// Compact human-readable relative time ("Just now", "12m ago", "3h ago", "4d ago").
pub fn format_relative(now: u64, at: u64) -> String {
    let diff = now.saturating_sub(at);
    match diff {
        0..60 => i18n::t("inbox.time.just_now").into(),
        60..3_600 => i18n::tp("inbox.time.minutes_ago", diff / 60, &[]),
        3_600..86_400 => i18n::tp("inbox.time.hours_ago", diff / 3_600, &[]),
        _ => i18n::tp("inbox.time.days_ago", diff / 86_400, &[]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_time_stays_compact() {
        assert_eq!(format_relative(1_000, 980), "Just now");
        assert_eq!(format_relative(1_000, 700), "5m ago");
        assert_eq!(format_relative(10_000, 2_800), "2h ago");
        assert_eq!(format_relative(500_000, 200_000), "3d ago");
    }
}

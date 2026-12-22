//! Spotlight-inspired quick launcher styled to match the dark translucent
//! dictation pill overlay (`pill.rs`): apps, running windows, guarded OS
//! commands, voice-command clarification, and inline AI answers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, CornerRadius, Key, Layout, Margin, RichText, Sense, Stroke, Ui, Vec2,
};

use super::task::Task;
use super::theme::{self, ERROR, OK, Palette};
use super::widgets::{self, HintPart, KeycapSize};
use crate::config::{LauncherConfig, LlmApi};
use crate::engine::{Command, Role, Shared};
use crate::http::Timeouts;
use crate::i18n;
use crate::launcher::apps::{AppEntry, RunningApp};
use crate::launcher::{self, Action, Category, SearchItem};
use crate::llm;
use crate::output;
use crate::secrets::{self, Account};

pub const WIDTH: f32 = 600.0;
const BAR_HEIGHT: f32 = 54.0;
const ROW_HEIGHT: f32 = 48.0;
const FOOTER_HEIGHT: f32 = 28.0;
const MAX_VISIBLE_ROWS: usize = 6;
pub const COMPACT_SIZE: [f32; 2] = [WIDTH, BAR_HEIGHT + 2.0];

const COPIED_SHOWN: Duration = Duration::from_millis(1500);
const FOCUS_DISMISS_GRACE: Duration = Duration::from_millis(450);

/// Settings snapshot needed by the launcher for inline Ask AI and shortcut hints.
#[derive(Clone)]
pub struct Hints {
    pub llm_api: LlmApi,
    pub llm_base_url: String,
    pub llm_model: String,
    pub llm_key: Account,
    pub voice_command_hotkey: String,
    pub config: LauncherConfig,
    pub history_enabled: bool,
    pub history_max_entries: usize,
}

enum Mode {
    Search,
    Confirm {
        action: Action,
        spoken: Option<String>,
    },
    Clarify {
        spoken: String,
        question: String,
        candidates: Vec<Action>,
        selected: usize,
    },
    Ai {
        question: String,
        answer: Option<Result<String, String>>,
        copied_at: Option<Instant>,
        copy_error: Option<String>,
    },
}

pub struct LauncherState {
    pub open: bool,
    focus_window: bool,
    focus_input: bool,
    opened_at: Instant,
    ever_focused: bool,
    /// When the search query is empty, stay a sleek single-row pill until the
    /// user types or presses Down to browse running apps and quick commands.
    browse_empty: bool,
    last_height: f32,
    mode: Mode,
    query: String,
    last_query: String,
    last_config: LauncherConfig,
    apps: Arc<Vec<AppEntry>>,
    index_generation: u64,
    running: Vec<RunningApp>,
    results: Vec<SearchItem>,
    selected: usize,
    scroll_to_selected: bool,
    icon_cache: HashMap<PathBuf, Option<egui::TextureHandle>>,
    running_task: Task<Vec<RunningApp>>,
    ai_task: Task<Result<String, String>>,
}

impl Default for LauncherState {
    fn default() -> Self {
        Self {
            open: false,
            focus_window: false,
            focus_input: false,
            opened_at: Instant::now(),
            ever_focused: false,
            browse_empty: false,
            last_height: COMPACT_SIZE[1],
            mode: Mode::Search,
            query: String::new(),
            last_query: String::new(),
            last_config: LauncherConfig::default(),
            apps: Arc::new(Vec::new()),
            index_generation: 0,
            running: Vec::new(),
            results: Vec::new(),
            selected: 0,
            scroll_to_selected: false,
            icon_cache: HashMap::new(),
            running_task: Task::idle(),
            ai_task: Task::idle(),
        }
    }
}

impl LauncherState {
    /// Toggles the launcher in search mode: closes if already open in search mode,
    /// otherwise opens immediately as a sleek pill bar with the cached app index
    /// and refreshes running windows off the UI thread.
    pub fn toggle(&mut self, ctx: &egui::Context, cfg: &LauncherConfig) {
        if self.open && matches!(self.mode, Mode::Search) {
            self.close();
            return;
        }
        self.open_search(ctx, cfg);
    }

    pub fn open_search(&mut self, ctx: &egui::Context, cfg: &LauncherConfig) {
        self.open = true;
        self.focus_window = true;
        self.focus_input = true;
        self.opened_at = Instant::now();
        self.ever_focused = false;
        self.browse_empty = false;
        self.mode = Mode::Search;
        self.query.clear();
        self.last_query.clear();
        self.selected = 0;
        self.scroll_to_selected = false;
        self.ai_task = Task::idle();
        let (apps, generation) = launcher::cached_apps();
        self.apps = apps;
        self.index_generation = generation;
        // Retry icons that failed earlier (for example a bundle that was still copying).
        self.icon_cache.retain(|_, tex| tex.is_some());
        self.recompute_results(cfg);
        self.last_height = self.target_height();
        self.running_task
            .spawn(ctx, launcher::apps::list_running_apps);
        let wake = ctx.clone();
        launcher::rescan_index_async(move || wake.request_repaint());
    }

    pub fn open_confirm(&mut self, action: Action, spoken: Option<String>) {
        self.open = true;
        self.focus_window = true;
        self.focus_input = false;
        self.opened_at = Instant::now();
        self.ever_focused = false;
        self.ai_task = Task::idle();
        self.mode = Mode::Confirm { action, spoken };
        self.last_height = self.target_height();
    }

    pub fn open_clarify(&mut self, spoken: String, question: String, candidates: Vec<Action>) {
        self.open = true;
        self.focus_window = true;
        self.focus_input = false;
        self.opened_at = Instant::now();
        self.ever_focused = false;
        self.ai_task = Task::idle();
        self.mode = Mode::Clarify {
            spoken,
            question,
            candidates,
            selected: 0,
        };
        self.last_height = self.target_height();
    }

    pub fn close(&mut self) {
        self.open = false;
        self.focus_window = false;
        self.focus_input = false;
        self.ever_focused = false;
        self.browse_empty = false;
        self.ai_task = Task::idle();
        self.running_task = Task::idle();
    }

    /// Initial viewport size when opening the launcher.
    pub fn initial_size(&self) -> [f32; 2] {
        [WIDTH, self.target_height()]
    }

    fn show_results_list(&self) -> bool {
        !self.query.trim().is_empty() || self.browse_empty
    }

    fn target_height(&self) -> f32 {
        match &self.mode {
            Mode::Search => {
                if !self.show_results_list() {
                    return BAR_HEIGHT + 2.0;
                }
                let visible = self.results.len().clamp(1, MAX_VISIBLE_ROWS) as f32;
                let list_h = if self.results.is_empty() {
                    60.0
                } else {
                    visible * (ROW_HEIGHT + 2.0) + 12.0
                };
                BAR_HEIGHT + 1.0 + list_h + 1.0 + FOOTER_HEIGHT + 2.0
            }
            Mode::Confirm { spoken, .. } => {
                if spoken.is_some() {
                    232.0
                } else {
                    206.0
                }
            }
            Mode::Clarify { candidates, .. } => {
                let visible = candidates.len().clamp(1, MAX_VISIBLE_ROWS) as f32;
                74.0 + visible * (ROW_HEIGHT + 2.0) + 12.0 + FOOTER_HEIGHT + 4.0
            }
            Mode::Ai { .. } => 340.0,
        }
    }

    fn recompute_results(&mut self, cfg: &LauncherConfig) {
        self.results = launcher::search(&self.query, &self.apps, &self.running, cfg);
        self.last_query.clone_from(&self.query);
        self.last_config = cfg.clone();
        if self.results.is_empty() || self.selected >= self.results.len() {
            self.selected = 0;
        }
    }

    fn start_ai(&mut self, ctx: &egui::Context, hints: &Hints, question: String) {
        self.mode = Mode::Ai {
            question: question.clone(),
            answer: None,
            copied_at: None,
            copy_error: None,
        };
        let hints = hints.clone();
        self.ai_task.spawn(ctx, move || {
            let started = Instant::now();
            let key = secrets::get(hints.llm_key).ok().flatten();
            let server = llm::Server {
                api: hints.llm_api,
                base_url: &hints.llm_base_url,
                model: &hints.llm_model,
                api_key: key.as_deref(),
            };
            let completion =
                llm::complete(&server, llm::ask_system_prompt(), &question, Timeouts::LLM)?;
            let llm_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            let now = crate::history::unix_now();
            let answer_words = completion.text.split_whitespace().count() as u64;
            let ask_stats = crate::stats::LauncherAiAsk {
                answer_words,
                llm_ms,
                usage: completion.usage,
                llm_model: &hints.llm_model,
            };
            if crate::stats::Store::open()
                .and_then(|s| s.record_launcher_ai_ask(&ask_stats, now))
                .is_err()
            {
                log::warn!("stats write failed");
            }
            if hints.history_enabled {
                let entry = crate::history::Entry::now(
                    crate::history::Kind::Ask,
                    question,
                    completion.text.clone(),
                )
                .with_timings(crate::history::Timings {
                    audio_ms: 0,
                    transcribe_ms: 0,
                    llm_ms: Some(llm_ms),
                    total_ms: llm_ms,
                })
                .with_models("", Some(&hints.llm_model));
                if crate::history::Store::open()
                    .and_then(|s| s.append(&entry, hints.history_max_entries))
                    .is_err()
                {
                    log::warn!("history write failed");
                }
            }
            Ok(completion.text)
        });
    }
}

/// Draws the launcher viewport; returns `true` when it should close.
pub fn show(
    ui: &mut Ui,
    state: &mut LauncherState,
    hints: &Hints,
    reading: bool,
    shared: &Shared,
) -> bool {
    let ctx = ui.ctx().clone();
    if std::mem::take(&mut state.focus_window) {
        super::focus::activate(&ctx, super::launcher_title());
    }

    // Pick up background app-index updates live, even while the user is typing.
    let latest_gen = launcher::index_generation();
    if latest_gen != state.index_generation {
        let (apps, generation) = launcher::cached_apps();
        state.apps = apps;
        state.index_generation = generation;
        state.icon_cache.retain(|_, tex| tex.is_some());
        if matches!(state.mode, Mode::Search) {
            state.recompute_results(&hints.config);
        }
    }

    // Poll async running-window refresh.
    if let Some(running) = state.running_task.poll_or(Vec::new) {
        state.running = running;
        if matches!(state.mode, Mode::Search) {
            state.recompute_results(&hints.config);
        }
    }

    // Poll async inline Ask AI reply.
    if let Some(result) = state
        .ai_task
        .poll_or(|| Err(i18n::t("common.errors.llm_stopped").into()))
        && let Mode::Ai { answer, .. } = &mut state.mode
    {
        if result.is_ok() {
            shared.bump_data_rev();
        }
        *answer = Some(result);
    }

    // Auto-dismiss when clicking outside the launcher once it has been focused.
    let focused = ui.input(|i| i.viewport().focused).unwrap_or(true);
    if focused {
        state.ever_focused = true;
    } else if state.ever_focused
        && state.opened_at.elapsed() >= FOCUS_DISMISS_GRACE
        && !matches!(state.mode, Mode::Ai { .. })
    {
        return true;
    }

    if super::close_requested(ui) {
        return true;
    }

    // Resize the overlay smoothly to match the current content height.
    let wanted_h = state.target_height();
    if (wanted_h - state.last_height).abs() > 0.5 {
        state.last_height = wanted_h;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(WIDTH, wanted_h)));
    }

    let is_compact_pill = matches!(state.mode, Mode::Search) && !state.show_results_list();
    let corner_radius = if is_compact_pill { 22 } else { 16 };
    let p = theme::palette(ui);
    let mut should_close = false;

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show(ui, |ui| {
            ui.scope(|ui| {
                apply_overlay_visuals(ui, &p);
                egui::Frame::new()
                    .fill(p.overlay_bg)
                    .stroke(Stroke::new(1.0, p.overlay_border))
                    .corner_radius(CornerRadius::same(corner_radius))
                    .inner_margin(Margin::ZERO)
                    .show(ui, |ui| {
                        let inner = Vec2::new(WIDTH - 2.0, wanted_h - 2.0);
                        ui.set_min_size(inner);
                        ui.set_max_size(inner);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        match &state.mode {
                            Mode::Search => {
                                should_close = show_search(ui, &ctx, state, hints, shared, &p);
                            }
                            Mode::Confirm { .. } => {
                                should_close = show_confirm(ui, state, shared, &p);
                            }
                            Mode::Clarify { .. } => {
                                should_close = show_clarify(ui, &ctx, state, hints, shared, &p);
                            }
                            Mode::Ai { .. } => {
                                should_close = show_ai(ui, state, reading, shared, &p);
                            }
                        }
                    });
            });
        });

    // If an edit or key changed the target height this frame, resize immediately.
    let next_h = state.target_height();
    if (next_h - state.last_height).abs() > 0.5 {
        state.last_height = next_h;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(WIDTH, next_h)));
        ctx.request_repaint();
    }

    should_close
}

fn apply_overlay_visuals(ui: &mut Ui, p: &Palette) {
    let v = ui.visuals_mut();
    v.dark_mode = p.is_dark;
    v.override_text_color = Some(p.text);
    v.selection.bg_fill = p.accent.gamma_multiply(if p.is_dark { 0.4 } else { 0.28 });
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.text_cursor.stroke = Stroke::new(1.5, p.accent);
    v.extreme_bg_color = Color32::TRANSPARENT;
    v.panel_fill = Color32::TRANSPARENT;
}

fn show_search(
    ui: &mut Ui,
    ctx: &egui::Context,
    state: &mut LauncherState,
    hints: &Hints,
    shared: &Shared,
    p: &Palette,
) -> bool {
    let mut close = false;
    let mut invoke_primary = false;
    let mut invoke_secondary = false;

    ui.input_mut(|i| {
        if i.consume_key(egui::Modifiers::NONE, Key::Escape) {
            close = true;
        }
        if i.consume_key(egui::Modifiers::NONE, Key::ArrowDown)
            || i.consume_key(egui::Modifiers::CTRL, Key::N)
            || i.consume_key(egui::Modifiers::CTRL, Key::J)
        {
            if !state.show_results_list() {
                state.browse_empty = true;
                state.selected = 0;
            } else if !state.results.is_empty() {
                state.selected = (state.selected + 1) % state.results.len();
            }
            state.scroll_to_selected = true;
        }
        if (i.consume_key(egui::Modifiers::NONE, Key::ArrowUp)
            || i.consume_key(egui::Modifiers::CTRL, Key::P)
            || i.consume_key(egui::Modifiers::CTRL, Key::K))
            && state.show_results_list()
            && !state.results.is_empty()
        {
            state.selected = if state.selected == 0 {
                state.results.len() - 1
            } else {
                state.selected - 1
            };
            state.scroll_to_selected = true;
        }
        if i.consume_key(egui::Modifiers::NONE, Key::Enter) {
            invoke_primary = true;
        }
        if i.consume_key(egui::Modifiers::NONE, Key::Tab) {
            invoke_secondary = true;
        }
    });

    if close {
        return true;
    }

    // Top search row pinned to an exact 54 px height with optically centered input
    // and an auto-sized right-aligned Voice button that never clips.
    let mut trigger_voice = false;
    let row_w = ui.available_width();
    let (bar_rect, _) = ui.allocate_exact_size(Vec2::new(row_w, BAR_HEIGHT), Sense::hover());

    // 1. Left logo, vertically centered.
    let logo_side = 22.0;
    let logo_rect = egui::Rect::from_min_size(
        egui::pos2(
            bar_rect.left() + 16.0,
            bar_rect.center().y - logo_side / 2.0,
        ),
        Vec2::splat(logo_side),
    );
    let mut logo_ui = ui.new_child(egui::UiBuilder::new().max_rect(logo_rect));
    widgets::overlay_logo(&mut logo_ui, logo_side, p.is_dark);

    // 2. Right Voice pill button, laid out right-to-left first so it auto-fits any shortcut.
    let right_area = egui::Rect::from_min_max(
        egui::pos2(logo_rect.right() + 12.0, bar_rect.top()),
        egui::pos2(bar_rect.right() - 14.0, bar_rect.bottom()),
    );
    let mut right_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(right_area)
            .layout(Layout::right_to_left(Align::Center)),
    );
    let voice_resp = widgets::overlay_hotkey_button(
        &mut right_ui,
        widgets::Icon::Mic,
        i18n::t("launcher.voice"),
        &hints.voice_command_hotkey,
        26.0,
    );
    if voice_resp.clicked() {
        trigger_voice = true;
    }

    // 3. Single-line search input centered vertically in the exact space between logo and button.
    let edit_h = 26.0;
    let edit_left = logo_rect.right() + 12.0;
    let edit_right = (voice_resp.rect.left() - 12.0).max(edit_left + 120.0);
    let edit_rect = egui::Rect::from_min_max(
        egui::pos2(edit_left, bar_rect.center().y - edit_h / 2.0),
        egui::pos2(edit_right, bar_rect.center().y + edit_h / 2.0),
    );
    let mut edit_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(edit_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let resp = edit_ui.add_sized(
        edit_rect.size(),
        egui::TextEdit::singleline(&mut state.query)
            .font(egui::FontId::proportional(15.5))
            .align(egui::Align2::LEFT_CENTER)
            .frame(egui::Frame::NONE)
            .text_color(p.text)
            .hint_text(RichText::new(i18n::t("launcher.search_hint")).color(p.muted)),
    );
    if std::mem::take(&mut state.focus_input) || !resp.has_focus() {
        resp.request_focus();
    }

    if trigger_voice {
        shared.send(Command::Toggle(Role::VoiceCommand));
        return true;
    }

    if state.query != state.last_query || state.last_config != hints.config {
        state.selected = 0;
        state.recompute_results(&hints.config);
    }

    // Compact pill mode when empty and not browsing yet.
    if !state.show_results_list() {
        if invoke_primary {
            state.browse_empty = true;
            state.selected = 0;
        }
        return false;
    }

    // Divider below search bar
    let (_, div_rect) = ui.allocate_space(Vec2::new(ui.available_width(), 1.0));
    ui.painter().rect_filled(div_rect, 0.0, p.divider);

    // Results list (12 px right margin keeps the floating scrollbar in the gutter).
    let list_h = (ui.available_height() - FOOTER_HEIGHT - 1.0).max(52.0);
    let mut chosen_action: Option<Action> = None;
    let scroll_selected = std::mem::take(&mut state.scroll_to_selected);

    egui::ScrollArea::vertical()
        .max_height(list_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(Margin {
                    left: 10,
                    right: 12,
                    top: 6,
                    bottom: 6,
                })
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if state.results.is_empty() {
                        ui.add_space(14.0);
                        ui.vertical_centered(|ui| {
                            let msg = if launcher::is_indexing() {
                                i18n::t("launcher.indexing")
                            } else {
                                i18n::t("launcher.empty")
                            };
                            ui.label(RichText::new(msg).color(p.muted));
                        });
                        return;
                    }
                    for (idx, item) in state.results.iter().enumerate() {
                        let is_selected = idx == state.selected;
                        if draw_result_row(
                            ui,
                            item,
                            is_selected,
                            is_selected && scroll_selected,
                            &mut state.icon_cache,
                            p,
                        ) {
                            state.selected = idx;
                            chosen_action = Some(item.action.clone());
                        }
                    }
                });
        });

    // Subtle footer strip
    let (_, foot_div) = ui.allocate_space(Vec2::new(ui.available_width(), 1.0));
    ui.painter().rect_filled(foot_div, 0.0, p.divider);
    let foot_w = ui.available_width();
    ui.allocate_ui_with_layout(
        Vec2::new(foot_w, FOOTER_HEIGHT),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.add_space(14.0);
            widgets::hint_line(
                ui,
                &[
                    HintPart::Keys(&["↑", "↓"]),
                    HintPart::Text(i18n::t("common.actions.select")),
                    HintPart::Sep,
                    HintPart::Keys(&[super::ENTER_LABEL]),
                    HintPart::Text(i18n::t("common.actions.run")),
                    HintPart::Sep,
                    HintPart::Keys(&["Tab"]),
                    HintPart::Text(i18n::t("launcher.footer.close_running")),
                    HintPart::Sep,
                    HintPart::Keys(&["?"]),
                    HintPart::Text(i18n::t("launcher.ask_ai")),
                    HintPart::Sep,
                    HintPart::Keys(&["Esc"]),
                    HintPart::Text(i18n::t("common.actions.close")),
                ],
            );
        },
    );

    if chosen_action.is_none() {
        if invoke_primary {
            chosen_action = state.results.get(state.selected).map(|i| i.action.clone());
        } else if invoke_secondary {
            chosen_action = state
                .results
                .get(state.selected)
                .and_then(|i| i.secondary.clone());
        }
    }

    if let Some(action) = chosen_action {
        return dispatch_action(action, ctx, state, hints, shared);
    }
    false
}

fn show_confirm(ui: &mut Ui, state: &mut LauncherState, shared: &Shared, p: &Palette) -> bool {
    let mut confirm = false;
    let mut cancel = false;
    ui.input_mut(|i| {
        if i.consume_key(egui::Modifiers::NONE, Key::Enter) {
            confirm = true;
        }
        if i.consume_key(egui::Modifiers::NONE, Key::Escape) {
            cancel = true;
        }
    });

    let Mode::Confirm { action, spoken } = &state.mode else {
        return false;
    };
    let action_clone = action.clone();
    let spoken_clone = spoken.clone();

    egui::Frame::new()
        .inner_margin(Margin::symmetric(20, 16))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.horizontal(|ui| {
                widgets::overlay_logo(ui, 20.0, p.is_dark);
                ui.add_space(6.0);
                ui.label(
                    RichText::new(i18n::t("launcher.confirm.title"))
                        .color(p.muted)
                        .size(13.0),
                );
            });

            if let Some(said) = &spoken_clone {
                ui.label(
                    RichText::new(i18n::tf("launcher.you_said", &[("text", said)]))
                        .small()
                        .color(p.muted),
                );
            }

            egui::Frame::new()
                .fill(p.overlay_card_bg)
                .stroke(Stroke::new(1.0, ERROR.gamma_multiply(0.55)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(action_clone.confirm_question())
                            .color(p.text)
                            .strong()
                            .size(16.0),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(i18n::t("launcher.confirm.warning"))
                            .small()
                            .color(p.muted),
                    );
                });

            ui.horizontal(|ui| {
                let danger = egui::Button::new(
                    RichText::new(format!(
                        "{} ({})",
                        action_clone.confirm_button_label(),
                        super::ENTER_LABEL
                    ))
                    .color(Color32::WHITE)
                    .strong(),
                )
                .fill(ERROR)
                .corner_radius(CornerRadius::same(12))
                .min_size(Vec2::new(124.0, 28.0));
                if ui
                    .add(danger)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    confirm = true;
                }
                ui.add_space(6.0);
                if widgets::icon_overlay_button(
                    ui,
                    widgets::Icon::Close,
                    i18n::t("launcher.confirm.cancel"),
                    28.0,
                    false,
                )
                .clicked()
                {
                    cancel = true;
                }
            });
        });

    if cancel {
        return true;
    }
    if confirm {
        if let Some(spoken) = spoken_clone {
            shared.send(Command::ExecuteVoiceAction {
                action: action_clone,
                spoken,
            });
        } else {
            shared.send(Command::ExecuteLauncherAction(action_clone));
        }
        return true;
    }
    false
}

fn show_clarify(
    ui: &mut Ui,
    ctx: &egui::Context,
    state: &mut LauncherState,
    hints: &Hints,
    shared: &Shared,
    p: &Palette,
) -> bool {
    let mut close = false;
    let mut invoke = false;

    let count = match &state.mode {
        Mode::Clarify { candidates, .. } => candidates.len(),
        _ => 0,
    };

    ui.input_mut(|i| {
        if i.consume_key(egui::Modifiers::NONE, Key::Escape) {
            close = true;
        }
        if i.consume_key(egui::Modifiers::NONE, Key::ArrowDown)
            && count > 0
            && let Mode::Clarify { selected, .. } = &mut state.mode
        {
            *selected = (*selected + 1) % count;
        }
        if i.consume_key(egui::Modifiers::NONE, Key::ArrowUp)
            && count > 0
            && let Mode::Clarify { selected, .. } = &mut state.mode
        {
            *selected = if *selected == 0 {
                count - 1
            } else {
                *selected - 1
            };
        }
        if i.consume_key(egui::Modifiers::NONE, Key::Enter) {
            invoke = true;
        }
    });

    if close {
        return true;
    }

    let (spoken, question, candidates, selected_idx) = match &state.mode {
        Mode::Clarify {
            spoken,
            question,
            candidates,
            selected,
        } => (
            spoken.clone(),
            question.clone(),
            candidates.clone(),
            *selected,
        ),
        _ => return false,
    };

    let mut chosen: Option<Action> = None;

    egui::Frame::new()
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                widgets::overlay_logo(ui, 20.0, p.is_dark);
                ui.add_space(6.0);
                ui.label(RichText::new(&question).color(p.text).strong().size(14.5));
            });
            ui.label(
                RichText::new(i18n::tf("launcher.you_said", &[("text", &spoken)]))
                    .small()
                    .color(p.muted),
            );
        });

    let (_, div) = ui.allocate_space(Vec2::new(ui.available_width(), 1.0));
    ui.painter().rect_filled(div, 0.0, p.divider);

    let list_h = (ui.available_height() - FOOTER_HEIGHT - 1.0).max(52.0);
    egui::ScrollArea::vertical()
        .max_height(list_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(Margin {
                    left: 10,
                    right: 12,
                    top: 6,
                    bottom: 6,
                })
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (idx, action) in candidates.iter().enumerate() {
                        let item = SearchItem {
                            title: action.title(),
                            subtitle: action.subtitle(),
                            icon_path: launcher::icon_for_action(action, &state.apps),
                            action: action.clone(),
                            secondary: None,
                            score: 0,
                        };
                        if draw_result_row(
                            ui,
                            &item,
                            idx == selected_idx,
                            false,
                            &mut state.icon_cache,
                            p,
                        ) {
                            chosen = Some(action.clone());
                        }
                    }
                });
        });

    let (_, foot_div) = ui.allocate_space(Vec2::new(ui.available_width(), 1.0));
    ui.painter().rect_filled(foot_div, 0.0, p.divider);
    let foot_w = ui.available_width();
    ui.allocate_ui_with_layout(
        Vec2::new(foot_w, FOOTER_HEIGHT),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.add_space(14.0);
            widgets::hint_line(
                ui,
                &[
                    HintPart::Keys(&["↑", "↓"]),
                    HintPart::Text(i18n::t("launcher.footer.choose")),
                    HintPart::Sep,
                    HintPart::Keys(&[super::ENTER_LABEL]),
                    HintPart::Text(i18n::t("common.actions.run")),
                    HintPart::Sep,
                    HintPart::Keys(&["Esc"]),
                    HintPart::Text(i18n::t("common.actions.cancel")),
                ],
            );
        },
    );

    if chosen.is_none() && invoke {
        chosen = candidates.get(selected_idx).cloned();
    }

    if let Some(action) = chosen {
        return dispatch_action_with_spoken(action, Some(spoken), ctx, state, hints, shared);
    }
    false
}

fn show_ai(
    ui: &mut Ui,
    state: &mut LauncherState,
    reading: bool,
    shared: &Shared,
    p: &Palette,
) -> bool {
    let mut back = false;
    ui.input_mut(|i| {
        if i.consume_key(egui::Modifiers::NONE, Key::Escape) {
            back = true;
        }
    });

    let mut open_in_ask: Option<(String, String)> = None;
    let mut close_window = false;

    if let Mode::Ai {
        question,
        answer,
        copied_at,
        copy_error,
    } = &mut state.mode
    {
        egui::Frame::new()
            .inner_margin(Margin::symmetric(16, 14))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.horizontal(|ui| {
                    widgets::overlay_logo(ui, 20.0, p.is_dark);
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(i18n::t("launcher.ask_ai"))
                            .small()
                            .color(p.muted),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::overlay_button(
                            ui,
                            i18n::t("launcher.ai.back"),
                            Vec2::new(76.0, 26.0),
                            true,
                        ) {
                            back = true;
                        }
                    });
                });

                ui.add(
                    egui::Label::new(RichText::new(question.as_str()).color(p.text).strong())
                        .wrap(),
                );

                // Reserve space for the bottom action bar (28 px) + spacing (8 px) + stroke (2 px).
                let card_h = (ui.available_height() - 40.0).max(104.0);
                egui::Frame::new()
                    .fill(p.overlay_card_bg)
                    .stroke(Stroke::new(1.0, p.divider))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::ZERO)
                    .show(ui, |ui| {
                        ui.set_min_size(Vec2::new(ui.available_width(), card_h));
                        ui.set_max_size(Vec2::new(ui.available_width(), card_h));
                        widgets::scroll_pane(
                            ui,
                            Margin::symmetric(14, 12),
                            None,
                            |ui| match answer {
                                None => {
                                    ui.horizontal(|ui| {
                                        ui.add(egui::Spinner::new().size(13.0).color(p.accent));
                                        ui.label(
                                            RichText::new(i18n::t("launcher.ai.thinking"))
                                                .color(p.muted),
                                        );
                                    });
                                }
                                Some(Ok(text)) => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(text.as_str()).color(p.text),
                                        )
                                        .wrap()
                                        .selectable(true),
                                    );
                                }
                                Some(Err(err)) => {
                                    ui.colored_label(p.error_text, err.as_str());
                                }
                            },
                        );
                    });

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if let Some(Ok(text)) = answer {
                        if widgets::icon_overlay_button(
                            ui,
                            widgets::Icon::Copy,
                            i18n::t("common.actions.copy"),
                            26.0,
                            true,
                        )
                        .clicked()
                        {
                            match output::copy_text(text) {
                                Ok(()) => {
                                    *copied_at = Some(Instant::now());
                                    *copy_error = None;
                                }
                                Err(e) => *copy_error = Some(e),
                            }
                        }
                        let (read_icon, read_label) = if reading {
                            (widgets::Icon::Stop, i18n::t("common.actions.stop"))
                        } else {
                            (widgets::Icon::Speaker, i18n::t("common.actions.read_aloud"))
                        };
                        if widgets::icon_overlay_button(ui, read_icon, read_label, 26.0, true)
                            .clicked()
                        {
                            shared.send(if reading {
                                Command::StopReading
                            } else {
                                Command::Read(text.clone())
                            });
                        }
                        if widgets::overlay_button(
                            ui,
                            i18n::t("launcher.ai.open_in_ask"),
                            Vec2::new(86.0, 26.0),
                            true,
                        ) {
                            open_in_ask = Some((question.clone(), text.clone()));
                            close_window = true;
                        }
                    }
                    if let Some(at) = *copied_at {
                        if at.elapsed() < COPIED_SHOWN {
                            ui.colored_label(OK, i18n::t("common.actions.copied"));
                            ui.ctx().request_repaint_after(COPIED_SHOWN);
                        } else {
                            *copied_at = None;
                        }
                    }
                    if let Some(err) = copy_error {
                        ui.colored_label(p.error_text, err.as_str());
                    }
                });
            });
    }

    if let Some((question, answer)) = open_in_ask {
        shared.send(Command::OpenAskAnswer { question, answer });
    }
    if close_window {
        return true;
    }
    if back {
        state.ai_task = Task::idle();
        state.mode = Mode::Search;
        state.focus_input = true;
    }
    false
}

fn dispatch_action(
    action: Action,
    ctx: &egui::Context,
    state: &mut LauncherState,
    hints: &Hints,
    shared: &Shared,
) -> bool {
    dispatch_action_with_spoken(action, None, ctx, state, hints, shared)
}

fn dispatch_action_with_spoken(
    action: Action,
    spoken: Option<String>,
    ctx: &egui::Context,
    state: &mut LauncherState,
    hints: &Hints,
    shared: &Shared,
) -> bool {
    if action.requires_confirmation() {
        state.mode = Mode::Confirm { action, spoken };
        return false;
    }
    if let Action::AskAi(question) = action {
        state.start_ai(ctx, hints, question);
        return false;
    }
    if let Some(spoken) = spoken {
        shared.send(Command::ExecuteVoiceAction { action, spoken });
    } else {
        shared.send(Command::ExecuteLauncherAction(action));
    }
    true
}

fn draw_result_row(
    ui: &mut Ui,
    item: &SearchItem,
    selected: bool,
    scroll_into_view: bool,
    icon_cache: &mut HashMap<PathBuf, Option<egui::TextureHandle>>,
    p: &Palette,
) -> bool {
    let desired = Vec2::new(ui.available_width(), ROW_HEIGHT);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if scroll_into_view {
        resp.scroll_to_me(None);
    }

    let fill = if selected {
        p.row_selected
    } else if resp.hovered() {
        p.row_hover
    } else {
        Color32::TRANSPARENT
    };
    if fill != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(10), fill);
    }
    if selected {
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 3.0, rect.top() + 9.0),
            Vec2::new(3.0, rect.height() - 18.0),
        );
        ui.painter()
            .rect_filled(bar, CornerRadius::same(2), p.accent);
    }

    let cat = item.action.category();
    let badge_color = category_color(cat, p);
    let inner = rect.shrink2(Vec2::new(12.0, 6.0));

    // Left 32x32 native app icon (or category glyph / monogram fallback).
    let icon_side = 32.0;
    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(inner.left(), inner.center().y - icon_side / 2.0),
        Vec2::splat(icon_side),
    );
    let tex = item
        .icon_path
        .as_deref()
        .and_then(|path| cached_app_icon(ui.ctx(), icon_cache, path));
    if let Some(texture) = tex {
        ui.painter().image(
            texture.id(),
            icon_rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    } else if cat == Category::Tool {
        let mut logo_ui = ui.new_child(egui::UiBuilder::new().max_rect(icon_rect));
        widgets::overlay_logo(&mut logo_ui, icon_side, p.is_dark);
    } else {
        ui.painter().rect_filled(
            icon_rect,
            CornerRadius::same(8),
            badge_color.gamma_multiply(if p.is_dark { 0.22 } else { 0.16 }),
        );
        let glyph = fallback_icon_glyph(&item.action, &item.title);
        ui.painter().text(
            icon_rect.center(),
            egui::Align2::CENTER_CENTER,
            glyph,
            egui::FontId::proportional(15.0),
            badge_color,
        );
    }

    // Running apps get a crisp live green dot at the icon's bottom-right corner.
    if cat == Category::Running {
        let dot_center = egui::pos2(icon_rect.right() - 3.0, icon_rect.bottom() - 3.0);
        ui.painter().circle_filled(dot_center, 5.0, p.overlay_bg);
        ui.painter().circle_filled(dot_center, 3.5, OK);
    }

    // Subtle right-aligned tags (Running / category pill for non-apps + Enter keycap on selected row).
    let mut right_cursor = inner.right();
    if selected {
        if item.action.requires_confirmation() {
            let confirm_label = i18n::t("common.actions.confirm");
            let confirm_galley = ui.painter().layout_no_wrap(
                confirm_label.to_string(),
                egui::FontId::proportional(11.5),
                p.muted,
            );
            let confirm_w = confirm_galley.size().x;
            let confirm_pos = egui::pos2(
                right_cursor - confirm_w,
                inner.center().y - confirm_galley.size().y / 2.0,
            );
            ui.painter().galley(confirm_pos, confirm_galley, p.muted);
            right_cursor -= confirm_w + 10.0;
        } else {
            let chip_h = 18.0;
            let chip_w = if cfg!(target_os = "macos") {
                22.0
            } else {
                42.0
            };
            let chip_rect = egui::Rect::from_min_size(
                egui::pos2(right_cursor - chip_w, inner.center().y - chip_h / 2.0),
                Vec2::new(chip_w, chip_h),
            );
            widgets::paint_keycap(ui, chip_rect, super::ENTER_LABEL, KeycapSize::Inline, true);
            right_cursor -= chip_w + 8.0;
        }
    }
    if cat != Category::App {
        let min_tag_w = match cat {
            Category::Tool => 66.0,
            Category::Running => 56.0,
            Category::Volume | Category::System => 54.0,
            Category::Ai => 28.0,
            Category::App => 0.0,
        };
        let tag_galley = ui.painter().layout_no_wrap(
            cat.label().to_string(),
            egui::FontId::proportional(11.0),
            badge_color,
        );
        let tag_w = (tag_galley.size().x + 14.0).max(min_tag_w);
        let tag_h = 18.0;
        let tag_rect = egui::Rect::from_min_size(
            egui::pos2(right_cursor - tag_w, inner.center().y - tag_h / 2.0),
            Vec2::new(tag_w, tag_h),
        );
        ui.painter().rect_filled(
            tag_rect,
            CornerRadius::same(5),
            badge_color.gamma_multiply(if p.is_dark { 0.18 } else { 0.14 }),
        );
        let tag_pos = egui::pos2(
            tag_rect.center().x - tag_galley.size().x / 2.0,
            tag_rect.center().y - tag_galley.size().y / 2.0,
        );
        ui.painter().galley(tag_pos, tag_galley, badge_color);
        right_cursor = tag_rect.left() - 10.0;
    }

    let text_left = icon_rect.right() + 12.0;
    let text_right = (right_cursor - 6.0).max(text_left + 80.0);
    let text_rect = egui::Rect::from_min_max(
        egui::pos2(text_left, inner.top()),
        egui::pos2(text_right, inner.bottom()),
    );
    let mut text_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(Layout::top_down(Align::Min)),
    );
    text_ui.spacing_mut().item_spacing.y = 1.0;
    text_ui.add(
        egui::Label::new(RichText::new(&item.title).color(p.text).size(14.0).strong()).truncate(),
    );
    text_ui
        .add(egui::Label::new(RichText::new(&item.subtitle).color(p.muted).size(12.0)).truncate());

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

fn cached_app_icon(
    ctx: &egui::Context,
    cache: &mut HashMap<PathBuf, Option<egui::TextureHandle>>,
    path: &Path,
) -> Option<egui::TextureHandle> {
    if let Some(entry) = cache.get(path) {
        return entry.clone();
    }
    let px = (32.0 * ctx.pixels_per_point()).ceil().clamp(32.0, 128.0) as u32;
    let texture = launcher::apps::load_icon_premultiplied(path, px).map(|rgba| {
        let image = egui::ColorImage::from_rgba_premultiplied([px as usize, px as usize], &rgba);
        ctx.load_texture(
            format!("app-icon:{}", path.display()),
            image,
            egui::TextureOptions::LINEAR,
        )
    });
    cache.insert(path.to_path_buf(), texture.clone());
    texture
}

fn fallback_icon_glyph(action: &Action, title: &str) -> String {
    match action {
        Action::SetVolume(_) | Action::AdjustVolume(_) | Action::Unmute => "♪".into(),
        Action::Mute | Action::ToggleMute => "×".into(),
        Action::LockScreen => "⚿".into(),
        Action::Sleep => "☾".into(),
        Action::Reboot => "↻".into(),
        Action::Shutdown => "⏻".into(),
        Action::LogOut => "↪".into(),
        Action::AddInboxNote(_) => "+".into(),
        Action::AskAi(_) => "✦".into(),
        _ => title
            .chars()
            .find(|c| c.is_alphanumeric())
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "•".into()),
    }
}

fn category_color(cat: Category, p: &Palette) -> Color32 {
    match (cat, p.is_dark) {
        (Category::Running, true) => OK,
        (Category::Running, false) => Color32::from_rgb(24, 136, 72),
        (Category::App, _) => p.accent,
        (Category::Volume, true) => Color32::from_rgb(184, 140, 250),
        (Category::Volume, false) => Color32::from_rgb(120, 68, 210),
        (Category::System, true) => Color32::from_rgb(245, 178, 72),
        (Category::System, false) => Color32::from_rgb(186, 108, 10),
        (Category::Tool, _) => p.muted,
        (Category::Ai, true) => Color32::from_rgb(104, 198, 255),
        (Category::Ai, false) => Color32::from_rgb(0, 122, 198),
    }
}

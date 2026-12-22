//! The Transcribe window: an audio file goes to the speech-to-text server and
//! the transcript comes back to read and copy.
//!
//! The file is read into memory on a worker thread and sent as it is (the
//! server reads the format). Only when the server refuses it as too long is it
//! decoded here and sent in pieces (`stt::transcribe_file_splitting`). It is
//! dropped when the window closes. Only counts and, with history on, the
//! transcript are kept.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Margin, RichText, Ui};

use super::languages::{self, LANGUAGES};
use super::task::Task;
use super::theme::{self, ERROR, OK};
use super::widgets;
use crate::audio_file::{self, AudioFile};
use crate::config::LlmApi;
use crate::engine::{Command, Shared};
use crate::http::Timeouts;
use crate::secrets::{self, Account};
use crate::{history, i18n, llm, output, pick, stats, stt};

pub const SIZE: [f32; 2] = [620.0, 520.0];
pub const MIN_SIZE: [f32; 2] = [460.0, 420.0];
const COPIED_SHOWN: Duration = Duration::from_millis(1500);

/// What the window needs from the applied settings.
#[derive(Clone)]
pub struct Hints {
    pub base_url: String,
    pub model: String,
    /// The language of the audio files (`transcribe.language`); empty lets
    /// the server detect it. Not the dictation language.
    pub language: String,
    /// The language model for the follow-up actions.
    pub llm_api: LlmApi,
    pub llm_base_url: String,
    pub llm_model: String,
    /// Whose key it uses: the speech server's when the model shares it.
    pub llm_key: Account,
    /// The dictation polish style (empty when polish is off).
    pub polish_style: String,
    /// The configured translate target, the dropdown's starting choice.
    pub translate_to: String,
    pub history_enabled: bool,
    pub history_max_entries: usize,
}

/// A file read from disk, with the name only this window shows.
struct Loaded {
    audio: AudioFile,
    name: String,
}

/// A finished request.
struct Done {
    result: Result<String, String>,
    elapsed_ms: u64,
    /// The decoded length when the file was split, else 0.
    audio_ms: u64,
}

/// The request in flight.
struct Run {
    /// What the window says while it works.
    stage: Arc<Mutex<String>>,
    /// Set to stop sending pieces.
    cancel: Arc<AtomicBool>,
    /// "MP3 file, 4.2 MB": what history keeps instead of the file's name.
    description: String,
}

#[derive(Default)]
pub struct TranscribeState {
    pub open: bool,
    /// The window should take focus on its next frame.
    focus: bool,
    /// A file waiting to be loaded on the next frame.
    pending: Option<PathBuf>,
    picking: Task<Result<Option<PathBuf>, String>>,
    loading: Task<Result<Loaded, String>>,
    running: Task<Done>,
    run: Option<Run>,
    /// The loaded file's name and size.
    file: Option<(String, String)>,
    /// The transcript; empty when no speech was found.
    result: Option<String>,
    error: Option<String>,
    copied_at: Option<Instant>,
    copy_error: Option<String>,
    /// A language picked in the dropdown, for the app to save.
    language_choice: Option<String>,
    /// The file's description ("MP3 file, 4.2 MB") for history entries.
    description: String,
    /// Results of the follow-up actions, oldest first.
    cards: Vec<Card>,
    /// Answered questions of the Ask conversation.
    conversation: Vec<(String, String)>,
    /// The follow-up request in flight, with the action it runs.
    follow_up: Task<FollowUpDone>,
    follow_up_action: Option<Action>,
    /// The question being typed.
    question: String,
    /// The Translate target picked here; the configured one until then.
    target: Option<String>,
    /// The results list should scroll to its end on the next frame.
    scroll_to_end: bool,
}

impl TranscribeState {
    /// Opens the window and brings it forward; a file starts transcribing.
    pub fn open_with(&mut self, path: Option<PathBuf>) {
        self.open = true;
        self.focus = true;
        // A file in progress is never replaced silently: the window only comes forward.
        if path.is_some() && !self.busy() {
            self.pending = path;
        }
    }

    /// Forgets the file and the transcript with the closed window; a request
    /// still in flight is abandoned and its result dropped.
    pub fn closed(&mut self) {
        self.abandon();
        *self = Self::default();
    }

    /// The language picked since the last call, to be saved by the caller. It
    /// applies to the next file; a file already sent keeps the one it started with.
    pub fn take_language_choice(&mut self) -> Option<String> {
        self.language_choice.take()
    }

    fn busy(&self) -> bool {
        self.picking.running() || self.loading.running() || self.running.running()
    }

    /// Starts reading a file, replacing any earlier file, request, and result.
    fn load_path(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.load(ctx, move || read(&path));
    }

    fn load(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce() -> Result<Loaded, String> + Send + 'static,
    ) {
        self.abandon();
        self.loading.spawn(ctx, work);
    }

    /// Drops the request in flight and everything shown from the last file.
    fn abandon(&mut self) {
        if let Some(run) = &self.run {
            run.cancel.store(true, Ordering::Release);
        }
        self.running = Task::idle();
        self.run = None;
        self.file = None;
        self.result = None;
        self.error = None;
        self.copied_at = None;
        self.copy_error = None;
        self.cancel_follow_up();
        self.cards.clear();
        self.conversation.clear();
        self.question.clear();
    }

    /// Drops the follow-up request in flight; its result is discarded.
    fn cancel_follow_up(&mut self) {
        self.follow_up = Task::idle();
        self.follow_up_action = None;
    }

    /// Starts a follow-up action on the shown transcript, unless one is running.
    fn start_follow_up(&mut self, ctx: &egui::Context, hints: &Hints, action: Action) {
        let Some(transcript) = self.result.clone().filter(|t| !t.is_empty()) else {
            return;
        };
        if self.follow_up.running() {
            return;
        }
        if matches!(action, Action::Ask(_)) {
            self.question.clear();
        }
        let earlier = self.conversation.clone();
        let hints = hints.clone();
        self.follow_up_action = Some(action.clone());
        self.scroll_to_end = true;
        self.follow_up.spawn(ctx, move || {
            run_action(&hints, &action, &transcript, &earlier)
        });
    }

    fn finish_follow_up(&mut self, done: FollowUpDone, hints: &Hints, shared: &Arc<Shared>) {
        let Some(action) = self.follow_up_action.take() else {
            return;
        };
        if let Ok(text) = &done.result {
            if let Action::Ask(question) = &action {
                self.conversation.push((question.clone(), text.clone()));
            }
            record_follow_up(hints, &action, &self.description, text, &done, shared);
        }
        self.cards.push(Card {
            title: action.title(),
            outcome: done.result,
            copied_at: None,
        });
        self.scroll_to_end = true;
    }

    fn begin(&mut self, ctx: &egui::Context, hints: &Hints, loaded: Loaded) {
        let Loaded { audio, name } = loaded;
        self.file = Some((name, audio_file::format_size(audio.bytes.len() as u64)));
        let stage = Arc::new(Mutex::new(i18n::t("overlays.pill.uploading").to_string()));
        let cancel = Arc::new(AtomicBool::new(false));
        self.run = Some(Run {
            stage: Arc::clone(&stage),
            cancel: Arc::clone(&cancel),
            description: audio.describe(),
        });
        let hints = hints.clone();
        let wake = ctx.clone();
        self.running.spawn(ctx, move || {
            let started = Instant::now();
            let key = secrets::get(Account::Stt).ok().flatten();
            let server = stt::Server {
                base_url: &hints.base_url,
                model: &hints.model,
                language: &hints.language,
                api_key: key.as_deref(),
            };
            let filename = audio.upload_name();
            let file = stt::AudioFile {
                filename: &filename,
                content_type: audio.content_type,
                bytes: &audio.bytes,
            };
            let result = stt::transcribe_file_splitting(
                &server,
                &file,
                &audio.extension,
                Timeouts::stt_for_file(audio.bytes.len()),
                &cancel,
                |progress| {
                    *stage.lock().unwrap_or_else(|p| p.into_inner()) = stage_text(progress);
                    wake.request_repaint();
                },
            );
            let (result, audio_ms) = match result {
                Ok(t) => (Ok(t.text), t.audio_ms),
                Err(e) => (Err(e), 0),
            };
            Done {
                result,
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                audio_ms,
            }
        });
    }

    fn finish(&mut self, done: Done, hints: &Hints, shared: &Arc<Shared>) {
        let run = self.run.take();
        match &done.result {
            Ok(text) => {
                if !text.is_empty() {
                    self.copy(text);
                    if let Some(run) = &run {
                        record(hints, &run.description, text, &done, shared);
                        self.description.clone_from(&run.description);
                    }
                }
                self.result = Some(text.clone());
            }
            Err(e) => self.error = Some(e.clone()),
        }
    }

    fn copy(&mut self, text: &str) {
        match output::copy_text(text) {
            Ok(()) => {
                self.copied_at = Some(Instant::now());
                self.copy_error = None;
            }
            Err(e) => self.copy_error = Some(e),
        }
    }

    /// Collects finished work: the dialog, the file read, and the request.
    fn poll(&mut self, ctx: &egui::Context, hints: &Hints, shared: &Arc<Shared>) {
        if let Some(path) = self.pending.take() {
            self.load_path(ctx, path);
        }
        if let Some(result) = self
            .picking
            .poll_or(|| Err(i18n::t("overlays.common.file_dialog_stopped").into()))
        {
            match result {
                Ok(Some(path)) => self.load_path(ctx, path),
                Ok(None) => {}
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(result) = self
            .loading
            .poll_or(|| Err(i18n::t("overlays.transcribe.read_error").into()))
        {
            match result {
                Ok(loaded) => self.begin(ctx, hints, loaded),
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(done) = self.running.poll_or(|| Done {
            result: Err(i18n::t("overlays.transcribe.transcription_stopped").into()),
            elapsed_ms: 0,
            audio_ms: 0,
        }) {
            self.finish(done, hints, shared);
        }
        if let Some(done) = self.follow_up.poll_or(|| FollowUpDone {
            result: Err(i18n::t("overlays.transcribe.request_stopped").into()),
            elapsed_ms: 0,
        }) {
            self.finish_follow_up(done, hints, shared);
        }
    }

    /// Pasted file references and dropped files.
    fn take_input(&mut self, ctx: &egui::Context, input_focused: bool) {
        let (text, dropped) = ctx.input(|i| {
            let text = i.events.iter().find_map(|event| match event {
                egui::Event::Paste(t) if !input_focused => Some(t.clone()),
                _ => None,
            });
            let dropped = i.raw.dropped_files.first().map(|f| f.path().to_path_buf());
            (text, dropped)
        });
        if let Some(text) = text {
            match pick::path_from_text(&text) {
                Some(path) => self.load_path(ctx, path),
                None => self.load(ctx, || {
                    let path = output::clipboard_file().ok_or_else(|| {
                        i18n::t("overlays.transcribe.clipboard_no_file").to_string()
                    })?;
                    read(&path)
                }),
            }
        }
        if let Some(path) = dropped {
            self.load_path(ctx, path);
        }
    }
}

/// What a follow-up button does with the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    Polish,
    Translate(String),
    Summarize,
    Ask(String),
}

impl Action {
    /// The result card's title.
    fn title(&self) -> String {
        match self {
            Self::Polish => i18n::t("overlays.transcribe.action.polished").into(),
            Self::Translate(language) => {
                let display = languages::display_name_for_english_name(language);
                i18n::tf(
                    "overlays.transcribe.action.translated",
                    &[("language", &display)],
                )
            }
            Self::Summarize => i18n::t("overlays.transcribe.action.summary").into(),
            Self::Ask(question) => question.clone(),
        }
    }

    /// What History keeps as the request: the action and the file's
    /// description (never its name), or the question.
    fn history_request(&self, description: &str) -> String {
        match self {
            Self::Polish => format!("Polish of {description}"),
            Self::Translate(language) => format!("Translation to {language} of {description}"),
            Self::Summarize => format!("Summary of {description}"),
            Self::Ask(question) => question.clone(),
        }
    }
}

/// A finished follow-up request.
struct FollowUpDone {
    result: Result<String, String>,
    elapsed_ms: u64,
}

/// One result under the transcript.
struct Card {
    title: String,
    outcome: Result<String, String>,
    copied_at: Option<Instant>,
}

/// Runs one action on a worker thread. Polish, Translate, and Summarize are
/// single requests; Ask continues the conversation of `earlier` answers.
fn run_action(
    hints: &Hints,
    action: &Action,
    transcript: &str,
    earlier: &[(String, String)],
) -> FollowUpDone {
    let started = Instant::now();
    let key = secrets::get(hints.llm_key).ok().flatten();
    let server = llm::Server {
        api: hints.llm_api,
        base_url: &hints.llm_base_url,
        model: &hints.llm_model,
        api_key: key.as_deref(),
    };
    let timeouts = Timeouts::LLM;
    let completion = match action {
        Action::Polish => llm::complete(
            &server,
            &llm::polish_system_prompt(&hints.polish_style, None),
            &llm::polish_user_message(transcript, None),
            timeouts,
        ),
        Action::Translate(language) => llm::complete(
            &server,
            &llm::polish_system_prompt(&hints.polish_style, Some(language)),
            &llm::polish_user_message(transcript, Some(language)),
            timeouts,
        ),
        Action::Summarize => llm::complete(
            &server,
            llm::summary_system_prompt(),
            &llm::summary_user_message(transcript),
            timeouts,
        ),
        Action::Ask(question) => llm::complete_turns(
            &server,
            llm::transcript_ask_system_prompt(),
            &llm::transcript_question_turns(transcript, earlier, question),
            timeouts,
        ),
    };
    FollowUpDone {
        result: completion.map(|c| c.text),
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

/// Keeps a finished follow-up in History when it is on.
fn record_follow_up(
    hints: &Hints,
    action: &Action,
    description: &str,
    text: &str,
    done: &FollowUpDone,
    shared: &Arc<Shared>,
) {
    let entry = history::Entry::now(
        history::Kind::Transcribe,
        action.history_request(description),
        text.to_string(),
    )
    .with_models("", Some(&hints.llm_model))
    .with_timings(history::Timings {
        audio_ms: 0,
        transcribe_ms: 0,
        llm_ms: Some(done.elapsed_ms),
        total_ms: done.elapsed_ms,
    });
    save(hints, shared, entry, None);
}

/// The Translate dropdown's choices: every language name, plus the current
/// target when it is not one of them (a hand-edited config).
fn target_options(current: &str) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = LANGUAGES
        .iter()
        .map(|(_, name)| {
            (
                (*name).to_string(),
                languages::display_name_for_english_name(name),
            )
        })
        .collect();
    if !current.is_empty() && !options.iter().any(|(value, _)| value == current) {
        options.push((current.to_string(), current.to_string()));
    }
    options
}

/// The option for a configured target: the list's own spelling when it has one.
fn target_current(target: &str) -> String {
    languages::canonical_name(target).map_or_else(|| target.to_string(), str::to_string)
}

/// The dropdown's choices: "Detect automatically" (empty code) first, then the
/// known languages by code. A code the list lacks (a hand-edited config) is
/// kept as its own choice so the dropdown never shows blank.
fn language_options(current: &str) -> Vec<(String, String)> {
    let mut options = vec![(
        String::new(),
        i18n::t("overlays.transcribe.detect_auto").to_string(),
    )];
    options.extend(
        LANGUAGES
            .iter()
            .map(|(code, _)| ((*code).to_string(), languages::display_name(code))),
    );
    if !current.is_empty() && !options.iter().any(|(code, _)| code == current) {
        options.push((current.to_string(), current.to_string()));
    }
    options
}

/// The option that stands for a configured code: the list's own spelling.
fn language_current(code: &str) -> String {
    languages::canonical_code(code).map_or_else(|| code.to_string(), str::to_string)
}

fn stage_text(progress: stt::Progress) -> String {
    match progress {
        stt::Progress::Transcribing => i18n::t("overlays.pill.transcribing").into(),
        stt::Progress::Splitting => i18n::t("overlays.transcribe.stage.splitting").into(),
        stt::Progress::Part { n, of: Some(of) } if n <= of => i18n::tf(
            "overlays.transcribe.stage.part_of",
            &[("n", &n.to_string()), ("of", &of.to_string())],
        ),
        stt::Progress::Part { n, .. } => {
            i18n::tf("overlays.transcribe.stage.part", &[("n", &n.to_string())])
        }
    }
}

/// Reads the file for transcription, up to the size limit.
fn read(path: &std::path::Path) -> Result<Loaded, String> {
    let audio = audio_file::load(path, audio_file::TRANSCRIBE_MAX_BYTES)?;
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    Ok(Loaded { audio, name })
}

/// Keeps what a finished transcription leaves behind: a history entry when
/// history is on (the file's description, never its name), and counts.
fn record(hints: &Hints, description: &str, text: &str, done: &Done, shared: &Arc<Shared>) {
    let entry = history::Entry::now(
        history::Kind::Transcribe,
        description.to_string(),
        text.to_string(),
    )
    .with_models(&hints.model, None)
    .with_timings(history::Timings {
        audio_ms: done.audio_ms,
        transcribe_ms: done.elapsed_ms,
        llm_ms: None,
        total_ms: done.elapsed_ms,
    });
    let words = text.split_whitespace().count() as u64;
    save(hints, shared, entry, Some(words));
}

/// Writes `entry` to History (when on) and, for a transcription, its word
/// count to the stats, on a short-lived thread: the history file is rewritten
/// when it is trimmed, which must not stall the window.
fn save(hints: &Hints, shared: &Arc<Shared>, entry: history::Entry, words: Option<u64>) {
    let history_max = hints.history_enabled.then_some(hints.history_max_entries);
    if history_max.is_none() && words.is_none() {
        return;
    }
    let model = hints.model.clone();
    let shared = Arc::clone(shared);
    let spawned = std::thread::Builder::new()
        .name("transcribe-save".into())
        .spawn(move || {
            if let Some(max) = history_max
                && history::Store::open()
                    .and_then(|store| store.append(&entry, max))
                    .is_err()
            {
                log::warn!("history write failed");
            }
            if let Some(words) = words {
                let file = stats::Transcription {
                    words,
                    model: &model,
                };
                if stats::Store::open()
                    .and_then(|store| store.record_transcription(&file, history::unix_now()))
                    .is_err()
                {
                    log::warn!("stats write failed");
                }
            }
            shared.bump_data_rev();
        });
    if spawned.is_err() {
        log::warn!("history write failed");
    }
}

/// Draws the window; returns true when it should close.
pub fn show(ui: &mut Ui, state: &mut TranscribeState, hints: &Hints, shared: &Arc<Shared>) -> bool {
    let ctx = ui.ctx().clone();
    // Escape and Ctrl+V while typing a question belong to the question field.
    let input_focused = ctx.memory(|m| m.focused().is_some());
    let mut close = super::close_requested(ui)
        || ui.input(|i| {
            i.key_pressed(egui::Key::Escape) && (!input_focused || state.question.is_empty())
        });
    if std::mem::take(&mut state.focus) {
        super::focus::activate(&ctx, super::transcribe_title());
    }
    state.take_input(&ctx, input_focused);
    state.poll(&ctx, hints, shared);

    let fill = egui::Color32::TRANSPARENT;
    let dark = theme::is_dark(ui);
    let loading = state.picking.running() || state.loading.running();
    let running = state.running.running();
    let reading = shared.status().reading.is_some();
    let mut chosen = None;

    widgets::overlay_shell(ui, |ui| {
        close |= widgets::overlay_header(ui, i18n::t("overlays.transcribe.title"), |ui| {
            let idle = !loading;
            if ui
                .add_enabled_ui(idle, |ui| {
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
                state.picking.spawn(&ctx, pick::audio_file);
            }
            if ui
                .add_enabled_ui(idle, |ui| {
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
                state.load(&ctx, || {
                    let path = output::clipboard_file().ok_or_else(|| {
                        i18n::t("overlays.transcribe.clipboard_no_file").to_string()
                    })?;
                    read(&path)
                });
            }
            let mut language = language_current(&hints.language);
            let options = language_options(&language);
            if widgets::choice_width(ui, "transcribe-language", &mut language, &options, 140.0) {
                state.language_choice = Some(language);
            }
        });
        if state.file.is_some() || state.error.is_some() {
            egui::Panel::top("transcribe-meta")
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .fill(fill)
                        .inner_margin(Margin::symmetric(18, 8)),
                )
                .show(ui, |ui| {
                    if let Some((name, size)) = &state.file {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("{name} \u{b7} {size}"))
                                    .small()
                                    .color(theme::muted(ui)),
                            )
                            .truncate(),
                        );
                    }
                    if let Some(error) = &state.error {
                        ui.add(egui::Label::new(RichText::new(error).color(ERROR)).wrap());
                    }
                });
        }

        egui::Panel::bottom("transcribe-actions")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(fill)
                    .inner_margin(Margin::symmetric(18, 12)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let transcript = state.result.clone().filter(|text| !text.is_empty());
                    if let Some(text) = &transcript {
                        if widgets::icon_primary_button(
                            ui,
                            widgets::Icon::Copy,
                            i18n::t("common.actions.copy"),
                        )
                        .clicked()
                        {
                            state.copy(text);
                        }
                        copied_label(ui, &mut state.copied_at);
                        if let Some(e) = &state.copy_error {
                            ui.colored_label(ERROR, e);
                        }
                    }
                    if running
                        && widgets::icon_button_labeled(
                            ui,
                            widgets::Icon::Close,
                            i18n::t("common.actions.cancel"),
                        )
                        .clicked()
                    {
                        // Stops the pieces still to send; a request in flight may finish in the
                        // background, and its result is dropped.
                        state.abandon();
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

        let has_transcript =
            !running && !loading && state.result.as_ref().is_some_and(|t| !t.is_empty());
        if has_transcript {
            egui::Panel::bottom("transcribe-follow-up")
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .fill(fill)
                        .inner_margin(Margin::symmetric(18, 6)),
                )
                .show(ui, |ui| {
                    chosen = follow_up_bar(ui, state, hints, reading, shared);
                });
        }
        if let Some(action) = chosen {
            state.start_follow_up(&ctx, hints, action);
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(fill)
                    .inner_margin(Margin::symmetric(18, 6)),
            )
            .show(ui, |ui| {
                if loading {
                    widgets::busy_label(ui, i18n::t("overlays.transcribe.reading_file"));
                } else if state.running.running() {
                    let stage = state.run.as_ref().map_or_else(
                        || i18n::t("overlays.pill.uploading").to_string(),
                        |run| run.stage.lock().unwrap_or_else(|p| p.into_inner()).clone(),
                    );
                    widgets::busy_label(ui, &stage);
                } else if let Some(text) = state.result.clone() {
                    results_view(ui, state, &text, dark, reading, shared);
                } else if !state.busy() {
                    drop_zone(ui, &ctx, dark);
                }
            });
    });
    close
}

/// The follow-up chips, the Translate target, and the question field. Returns
/// the action the user picked.
fn follow_up_bar(
    ui: &mut Ui,
    state: &mut TranscribeState,
    hints: &Hints,
    reading: bool,
    shared: &Shared,
) -> Option<Action> {
    let busy = state.follow_up.running();
    let transcript = state.result.clone().unwrap_or_default();
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        let (read_icon, read) = if reading {
            (widgets::Icon::Stop, i18n::t("common.actions.stop"))
        } else {
            (widgets::Icon::Speaker, i18n::t("common.actions.read_aloud"))
        };
        if widgets::icon_chip_button(ui, read_icon, read)
            .on_hover_text(i18n::t("overlays.transcribe.read_tip"))
            .clicked()
        {
            shared.send(if reading {
                Command::StopReading
            } else {
                Command::Read(transcript.clone())
            });
        }
        if chip_when_idle(
            ui,
            busy,
            i18n::t("overlays.polish.title"),
            i18n::t("overlays.transcribe.polish_tip"),
        ) {
            action = Some(Action::Polish);
        }
        let mut target = target_current(state.target.as_deref().unwrap_or(&hints.translate_to));
        let target_display = languages::display_name_for_english_name(&target);
        let label = i18n::tf(
            "overlays.common.translate_to",
            &[("language", &target_display)],
        );
        if chip_when_idle(
            ui,
            busy,
            &label,
            i18n::t("overlays.transcribe.translate_tip"),
        ) {
            action = Some(Action::Translate(target.clone()));
        }
        let options = target_options(&target);
        if widgets::choice_width(ui, "transcribe-target", &mut target, &options, 110.0) {
            state.target = Some(target);
        }
        if chip_when_idle(
            ui,
            busy,
            i18n::t("overlays.transcribe.summarize"),
            i18n::t("overlays.transcribe.summarize_tip"),
        ) {
            action = Some(Action::Summarize);
        }
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let ask_width = 64.0;
        let field = ui
            .add_enabled_ui(!busy, |ui| {
                ui.add_sized(
                    [
                        ui.available_width() - ask_width - 8.0,
                        theme::CONTROL_HEIGHT,
                    ],
                    egui::TextEdit::singleline(&mut state.question)
                        .hint_text(i18n::t("overlays.transcribe.question_hint"))
                        .margin(Margin::symmetric(8, 5)),
                )
            })
            .inner;
        let submitted = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let ready = !busy && !state.question.trim().is_empty();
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
            action = Some(Action::Ask(state.question.trim().to_string()));
            field.request_focus();
        }
    });
    action
}

fn chip_when_idle(ui: &mut Ui, busy: bool, label: &str, help: &str) -> bool {
    ui.add_enabled_ui(!busy, |ui| widgets::chip_button(ui, label))
        .inner
        .on_hover_text(help)
        .clicked()
}

/// The transcript, then the result cards, in one scrolling card.
fn results_view(
    ui: &mut Ui,
    state: &mut TranscribeState,
    text: &str,
    dark: bool,
    reading: bool,
    shared: &Shared,
) {
    let card_size = ui.available_size();
    let mut cancel = false;
    widgets::card_shell(ui, card_size, dark, |ui| {
        widgets::scroll_pane(ui, Margin::symmetric(14, 10), None, |ui| {
            if text.is_empty() {
                ui.label(
                    RichText::new(i18n::t("overlays.transcribe.no_speech")).color(theme::muted(ui)),
                );
            } else {
                ui.add(
                    egui::Label::new(RichText::new(text).size(15.0))
                        .wrap()
                        .selectable(true),
                );
            }
            for card in &mut state.cards {
                ui.add_space(10.0);
                result_card(ui, card, dark, reading, shared);
            }
            if let (Some(action), true) = (&state.follow_up_action, state.follow_up.running()) {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    widgets::busy_label(
                        ui,
                        &i18n::tf(
                            "overlays.transcribe.action_progress",
                            &[("action", &action.title())],
                        ),
                    );
                    cancel = widgets::icon_button_labeled(
                        ui,
                        widgets::Icon::Close,
                        i18n::t("common.actions.cancel"),
                    )
                    .clicked();
                });
            }
            if std::mem::take(&mut state.scroll_to_end) {
                ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
            }
        });
    });
    if cancel {
        // The request may finish in the background; its result is dropped.
        state.cancel_follow_up();
    }
}

fn result_card(ui: &mut Ui, card: &mut Card, dark: bool, reading: bool, shared: &Shared) {
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, theme::card_border(dark)))
        .corner_radius(theme::RADIUS)
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(&card.title)
                    .small()
                    .strong()
                    .color(theme::muted(ui)),
            );
            match &card.outcome {
                Ok(text) => {
                    ui.add(
                        egui::Label::new(RichText::new(text).size(15.0))
                            .wrap()
                            .selectable(true),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if widgets::icon_primary_button(
                            ui,
                            widgets::Icon::Copy,
                            i18n::t("common.actions.copy"),
                        )
                        .clicked()
                            && output::copy_text(text).is_ok()
                        {
                            card.copied_at = Some(Instant::now());
                        }
                        let (read_icon, read) = if reading {
                            (widgets::Icon::Stop, i18n::t("common.actions.stop"))
                        } else {
                            (widgets::Icon::Speaker, i18n::t("common.actions.read_aloud"))
                        };
                        if widgets::icon_button_labeled(ui, read_icon, read).clicked() {
                            shared.send(if reading {
                                Command::StopReading
                            } else {
                                Command::Read(text.clone())
                            });
                        }
                        copied_label(ui, &mut card.copied_at);
                    });
                }
                Err(e) => {
                    ui.add(egui::Label::new(RichText::new(e).color(ERROR)).wrap());
                }
            }
        });
}

/// "Copied" for a moment after a copy.
fn copied_label(ui: &mut Ui, copied_at: &mut Option<Instant>) {
    if let Some(at) = *copied_at {
        if at.elapsed() < COPIED_SHOWN {
            ui.colored_label(OK, i18n::t("common.actions.copied"));
            ui.ctx().request_repaint_after(COPIED_SHOWN);
        } else {
            *copied_at = None;
        }
    }
}

fn drop_zone(ui: &mut Ui, ctx: &egui::Context, dark: bool) {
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
                ui.add_space((ui.available_height() / 2.0 - 30.0).max(0.0));
                ui.label(
                    RichText::new(i18n::t("overlays.transcribe.drop_hint")).color(theme::muted(ui)),
                );
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_start_with_detect_and_list_every_language() {
        let options = language_options("");
        assert_eq!(options[0], (String::new(), "Detect automatically".into()));
        assert_eq!(options.len(), LANGUAGES.len() + 1);
        assert!(options.contains(&("de".into(), "German".into())));
    }

    #[test]
    fn unknown_code_is_kept_as_a_choice_and_known_codes_are_not_doubled() {
        let options = language_options("xx");
        assert_eq!(options.last(), Some(&("xx".into(), "xx".into())));
        assert_eq!(language_options("de").len(), LANGUAGES.len() + 1);
    }

    #[test]
    fn card_titles_name_the_action() {
        assert_eq!(Action::Polish.title(), "Polished");
        assert_eq!(
            Action::Translate("German".into()).title(),
            "Translated to German"
        );
        assert_eq!(Action::Summarize.title(), "Summary");
        assert_eq!(Action::Ask("Who spoke?".into()).title(), "Who spoke?");
    }

    #[test]
    fn history_requests_keep_the_description_never_a_file_name() {
        let d = "MP3 file, 4.2 MB";
        assert_eq!(
            Action::Summarize.history_request(d),
            "Summary of MP3 file, 4.2 MB"
        );
        assert_eq!(
            Action::Polish.history_request(d),
            "Polish of MP3 file, 4.2 MB"
        );
        assert_eq!(
            Action::Translate("German".into()).history_request(d),
            "Translation to German of MP3 file, 4.2 MB"
        );
        assert_eq!(
            Action::Ask("Who spoke?".into()).history_request(d),
            "Who spoke?"
        );
    }

    #[test]
    fn target_options_list_language_names_and_keep_an_unlisted_target() {
        let options = target_options("German");
        assert_eq!(options.len(), LANGUAGES.len());
        assert!(options.contains(&("German".into(), "German".into())));
        assert_eq!(
            target_options("Klingon").last(),
            Some(&("Klingon".into(), "Klingon".into()))
        );
        assert_eq!(target_current("german"), "German");
        assert_eq!(target_current("Klingon"), "Klingon");
    }

    #[test]
    fn current_code_maps_to_the_listed_spelling() {
        assert_eq!(language_current("DE"), "de");
        assert_eq!(language_current(""), "");
        assert_eq!(language_current("xx"), "xx");
    }
}

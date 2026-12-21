//! The Settings window: a sidebar of sections and one section at a time on the
//! right. Every change is validated and applied at once; there is no Save button.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Margin, RichText, Ui};

use super::history_view::HistoryView;
use super::languages::{self, LANGUAGES};
use super::stats_view::StatsView;
use super::task::Task;
use super::theme::{self, ERROR};
use super::widgets::{self, HintPart, Rows, Tone};
use crate::config::{
    self, AfterScreenshot, AppTheme, Config, DEFAULT_INBOX_PROMPT, DEFAULT_POLISH_PROMPT, Field,
    HotkeyMode, LlmApi, OutputMethod, PasteShortcut, Problem, problem_for,
};
use crate::engine::{Command, NoticeKind, Phase, Role, Shared, UiRequest, notice_is_fresh};
use crate::hotkeys::{Capture, CaptureOutcome, Hotkeys};
use crate::secrets::{self, Account};
use crate::{autostart, folder, llm, pick, stt};

mod voice;

type Outcome = Result<String, String>;

/// A server as edited in Settings, owned so a background request can take it.
struct Target {
    api: LlmApi,
    base_url: String,
    model: String,
    language: String,
    /// A key typed but not yet saved wins over the stored one.
    typed_key: Option<String>,
    account: Account,
}

impl Target {
    /// The key to send; reads the keychain, so call it off the UI thread.
    fn key(&self) -> Option<String> {
        self.typed_key
            .clone()
            .or_else(|| secrets::get(self.account).ok().flatten())
    }

    fn stt_server<'a>(&'a self, api_key: Option<&'a str>) -> stt::Server<'a> {
        stt::Server {
            base_url: &self.base_url,
            model: &self.model,
            language: &self.language,
            api_key,
        }
    }

    fn llm_server<'a>(&'a self, api_key: Option<&'a str>) -> llm::Server<'a> {
        llm::Server {
            api: self.api,
            base_url: &self.base_url,
            model: &self.model,
            api_key,
        }
    }
}

/// A Model field's list from the server. It loads by itself for the applied
/// URL when its section opens, and again after that URL changes.
/// What a model list is for: it decides which models come first and which
/// server and key it is fetched from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ModelKind {
    Speech,
    Chat,
    Voice,
}

impl ModelKind {
    const ALL: [ModelKind; 3] = [ModelKind::Speech, ModelKind::Chat, ModelKind::Voice];

    fn title(self) -> &'static str {
        match self {
            ModelKind::Speech => "Speech-to-text",
            ModelKind::Chat => "Language & vision",
            ModelKind::Voice => "Text-to-speech",
        }
    }

    fn purpose(self) -> &'static str {
        match self {
            ModelKind::Speech => "Dictation, Ask, Translate, Voice edit & Voice Inbox",
            ModelKind::Chat => "Polish, Voice edit, Voice Inbox, Translate, Ask & Vision",
            ModelKind::Voice => "Read aloud, Ask spoken answers",
        }
    }
}

/// A server's models, and for a voice server the preset voices each names.
#[derive(Debug, Default)]
struct Listing {
    models: Vec<String>,
    voices: BTreeMap<String, Vec<String>>,
}

impl Listing {
    fn models(models: Vec<String>) -> Self {
        Self {
            models,
            voices: BTreeMap::new(),
        }
    }
}

struct ModelList {
    task: Task<Result<Listing, String>>,
    models: Vec<String>,
    voices: BTreeMap<String, Vec<String>>,
    result: Option<Outcome>,
    /// The URL the list (or its error) is for.
    source: Option<String>,
    kind: ModelKind,
}

impl ModelList {
    fn new(kind: ModelKind) -> Self {
        Self {
            task: Task::idle(),
            models: Vec::new(),
            voices: BTreeMap::new(),
            result: None,
            source: None,
            kind,
        }
    }

    fn poll(&mut self) {
        if let Some(result) = self
            .task
            .poll_or(|| Err("Fetching the models stopped unexpectedly".into()))
        {
            self.result = Some(result.map(|listing| {
                let count = listing.models.len();
                self.models = rank_models(listing.models, self.kind);
                self.voices = listing.voices;
                format!("{count} models on the server")
            }));
        }
    }

    /// The server this list is for in `cfg`: URL, API style, and which key it
    /// sends, so changing any of them loads the list again.
    fn source(&self, cfg: &Config) -> String {
        match self.kind {
            ModelKind::Speech => format!("speech {}", cfg.stt.base_url.trim()),
            ModelKind::Chat => {
                let key = if cfg.llm_shares_stt_server() {
                    "speech key"
                } else {
                    "own key"
                };
                format!("{:?} {key} {}", cfg.llm.api, cfg.llm_base_url().trim())
            }
            ModelKind::Voice => {
                let key = if cfg.tts.same_server {
                    "speech key"
                } else {
                    "own key"
                };
                format!("voice {key} {}", cfg.tts_base_url().trim())
            }
        }
    }

    fn url(&self, cfg: &Config) -> String {
        match self.kind {
            ModelKind::Speech => cfg.stt.base_url.clone(),
            ModelKind::Chat => cfg.llm_base_url().to_string(),
            ModelKind::Voice => cfg.tts_base_url().to_string(),
        }
    }

    /// Whether to load the list unasked: the fields show the applied server, its
    /// URL is valid, and the list is not already for it.
    fn wants_auto_fetch(&self, applied: &Config, draft: &Config) -> bool {
        let source = self.source(applied);
        !self.task.running()
            && self.source(draft) == source
            && self.source.as_ref() != Some(&source)
            && config::validate_http_url(self.url(applied).trim()).is_ok()
    }

    fn fetch(
        &mut self,
        ctx: &egui::Context,
        source: String,
        work: impl FnOnce() -> Result<Listing, String> + Send + 'static,
    ) {
        // A new server's list replaces the old one, also when the fetch fails.
        self.result = None;
        self.models.clear();
        self.voices.clear();
        self.source = Some(source);
        self.task.spawn(ctx, work);
    }

    /// The status line under the Model row.
    fn note(&self, rows: &mut Rows<'_>, model: &str) {
        let model = model.trim();
        match &self.result {
            _ if self.task.running() => rows.busy_note("Fetching the server's models…"),
            Some(Err(message)) => rows.note(message, true),
            Some(Ok(_)) if !model.is_empty() && !self.models.iter().any(|m| m == model) => {
                rows.note(&format!("{model} is not on the server's list."), true);
            }
            Some(Ok(message)) => rows.note(message, false),
            None if self.models.is_empty() => {
                rows.note(
                    "Type a model name, or fetch the list from the server.",
                    false,
                );
            }
            None => {}
        }
    }
}

/// Words that mark a speech-to-text model in a server's model list.
const SPEECH_MODEL_HINTS: &[&str] = &[
    "whisper",
    "transcribe",
    "parakeet",
    "canary",
    "asr",
    "speech",
];

/// Words that mark a text-to-speech model.
const VOICE_MODEL_HINTS: &[&str] = &[
    "tts", "kokoro", "piper", "orpheus", "xtts", "voice", "melo", "f5-", "sesame",
];

fn has_hint(id: &str, hints: &[&str]) -> bool {
    let id = id.to_ascii_lowercase();
    hints.iter().any(|hint| id.contains(hint))
}

fn is_voice_model(id: &str) -> bool {
    has_hint(id, VOICE_MODEL_HINTS)
}

fn is_speech_model(id: &str) -> bool {
    !is_voice_model(id) && has_hint(id, SPEECH_MODEL_HINTS)
}

/// Puts the models of the wanted kind first (and for chat, the audio models
/// last), keeping the server's order otherwise, so a server hosting every kind
/// offers the right ones at the top.
fn rank_models(mut models: Vec<String>, kind: ModelKind) -> Vec<String> {
    models.sort_by_key(|id| match kind {
        ModelKind::Speech => !is_speech_model(id),
        ModelKind::Voice => !is_voice_model(id),
        ModelKind::Chat => is_speech_model(id) || is_voice_model(id),
    });
    models
}

/// The Model row: an editable dropdown of the server's models and a refresh
/// button. Returns whether the value was committed; sets `fetch` on refresh.
fn model_row(
    rows: &mut Rows<'_>,
    id: &str,
    model: &mut String,
    list: &mut ModelList,
    fetch: &mut bool,
) -> bool {
    let mut commit = false;
    let fetching = list.task.running();
    rows.row("Model", None, |ui| {
        *fetch |= widgets::refresh_button(ui, !fetching);
        commit = widgets::editable_combo(ui, id, model, &list.models, widgets::WIDE_WIDTH - 30.0);
    });
    commit
}

const SAVED_SHOWN: Duration = Duration::from_millis(2000);
const SIDEBAR_WIDTH: f32 = 190.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Section {
    General,
    Models,
    Hotkeys,
    Writing,
    Inbox,
    Screen,
    ReadAloud,
    Launcher,
    History,
    Stats,
}

const NAV_GROUPS: &[(&str, &[Section])] = &[
    (
        "Setup",
        &[Section::General, Section::Models, Section::Hotkeys],
    ),
    (
        "Features",
        &[
            Section::Writing,
            Section::Inbox,
            Section::Screen,
            Section::ReadAloud,
            Section::Launcher,
        ],
    ),
    ("Activity", &[Section::History, Section::Stats]),
];

impl Section {
    #[cfg(test)]
    const ALL: [Section; 10] = [
        Section::General,
        Section::Models,
        Section::Hotkeys,
        Section::Writing,
        Section::Inbox,
        Section::Screen,
        Section::ReadAloud,
        Section::Launcher,
        Section::History,
        Section::Stats,
    ];

    fn title(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Models => "Models",
            Section::Hotkeys => "Hotkeys",
            Section::Writing => "Dictation & writing",
            Section::Inbox => "Voice Inbox",
            Section::Screen => "Screen & images",
            Section::ReadAloud => "Read aloud",
            Section::Launcher => "Launcher & OS",
            Section::History => "History",
            Section::Stats => "Stats",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Section::General => concat!(
                "Startup, text delivery, and local folders. Closing this window keeps ",
                display_name!(),
                " running in the tray."
            ),
            Section::Models => {
                "Connected AI models, what each one powers, and their server connections."
            }
            Section::Hotkeys => {
                "Switch a hotkey off to free its keys. Change records new keys: hold the modifiers and press one key."
            }
            Section::Writing => {
                "Spoken language, recording length, writing style polish, voice edits, and translation target."
            }
            Section::Inbox => {
                "Zero-friction voice and typed notes saved as plain Markdown files in a folder you choose."
            }
            Section::Screen => {
                "Read text or ask about your screen with a vision model, or take plain screenshots."
            }
            Section::ReadAloud => {
                "Reads selected text, pasted text, and Ask answers aloud with your voice model."
            }
            Section::Launcher => {
                "Fast app launcher, voice commands, and which OS tools are allowed to run."
            }
            Section::History => {
                "A local list of past dictations, polishes, translations, answers, images, and screenshots."
            }
            Section::Stats => concat!("What ", display_name!(), " has done for you so far."),
        }
    }
}

struct KeyField {
    account: Account,
    input: String,
    shown: bool,
    /// `None` while the keychain is being read.
    stored: Option<bool>,
    lookup: Task<Result<bool, String>>,
    save: Task<Result<(), String>>,
    /// Whether a key exists once the running save succeeds.
    stored_after: bool,
    /// Reads the stored key for Show.
    reveal: Task<Result<Option<String>, String>>,
    /// The stored key as shown, so an unedited reveal is neither saved back nor kept after Hide.
    revealed: Option<String>,
}

enum KeyAction {
    None,
    Save,
    Remove,
}

impl KeyField {
    fn new(account: Account) -> Self {
        Self {
            account,
            input: String::new(),
            shown: false,
            stored: None,
            lookup: Task::idle(),
            save: Task::idle(),
            stored_after: false,
            reveal: Task::idle(),
            revealed: None,
        }
    }

    fn clear_local(&mut self) {
        self.input.clear();
        self.shown = false;
        self.revealed = None;
        self.stored = None;
    }

    fn reset(&mut self, ctx: &egui::Context) {
        self.clear_local();
        self.ensure_loaded(ctx);
    }

    fn ensure_loaded(&mut self, ctx: &egui::Context) {
        if self.stored.is_some() || self.lookup.running() {
            return;
        }
        let account = self.account;
        self.lookup
            .spawn(ctx, move || secrets::get(account).map(|key| key.is_some()));
    }

    /// Writes the typed key, or removes the stored one (`None`), to the keychain.
    fn start_save(&mut self, ctx: &egui::Context, value: Option<String>) {
        if self.save.running() {
            return;
        }
        let account = self.account;
        self.stored_after = value.is_some();
        let key = value.unwrap_or_default();
        self.input.clear();
        self.shown = false;
        self.revealed = None;
        self.save.spawn(ctx, move || secrets::set(account, &key));
    }

    fn flush(&mut self, ctx: &egui::Context) {
        let typed = self.input.trim().to_string();
        if !typed.is_empty() && !self.is_unedited_reveal() {
            self.start_save(ctx, Some(typed));
        }
    }

    fn is_unedited_reveal(&self) -> bool {
        self.revealed.as_deref() == Some(self.input.as_str())
    }

    /// Show reads the stored key into the field (when nothing is typed); Hide clears an
    /// unedited reveal so the key does not linger on screen or in memory.
    fn toggle_shown(&mut self, ctx: &egui::Context) {
        if self.shown {
            self.shown = false;
            if self.is_unedited_reveal() {
                self.input.clear();
                self.revealed = None;
            }
            return;
        }
        self.shown = true;
        if self.input.is_empty() && self.stored == Some(true) && !self.reveal.running() {
            let account = self.account;
            self.reveal.spawn(ctx, move || secrets::get(account));
        }
    }

    /// The key a Test button should use: typed, else the stored one (read on the worker).
    fn for_test(&self) -> Option<String> {
        let typed = self.input.trim();
        (!typed.is_empty()).then(|| typed.to_string())
    }
}

#[derive(Default)]
struct Feedback {
    saved_at: Option<Instant>,
    error: Option<String>,
}

impl Feedback {
    fn saved(&mut self) {
        self.saved_at = Some(Instant::now());
        self.error = None;
    }

    fn failed(&mut self, message: String) {
        self.saved_at = None;
        self.error = Some(message);
    }
}

pub struct Settings {
    /// What is applied and on disk.
    config: Config,
    /// What the fields currently show, including edits that were rejected.
    draft: Config,
    problems: Vec<Problem>,
    load_error: Option<String>,
    section: Section,
    model_tab: ModelKind,
    /// A section another page asked to open, applied at the end of the frame.
    pub(super) jump: Option<Section>,
    /// A model role to focus inside `Section::Models`, applied at the end of the frame.
    pub(super) jump_model: Option<ModelKind>,
    /// A hotkey row's Change or Cancel, applied at the end of the frame.
    hotkey_request: Option<HotkeyRequest>,
    /// Whether global hotkeys work in this session, refreshed every frame.
    hotkeys_available: bool,
    /// Hotkeys the system refused, refreshed every frame.
    hotkey_errors: Vec<(Role, String)>,
    commit: bool,
    last_failed_save: Option<Config>,
    feedback: Feedback,
    stt_key: KeyField,
    llm_key: KeyField,
    tts_key: KeyField,
    stt_test: Task<Outcome>,
    stt_result: Option<Outcome>,
    llm_test: Task<Outcome>,
    llm_result: Option<Outcome>,
    stt_models: ModelList,
    llm_models: ModelList,
    tts_models: ModelList,
    tts_test: Task<Outcome>,
    tts_result: Option<Outcome>,
    library: voice::Library,
    clone_form: voice::CloneForm,
    /// Pending voice preview: `Some(None)` reads with the current voice,
    /// `Some(Some(id))` previews that specific voice id once applied.
    try_voice: Option<Option<String>>,
    /// Which cloned voice id (if any) was last previewed from the Cloned voices list.
    previewing_voice: Option<String>,
    /// True while the user is actively dragging the volume slider (defers disk write).
    volume_dragging: bool,
    stt_language_other: bool,
    target_other: bool,
    capture: Option<(Field, Capture)>,
    capture_error: Option<(Field, String)>,
    keychain_error: Option<String>,
    folder_pick: Task<Result<Option<PathBuf>, String>>,
    inbox_folder_pick: Task<Result<Option<PathBuf>, String>>,
    history: HistoryView,
    stats_view: StatsView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeyRequest {
    Start(Field),
    Cancel,
}

/// A dropdown choice for a language setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LangPick {
    Auto,
    Known(&'static str),
    Other,
}

fn stt_pick(language: &str, other: bool) -> LangPick {
    if other {
        LangPick::Other
    } else if language.is_empty() {
        LangPick::Auto
    } else {
        languages::canonical_code(language).map_or(LangPick::Other, LangPick::Known)
    }
}

fn target_pick(target: &str, other: bool) -> LangPick {
    if other {
        LangPick::Other
    } else {
        languages::canonical_name(target).map_or(LangPick::Other, LangPick::Known)
    }
}

/// Copies one field's value from `src` into `dst`.
fn copy_field(dst: &mut Config, src: &Config, field: Field) {
    match field {
        Field::SttUrl => dst.stt.base_url.clone_from(&src.stt.base_url),
        Field::SttModel => dst.stt.model.clone_from(&src.stt.model),
        Field::SttLanguage => dst.stt.language.clone_from(&src.stt.language),
        Field::TranscribeLanguage => dst.transcribe.language.clone_from(&src.transcribe.language),
        Field::LlmUrl => dst.llm.base_url.clone_from(&src.llm.base_url),
        Field::TranslateTarget => dst
            .translate
            .target_language
            .clone_from(&src.translate.target_language),
        Field::MaxSeconds => dst.recording.max_seconds = src.recording.max_seconds,
        Field::HistoryMaxEntries => dst.history.max_entries = src.history.max_entries,
        Field::HotkeyDictation => dst.hotkeys.copy_role(&src.hotkeys, Role::Dictation),
        Field::HotkeyAsk => dst.hotkeys.copy_role(&src.hotkeys, Role::Ask),
        Field::HotkeyTranslate => dst.hotkeys.copy_role(&src.hotkeys, Role::Translate),
        Field::HotkeyPolish => dst.hotkeys.copy_role(&src.hotkeys, Role::Polish),
        Field::HotkeyVoiceEdit => dst.hotkeys.copy_role(&src.hotkeys, Role::VoiceEdit),
        Field::HotkeyInboxCapture => dst.hotkeys.copy_role(&src.hotkeys, Role::InboxCapture),
        Field::HotkeyInbox => dst.hotkeys.copy_role(&src.hotkeys, Role::Inbox),
        Field::HotkeyImage => dst.hotkeys.copy_role(&src.hotkeys, Role::Image),
        Field::HotkeyImageFull => dst.hotkeys.copy_role(&src.hotkeys, Role::ImageFull),
        Field::HotkeyScreenshotArea => dst.hotkeys.copy_role(&src.hotkeys, Role::ScreenshotArea),
        Field::HotkeyScreenshotFull => dst.hotkeys.copy_role(&src.hotkeys, Role::ScreenshotFull),
        Field::HotkeyReadAloud => dst.hotkeys.copy_role(&src.hotkeys, Role::ReadAloud),
        Field::HotkeyTranscribe => dst.hotkeys.copy_role(&src.hotkeys, Role::Transcribe),
        Field::HotkeyLauncher => dst.hotkeys.copy_role(&src.hotkeys, Role::Launcher),
        Field::HotkeyVoiceCommand => dst.hotkeys.copy_role(&src.hotkeys, Role::VoiceCommand),
        Field::HotkeySettings => dst.hotkeys.copy_role(&src.hotkeys, Role::Settings),
        Field::HotkeyShortcuts => dst.hotkeys.copy_role(&src.hotkeys, Role::Shortcuts),
        Field::TtsUrl => dst.tts.base_url.clone_from(&src.tts.base_url),
        Field::TtsSpeed => dst.tts.speed = src.tts.speed,
        Field::TtsVolume => dst.tts.volume = src.tts.volume,
        Field::TtsPauseMs => dst.tts.pause_ms = src.tts.pause_ms,
        Field::LauncherVolumeStep => dst.launcher.volume_step = src.launcher.volume_step,
        Field::VoicesUrl => dst.tts.voices_url.clone_from(&src.tts.voices_url),
    }
}

/// The edited config with every field that has a problem put back to its applied
/// value, so one bad field never blocks the others.
fn merge_valid(applied: &Config, wanted: &Config, problems: &[Problem]) -> Config {
    let mut merged = wanted.clone();
    for problem in problems {
        copy_field(&mut merged, applied, problem.field);
    }
    merged
}

fn recording_options(current: u32) -> Vec<(u32, String)> {
    let mut options: Vec<(u32, String)> = [
        (30, "30 seconds"),
        (60, "1 minute"),
        (120, "2 minutes"),
        (300, "5 minutes"),
        (600, "10 minutes"),
    ]
    .iter()
    .map(|(n, label)| (*n, (*label).to_string()))
    .collect();
    if !options.iter().any(|(n, _)| *n == current) {
        options.push((current, format!("{current} seconds")));
        options.sort_by_key(|(n, _)| *n);
    }
    options
}

fn volume_step_options(current: u8) -> Vec<(u8, String)> {
    let mut options: Vec<(u8, String)> = [5, 10, 15, 20]
        .iter()
        .map(|&n| (n, format!("{n}%")))
        .collect();
    if !options.iter().any(|(n, _)| *n == current) {
        options.push((current, format!("{current}%")));
        options.sort_by_key(|(n, _)| *n);
    }
    options
}

impl Settings {
    pub fn new(config: Config, load_error: Option<String>) -> Self {
        let mut settings = Self {
            draft: config.clone(),
            config,
            problems: Vec::new(),
            load_error,
            section: Section::General,
            model_tab: ModelKind::Speech,
            jump: None,
            jump_model: None,
            hotkey_request: None,
            hotkeys_available: false,
            hotkey_errors: Vec::new(),
            commit: false,
            last_failed_save: None,
            feedback: Feedback::default(),
            stt_key: KeyField::new(Account::Stt),
            llm_key: KeyField::new(Account::Llm),
            tts_key: KeyField::new(Account::Tts),
            stt_test: Task::idle(),
            stt_result: None,
            llm_test: Task::idle(),
            llm_result: None,
            stt_models: ModelList::new(ModelKind::Speech),
            llm_models: ModelList::new(ModelKind::Chat),
            tts_models: ModelList::new(ModelKind::Voice),
            tts_test: Task::idle(),
            tts_result: None,
            library: voice::Library::new(),
            clone_form: voice::CloneForm::new(),
            try_voice: None,
            previewing_voice: None,
            volume_dragging: false,
            stt_language_other: false,
            target_other: false,
            capture: None,
            capture_error: None,
            keychain_error: None,
            folder_pick: Task::idle(),
            inbox_folder_pick: Task::idle(),
            history: HistoryView::new(),
            stats_view: StatsView::new(),
        };
        settings.sync_other_flags();
        settings
    }

    fn sync_other_flags(&mut self) {
        self.stt_language_other = !self.draft.stt.language.is_empty()
            && languages::canonical_code(&self.draft.stt.language).is_none();
        self.target_other =
            languages::canonical_name(&self.draft.translate.target_language).is_none();
    }

    /// Called whenever the window is opened: show what is applied.
    pub fn capturing(&self) -> bool {
        self.capture.is_some()
    }

    pub fn open_hotkeys_section(&mut self) {
        self.section = Section::Hotkeys;
    }

    pub fn on_open(&mut self, ctx: &egui::Context) {
        self.draft = self.config.clone();
        self.problems.clear();
        self.sync_other_flags();
        self.stt_key.reset(ctx);
        if self.draft.llm_shares_stt_server() {
            self.llm_key.clear_local();
        } else {
            self.llm_key.reset(ctx);
        }
        if self.draft.tts.same_server {
            self.tts_key.clear_local();
        } else {
            self.tts_key.reset(ctx);
        }
        self.stt_result = None;
        self.llm_result = None;
        self.tts_result = None;
        self.feedback = Feedback::default();
        self.capture_error = None;
        self.keychain_error = None;
        self.last_failed_save = None;
        if self.section == Section::History {
            self.history.reload(ctx);
        }
    }

    /// Called when the window closes: keep pending edits, drop a running capture
    /// (resuming the hotkeys it suspended), and forget the history in memory.
    pub fn on_close(
        &mut self,
        ctx: &egui::Context,
        shared: &Shared,
        hotkeys: &mut Option<Hotkeys>,
    ) {
        self.cancel_capture(shared, hotkeys);
        self.apply(shared, hotkeys);
        self.stt_key.flush(ctx);
        self.llm_key.flush(ctx);
        self.tts_key.flush(ctx);
        self.history.release();
        self.stats_view.release();
        self.clone_form.clear();
    }

    fn cancel_capture(&mut self, shared: &Shared, hotkeys: &mut Option<Hotkeys>) {
        if let Some((_, capture)) = self.capture.take() {
            capture.cancel();
            self.resume_hotkeys(shared, hotkeys);
        }
        self.capture_error = None;
    }

    /// Collects finished background work. Runs every frame, even with the window closed.
    pub fn poll(&mut self, ctx: &egui::Context, shared: &Shared, hotkeys: &mut Option<Hotkeys>) {
        for key in [&mut self.stt_key, &mut self.llm_key, &mut self.tts_key] {
            match key
                .lookup
                .poll_or(|| Err("Reading the keychain stopped unexpectedly".into()))
            {
                Some(Ok(stored)) => key.stored = Some(stored),
                Some(Err(e)) => {
                    key.stored = Some(false);
                    self.keychain_error = Some(e);
                }
                None => {}
            }
            match key
                .reveal
                .poll_or(|| Err("Reading the keychain stopped unexpectedly".into()))
            {
                // Only fill the field if the user still wants it shown and typed nothing meanwhile.
                Some(Ok(Some(stored))) if key.shown && key.input.is_empty() => {
                    key.input = stored.clone();
                    key.revealed = Some(stored);
                }
                Some(Err(e)) => self.keychain_error = Some(e),
                _ => {}
            }
            match key
                .save
                .poll_or(|| Err("Saving the key stopped unexpectedly".into()))
            {
                Some(Ok(())) => {
                    key.stored = Some(key.stored_after);
                    self.keychain_error = None;
                    shared.send(Command::ReloadKeys);
                    self.feedback.saved();
                }
                Some(Err(e)) => self.feedback.failed(e),
                None => {}
            }
        }
        if let Some(result) = self
            .stt_test
            .poll_or(|| Err("The test stopped unexpectedly".into()))
        {
            self.stt_result = Some(result);
        }
        if let Some(result) = self
            .llm_test
            .poll_or(|| Err("The test stopped unexpectedly".into()))
        {
            self.llm_result = Some(result);
        }
        self.stt_models.poll();
        self.llm_models.poll();
        self.poll_voice(ctx);
        self.history.poll(ctx, shared);
        self.stats_view.poll(shared);
        if let Some(result) = self
            .folder_pick
            .poll_or(|| Err("The folder dialog stopped".into()))
        {
            match result {
                Ok(Some(path)) => {
                    self.draft.screenshot.save_dir = path.to_string_lossy().into_owned();
                    self.commit = true;
                }
                Ok(None) => {}
                Err(e) => self.feedback.failed(e),
            }
        }
        if let Some(result) = self
            .inbox_folder_pick
            .poll_or(|| Err("The folder dialog stopped".into()))
        {
            match result {
                Ok(Some(path)) => {
                    self.draft.inbox.dir = path.to_string_lossy().into_owned();
                    self.commit = true;
                }
                Ok(None) => {}
                Err(e) => self.feedback.failed(e),
            }
        }
        if let Some((field, capture)) = &self.capture
            && let Some(outcome) = capture.poll()
        {
            let field = *field;
            self.capture = None;
            self.resume_hotkeys(shared, hotkeys);
            match outcome {
                CaptureOutcome::Hotkey(text) => {
                    *self.hotkey_text(field) = text;
                    self.capture_error = None;
                    self.commit = true;
                }
                CaptureOutcome::Cancelled => self.capture_error = None,
                CaptureOutcome::Failed(e) => self.capture_error = Some((field, e)),
            }
        }
    }

    /// What the image window shows from the applied settings.
    pub fn image_hints(&self) -> super::image::Hints {
        let hotkeys = &self.config.hotkeys;
        super::image::Hints {
            ask_hotkey: hotkeys.active(Role::Ask).to_string(),
            capture_hotkey: hotkeys.active(Role::Image).to_string(),
            capture_full_hotkey: hotkeys.active(Role::ImageFull).to_string(),
            translate_to: self.config.translate.target_language.clone(),
        }
    }

    /// What the Transcribe window needs from the applied settings.
    pub fn transcribe_hints(&self) -> super::transcribe::Hints {
        let stt = &self.config.stt;
        super::transcribe::Hints {
            base_url: stt.base_url.trim().to_string(),
            model: stt.model.trim().to_string(),
            language: self.config.transcribe.language.trim().to_string(),
            llm_api: self.config.llm.api,
            llm_base_url: self.config.llm_base_url().trim().to_string(),
            llm_model: self.config.llm.model.trim().to_string(),
            llm_key: if self.config.llm_shares_stt_server() {
                Account::Stt
            } else {
                Account::Llm
            },
            polish_style: self.config.polish_style().to_string(),
            translate_to: self.config.translate.target_language.trim().to_string(),
            history_enabled: self.config.history.enabled,
            history_max_entries: self.config.history.max_entries as usize,
        }
    }

    /// Saves the language chosen in the Transcribe window (empty detects it)
    /// and applies it to the engine; settings edits in progress stay.
    pub fn set_transcribe_language(&mut self, code: &str, shared: &Shared) {
        if self.config.transcribe.language == code {
            return;
        }
        let mut candidate = self.config.clone();
        candidate.transcribe.language = code.to_string();
        if let Err(e) = config::save(&candidate) {
            self.feedback.failed(e.clone());
            log::warn!("saving the transcribe language failed: {e}");
            return;
        }
        self.config = candidate.clone();
        self.draft.transcribe.language = code.to_string();
        shared.send(Command::Config(Box::new(candidate)));
    }

    /// What the Polish window shows from the applied settings.
    pub fn polish_hints(&self) -> super::polish::Hints {
        let hotkeys = &self.config.hotkeys;
        super::polish::Hints {
            hotkey: hotkeys.active(Role::Polish).to_string(),
            translate_to: self.config.translate.target_language.clone(),
        }
    }

    /// What the Launcher needs from the applied settings.
    pub fn launcher_hints(&self) -> super::launcher::Hints {
        let hotkeys = &self.config.hotkeys;
        super::launcher::Hints {
            llm_api: self.config.llm.api,
            llm_base_url: self.config.llm_base_url().trim().to_string(),
            llm_model: self.config.llm.model.trim().to_string(),
            llm_key: if self.config.llm_shares_stt_server() {
                Account::Stt
            } else {
                Account::Llm
            },
            voice_command_hotkey: hotkeys.active(Role::VoiceCommand).to_string(),
            config: self.config.launcher.clone(),
            history_enabled: self.config.history.enabled,
            history_max_entries: self.config.history.max_entries as usize,
        }
    }

    fn resume_hotkeys(&mut self, shared: &Shared, hotkeys: &mut Option<Hotkeys>) {
        if let Some(hotkeys) = hotkeys {
            let errors = hotkeys.resume();
            shared.update(|s| s.hotkey_errors = errors);
        }
    }

    fn hotkey_text(&mut self, field: Field) -> &mut String {
        let role = Role::ALL
            .into_iter()
            .find(|role| Field::hotkey(*role) == field)
            .unwrap_or(Role::Dictation);
        self.draft.hotkeys.get_mut(role)
    }

    /// Validates the edits and applies every valid one: file, engine, hotkeys, autostart.
    fn apply(&mut self, shared: &Shared, hotkeys: &mut Option<Hotkeys>) {
        // Hotkeys are suspended while recording a new one; the result applies afterwards.
        if self.capture.is_some() {
            return;
        }
        let wanted = self.draft.clone().trimmed();
        self.problems = wanted.validate();
        let candidate = merge_valid(&self.config, &wanted, &self.problems);
        if candidate == self.config || self.last_failed_save.as_ref() == Some(&candidate) {
            return;
        }
        if let Err(e) = config::save(&candidate) {
            self.feedback.failed(e);
            self.last_failed_save = Some(candidate);
            return;
        }
        self.last_failed_save = None;
        let previous = std::mem::replace(&mut self.config, candidate.clone());
        let mut notes = Vec::new();
        if previous.hotkeys != candidate.hotkeys
            && let Some(hotkeys) = hotkeys
        {
            // Refused hotkeys show under their own rows.
            let errors = hotkeys.apply(&candidate.hotkeys);
            shared.update(|s| s.hotkey_errors = errors);
        }
        if previous.app.autostart != candidate.app.autostart
            && let Err(e) = autostart::set_enabled(candidate.app.autostart)
        {
            notes.push(e);
        }
        shared.send(Command::Config(Box::new(candidate)));
        self.load_error = None;
        if notes.is_empty() {
            self.feedback.saved();
        } else {
            self.feedback
                .failed(format!("Saved, but: {}", notes.join("; ")));
        }
    }

    fn select(
        &mut self,
        ctx: &egui::Context,
        shared: &Shared,
        hotkeys: &mut Option<Hotkeys>,
        section: Section,
    ) {
        if section == self.section {
            return;
        }
        self.cancel_capture(shared, hotkeys);
        self.apply(shared, hotkeys);
        self.stt_key.flush(ctx);
        self.llm_key.flush(ctx);
        self.tts_key.flush(ctx);
        match self.section {
            Section::History => self.history.release(),
            Section::Stats => self.stats_view.release(),
            _ => {}
        }
        self.section = section;
        if section == Section::History && self.draft.history.enabled {
            self.history.reload(ctx);
        }
    }

    pub fn show(&mut self, ui: &mut Ui, shared: &Arc<Shared>, hotkeys: &mut Option<Hotkeys>) {
        let ctx = ui.ctx().clone();
        let dark = theme::is_dark(ui);
        let fill = ui.visuals().panel_fill;
        let status = shared.status();
        let mut next = None;
        self.hotkeys_available = hotkeys.is_some();
        self.hotkey_errors.clone_from(&status.hotkey_errors);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Some((_, capture)) = &self.capture
            && let Some(outcome) = event_capture(ui)
        {
            let _ = capture.sender().send(outcome);
        }

        egui::Panel::left("settings-nav")
            .exact_size(SIDEBAR_WIDTH)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::sidebar_fill(dark))
                    .inner_margin(Margin::symmetric(10, 16)),
            )
            .show(ui, |ui| {
                sidebar_header(ui, &status);
                ui.add_space(12.0);
                ui.spacing_mut().item_spacing.y = 2.0;
                for (index, (group_title, sections)) in NAV_GROUPS.iter().enumerate() {
                    if index > 0 {
                        ui.add_space(10.0);
                    }
                    widgets::nav_group_label(ui, group_title);
                    ui.add_space(2.0);
                    for &section in *sections {
                        if widgets::nav_item(ui, section.title(), self.section == section).clicked()
                        {
                            next = Some(section);
                        }
                    }
                }
                let dictation = self.config.hotkeys.active(Role::Dictation);
                if !dictation.is_empty() {
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            widgets::hint_wrapped(
                                ui,
                                &[HintPart::Text("Dictate with"), HintPart::Hotkey(dictation)],
                            );
                        });
                    });
                }
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(fill).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                if self.section == Section::History {
                    // The list scrolls on its own, edge-to-edge so its scrollbar
                    // sits on the window's right edge just like every other page.
                    widgets::page_column(
                        ui,
                        Margin {
                            left: widgets::PAGE_PAD_X,
                            right: widgets::PAGE_PAD_X,
                            top: widgets::PAGE_PAD_Y,
                            bottom: 0,
                        },
                        |ui| self.header(ui),
                    );
                    self.history(ui, &ctx, shared);
                    return;
                }
                ui.push_id(self.section, |ui| {
                    widgets::scroll_pane(
                        ui,
                        Margin::symmetric(widgets::PAGE_PAD_X, widgets::PAGE_PAD_Y),
                        Some(widgets::COLUMN_WIDTH),
                        |ui| {
                            self.header(ui);
                            match self.section {
                                Section::General => self.general(ui, &ctx, shared),
                                Section::Models => self.models(ui, &ctx),
                                Section::Hotkeys => self.hotkeys(ui, shared),
                                Section::Writing => self.writing(ui, shared),
                                Section::Inbox => self.inbox_section(ui, &ctx, shared),
                                Section::Screen => self.screen(ui, &ctx, shared),
                                Section::ReadAloud => self.read_aloud(ui, &ctx, shared),
                                Section::Launcher => self.launcher_page(ui, &ctx, shared),
                                Section::Stats => self.stats_view.show(ui, shared),
                                Section::History => {}
                            }
                        },
                    );
                });
            });

        match self.hotkey_request.take() {
            Some(HotkeyRequest::Cancel) => self.cancel_capture(shared, hotkeys),
            Some(HotkeyRequest::Start(field)) => self.begin_capture(&ctx, field, hotkeys),
            None => {}
        }
        if let Some(model) = self.jump_model.take() {
            if model != self.model_tab {
                self.apply(shared, hotkeys);
                self.stt_key.flush(&ctx);
                self.llm_key.flush(&ctx);
                self.tts_key.flush(&ctx);
                self.model_tab = model;
            }
            next = Some(Section::Models);
        }
        if let Some(section) = self.jump.take() {
            next = Some(section);
        }
        if let Some(section) = next {
            self.select(&ctx, shared, hotkeys, section);
        }
        self.save_keys(&ctx);
        let focused = ctx.memory(|m| m.focused().is_some());
        let edited = self.draft.clone().trimmed() != self.config;
        if std::mem::take(&mut self.commit) || (!focused && !self.volume_dragging && edited) {
            self.apply(shared, hotkeys);
        }
        if let Some(voice_override) = self.try_voice.take() {
            match voice_override {
                Some(voice) => {
                    self.previewing_voice = Some(voice.clone());
                    shared.send(Command::ReadWithVoice {
                        text: voice::SAMPLE_TEXT.into(),
                        voice,
                    });
                }
                None => {
                    self.previewing_voice = None;
                    shared.send(Command::Read(voice::SAMPLE_TEXT.into()));
                }
            }
        }
    }

    /// The settings in effect.
    pub fn applied(&self) -> &Config {
        &self.config
    }

    /// Applies edits made outside the Settings window (the Read aloud window's
    /// voice and speed).
    pub fn apply_now(&mut self, shared: &Shared, hotkeys: &mut Option<Hotkeys>) {
        self.apply(shared, hotkeys);
    }

    fn header(&mut self, ui: &mut Ui) {
        if let Some(error) = &self.load_error {
            ui.add(egui::Label::new(RichText::new(error).color(ERROR)).wrap());
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(self.section.title()).size(20.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(error) = &self.feedback.error {
                    ui.add(egui::Label::new(RichText::new(error).small().color(ERROR)).wrap());
                } else if let Some(at) = self.feedback.saved_at {
                    let elapsed = at.elapsed();
                    if elapsed < SAVED_SHOWN {
                        ui.label(RichText::new("Saved").small().color(theme::muted(ui)));
                        ui.ctx().request_repaint_after(SAVED_SHOWN - elapsed);
                    } else {
                        self.feedback.saved_at = None;
                    }
                }
            });
        });
        ui.add(
            egui::Label::new(RichText::new(self.section.description()).color(theme::muted(ui)))
                .wrap(),
        );
        ui.add_space(16.0);
    }

    /// Starts keychain writes for keys the user finished typing.
    fn save_keys(&mut self, ctx: &egui::Context) {
        let focused = ctx.memory(|m| m.focused().is_some());
        if !focused {
            self.stt_key.flush(ctx);
            self.llm_key.flush(ctx);
            self.tts_key.flush(ctx);
        }
    }

    // Reuse(ui, hotkey): the one hotkey editor row, used on every page that shows a hotkey
    /// A hotkey as keycaps with Change (recording in place) and, for an optional
    /// hotkey, a clear button; its problem or recording hint goes underneath.
    fn hotkey_row(&mut self, rows: &mut Rows<'_>, role: Role, label: &str, sub: Option<&str>) {
        let field = Field::hotkey(role);
        let capturing = self.capture.as_ref().is_some_and(|(f, _)| *f == field);
        let busy = self.capture.is_some();
        let text = self.hotkey_text(field).clone();
        let mut on = self.draft.hotkeys.is_on(role);
        let available = self.hotkeys_available;
        let mut request = None;
        let mut toggled = false;
        rows.row(label, sub, |ui| {
            toggled = ui
                .add_enabled_ui(!capturing, |ui| widgets::switch(ui, &mut on))
                .inner;
            let button = if capturing { "Cancel" } else { "Change" };
            let enabled = capturing || (available && on && !busy);
            if ui.add_enabled(enabled, egui::Button::new(button)).clicked() {
                request = Some(if capturing {
                    HotkeyRequest::Cancel
                } else {
                    HotkeyRequest::Start(field)
                });
            }
            if capturing {
                let accent = theme::accent(theme::is_dark(ui));
                ui.label(RichText::new("Press keys…").color(accent));
            } else if !text.is_empty() {
                widgets::keycaps(ui, &text, on);
            }
        });
        if request.is_some() {
            self.hotkey_request = request;
        }
        if toggled {
            self.draft.hotkeys.set_on(role, on);
            self.commit = true;
        }
        let own_error = self.capture_error.as_ref().filter(|(f, _)| *f == field);
        if let Some(message) = problem_for(&self.problems, field) {
            rows.note(message, true);
        } else if let Some((_, message)) = own_error {
            rows.note(message, true);
        } else if let Some((_, message)) = self
            .hotkey_errors
            .iter()
            .find(|(r, _)| *r == role)
            .filter(|_| on)
        {
            rows.note(message, true);
        } else if capturing {
            rows.note_with(|ui| {
                widgets::hint_wrapped(
                    ui,
                    &[
                        HintPart::Text("Hold the modifiers, press one key, then release."),
                        HintPart::Keys(&["Esc"]),
                        HintPart::Text("cancels."),
                    ],
                );
            });
        }
    }

    // ------------------------------------------------------------ sections

    fn general(&mut self, ui: &mut Ui, ctx: &egui::Context, shared: &Arc<Shared>) {
        widgets::group(ui, Some("App"), |rows| {
            rows.row(
                "Appearance",
                Some("Applied live across every window, the Launcher, and the status pill."),
                |ui| {
                    let options = widgets::options(&[
                        (AppTheme::System, "Follow system"),
                        (AppTheme::Light, "Light"),
                        (AppTheme::Dark, "Dark"),
                        (AppTheme::DeadDark, "Dead dark"),
                    ]);
                    if widgets::choice(ui, "app-theme", &mut self.draft.app.theme, &options) {
                        theme::set_preference(ctx, self.draft.app.theme);
                        self.commit = true;
                    }
                },
            );
            rows.row(
                "Start at login",
                Some("Starts in the tray, without opening this window."),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.app.autostart) {
                        self.commit = true;
                    }
                },
            );
        });
        self.output_group(ui);
        let settings_dir = config::config_path().and_then(|p| p.parent().map(Path::to_path_buf));
        let data_dir = config::data_dir();
        // macOS keeps both in one Application Support folder: one row then.
        let folders = if settings_dir == data_dir {
            vec![("Settings, history, and stats", settings_dir)]
        } else {
            vec![("Settings", settings_dir), ("History and stats", data_dir)]
        };
        widgets::group(ui, Some("Files"), |rows| {
            for (label, dir) in folders {
                let Some(dir) = dir else { continue };
                let exists = dir.is_dir();
                let full = dir.display().to_string();
                let shown = home_relative(&dir);
                rows.row_with(
                    true,
                    |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(label);
                            let sub = if exists {
                                shown.clone()
                            } else {
                                format!("{shown} (created on first use)")
                            };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(sub).small().color(theme::muted(ui)),
                                )
                                .truncate()
                                .selectable(true),
                            )
                            .on_hover_text(&full);
                        });
                    },
                    |ui| {
                        if ui
                            .add_enabled(exists, egui::Button::new("Open folder"))
                            .clicked()
                            && let Err(e) = folder::open(&dir)
                        {
                            self.feedback.failed(e);
                        }
                    },
                );
            }
        });
        if let Some(error) = &self.keychain_error {
            widgets::error(ui, error);
        }
        if let Some(error) = shared.status().last_error {
            ui.add_space(4.0);
            widgets::error(ui, &format!("Last problem: {error}"));
        }
    }

    fn models(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let all_busy =
            self.stt_test.running() && self.llm_test.running() && self.tts_test.running();
        let mut test_all = false;
        let mut next_model = None;
        widgets::group_with_header(
            ui,
            "Connected models",
            |ui| {
                test_all = ui
                    .add_enabled_ui(!all_busy, |ui| widgets::quiet_button(ui, "Test all"))
                    .inner;
            },
            |rows| {
                for kind in ModelKind::ALL {
                    let selected = self.model_tab == kind;
                    let (busy, result, model_name) = match kind {
                        ModelKind::Speech => (
                            self.stt_test.running(),
                            self.stt_result.as_ref(),
                            self.draft.stt.model.as_str(),
                        ),
                        ModelKind::Chat => (
                            self.llm_test.running(),
                            self.llm_result.as_ref(),
                            self.draft.llm.model.as_str(),
                        ),
                        ModelKind::Voice => (
                            self.tts_test.running(),
                            self.tts_result.as_ref(),
                            self.draft.tts.model.as_str(),
                        ),
                    };
                    let (tone, summary) = connection_summary(busy, result);
                    let tooltip = match result {
                        Some(Err(err)) if !busy => format!("{summary}: {err}"),
                        _ => summary,
                    };
                    let (shown_model, is_placeholder) = model_display_label(kind, model_name);
                    let id = match kind {
                        ModelKind::Speech => "model-row-speech",
                        ModelKind::Chat => "model-row-chat",
                        ModelKind::Voice => "model-row-voice",
                    };
                    if rows.selectable_row(id, kind.title(), kind.purpose(), selected, |ui| {
                        if busy {
                            ui.add(egui::Spinner::new().size(12.0));
                        } else {
                            let (rect, resp) = ui
                                .allocate_exact_size(egui::Vec2::splat(8.0), egui::Sense::hover());
                            ui.painter()
                                .circle_filled(rect.center(), 4.0, tone.color(ui));
                            resp.on_hover_text(&tooltip);
                        }
                        let color = if is_placeholder {
                            theme::muted(ui)
                        } else {
                            ui.visuals().text_color()
                        };
                        ui.add_sized(
                            [180.0, theme::CONTROL_HEIGHT],
                            egui::Label::new(RichText::new(&shown_model).small().color(color))
                                .truncate(),
                        )
                        .on_hover_text(&shown_model);
                    }) {
                        next_model = Some(kind);
                    }
                }
            },
        );
        if test_all {
            if !self.stt_test.running() {
                self.start_stt_test(ctx);
            }
            if !self.llm_test.running() {
                self.start_llm_test(ctx);
            }
            if !self.tts_test.running() {
                self.start_tts_test(ctx);
            }
        }
        if let Some(kind) = next_model {
            self.jump_model = Some(kind);
        }

        match self.model_tab {
            ModelKind::Speech => self.stt_server(ui, ctx),
            ModelKind::Chat => self.llm_server(ui, ctx),
            ModelKind::Voice => self.tts_server(ui, ctx),
        }
    }

    fn start_stt_test(&mut self, ctx: &egui::Context) {
        let target = self.stt_target();
        self.stt_result = None;
        self.stt_test.spawn(ctx, move || {
            stt::test(&target.stt_server(target.key().as_deref()))
        });
    }

    fn start_llm_test(&mut self, ctx: &egui::Context) {
        let target = self.llm_target();
        self.llm_result = None;
        self.llm_test.spawn(ctx, move || {
            llm::test(&target.llm_server(target.key().as_deref()))
        });
    }

    fn stt_server(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let mut fetch = self.stt_models.wants_auto_fetch(&self.config, &self.draft);
        widgets::group(ui, Some("Speech-to-text server"), |rows| {
            let problem = problem_for(&self.problems, Field::SttUrl);
            rows.row("Server URL", None, |ui| {
                self.commit |= widgets::text(ui, &mut self.draft.stt.base_url, problem.is_some());
            });
            if let Some(problem) = problem {
                rows.note(problem, true);
            }
            let problem = problem_for(&self.problems, Field::SttModel);
            self.commit |= model_row(
                rows,
                "stt-model",
                &mut self.draft.stt.model,
                &mut self.stt_models,
                &mut fetch,
            );
            if let Some(problem) = problem {
                rows.note(problem, true);
            } else {
                self.stt_models.note(rows, &self.draft.stt.model);
            }
            rows.note(
                "Any server with an OpenAI-style /audio/transcriptions endpoint, such as Whisper.",
                false,
            );
        });
        if fetch {
            let target = self.stt_target();
            let source = self.stt_models.source(&self.draft);
            self.stt_models.fetch(ctx, source, move || {
                stt::list_models(&target.stt_server(target.key().as_deref())).map(Listing::models)
            });
        }
        let shared_note = shared_server_note(
            self.draft.llm_shares_stt_server(),
            self.draft.tts.same_server,
        );
        let action = widgets::group(ui, Some("Authentication"), |rows| {
            let action = key_row(rows, &mut self.stt_key);
            if let Some(note) = shared_note {
                rows.note(note, false);
            }
            action
        });
        self.key_action(ctx, Account::Stt, action);
        let busy = self.stt_test.running();
        let mut test = false;
        widgets::group(ui, Some("Connection"), |rows| {
            test = connection_row(rows, busy, self.stt_result.as_ref());
        });
        if test {
            self.start_stt_test(ctx);
        }
    }

    fn llm_server(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let mut fetch = self.llm_models.wants_auto_fetch(&self.config, &self.draft);
        let shares = self.draft.llm_shares_stt_server();
        widgets::group(ui, Some("Language & vision server"), |rows| {
            rows.row("API style", None, |ui| {
                let options = widgets::options(&[
                    (LlmApi::Openai, "OpenAI-compatible"),
                    (LlmApi::Anthropic, "Anthropic (Claude)"),
                ]);
                if widgets::choice(ui, "llm-api", &mut self.draft.llm.api, &options) {
                    self.commit = true;
                }
            });
            if self.draft.llm.api == LlmApi::Openai {
                rows.row(
                    "Same server as speech",
                    Some("Uses the speech server's URL and API key."),
                    |ui| {
                        if widgets::switch(ui, &mut self.draft.llm.same_server) {
                            self.commit = true;
                            self.llm_result = None;
                        }
                    },
                );
            }
            if shares {
                rows.row("Server URL", None, |ui| {
                    let url = self.draft.stt.base_url.trim();
                    ui.add(egui::Label::new(RichText::new(url).color(theme::muted(ui))).truncate())
                        .on_hover_text(url);
                });
            } else {
                let problem = problem_for(&self.problems, Field::LlmUrl);
                rows.row("Server URL", None, |ui| {
                    self.commit |=
                        widgets::text(ui, &mut self.draft.llm.base_url, problem.is_some());
                });
                if let Some(problem) = problem {
                    rows.note(problem, true);
                }
            }
            self.commit |= model_row(
                rows,
                "llm-model",
                &mut self.draft.llm.model,
                &mut self.llm_models,
                &mut fetch,
            );
            self.llm_models.note(rows, &self.draft.llm.model);
            rows.note(
                "Pick a vision-capable model to read screenshots and images.",
                false,
            );
        });
        if fetch {
            let target = self.llm_target();
            let source = self.llm_models.source(&self.draft);
            self.llm_models.fetch(ctx, source, move || {
                llm::list_models(&target.llm_server(target.key().as_deref())).map(Listing::models)
            });
        }
        if !shares {
            self.llm_key.ensure_loaded(ctx);
            let action = widgets::group(ui, Some("Authentication"), |rows| {
                key_row(rows, &mut self.llm_key)
            });
            self.key_action(ctx, Account::Llm, action);
        }
        let busy = self.llm_test.running();
        let mut test = false;
        widgets::group(ui, Some("Connection"), |rows| {
            test = connection_row(rows, busy, self.llm_result.as_ref());
        });
        if test {
            self.start_llm_test(ctx);
        }
    }

    /// The speech-to-text server as edited, for a background request.
    fn stt_target(&self) -> Target {
        let cfg = self.draft.clone().trimmed();
        Target {
            api: LlmApi::Openai,
            base_url: cfg.stt.base_url,
            model: cfg.stt.model,
            language: cfg.stt.language,
            typed_key: self.stt_key.for_test(),
            account: Account::Stt,
        }
    }

    /// The language model server as edited, following the same-server switch.
    fn llm_target(&self) -> Target {
        let cfg = self.draft.clone().trimmed();
        let (key, account) = if cfg.llm_shares_stt_server() {
            (&self.stt_key, Account::Stt)
        } else {
            (&self.llm_key, Account::Llm)
        };
        Target {
            api: cfg.llm.api,
            base_url: cfg.llm_base_url().to_string(),
            model: cfg.llm.model,
            language: String::new(),
            typed_key: key.for_test(),
            account,
        }
    }

    fn key_action(&mut self, ctx: &egui::Context, account: Account, action: KeyAction) {
        let key = match account {
            Account::Stt => &mut self.stt_key,
            Account::Llm => &mut self.llm_key,
            Account::Tts => &mut self.tts_key,
        };
        match action {
            KeyAction::None => {}
            KeyAction::Save => key.flush(ctx),
            KeyAction::Remove => key.start_save(ctx, None),
        }
    }

    fn writing(&mut self, ui: &mut Ui, shared: &Arc<Shared>) {
        let mut jump_hotkeys = false;
        widgets::group_with_header(
            ui,
            "Dictation",
            |ui| {
                jump_hotkeys |= widgets::quiet_button(ui, "Edit hotkeys");
            },
            |rows| {
                let problem = problem_for(&self.problems, Field::SttLanguage);
                rows.row(
                    "Spoken language",
                    Some("Auto-detect keeps whatever language you speak."),
                    |ui| {
                        let mut options = vec![(LangPick::Auto, "Auto-detect".to_string())];
                        options.extend(
                            LANGUAGES
                                .iter()
                                .map(|(code, name)| (LangPick::Known(code), (*name).to_string())),
                        );
                        options.push((LangPick::Other, "Other…".into()));
                        let mut pick = stt_pick(&self.draft.stt.language, self.stt_language_other);
                        if widgets::choice(ui, "stt-language", &mut pick, &options) {
                            self.stt_language_other = pick == LangPick::Other;
                            match pick {
                                LangPick::Auto => self.draft.stt.language.clear(),
                                LangPick::Known(code) => self.draft.stt.language = code.to_string(),
                                LangPick::Other => {}
                            }
                            self.commit |= pick != LangPick::Other;
                        }
                        if self.stt_language_other {
                            self.commit |= widgets::short_text(
                                ui,
                                &mut self.draft.stt.language,
                                80.0,
                                problem.is_some(),
                            );
                        }
                    },
                );
                if let Some(problem) = problem {
                    rows.note(problem, true);
                } else if self.stt_language_other {
                    rows.note(
                        "A two-letter code such as en. Empty means auto-detect.",
                        false,
                    );
                }
                rows.row(
                    "Longest recording",
                    Some("Recording stops by itself after this long."),
                    |ui| {
                        let options = recording_options(self.draft.recording.max_seconds);
                        if widgets::choice(
                            ui,
                            "max-seconds",
                            &mut self.draft.recording.max_seconds,
                            &options,
                        ) {
                            self.commit = true;
                        }
                    },
                );
                rows.row(
                    "Polish dictation",
                    Some("Runs dictation through the language model before pasting."),
                    |ui| {
                        if widgets::switch(ui, &mut self.draft.polish.enabled) {
                            self.commit = true;
                        }
                    },
                );
            },
        );

        let polish_key = self.config.hotkeys.active(Role::Polish).to_string();
        let voice_edit_key = self.config.hotkeys.active(Role::VoiceEdit).to_string();
        let style_enabled = self.draft.polish.enabled
            || self.draft.hotkeys.is_on(Role::Polish)
            || self.draft.hotkeys.is_on(Role::VoiceEdit);
        widgets::group(ui, Some("Polish & voice edits"), |rows| {
            rows.row_sub(
                "Polish window",
                |ui| {
                    if polish_key.is_empty() {
                        ui.label(
                            RichText::new(
                                "Paste or type text directly to compare before and after.",
                            )
                            .small()
                            .color(theme::muted(ui)),
                        );
                    } else {
                        widgets::hint_wrapped(
                            ui,
                            &[
                                HintPart::Text("Select text and press"),
                                HintPart::Hotkey(&polish_key),
                                HintPart::Text(", or open to paste text directly."),
                            ],
                        );
                    }
                },
                |ui| {
                    if ui.button("Open").clicked() {
                        shared.request_ui(UiRequest::ShowPolish);
                    }
                },
            );
            rows.row_sub(
                "Replace directly on voice edit",
                |ui| {
                    if voice_edit_key.is_empty() {
                        ui.label(
                            RichText::new(
                                "Off: review the diff in Polish first. On: replace selected text directly.",
                            )
                            .small()
                            .color(theme::muted(ui)),
                        );
                    } else {
                        widgets::hint_wrapped(
                            ui,
                            &[
                                HintPart::Text("Select text, press"),
                                HintPart::Hotkey(&voice_edit_key),
                                HintPart::Text(
                                    ", and speak an edit. Off reviews in Polish first; On replaces right away.",
                                ),
                            ],
                        );
                    }
                },
                |ui| {
                    if widgets::switch(ui, &mut self.draft.polish.voice_edit_instant) {
                        self.commit = true;
                    }
                },
            );
            rows.block(|ui| {
                ui.label(RichText::new("Style instructions").color(ui.visuals().text_color()));
                ui.label(
                    RichText::new("Used for both Polish selected text and Polish dictation.")
                        .small()
                        .color(theme::muted(ui)),
                );
                ui.add_space(6.0);
                ui.add_enabled_ui(style_enabled, |ui| {
                    let response = ui.add(
                        egui::TextEdit::multiline(&mut self.draft.polish.prompt)
                            .desired_rows(7)
                            .desired_width(f32::INFINITY),
                    );
                    self.commit |= response.lost_focus();
                    ui.add_space(6.0);
                    if ui.button("Reset to default").clicked() {
                        self.draft.polish.prompt = DEFAULT_POLISH_PROMPT.to_string();
                        self.commit = true;
                    }
                });
            });
        });

        let translate_key = self.config.hotkeys.active(Role::Translate).to_string();
        widgets::group(ui, Some("Translate"), |rows| {
            let problem = problem_for(&self.problems, Field::TranslateTarget);
            rows.row_sub(
                "Target language",
                |ui| {
                    if translate_key.is_empty() {
                        ui.label(
                            RichText::new("Used by Translate and translate quick actions.")
                                .small()
                                .color(theme::muted(ui)),
                        );
                    } else {
                        widgets::hint_wrapped(
                            ui,
                            &[
                                HintPart::Text("Speak in any language with"),
                                HintPart::Hotkey(&translate_key),
                                HintPart::Text("to paste in this language."),
                            ],
                        );
                    }
                },
                |ui| {
                    let mut options: Vec<(LangPick, String)> = LANGUAGES
                        .iter()
                        .map(|(_, name)| (LangPick::Known(name), (*name).to_string()))
                        .collect();
                    options.push((LangPick::Other, "Other…".into()));
                    let mut pick =
                        target_pick(&self.draft.translate.target_language, self.target_other);
                    if widgets::choice(ui, "translate-target", &mut pick, &options) {
                        self.target_other = pick == LangPick::Other;
                        if let LangPick::Known(name) = pick {
                            self.draft.translate.target_language = name.to_string();
                            self.commit = true;
                        }
                    }
                    if self.target_other {
                        self.commit |= widgets::short_text(
                            ui,
                            &mut self.draft.translate.target_language,
                            120.0,
                            problem.is_some(),
                        );
                    }
                },
            );
            if let Some(problem) = problem {
                rows.note(problem, true);
            } else if self.target_other {
                rows.note(
                    "Any language name the model understands, in English.",
                    false,
                );
            }
        });

        if jump_hotkeys {
            self.jump = Some(Section::Hotkeys);
        }
    }

    fn inbox_section(&mut self, ui: &mut Ui, ctx: &egui::Context, shared: &Arc<Shared>) {
        let capture_key = self.config.hotkeys.active(Role::InboxCapture).to_string();
        let open_key = self.config.hotkeys.active(Role::Inbox).to_string();

        widgets::group(ui, Some("Quick actions"), |rows| {
            rows.row_sub(
                "Voice Inbox window",
                |ui| {
                    if open_key.is_empty() {
                        ui.label(
                            RichText::new(
                                "Browse, check off tasks, pin, archive, or digest your captured notes.",
                            )
                            .small()
                            .color(theme::muted(ui)),
                        );
                    } else {
                        widgets::hint_wrapped(
                            ui,
                            &[
                                HintPart::Text("Press"),
                                HintPart::Hotkey(&open_key),
                                HintPart::Text("to toggle the floating Voice Inbox triage window."),
                            ],
                        );
                    }
                },
                |ui| {
                    if ui.button("Open").clicked() {
                        shared.request_ui(UiRequest::OpenInbox(None));
                    }
                },
            );
            rows.row_sub(
                "Capture voice note",
                |ui| {
                    if capture_key.is_empty() {
                        ui.label(
                            RichText::new(
                                "Speak a quick thought from anywhere without leaving your current app.",
                            )
                            .small()
                            .color(theme::muted(ui)),
                        );
                    } else {
                        widgets::hint_wrapped(
                            ui,
                            &[
                                HintPart::Text("Press"),
                                HintPart::Hotkey(&capture_key),
                                HintPart::Text(
                                    "anywhere to capture a voice note without stealing focus.",
                                ),
                            ],
                        );
                    }
                },
                |ui| {
                    if widgets::mic_pill_button(ui, "Speak now", true, false, theme::CONTROL_HEIGHT)
                        .clicked()
                    {
                        shared.send(Command::Toggle(Role::InboxCapture));
                    }
                },
            );
        });

        let inbox_dir = self.draft.inbox_dir();
        let dir_label = inbox_dir
            .as_deref()
            .map(home_relative)
            .unwrap_or_else(|| "Not set".into());
        let dir_exists = inbox_dir.as_deref().is_some_and(Path::is_dir);
        let dir_sub = if dir_exists || inbox_dir.is_none() {
            dir_label.clone()
        } else {
            format!("{dir_label} (created on first note)")
        };

        widgets::group(ui, Some("Markdown folder"), |rows| {
            rows.row_with(
                true,
                |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label("Notes folder");
                        let full = inbox_dir
                            .as_deref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default();
                        ui.add(
                            egui::Label::new(
                                RichText::new(&dir_sub).small().color(theme::muted(ui)),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&full);
                    });
                },
                |ui| {
                    if !self.draft.inbox.dir.trim().is_empty() && ui.button("Reset").clicked() {
                        self.draft.inbox.dir.clear();
                        self.commit = true;
                    }
                    if ui
                        .add_enabled_ui(dir_exists, |ui| {
                            widgets::icon_button_labeled(ui, widgets::Icon::Folder, "Open")
                        })
                        .inner
                        .clicked()
                        && let Some(dir) = &inbox_dir
                        && let Err(e) = folder::open(dir)
                    {
                        self.feedback.failed(e);
                    }
                    if ui
                        .add_enabled_ui(!self.inbox_folder_pick.running(), |ui| {
                            widgets::icon_button_labeled(ui, widgets::Icon::Folder, "Choose…")
                        })
                        .inner
                        .clicked()
                    {
                        self.inbox_folder_pick.spawn(ctx, pick::folder);
                    }
                },
            );
            rows.note(
                "Each note is a plain .md file with YAML frontmatter — point this at an Obsidian vault or Syncthing folder to sync automatically.",
                false,
            );
        });

        widgets::group(ui, Some("AI organization"), |rows| {
            rows.row(
                "Organize voice captures with AI",
                Some("Adds a short title, cleans filler words, turns tasks into - [ ] checkboxes, and tags topics."),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.inbox.organize) {
                        self.commit = true;
                    }
                },
            );
            rows.block(|ui| {
                ui.label(RichText::new("Organization style").color(ui.visuals().text_color()));
                ui.label(
                    RichText::new(
                        "Guides how spoken captures are formatted. Raw transcripts remain tucked inside each note.",
                    )
                    .small()
                    .color(theme::muted(ui)),
                );
                ui.add_space(6.0);
                ui.add_enabled_ui(self.draft.inbox.organize, |ui| {
                    let response = ui.add(
                        egui::TextEdit::multiline(&mut self.draft.inbox.prompt)
                            .desired_rows(4)
                            .desired_width(f32::INFINITY),
                    );
                    self.commit |= response.lost_focus();
                    ui.add_space(6.0);
                    if ui.button("Reset to default").clicked() {
                        self.draft.inbox.prompt = DEFAULT_INBOX_PROMPT.to_string();
                        self.commit = true;
                    }
                });
            });
        });
    }

    fn screen(&mut self, ui: &mut Ui, ctx: &egui::Context, shared: &Arc<Shared>) {
        let mut jump_hotkeys = false;
        let ask = self.config.hotkeys.active(Role::Ask).to_string();
        let image_area = self.config.hotkeys.active(Role::Image).to_string();
        let image_full = self.config.hotkeys.active(Role::ImageFull).to_string();
        let shot_area = self.config.hotkeys.active(Role::ScreenshotArea).to_string();
        let shot_full = self.config.hotkeys.active(Role::ScreenshotFull).to_string();
        widgets::group_with_header(
            ui,
            "Read screen with AI",
            |ui| {
                jump_hotkeys |= widgets::quiet_button(ui, "Edit hotkeys");
            },
            |rows| {
                rows.row_sub(
                    "Read now",
                    |ui| {
                        widgets::shortcut_pair_hint(
                            ui,
                            &image_area,
                            &image_full,
                            "Uses your language model (must support vision).",
                        );
                    },
                    |ui| {
                        if ui.button("Full screen").clicked() {
                            shared.send(Command::Toggle(Role::ImageFull));
                        }
                        if ui.button("Area").clicked() {
                            shared.send(Command::Toggle(Role::Image));
                        }
                    },
                );
                rows.row(
                    "Copy text automatically",
                    Some("Text and tables read from an image go straight to the clipboard."),
                    |ui| {
                        if widgets::switch(ui, &mut self.draft.image.auto_copy) {
                            self.commit = true;
                        }
                    },
                );
                rows.row_sub(
                    "Image window",
                    |ui| {
                        if ask.is_empty() {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text("Paste"),
                                    HintPart::Keys(&[super::CMD_LABEL, "V"]),
                                    HintPart::Text(", drop, or open a picture."),
                                ],
                            );
                        } else {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text("Paste"),
                                    HintPart::Keys(&[super::CMD_LABEL, "V"]),
                                    HintPart::Text(", drop, or open a picture;"),
                                    HintPart::Hotkey(&ask),
                                    HintPart::Text("asks about it by voice."),
                                ],
                            );
                        }
                    },
                    |ui| {
                        if ui.button("Open").clicked() {
                            shared.request_ui(UiRequest::ShowImage);
                        }
                    },
                );
            },
        );

        let after_options = widgets::options(&[
            (AfterScreenshot::Nothing, "Do nothing"),
            (AfterScreenshot::OpenFile, "Open screenshot"),
            (AfterScreenshot::OpenFolder, "Open folder"),
        ]);
        let save_dir = self.draft.screenshot_save_dir();
        let dir_label = save_dir
            .as_deref()
            .map(home_relative)
            .unwrap_or_else(|| "Not set".into());
        let dir_exists = save_dir.as_deref().is_some_and(Path::is_dir);
        let dir_sub = if dir_exists || save_dir.is_none() {
            dir_label.clone()
        } else {
            format!("{dir_label} (created on first screenshot)")
        };

        widgets::group(ui, Some("Screenshots"), |rows| {
            rows.row_sub(
                "Take a screenshot now",
                |ui| {
                    widgets::shortcut_pair_hint(
                        ui,
                        &shot_area,
                        &shot_full,
                        "Capture directly without sending to an AI model.",
                    );
                },
                |ui| {
                    if ui.button("Full screen").clicked() {
                        shared.send(Command::Toggle(Role::ScreenshotFull));
                    }
                    if ui.button("Area").clicked() {
                        shared.send(Command::Toggle(Role::ScreenshotArea));
                    }
                },
            );
            rows.row(
                "Copy to clipboard",
                Some("Puts the screenshot on the clipboard right away."),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.screenshot.copy_to_clipboard) {
                        self.commit = true;
                    }
                },
            );
            rows.row(
                "Save to file",
                Some("Writes each screenshot as a PNG file."),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.screenshot.save_to_file) {
                        self.commit = true;
                    }
                },
            );
            if !self.draft.screenshot.copy_to_clipboard && !self.draft.screenshot.save_to_file {
                rows.note(
                    "With both switched off, screenshots still copy to the clipboard.",
                    false,
                );
            }
            if self.draft.screenshot.save_to_file {
                rows.row_with(
                    true,
                    |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label("Save folder");
                            let full = save_dir
                                .as_deref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_default();
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&dir_sub).small().color(theme::muted(ui)),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&full);
                        });
                    },
                    |ui| {
                        if ui
                            .add_enabled_ui(dir_exists, |ui| {
                                widgets::icon_button_labeled(ui, widgets::Icon::Folder, "Open")
                            })
                            .inner
                            .clicked()
                            && let Some(dir) = &save_dir
                            && let Err(e) = folder::open(dir)
                        {
                            self.feedback.failed(e);
                        }
                        if ui
                            .add_enabled_ui(!self.folder_pick.running(), |ui| {
                                widgets::icon_button_labeled(ui, widgets::Icon::Folder, "Choose…")
                            })
                            .inner
                            .clicked()
                        {
                            self.folder_pick.spawn(ctx, pick::folder);
                        }
                    },
                );
                rows.row(
                    "After saving",
                    Some("The status pill also offers Open and Folder briefly after each shot."),
                    |ui| {
                        if widgets::choice(
                            ui,
                            "screenshot-after-save",
                            &mut self.draft.screenshot.after_save,
                            &after_options,
                        ) {
                            self.commit = true;
                        }
                    },
                );
                if self.draft.screenshot.after_save == AfterScreenshot::OpenFolder {
                    rows.row(
                        "Only if not already open",
                        Some("Skips opening a new window when that folder is already open."),
                        |ui| {
                            if widgets::switch(
                                ui,
                                &mut self.draft.screenshot.open_folder_only_if_closed,
                            ) {
                                self.commit = true;
                            }
                        },
                    );
                    if self.draft.screenshot.open_folder_only_if_closed {
                        rows.row(
                            "Bring to front",
                            Some("Raises the existing window when the folder is already open."),
                            |ui| {
                                if widgets::switch(
                                    ui,
                                    &mut self.draft.screenshot.bring_folder_to_front,
                                ) {
                                    self.commit = true;
                                }
                            },
                        );
                    }
                }
            }
        });

        if jump_hotkeys {
            self.jump = Some(Section::Hotkeys);
        }
    }

    fn launcher_page(&mut self, ui: &mut Ui, ctx: &egui::Context, shared: &Arc<Shared>) {
        let mut jump_hotkeys = false;
        let launcher_key = self.config.hotkeys.active(Role::Launcher).to_string();
        let app_count_sub = match crate::launcher::indexed_app_count() {
            Some(n) => format!("{n} applications indexed in memory for instant search."),
            None => "Indexing installed desktop applications…".to_string(),
        };

        widgets::group_with_header(
            ui,
            "Launcher",
            |ui| {
                jump_hotkeys |= widgets::quiet_button(ui, "Edit hotkeys");
            },
            |rows| {
                rows.row_sub(
                    "Launcher bar",
                    |ui| {
                        if launcher_key.is_empty() {
                            ui.label(
                                RichText::new(
                                    "Search installed apps, running windows, system commands, and AI.",
                                )
                                .small()
                                .color(theme::muted(ui)),
                            );
                        } else {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text("Press"),
                                    HintPart::Hotkey(&launcher_key),
                                    HintPart::Text("anywhere to open the quick launcher bar."),
                                ],
                            );
                        }
                    },
                    |ui| {
                        if ui.button("Open").clicked() {
                            shared.request_ui(UiRequest::ToggleLauncher);
                        }
                    },
                );
                rows.row("Installed apps", Some(&app_count_sub), |ui| {
                    if widgets::icon_button_labeled(ui, widgets::Icon::Refresh, "Rescan").clicked()
                    {
                        let wake = ctx.clone();
                        crate::launcher::rescan_index_async(move || wake.request_repaint());
                    }
                });
                rows.row_sub(
                    "Ask AI from launcher",
                    |ui| {
                        widgets::hint_wrapped(
                            ui,
                            &[
                                HintPart::Text("Type"),
                                HintPart::Keys(&["?"]),
                                HintPart::Text(
                                    "followed by a question, or pick the bottom Ask AI row.",
                                ),
                            ],
                        );
                    },
                    |ui| {
                        if widgets::switch(ui, &mut self.draft.launcher.allow_ai) {
                            self.commit = true;
                        }
                    },
                );
            },
        );

        let voice_key = self.config.hotkeys.active(Role::VoiceCommand).to_string();
        widgets::group(ui, Some("Voice commands"), |rows| {
            rows.row_sub(
                "Speak a command",
                |ui| {
                    if voice_key.is_empty() {
                        ui.label(
                            RichText::new(
                                "Say commands like \"start Firefox\", \"set volume to 50%\", or \"mute\".",
                            )
                            .small()
                            .color(theme::muted(ui)),
                        );
                    } else {
                        widgets::hint_wrapped(
                            ui,
                            &[
                                HintPart::Text("Press"),
                                HintPart::Hotkey(&voice_key),
                                HintPart::Text(
                                    "and speak a command (e.g. \"start Firefox\", \"lower volume by 10%\").",
                                ),
                            ],
                        );
                    }
                },
                |ui| {
                    if widgets::mic_pill_button(ui, "Listen now", true, false, theme::CONTROL_HEIGHT)
                        .clicked()
                    {
                        shared.send(Command::Toggle(Role::VoiceCommand));
                    }
                },
            );
            rows.row(
                "AI fallback for natural phrasing",
                Some(
                    "When local matching does not recognize a phrase literally, ask your language model to pick one allowlisted action.",
                ),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.launcher.ai_routing) {
                        self.commit = true;
                    }
                },
            );
            let step_problem = problem_for(&self.problems, Field::LauncherVolumeStep);
            rows.row(
                "Default volume step",
                Some("Used when raising or lowering volume without naming a percentage."),
                |ui| {
                    let options = volume_step_options(self.draft.launcher.volume_step);
                    if widgets::choice(
                        ui,
                        "launcher-volume-step",
                        &mut self.draft.launcher.volume_step,
                        &options,
                    ) {
                        self.commit = true;
                    }
                },
            );
            if let Some(problem) = step_problem {
                rows.note(problem, true);
            }
        });

        widgets::group(ui, Some("Allowed OS tools"), |rows| {
            rows.row(
                "Launch and switch apps",
                Some("Start installed applications and focus open windows."),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.launcher.allow_apps) {
                        self.commit = true;
                    }
                },
            );
            rows.row_sub(
                "Close running apps",
                |ui| {
                    widgets::hint_wrapped(
                        ui,
                        &[
                            HintPart::Text(
                                "Gracefully close open application windows via voice or",
                            ),
                            HintPart::Keys(&["Tab"]),
                            HintPart::Text("."),
                        ],
                    );
                },
                |ui| {
                    if widgets::switch(ui, &mut self.draft.launcher.allow_close_apps) {
                        self.commit = true;
                    }
                },
            );
            rows.row(
                "Volume and mute",
                Some("Set volume percentage, raise or lower volume, and mute audio."),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.launcher.allow_volume) {
                        self.commit = true;
                    }
                },
            );
            rows.row(
                "Lock screen",
                Some("Lock the desktop session immediately without a confirmation prompt."),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.launcher.allow_lock_screen) {
                        self.commit = true;
                    }
                },
            );
            rows.row(
                "Power and session actions",
                Some("Sleep, Restart, Shut down, and Log out. Always asks for confirmation first."),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.launcher.allow_power_actions) {
                        self.commit = true;
                    }
                },
            );
        });

        if jump_hotkeys {
            self.jump = Some(Section::Hotkeys);
        }
    }

    fn hotkeys(&mut self, ui: &mut Ui, shared: &Arc<Shared>) {
        if !self.hotkeys_available {
            widgets::error(ui, "Global hotkeys are unavailable in this session.");
            ui.add_space(4.0);
        }
        widgets::group(ui, Some("Quick reference"), |rows| {
            let key = self.config.hotkeys.active(Role::Shortcuts).to_string();
            rows.row_sub(
                "Shortcuts cheat sheet",
                |ui| {
                    if key.is_empty() {
                        ui.label(
                            RichText::new(
                                "Open a floating cheat sheet of all your configured shortcuts.",
                            )
                            .small()
                            .color(theme::muted(ui)),
                        );
                    } else {
                        widgets::hint_wrapped(
                            ui,
                            &[
                                HintPart::Text("Press"),
                                HintPart::Hotkey(&key),
                                HintPart::Text(
                                    "anytime to glance at all your configured shortcuts.",
                                ),
                            ],
                        );
                    }
                },
                |ui| {
                    if ui.button("Open").clicked() {
                        shared.request_ui(UiRequest::ToggleShortcuts);
                    }
                },
            );
        });
        for (title, roles) in HOTKEY_GROUPS {
            widgets::group(ui, Some(title), |rows| {
                for &role in *roles {
                    self.hotkey_row(rows, role, role.label(), None);
                }
            });
        }
        widgets::group(ui, Some("Behavior"), |rows| {
            rows.row("Mode", Some(mode_help(self.draft.hotkeys.mode)), |ui| {
                let options = widgets::options(&[
                    (HotkeyMode::Auto, "Auto"),
                    (HotkeyMode::Toggle, "Toggle"),
                    (HotkeyMode::Hold, "Hold"),
                ]);
                if widgets::choice(ui, "hotkey-mode", &mut self.draft.hotkeys.mode, &options) {
                    self.commit = true;
                }
            });
        });
    }

    fn begin_capture(&mut self, ctx: &egui::Context, field: Field, hotkeys: &mut Option<Hotkeys>) {
        let Some(hotkeys) = hotkeys else { return };
        hotkeys.suspend();
        let wake = ctx.clone();
        self.capture = Some((field, Capture::start(move || wake.request_repaint())));
        self.capture_error = None;
    }

    fn output_group(&mut self, ui: &mut Ui) {
        let pastes = self.draft.output.method == OutputMethod::Paste;
        widgets::group(ui, Some("Output"), |rows| {
            let sub = match self.draft.output.method {
                OutputMethod::Paste => "Fast. Uses the clipboard and the paste shortcut.",
                OutputMethod::Type => "Slower, but leaves the clipboard alone.",
                OutputMethod::Clipboard => "Nothing is pasted; press paste yourself.",
            };
            rows.row("Method", Some(sub), |ui| {
                let options = widgets::options(&[
                    (OutputMethod::Paste, "Paste at the cursor"),
                    (OutputMethod::Type, "Type the characters"),
                    (OutputMethod::Clipboard, "Copy to the clipboard only"),
                ]);
                if widgets::choice(ui, "output-method", &mut self.draft.output.method, &options) {
                    self.commit = true;
                }
            });
            if !cfg!(target_os = "macos") {
                rows.row(
                    "Paste shortcut",
                    Some("Automatic uses each terminal's own paste keys."),
                    |ui| {
                        ui.add_enabled_ui(pastes, |ui| {
                            let options = widgets::options(&[
                                (PasteShortcut::Auto, "Automatic"),
                                (PasteShortcut::CtrlV, "Always Ctrl+V"),
                                (PasteShortcut::CtrlShiftV, "Always Ctrl+Shift+V"),
                            ]);
                            if widgets::choice(
                                ui,
                                "output-shortcut",
                                &mut self.draft.output.paste_shortcut,
                                &options,
                            ) {
                                self.commit = true;
                            }
                        });
                    },
                );
            }
            rows.row(
                "Restore clipboard",
                Some("Puts back your previous clipboard text after pasting."),
                |ui| {
                    ui.add_enabled_ui(pastes, |ui| {
                        if widgets::switch(ui, &mut self.draft.output.restore_clipboard) {
                            self.commit = true;
                        }
                    });
                },
            );
        });
    }

    fn history(&mut self, ui: &mut Ui, ctx: &egui::Context, shared: &Shared) {
        let dictation = self.config.hotkeys.active(Role::Dictation);
        let changes = self.history.show(ui, &self.draft.history, dictation);
        if let Some(enabled) = changes.enabled {
            self.draft.history.enabled = enabled;
            self.commit = true;
            if enabled {
                self.history.reload(ctx);
            } else {
                self.history.release();
            }
        }
        if let Some(limit) = changes.max_entries {
            self.draft.history.max_entries = limit;
            self.commit = true;
        }
        if let Some(picture) = changes.reopen_image {
            shared.send(Command::ImageOpen(picture));
        }
        if let Some((original, polished)) = changes.reopen_polish {
            shared.send(Command::PolishOpen { original, polished });
        }
        if let Some(note_id) = changes.reopen_inbox {
            shared.request_ui(UiRequest::OpenInbox(Some(note_id)));
        }
    }
}

const HOTKEY_GROUPS: &[(&str, &[Role])] = &[
    ("Launcher", &[Role::Launcher, Role::VoiceCommand]),
    ("Voice", &[Role::Dictation, Role::Translate, Role::Ask]),
    (
        "Selected text",
        &[Role::Polish, Role::VoiceEdit, Role::ReadAloud],
    ),
    ("Voice Inbox", &[Role::InboxCapture, Role::Inbox]),
    ("Read screen (AI)", &[Role::ImageFull, Role::Image]),
    ("Screenshots", &[Role::ScreenshotFull, Role::ScreenshotArea]),
    ("Audio files", &[Role::Transcribe]),
    ("App", &[Role::Settings, Role::Shortcuts]),
];

/// Display name and placeholder flag for one connected model row.
fn model_display_label(kind: ModelKind, model: &str) -> (String, bool) {
    let model = model.trim();
    if !model.is_empty() {
        return (model.to_string(), false);
    }
    let placeholder = match kind {
        ModelKind::Voice => "Auto from server",
        ModelKind::Speech | ModelKind::Chat => "Not set",
    };
    (placeholder.to_string(), true)
}

/// Shared-server note shown under the speech server's authentication row.
fn shared_server_note(llm_shares: bool, tts_shares: bool) -> Option<&'static str> {
    match (llm_shares, tts_shares) {
        (true, true) => Some("Language and voice models share this server and key."),
        (true, false) => Some("The language model shares this server and key."),
        (false, true) => Some("The voice model shares this server and key."),
        (false, false) => None,
    }
}

fn mode_help(mode: HotkeyMode) -> &'static str {
    match mode {
        HotkeyMode::Auto => "Tap to start and stop, or hold to talk.",
        HotkeyMode::Toggle => "Press once to start, again to stop.",
        HotkeyMode::Hold => "Record only while the key is held down.",
    }
}

/// The logo beside the app name and a live status line, at the top of the
/// sidebar.
fn sidebar_header(ui: &mut Ui, status: &crate::engine::Status) {
    let (label, tone) = status_summary(
        &status.phase,
        status
            .notice
            .as_ref()
            .is_some_and(|n| matches!(n.kind, NoticeKind::Error) && notice_is_fresh(n)),
        status.reading.is_some(),
    );
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        widgets::logo(ui, 36.0);
        ui.add_space(2.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(RichText::new(display_name!()).size(15.0).strong());
            ui.horizontal(|ui| {
                widgets::status_dot(ui, tone.color(ui));
                ui.label(RichText::new(label).small().color(theme::muted(ui)));
            });
        });
    });
}

/// `path` with the home folder written as `~`, for display.
fn home_relative(path: &Path) -> String {
    directories::BaseDirs::new()
        .and_then(|dirs| {
            path.strip_prefix(dirs.home_dir())
                .ok()
                .map(|rest| format!("~/{}", rest.display()))
        })
        .unwrap_or_else(|| path.display().to_string())
}

/// The sidebar's status words and dot tone for the engine phase.
fn status_summary(phase: &Phase, error: bool, reading: bool) -> (&'static str, Tone) {
    match phase {
        Phase::Recording { .. } => ("Recording", Tone::Bad),
        Phase::Capturing { .. }
        | Phase::Uploading { .. }
        | Phase::Transcribing { .. }
        | Phase::Working { .. } => ("Working", Tone::Busy),
        Phase::Idle if error => ("Error", Tone::Bad),
        Phase::Idle if reading => ("Reading aloud", Tone::Busy),
        Phase::Idle => ("Ready", Tone::Good),
    }
}

/// The dot tone and words of a connection test.
fn connection_summary(busy: bool, result: Option<&Outcome>) -> (Tone, String) {
    if busy {
        return (Tone::Busy, "Testing…".into());
    }
    match result {
        Some(Ok(message)) => (Tone::Good, message.clone()),
        Some(Err(_)) => (Tone::Bad, "Connection failed".into()),
        None => (Tone::Idle, "Not tested".into()),
    }
}

/// A status row (dot and words, Test on the right); returns true when Test was clicked.
fn connection_row(rows: &mut Rows<'_>, busy: bool, result: Option<&Outcome>) -> bool {
    let (tone, text) = connection_summary(busy, result);
    let mut clicked = false;
    rows.row_with(
        false,
        |ui| {
            if busy {
                ui.add(egui::Spinner::new().size(12.0));
            } else {
                widgets::status_dot(ui, tone.color(ui));
            }
            ui.add(egui::Label::new(text).truncate());
        },
        |ui| {
            clicked = ui
                .add_enabled(!busy, egui::Button::new("Test connection"))
                .clicked();
        },
    );
    if let (false, Some(Err(message))) = (busy, result) {
        rows.note(message, true);
    }
    clicked
}

/// The API key row: password field, Show, and Remove when a key is saved.
fn key_row(rows: &mut Rows<'_>, key: &mut KeyField) -> KeyAction {
    let mut action = KeyAction::None;
    let sub = match key.stored {
        Some(true) => "Saved in keychain",
        Some(false) => "Optional. Leave empty if the server needs no key.",
        None => "Reading the keychain…",
    };
    rows.row("API key", Some(sub), |ui| {
        if key.stored == Some(true)
            && widgets::icon_danger_button(ui, widgets::Icon::Trash, "Remove").clicked()
        {
            action = KeyAction::Remove;
        }
        if ui.button(if key.shown { "Hide" } else { "Show" }).clicked() {
            key.toggle_shown(ui.ctx());
        }
        let response = ui.add(
            egui::TextEdit::singleline(&mut key.input)
                .password(!key.shown)
                .hint_text(match key.stored {
                    Some(true) => "Type to replace",
                    _ => "",
                })
                .desired_width(150.0),
        );
        if response.lost_focus() && !key.input.trim().is_empty() && !key.is_unedited_reveal() {
            action = KeyAction::Save;
        }
    });
    action
}

/// Maps an `egui::Key` to a token accepted by `hotkeys::parse`.
/// Avoids `egui::Key::symbol_or_name()`, which emits Unicode arrow glyphs (`⏷`, etc.)
/// that the hotkey parser does not accept.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn event_key_token(key: egui::Key) -> Option<&'static str> {
    use egui::Key;
    Some(match key {
        Key::ArrowDown => "Down",
        Key::ArrowLeft => "Left",
        Key::ArrowRight => "Right",
        Key::ArrowUp => "Up",
        Key::Escape => "Escape",
        Key::Tab => "Tab",
        Key::Backspace => "BackSpace",
        Key::Enter => "Return",
        Key::Space => "space",
        Key::Insert => "Insert",
        Key::Delete => "Delete",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "Page_Up",
        Key::PageDown => "Page_Down",
        Key::Comma => ",",
        Key::Minus => "-",
        Key::Period => ".",
        Key::Semicolon => ";",
        Key::Slash => "/",
        Key::Backslash => "\\",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Backtick => "`",
        Key::Quote => "'",
        Key::Equals => "=",
        Key::A => "a",
        Key::B => "b",
        Key::C => "c",
        Key::D => "d",
        Key::E => "e",
        Key::F => "f",
        Key::G => "g",
        Key::H => "h",
        Key::I => "i",
        Key::J => "j",
        Key::K => "k",
        Key::L => "l",
        Key::M => "m",
        Key::N => "n",
        Key::O => "o",
        Key::P => "p",
        Key::Q => "q",
        Key::R => "r",
        Key::S => "s",
        Key::T => "t",
        Key::U => "u",
        Key::V => "v",
        Key::W => "w",
        Key::X => "x",
        Key::Y => "y",
        Key::Z => "z",
        Key::Num0 => "0",
        Key::Num1 => "1",
        Key::Num2 => "2",
        Key::Num3 => "3",
        Key::Num4 => "4",
        Key::Num5 => "5",
        Key::Num6 => "6",
        Key::Num7 => "7",
        Key::Num8 => "8",
        Key::Num9 => "9",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        Key::F13 => "F13",
        Key::F14 => "F14",
        Key::F15 => "F15",
        Key::F16 => "F16",
        Key::F17 => "F17",
        Key::F18 => "F18",
        Key::F19 => "F19",
        Key::F20 => "F20",
        _ => return None,
    })
}

/// True for standalone modifier/lock keys that egui 0.38 emits as `Event::Key`
/// presses while the user is holding modifiers before pressing the main key.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn is_modifier_key(key: egui::Key) -> bool {
    matches!(
        key,
        egui::Key::ShiftLeft
            | egui::Key::ShiftRight
            | egui::Key::ControlLeft
            | egui::Key::ControlRight
            | egui::Key::AltLeft
            | egui::Key::AltRight
            | egui::Key::SuperLeft
            | egui::Key::SuperRight
            | egui::Key::CapsLock
            | egui::Key::NumLock
            | egui::Key::ScrollLock
            | egui::Key::Fn
    )
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn event_capture_outcome(
    key: egui::Key,
    physical_key: Option<egui::Key>,
    modifiers: egui::Modifiers,
) -> Option<CaptureOutcome> {
    if is_modifier_key(key) || physical_key.is_some_and(is_modifier_key) {
        return None;
    }
    if !modifiers.any() && (physical_key == Some(egui::Key::Escape) || key == egui::Key::Escape) {
        return Some(CaptureOutcome::Cancelled);
    }
    // Prefer the unshifted physical key: on macOS, Shift+/ reports logical
    // Questionmark and Option+P composes π, whereas global-hotkey registers
    // physical virtual keycodes; the same avoids shifted punctuation mismatches
    // on Windows.
    let Some(token) = physical_key
        .and_then(event_key_token)
        .or_else(|| event_key_token(key))
    else {
        let os = if cfg!(target_os = "macos") {
            "macOS"
        } else {
            "Windows"
        };
        return Some(CaptureOutcome::Failed(format!(
            "{}: this key cannot be used as a hotkey on {os}",
            key.name()
        )));
    };
    let mut parts = Vec::new();
    if modifiers.ctrl {
        parts.push("Ctrl");
    }
    if modifiers.alt {
        parts.push("Alt");
    }
    if modifiers.shift {
        parts.push("Shift");
    }
    // On Windows, `modifiers.mac_cmd` is always false and `modifiers.command`
    // mirrors `ctrl`, so only map macOS Cmd to `"Super"`.
    if cfg!(target_os = "macos") && modifiers.mac_cmd {
        parts.push("Super");
    }
    parts.push(token);
    let text = parts.join("+");
    Some(match crate::hotkeys::parse(&text) {
        Ok(spec) => CaptureOutcome::Hotkey(spec.to_string()),
        Err(e) => CaptureOutcome::Failed(e),
    })
}

/// macOS and Windows capture a hotkey from the window's own key events.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn event_capture(ui: &Ui) -> Option<CaptureOutcome> {
    ui.input(|input| {
        input.events.iter().find_map(|event| {
            let egui::Event::Key {
                key,
                physical_key,
                pressed: true,
                repeat: false,
                modifiers,
            } = event
            else {
                return None;
            };
            event_capture_outcome(*key, *physical_key, *modifiers)
        })
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn hide_clears_an_unedited_reveal_but_keeps_typed_text() {
        let ctx = egui::Context::default();
        let mut key = KeyField::new(Account::Llm);
        key.stored = Some(true);
        key.shown = true;
        key.input = "synthetic-stored-key".into();
        key.revealed = Some("synthetic-stored-key".into());
        assert!(key.is_unedited_reveal());
        key.toggle_shown(&ctx);
        assert!(!key.shown);
        assert!(key.input.is_empty());
        assert!(key.revealed.is_none());

        key.shown = true;
        key.input = "synthetic-new-key".into();
        key.revealed = Some("synthetic-stored-key".into());
        assert!(!key.is_unedited_reveal());
        key.toggle_shown(&ctx);
        assert_eq!(key.input, "synthetic-new-key");
    }

    use super::*;

    #[test]
    fn sidebar_status_follows_the_phase() {
        let now = Instant::now();
        let role = Role::Dictation;
        assert_eq!(
            status_summary(&Phase::Idle, false, false),
            ("Ready", Tone::Good)
        );
        assert_eq!(
            status_summary(&Phase::Idle, true, false),
            ("Error", Tone::Bad)
        );
        assert_eq!(
            status_summary(&Phase::Idle, false, true),
            ("Reading aloud", Tone::Busy)
        );
        assert_eq!(
            status_summary(&Phase::Idle, true, true),
            ("Error", Tone::Bad),
            "a fresh error wins"
        );
        assert_eq!(
            status_summary(&Phase::Recording { role, since: now }, false, true),
            ("Recording", Tone::Bad)
        );
        assert_eq!(
            status_summary(&Phase::Uploading { role, since: now }, true, false),
            ("Working", Tone::Busy)
        );
        assert_eq!(
            status_summary(&Phase::Transcribing { role, since: now }, true, false),
            ("Working", Tone::Busy)
        );
        assert_eq!(
            status_summary(&Phase::Working { role, since: now }, false, false),
            ("Working", Tone::Busy)
        );
    }

    #[test]
    fn connection_status_words() {
        assert_eq!(
            connection_summary(false, None),
            (Tone::Idle, "Not tested".into())
        );
        assert_eq!(connection_summary(true, None).0, Tone::Busy);
        let ok: Outcome = Ok("Connected".into());
        assert_eq!(
            connection_summary(false, Some(&ok)),
            (Tone::Good, "Connected".into())
        );
        let err: Outcome = Err("HTTP 500".into());
        assert_eq!(
            connection_summary(false, Some(&err)),
            (Tone::Bad, "Connection failed".into())
        );
        // A running test hides the previous result.
        assert_eq!(connection_summary(true, Some(&ok)).0, Tone::Busy);
    }

    #[test]
    fn invalid_fields_keep_their_applied_value_and_valid_ones_apply() {
        let applied = Config::default();
        let mut wanted = applied.clone();
        wanted.stt.base_url = "not a url".into();
        wanted.stt.model = "other-model".into();
        wanted.output.method = OutputMethod::Clipboard;
        let problems = wanted.validate();
        assert_eq!(problems.len(), 1);
        let merged = merge_valid(&applied, &wanted, &problems);
        assert_eq!(merged.stt.base_url, applied.stt.base_url);
        assert_eq!(merged.stt.model, "other-model");
        assert_eq!(merged.output.method, OutputMethod::Clipboard);
        assert!(merged.validate().is_empty());
    }

    #[test]
    fn a_duplicate_hotkey_is_rejected_alone() {
        let applied = Config::default();
        let mut wanted = applied.clone();
        wanted.hotkeys.ask = wanted.hotkeys.dictation.clone();
        wanted.recording.max_seconds = 300;
        let problems = wanted.validate();
        let merged = merge_valid(&applied, &wanted, &problems);
        assert_eq!(merged.hotkeys, applied.hotkeys);
        assert_eq!(merged.recording.max_seconds, 300);
    }

    #[test]
    fn language_picks_follow_the_stored_value() {
        assert_eq!(stt_pick("", false), LangPick::Auto);
        assert_eq!(stt_pick("DE", false), LangPick::Known("de"));
        assert_eq!(stt_pick("xx", false), LangPick::Other);
        assert_eq!(stt_pick("de", true), LangPick::Other);
        assert_eq!(target_pick("german", false), LangPick::Known("German"));
        assert_eq!(target_pick("Klingon", false), LangPick::Other);
        assert_eq!(target_pick("English", true), LangPick::Other);
    }

    #[test]
    fn recording_options_include_a_hand_set_value() {
        let default = recording_options(120);
        assert_eq!(default.len(), 5);
        let custom = recording_options(45);
        assert_eq!(custom.len(), 6);
        assert!(custom.contains(&(45, "45 seconds".to_string())));
        assert!(custom.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn a_new_settings_window_shows_the_applied_config() {
        let mut config = Config::default();
        config.stt.language = "xx".into();
        config.translate.target_language = "Klingon".into();
        let settings = Settings::new(config, None);
        assert!(settings.stt_language_other);
        assert!(settings.target_other);
    }

    #[test]
    fn folders_show_home_as_a_tilde() {
        let home = directories::BaseDirs::new()
            .unwrap()
            .home_dir()
            .to_path_buf();
        assert_eq!(
            home_relative(&home.join(".config/my-ai-buddy")),
            "~/.config/my-ai-buddy"
        );
        assert_eq!(home_relative(Path::new("/etc/elsewhere")), "/etc/elsewhere");
    }

    #[test]
    fn model_lists_put_the_right_kind_first() {
        let models = || {
            vec![
                "Qwen/Qwen3.8-27B".to_string(),
                "whisper-large-v3-turbo".into(),
                "llama3".into(),
                "nvidia/parakeet-tdt".into(),
            ]
        };
        assert_eq!(
            rank_models(models(), ModelKind::Speech),
            [
                "whisper-large-v3-turbo",
                "nvidia/parakeet-tdt",
                "Qwen/Qwen3.8-27B",
                "llama3"
            ]
        );
        assert_eq!(
            rank_models(models(), ModelKind::Chat),
            [
                "Qwen/Qwen3.8-27B",
                "llama3",
                "whisper-large-v3-turbo",
                "nvidia/parakeet-tdt"
            ]
        );
        let mixed = || {
            vec![
                "Qwen/Qwen3.8-27B".to_string(),
                "whisper-large-v3-turbo".into(),
                "Qwen/Qwen3-TTS".into(),
            ]
        };
        assert_eq!(
            rank_models(mixed(), ModelKind::Voice),
            [
                "Qwen/Qwen3-TTS",
                "Qwen/Qwen3.8-27B",
                "whisper-large-v3-turbo"
            ]
        );
        assert_eq!(
            rank_models(mixed(), ModelKind::Chat),
            [
                "Qwen/Qwen3.8-27B",
                "whisper-large-v3-turbo",
                "Qwen/Qwen3-TTS"
            ]
        );
        assert!(
            !is_speech_model("gpt-4o-mini-tts"),
            "a voice model is not a transcription model"
        );
    }

    #[test]
    fn model_lists_load_once_per_applied_server() {
        let mut applied = Config::default();
        applied.stt.base_url = "http://h/v1".into();
        applied.llm.base_url = "http://chat/v1".into();
        let mut speech = ModelList::new(ModelKind::Speech);
        let mut chat = ModelList::new(ModelKind::Chat);
        assert!(speech.wants_auto_fetch(&applied, &applied));
        assert!(chat.wants_auto_fetch(&applied, &applied));

        let mut editing = applied.clone();
        editing.stt.base_url = "http://h/v1x".into();
        assert!(
            !speech.wants_auto_fetch(&applied, &editing),
            "not while the URL is edited"
        );
        let mut invalid = applied.clone();
        invalid.stt.base_url = "nope".into();
        assert!(
            !speech.wants_auto_fetch(&invalid, &invalid),
            "not for an invalid URL"
        );

        speech.source = Some(speech.source(&applied));
        chat.source = Some(chat.source(&applied));
        assert!(
            !speech.wants_auto_fetch(&applied, &applied),
            "already loaded"
        );
        assert!(!chat.wants_auto_fetch(&applied, &applied), "already loaded");

        // Same URL, but another API style or key: the list loads again.
        let mut anthropic = applied.clone();
        anthropic.llm.api = LlmApi::Anthropic;
        assert!(chat.wants_auto_fetch(&anthropic, &anthropic));
        let mut shared = applied.clone();
        shared.llm.base_url = shared.stt.base_url.clone();
        let before = chat.source(&shared);
        shared.llm.same_server = true;
        assert_ne!(chat.source(&shared), before, "the shared key counts too");
    }

    #[test]
    fn hotkey_groups_cover_every_role_once() {
        let grouped: Vec<Role> = HOTKEY_GROUPS
            .iter()
            .flat_map(|(_, roles)| roles.iter().copied())
            .collect();
        assert_eq!(grouped.len(), Role::ALL.len());
        for role in Role::ALL {
            assert_eq!(
                grouped.iter().filter(|&&r| r == role).count(),
                1,
                "role {role:?} should appear once in HOTKEY_GROUPS"
            );
        }
    }

    #[test]
    fn sidebar_groups_cover_every_section_once() {
        let grouped: Vec<Section> = NAV_GROUPS
            .iter()
            .flat_map(|(_, sections)| sections.iter().copied())
            .collect();
        assert_eq!(grouped.len(), Section::ALL.len());
        for section in Section::ALL {
            assert_eq!(
                grouped.iter().filter(|&&s| s == section).count(),
                1,
                "section {section:?} should appear once in NAV_GROUPS"
            );
        }
    }

    #[test]
    fn model_overview_labels_and_shared_server_notes_match_state() {
        assert_eq!(
            model_display_label(ModelKind::Speech, " whisper-large-v3 "),
            ("whisper-large-v3".into(), false)
        );
        assert_eq!(
            model_display_label(ModelKind::Chat, ""),
            ("Not set".into(), true)
        );
        assert_eq!(
            model_display_label(ModelKind::Voice, "   "),
            ("Auto from server".into(), true)
        );
        assert_eq!(
            shared_server_note(true, true),
            Some("Language and voice models share this server and key.")
        );
        assert_eq!(
            shared_server_note(true, false),
            Some("The language model shares this server and key.")
        );
        assert_eq!(
            shared_server_note(false, true),
            Some("The voice model shares this server and key.")
        );
        assert_eq!(shared_server_note(false, false), None);
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn event_hotkey_capture_ignores_modifiers_and_maps_chords() {
        let ctrl = egui::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        let ctrl_shift = egui::Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        let opt_shift = egui::Modifiers {
            alt: true,
            shift: true,
            ..Default::default()
        };
        let cmd_shift = egui::Modifiers {
            shift: true,
            mac_cmd: true,
            command: true,
            ..Default::default()
        };
        // Pressing modifier keys first must keep capture waiting for the main key.
        for modifier in [
            egui::Key::ShiftLeft,
            egui::Key::ShiftRight,
            egui::Key::ControlLeft,
            egui::Key::AltLeft,
            egui::Key::SuperLeft,
            egui::Key::SuperRight,
            egui::Key::Fn,
        ] {
            assert_eq!(
                event_capture_outcome(modifier, Some(modifier), cmd_shift),
                None
            );
        }
        assert_eq!(
            event_capture_outcome(egui::Key::Escape, None, egui::Modifiers::NONE),
            Some(CaptureOutcome::Cancelled)
        );
        assert_eq!(
            event_capture_outcome(egui::Key::Slash, Some(egui::Key::Slash), ctrl),
            Some(CaptureOutcome::Hotkey("Ctrl+/".into()))
        );
        // Shift+/ emits logical Questionmark on macOS; physical Slash must win.
        assert_eq!(
            event_capture_outcome(egui::Key::Questionmark, Some(egui::Key::Slash), ctrl_shift),
            Some(CaptureOutcome::Hotkey("Ctrl+Shift+/".into()))
        );
        assert_eq!(
            event_capture_outcome(egui::Key::Num4, Some(egui::Key::Num4), opt_shift),
            Some(CaptureOutcome::Hotkey("Alt+Shift+4".into()))
        );
        assert_eq!(
            event_capture_outcome(egui::Key::ArrowUp, Some(egui::Key::ArrowUp), ctrl),
            Some(CaptureOutcome::Hotkey("Ctrl+Up".into()))
        );
        assert_eq!(
            event_capture_outcome(egui::Key::ArrowDown, Some(egui::Key::ArrowDown), ctrl),
            Some(CaptureOutcome::Hotkey("Ctrl+Down".into()))
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            event_capture_outcome(egui::Key::PageUp, Some(egui::Key::PageUp), cmd_shift),
            Some(CaptureOutcome::Hotkey("Shift+Super+Page_Up".into()))
        );
        #[cfg(target_os = "windows")]
        {
            let ctrl_command = egui::Modifiers {
                ctrl: true,
                command: true,
                ..Default::default()
            };
            assert_eq!(
                event_capture_outcome(egui::Key::PageUp, Some(egui::Key::PageUp), ctrl_command),
                Some(CaptureOutcome::Hotkey("Ctrl+Page_Up".into()))
            );
        }
        assert_eq!(
            event_capture_outcome(egui::Key::F18, Some(egui::Key::F18), egui::Modifiers::NONE),
            Some(CaptureOutcome::Hotkey("F18".into()))
        );
        assert!(matches!(
            event_capture_outcome(egui::Key::A, Some(egui::Key::A), egui::Modifiers::NONE),
            Some(CaptureOutcome::Failed(_))
        ));
    }
}

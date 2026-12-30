//! The Settings window: a sidebar of sections and one section at a time on the
//! right. Every change is validated and applied at once; there is no Save button.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Margin, RichText, Ui};

use super::history_view::{self, HistoryView};
use super::stats_view::StatsView;
use super::task::Task;
use super::theme::{self, ERROR};
use super::widgets::{self, HintPart, Rows, Tone};
use crate::config::{
    self, AfterScreenshot, AppLanguage, AppTheme, Config, DEFAULT_INBOX_PROMPT,
    DEFAULT_POLISH_PROMPT, Field, HotkeyMode, LlmApi, MAX_SPOKEN_LANGUAGES, OutputMethod,
    PasteShortcut, Problem, UploadFormat, problem_for,
};
use crate::engine::{Command, Phase, Role, Shared, UiRequest, notice_is_fresh};
use crate::hotkeys::{Capture, CaptureOutcome, Hotkeys};
use crate::i18n;
use crate::languages;
use crate::secrets::{self, Account};
use crate::{autostart, folder, history, llm, pick, stt};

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
            ModelKind::Speech => i18n::t("settings.models.speech_title"),
            ModelKind::Chat => i18n::t("settings.models.chat_title"),
            ModelKind::Voice => i18n::t("settings.models.voice_title"),
        }
    }

    fn purpose(self) -> &'static str {
        match self {
            ModelKind::Speech => i18n::t("settings.models.speech_purpose"),
            ModelKind::Chat => i18n::t("settings.models.chat_purpose"),
            ModelKind::Voice => i18n::t("settings.models.voice_purpose"),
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
            .poll_or(|| Err(i18n::t("settings.models.fetch_stopped").into()))
        {
            self.result = Some(result.map(|listing| {
                let count = listing.models.len();
                self.models = rank_models(listing.models, self.kind);
                self.voices = listing.voices;
                i18n::tp("settings.models.count", count as u64, &[])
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
            _ if self.task.running() => rows.busy_note(i18n::t("settings.models.fetching")),
            Some(Err(message)) => rows.note(message, true),
            Some(Ok(_)) if !model.is_empty() && !self.models.iter().any(|m| m == model) => {
                rows.note(
                    &i18n::tf("settings.models.not_on_list", &[("model", model)]),
                    true,
                );
            }
            Some(Ok(message)) => rows.note(message, false),
            None if self.models.is_empty() => {
                rows.note(i18n::t("settings.models.list_hint"), false);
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
    rows.row(i18n::t("settings.models.model_label"), None, |ui| {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavGroup {
    Setup,
    Features,
    Activity,
}

impl NavGroup {
    fn title(self) -> &'static str {
        match self {
            NavGroup::Setup => i18n::t("settings.nav.setup"),
            NavGroup::Features => i18n::t("settings.nav.features"),
            NavGroup::Activity => i18n::t("settings.nav.activity"),
        }
    }
}

const NAV_GROUPS: &[(NavGroup, &[Section])] = &[
    (
        NavGroup::Setup,
        &[Section::General, Section::Models, Section::Hotkeys],
    ),
    (
        NavGroup::Features,
        &[
            Section::Writing,
            Section::Inbox,
            Section::Screen,
            Section::ReadAloud,
            Section::Launcher,
        ],
    ),
    (NavGroup::Activity, &[Section::History, Section::Stats]),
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
            Section::General => i18n::t("settings.sections.general"),
            Section::Models => i18n::t("settings.sections.models"),
            Section::Hotkeys => i18n::t("settings.sections.hotkeys"),
            Section::Writing => i18n::t("settings.sections.writing"),
            Section::Inbox => i18n::t("settings.sections.inbox"),
            Section::Screen => i18n::t("settings.sections.screen"),
            Section::ReadAloud => i18n::t("settings.sections.read_aloud"),
            Section::Launcher => i18n::t("settings.sections.launcher"),
            Section::History => i18n::t("settings.sections.history"),
            Section::Stats => i18n::t("settings.sections.stats"),
        }
    }

    fn description(self) -> Cow<'static, str> {
        match self {
            Section::General => Cow::Owned(i18n::tf(
                "settings.sections.general_desc",
                &[("app", display_name!())],
            )),
            Section::Models => Cow::Borrowed(i18n::t("settings.sections.models_desc")),
            Section::Hotkeys => Cow::Borrowed(i18n::t("settings.sections.hotkeys_desc")),
            Section::Writing => Cow::Borrowed(i18n::t("settings.sections.writing_desc")),
            Section::Inbox => Cow::Borrowed(i18n::t("settings.sections.inbox_desc")),
            Section::Screen => Cow::Borrowed(i18n::t("settings.sections.screen_desc")),
            Section::ReadAloud => Cow::Borrowed(i18n::t("settings.sections.read_aloud_desc")),
            Section::Launcher => Cow::Borrowed(i18n::t("settings.sections.launcher_desc")),
            Section::History => Cow::Borrowed(i18n::t("settings.sections.history_desc")),
            Section::Stats => Cow::Owned(i18n::tf(
                "settings.sections.stats_desc",
                &[("app", display_name!())],
            )),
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
        Field::HotkeySwitchLanguage => {
            dst.hotkeys.copy_role(&src.hotkeys, Role::SwitchLanguage);
        }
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
        (30, i18n::tp("settings.writing.seconds", 30, &[])),
        (60, i18n::tp("settings.writing.minutes", 1, &[])),
        (120, i18n::tp("settings.writing.minutes", 2, &[])),
        (300, i18n::tp("settings.writing.minutes", 5, &[])),
        (600, i18n::tp("settings.writing.minutes", 10, &[])),
    ]
    .into_iter()
    .collect();
    if !options.iter().any(|(n, _)| *n == current) {
        options.push((
            current,
            i18n::tp("settings.writing.seconds", u64::from(current), &[]),
        ));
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

    pub fn open_languages_section(&mut self) {
        self.section = Section::Writing;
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
                .poll_or(|| Err(i18n::t("settings.errors.keychain_read_stopped").into()))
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
                .poll_or(|| Err(i18n::t("settings.errors.keychain_read_stopped").into()))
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
                .poll_or(|| Err(i18n::t("settings.errors.keychain_save_stopped").into()))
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
            .poll_or(|| Err(i18n::t("settings.errors.test_stopped").into()))
        {
            self.stt_result = Some(result);
        }
        if let Some(result) = self
            .llm_test
            .poll_or(|| Err(i18n::t("settings.errors.test_stopped").into()))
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
            .poll_or(|| Err(i18n::t("settings.errors.folder_dialog_stopped").into()))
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
            .poll_or(|| Err(i18n::t("settings.errors.folder_dialog_stopped").into()))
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

    /// Saves the spoken language the engine switched to; settings edits in
    /// progress stay.
    pub fn save_spoken_language(&mut self, code: &str, shared: &Shared) {
        let mut candidate = self.config.clone();
        candidate.stt.speak(code);
        if candidate != self.config {
            if let Err(e) = config::save(&candidate) {
                self.feedback.failed(e.clone());
                shared.send(Command::Notice(e));
                return;
            }
            self.config = candidate;
        }
        self.draft
            .stt
            .language
            .clone_from(&self.config.stt.language);
        self.draft
            .stt
            .languages
            .clone_from(&self.config.stt.languages);
        self.sync_other_flags();
        shared.send(Command::Config(Box::new(self.config.clone())));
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
            self.feedback.failed(i18n::tf(
                "settings.feedback.saved_with_warning",
                &[("details", &notes.join("; "))],
            ));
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
                for (index, (group, sections)) in NAV_GROUPS.iter().enumerate() {
                    if index > 0 {
                        ui.add_space(10.0);
                    }
                    widgets::nav_group_label(ui, group.title());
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
                                &[
                                    HintPart::Text(i18n::t("settings.sidebar.dictate_with")),
                                    HintPart::Hotkey(dictation),
                                ],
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
                        text: voice::sample_text().into(),
                        voice,
                    });
                }
                None => {
                    self.previewing_voice = None;
                    shared.send(Command::Read(voice::sample_text().into()));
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
                        ui.label(
                            RichText::new(i18n::t("settings.feedback.saved"))
                                .small()
                                .color(theme::muted(ui)),
                        );
                        ui.ctx().request_repaint_after(SAVED_SHOWN - elapsed);
                    } else {
                        self.feedback.saved_at = None;
                    }
                }
            });
        });
        ui.add(
            egui::Label::new(
                RichText::new(self.section.description().as_ref()).color(theme::muted(ui)),
            )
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
            let button = if capturing {
                i18n::t("common.actions.cancel")
            } else {
                i18n::t("settings.hotkeys.change")
            };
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
                ui.label(RichText::new(i18n::t("settings.hotkeys.press_keys")).color(accent));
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
                        HintPart::Text(i18n::t("settings.hotkeys.capture_hint_before")),
                        HintPart::Keys(&["Esc"]),
                        HintPart::Text(i18n::t("settings.hotkeys.capture_hint_after")),
                    ],
                );
            });
        }
    }

    // ------------------------------------------------------------ sections

    fn general(&mut self, ui: &mut Ui, ctx: &egui::Context, shared: &Arc<Shared>) {
        widgets::group(ui, Some(i18n::t("settings.general.group_app")), |rows| {
            rows.row(
                i18n::t("settings.general.language"),
                Some(i18n::t("settings.general.language_desc")),
                |ui| {
                    let sys = i18n::system_locale();
                    let follow_label = i18n::tf(
                        "common.language.follow_system",
                        &[("language", sys.native_name())],
                    );
                    let mut options: Vec<(AppLanguage, String)> =
                        vec![(AppLanguage::System, follow_label)];
                    for &locale in i18n::Locale::ALL {
                        options.push((
                            AppLanguage::Code(locale.code().to_string()),
                            locale.native_name().to_string(),
                        ));
                    }
                    if widgets::choice(ui, "app-language", &mut self.draft.app.language, &options) {
                        i18n::set_preference(&self.draft.app.language);
                        ctx.request_repaint();
                        self.commit = true;
                    }
                },
            );
            rows.row(
                i18n::t("settings.general.appearance"),
                Some(i18n::t("settings.general.appearance_desc")),
                |ui| {
                    let options = widgets::options(&[
                        (AppTheme::System, i18n::t("settings.general.theme_system")),
                        (AppTheme::Light, i18n::t("settings.general.theme_light")),
                        (AppTheme::Dark, i18n::t("settings.general.theme_dark")),
                        (
                            AppTheme::DeadDark,
                            i18n::t("settings.general.theme_dead_dark"),
                        ),
                    ]);
                    if widgets::choice(ui, "app-theme", &mut self.draft.app.theme, &options) {
                        theme::set_preference(ctx, self.draft.app.theme);
                        self.commit = true;
                    }
                },
            );
            rows.row(
                i18n::t("settings.general.autostart"),
                Some(i18n::t("settings.general.autostart_desc")),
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
            vec![(i18n::t("settings.general.folder_all"), settings_dir)]
        } else {
            vec![
                (i18n::t("settings.general.folder_settings"), settings_dir),
                (i18n::t("settings.general.folder_data"), data_dir),
            ]
        };
        widgets::group(ui, Some(i18n::t("settings.general.group_files")), |rows| {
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
                                i18n::tf(
                                    "settings.general.folder_created_on_use",
                                    &[("path", &shown)],
                                )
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
                            .add_enabled(
                                exists,
                                egui::Button::new(i18n::t("common.actions.open_folder")),
                            )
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
        let status = shared.status();
        if let Some(error) = &status.last_error {
            ui.add_space(4.0);
            let when = history_view::relative_time(history::unix_now(), status.last_error_at);
            widgets::error(
                ui,
                &i18n::tf(
                    "settings.general.last_problem",
                    &[("when", &when), ("error", error)],
                ),
            );
        }
        if status.kept_recordings > 0 {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(i18n::tp(
                    "settings.general.kept_recordings",
                    status.kept_recordings as u64,
                    &[],
                ));
                let idle = status.phase.is_idle();
                if ui
                    .add_enabled(idle, egui::Button::new(i18n::t("common.actions.retry")))
                    .clicked()
                {
                    shared.send(Command::RetryRecording);
                }
            });
        }
    }

    fn models(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let all_busy =
            self.stt_test.running() && self.llm_test.running() && self.tts_test.running();
        let mut test_all = false;
        let mut next_model = None;
        widgets::group_with_header(
            ui,
            i18n::t("settings.models.group_connected"),
            |ui| {
                test_all = ui
                    .add_enabled_ui(!all_busy, |ui| {
                        widgets::quiet_button(ui, i18n::t("settings.models.test_all"))
                    })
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
        widgets::group(ui, Some(i18n::t("settings.models.stt_server")), |rows| {
            let problem = problem_for(&self.problems, Field::SttUrl);
            rows.row(i18n::t("settings.models.server_url"), None, |ui| {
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
            rows.note(i18n::t("settings.models.stt_note"), false);
            rows.row(
                i18n::t("settings.models.upload_format"),
                Some(i18n::t("settings.models.upload_format_desc")),
                |ui| {
                    let options = widgets::options(&[
                        (UploadFormat::Wav, UploadFormat::Wav.label()),
                        (UploadFormat::Flac, UploadFormat::Flac.label()),
                    ]);
                    let format = &mut self.draft.stt.upload_format;
                    self.commit |= widgets::choice(ui, "stt-upload-format", format, &options);
                },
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
        let action = widgets::group(ui, Some(i18n::t("settings.models.group_auth")), |rows| {
            let action = key_row(rows, &mut self.stt_key);
            if let Some(note) = shared_note {
                rows.note(note, false);
            }
            action
        });
        self.key_action(ctx, Account::Stt, action);
        let busy = self.stt_test.running();
        let mut test = false;
        widgets::group(
            ui,
            Some(i18n::t("settings.models.group_connection")),
            |rows| {
                test = connection_row(rows, busy, self.stt_result.as_ref());
            },
        );
        if test {
            self.start_stt_test(ctx);
        }
    }

    fn llm_server(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let mut fetch = self.llm_models.wants_auto_fetch(&self.config, &self.draft);
        let shares = self.draft.llm_shares_stt_server();
        widgets::group(ui, Some(i18n::t("settings.models.llm_server")), |rows| {
            rows.row(i18n::t("settings.models.api_style"), None, |ui| {
                let options = widgets::options(&[
                    (LlmApi::Openai, i18n::t("settings.models.api_openai")),
                    (LlmApi::Anthropic, i18n::t("settings.models.api_anthropic")),
                ]);
                if widgets::choice(ui, "llm-api", &mut self.draft.llm.api, &options) {
                    self.commit = true;
                }
            });
            if self.draft.llm.api == LlmApi::Openai {
                rows.row(
                    i18n::t("settings.models.same_server_as_speech"),
                    Some(i18n::t("settings.models.same_server_as_speech_desc")),
                    |ui| {
                        if widgets::switch(ui, &mut self.draft.llm.same_server) {
                            self.commit = true;
                            self.llm_result = None;
                        }
                    },
                );
            }
            if shares {
                rows.row(i18n::t("settings.models.server_url"), None, |ui| {
                    let url = self.draft.stt.base_url.trim();
                    ui.add(egui::Label::new(RichText::new(url).color(theme::muted(ui))).truncate())
                        .on_hover_text(url);
                });
            } else {
                let problem = problem_for(&self.problems, Field::LlmUrl);
                rows.row(i18n::t("settings.models.server_url"), None, |ui| {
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
            rows.note(i18n::t("settings.models.llm_vision_note"), false);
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
            let action = widgets::group(ui, Some(i18n::t("settings.models.group_auth")), |rows| {
                key_row(rows, &mut self.llm_key)
            });
            self.key_action(ctx, Account::Llm, action);
        }
        let busy = self.llm_test.running();
        let mut test = false;
        widgets::group(
            ui,
            Some(i18n::t("settings.models.group_connection")),
            |rows| {
                test = connection_row(rows, busy, self.llm_result.as_ref());
            },
        );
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

    /// The languages the switch hotkey steps through: one row each, and a
    /// dropdown to add another.
    fn language_switch(&mut self, ui: &mut Ui) {
        let key = self.config.hotkeys.active(Role::SwitchLanguage).to_string();
        let list = self.draft.stt.spoken_languages();
        let current = self.draft.stt.spoken_language();
        let can_switch = list.len() > 1;
        let mut speak = None;
        let mut remove = None;
        let mut add = None;
        widgets::group(
            ui,
            Some(i18n::t("settings.writing.group_languages")),
            |rows| {
                for code in list.iter().filter(|_| can_switch) {
                    let name = languages::spoken_name(code);
                    let active = *code == current;
                    rows.row_with(
                        false,
                        |ui| {
                            let tone = if active { Tone::Good } else { Tone::Idle };
                            widgets::status_dot(ui, tone.color(ui));
                            ui.label(&name);
                            if active {
                                ui.label(
                                    RichText::new(i18n::t("settings.writing.language_in_use"))
                                        .small()
                                        .color(theme::muted(ui)),
                                );
                            }
                        },
                        |ui| {
                            let label = i18n::tf(
                                "settings.writing.remove_language",
                                &[("language", &name)],
                            );
                            if widgets::icon_only_danger_button(ui, widgets::Icon::Trash, &label)
                                .clicked()
                            {
                                remove = Some(code.clone());
                            }
                            if !active
                                && ui
                                    .button(i18n::t("settings.writing.use_language"))
                                    .clicked()
                            {
                                speak = Some(code.clone());
                            }
                        },
                    );
                }
                let full = list.len() >= MAX_SPOKEN_LANGUAGES;
                rows.row_sub(
                    i18n::t("settings.writing.add_language"),
                    |ui| {
                        if full {
                            widgets::hint_wrapped(
                                ui,
                                &[HintPart::Text(i18n::t("settings.writing.languages_full"))],
                            );
                        } else if key.is_empty() {
                            widgets::hint_wrapped(
                                ui,
                                &[HintPart::Text(i18n::t("settings.writing.languages_desc"))],
                            );
                        } else {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text(i18n::t(
                                        "settings.writing.languages_hint_before",
                                    )),
                                    HintPart::Hotkey(&key),
                                    HintPart::Text(i18n::t(
                                        "settings.writing.languages_hint_after",
                                    )),
                                ],
                            );
                        }
                    },
                    |ui| {
                        if full {
                            return;
                        }
                        let options: Vec<(&str, String)> =
                            std::iter::once(("", languages::spoken_name("")))
                                .chain(languages::listed().into_iter().map(|l| (l.0, l.2)))
                                .filter(|(code, _)| !list.iter().any(|c| c == code))
                                .collect();
                        let prompt = i18n::t("settings.writing.choose_language");
                        add = widgets::pick_from(ui, "add-language", prompt, &options);
                    },
                );
            },
        );
        let stt = &mut self.draft.stt;
        if let Some(code) = speak {
            stt.speak(&code);
        } else if let Some(code) = remove {
            stt.remove_language(&code);
        } else if let Some(code) = add {
            stt.add_language(code);
        } else {
            return;
        }
        self.sync_other_flags();
        self.commit = true;
    }

    fn writing(&mut self, ui: &mut Ui, shared: &Arc<Shared>) {
        let mut jump_hotkeys = false;
        widgets::group_with_header(
            ui,
            i18n::t("settings.writing.group_dictation"),
            |ui| {
                jump_hotkeys |= widgets::quiet_button(ui, i18n::t("settings.edit_hotkeys"));
            },
            |rows| {
                let problem = problem_for(&self.problems, Field::SttLanguage);
                rows.row(
                    i18n::t("settings.writing.spoken_language"),
                    Some(i18n::t("settings.writing.spoken_language_desc")),
                    |ui| {
                        let mut options = vec![(
                            LangPick::Auto,
                            i18n::t("settings.writing.lang_auto").to_string(),
                        )];
                        options.extend(
                            languages::listed()
                                .into_iter()
                                .map(|(code, _, label)| (LangPick::Known(code), label)),
                        );
                        options.push((
                            LangPick::Other,
                            i18n::t("settings.writing.lang_other").into(),
                        ));
                        let mut pick = stt_pick(&self.draft.stt.language, self.stt_language_other);
                        if widgets::choice(ui, "stt-language", &mut pick, &options) {
                            self.stt_language_other = pick == LangPick::Other;
                            match pick {
                                LangPick::Auto => self.draft.stt.speak(""),
                                LangPick::Known(code) => self.draft.stt.speak(code),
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
                    rows.note(i18n::t("settings.writing.lang_code_note"), false);
                }
                rows.row(
                    i18n::t("settings.writing.max_recording"),
                    Some(i18n::t("settings.writing.max_recording_desc")),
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
                    i18n::t("settings.writing.polish_dictation"),
                    Some(i18n::t("settings.writing.polish_dictation_desc")),
                    |ui| {
                        if widgets::switch(ui, &mut self.draft.polish.enabled) {
                            self.commit = true;
                        }
                    },
                );
            },
        );

        self.language_switch(ui);

        let polish_key = self.config.hotkeys.active(Role::Polish).to_string();
        let voice_edit_key = self.config.hotkeys.active(Role::VoiceEdit).to_string();
        let style_enabled = self.draft.polish.enabled
            || self.draft.hotkeys.is_on(Role::Polish)
            || self.draft.hotkeys.is_on(Role::VoiceEdit);
        widgets::group(ui, Some(i18n::t("settings.writing.group_polish")), |rows| {
            rows.row_sub(
                i18n::t("settings.writing.polish_window"),
                |ui| {
                    if polish_key.is_empty() {
                        ui.label(
                            RichText::new(i18n::t("settings.writing.polish_window_desc"))
                                .small()
                                .color(theme::muted(ui)),
                        );
                    } else {
                        widgets::hint_wrapped(
                            ui,
                            &[
                                HintPart::Text(i18n::t(
                                    "settings.writing.polish_window_hint_before",
                                )),
                                HintPart::Hotkey(&polish_key),
                                HintPart::Text(i18n::t(
                                    "settings.writing.polish_window_hint_after",
                                )),
                            ],
                        );
                    }
                },
                |ui| {
                    if ui.button(i18n::t("common.actions.open")).clicked() {
                        shared.request_ui(UiRequest::ShowPolish);
                    }
                },
            );
            rows.row_sub(
                i18n::t("settings.writing.voice_edit_instant"),
                |ui| {
                    if voice_edit_key.is_empty() {
                        ui.label(
                            RichText::new(i18n::t("settings.writing.voice_edit_instant_desc"))
                                .small()
                                .color(theme::muted(ui)),
                        );
                    } else {
                        widgets::hint_wrapped(
                            ui,
                            &[
                                HintPart::Text(i18n::t(
                                    "settings.writing.voice_edit_instant_hint_before",
                                )),
                                HintPart::Hotkey(&voice_edit_key),
                                HintPart::Text(i18n::t(
                                    "settings.writing.voice_edit_instant_hint_after",
                                )),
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
                ui.label(
                    RichText::new(i18n::t("settings.writing.style_instructions"))
                        .color(ui.visuals().text_color()),
                );
                ui.label(
                    RichText::new(i18n::t("settings.writing.style_instructions_desc"))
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
                    if ui.button(i18n::t("settings.reset_to_default")).clicked() {
                        self.draft.polish.prompt = DEFAULT_POLISH_PROMPT.to_string();
                        self.commit = true;
                    }
                });
            });
        });

        let translate_key = self.config.hotkeys.active(Role::Translate).to_string();
        widgets::group(
            ui,
            Some(i18n::t("settings.writing.group_translate")),
            |rows| {
                let problem = problem_for(&self.problems, Field::TranslateTarget);
                rows.row_sub(
                    i18n::t("settings.writing.target_language"),
                    |ui| {
                        if translate_key.is_empty() {
                            ui.label(
                                RichText::new(i18n::t("settings.writing.target_language_desc"))
                                    .small()
                                    .color(theme::muted(ui)),
                            );
                        } else {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text(i18n::t(
                                        "settings.writing.target_language_hint_before",
                                    )),
                                    HintPart::Hotkey(&translate_key),
                                    HintPart::Text(i18n::t(
                                        "settings.writing.target_language_hint_after",
                                    )),
                                ],
                            );
                        }
                    },
                    |ui| {
                        let mut options: Vec<(LangPick, String)> = languages::listed()
                            .into_iter()
                            .map(|(_, name, label)| (LangPick::Known(name), label))
                            .collect();
                        options.push((
                            LangPick::Other,
                            i18n::t("settings.writing.lang_other").into(),
                        ));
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
                    rows.note(i18n::t("settings.writing.target_other_note"), false);
                }
            },
        );

        if jump_hotkeys {
            self.jump = Some(Section::Hotkeys);
        }
    }

    fn inbox_section(&mut self, ui: &mut Ui, ctx: &egui::Context, shared: &Arc<Shared>) {
        let capture_key = self.config.hotkeys.active(Role::InboxCapture).to_string();
        let open_key = self.config.hotkeys.active(Role::Inbox).to_string();

        widgets::group(
            ui,
            Some(i18n::t("settings.inbox.group_quick_actions")),
            |rows| {
                rows.row_sub(
                    i18n::t("settings.inbox.window"),
                    |ui| {
                        if open_key.is_empty() {
                            ui.label(
                                RichText::new(i18n::t("settings.inbox.window_desc"))
                                    .small()
                                    .color(theme::muted(ui)),
                            );
                        } else {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text(i18n::t("settings.inbox.window_hint_before")),
                                    HintPart::Hotkey(&open_key),
                                    HintPart::Text(i18n::t("settings.inbox.window_hint_after")),
                                ],
                            );
                        }
                    },
                    |ui| {
                        if ui.button(i18n::t("common.actions.open")).clicked() {
                            shared.request_ui(UiRequest::OpenInbox(None));
                        }
                    },
                );
                rows.row_sub(
                    i18n::t("settings.inbox.capture"),
                    |ui| {
                        if capture_key.is_empty() {
                            ui.label(
                                RichText::new(i18n::t("settings.inbox.capture_desc"))
                                    .small()
                                    .color(theme::muted(ui)),
                            );
                        } else {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text(i18n::t("settings.inbox.capture_hint_before")),
                                    HintPart::Hotkey(&capture_key),
                                    HintPart::Text(i18n::t("settings.inbox.capture_hint_after")),
                                ],
                            );
                        }
                    },
                    |ui| {
                        if widgets::mic_pill_button(
                            ui,
                            i18n::t("settings.inbox.speak_now"),
                            true,
                            false,
                            theme::CONTROL_HEIGHT,
                        )
                        .clicked()
                        {
                            shared.send(Command::Toggle(Role::InboxCapture));
                        }
                    },
                );
            },
        );

        let inbox_dir = self.draft.inbox_dir();
        let dir_label = inbox_dir
            .as_deref()
            .map(home_relative)
            .unwrap_or_else(|| i18n::t("settings.not_set").into());
        let dir_exists = inbox_dir.as_deref().is_some_and(Path::is_dir);
        let dir_sub = if dir_exists || inbox_dir.is_none() {
            dir_label.clone()
        } else {
            i18n::tf(
                "settings.inbox.folder_created_on_use",
                &[("path", &dir_label)],
            )
        };

        widgets::group(ui, Some(i18n::t("settings.inbox.group_folder")), |rows| {
            rows.row_with(
                true,
                |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(i18n::t("settings.inbox.notes_folder"));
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
                    if !self.draft.inbox.dir.trim().is_empty()
                        && ui.button(i18n::t("common.actions.reset")).clicked()
                    {
                        self.draft.inbox.dir.clear();
                        self.commit = true;
                    }
                    if ui
                        .add_enabled_ui(dir_exists, |ui| {
                            widgets::icon_button_labeled(
                                ui,
                                widgets::Icon::Folder,
                                i18n::t("common.actions.open"),
                            )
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
                            widgets::icon_button_labeled(
                                ui,
                                widgets::Icon::Folder,
                                i18n::t("settings.choose"),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        self.inbox_folder_pick.spawn(ctx, pick::folder);
                    }
                },
            );
            rows.note(i18n::t("settings.inbox.folder_note"), false);
        });

        widgets::group(ui, Some(i18n::t("settings.inbox.group_organize")), |rows| {
            rows.row(
                i18n::t("settings.inbox.organize"),
                Some(i18n::t("settings.inbox.organize_desc")),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.inbox.organize) {
                        self.commit = true;
                    }
                },
            );
            rows.block(|ui| {
                ui.label(
                    RichText::new(i18n::t("settings.inbox.organize_style"))
                        .color(ui.visuals().text_color()),
                );
                ui.label(
                    RichText::new(i18n::t("settings.inbox.organize_style_desc"))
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
                    if ui.button(i18n::t("settings.reset_to_default")).clicked() {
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
            i18n::t("settings.screen.group_read_ai"),
            |ui| {
                jump_hotkeys |= widgets::quiet_button(ui, i18n::t("settings.edit_hotkeys"));
            },
            |rows| {
                rows.row_sub(
                    i18n::t("settings.screen.read_now"),
                    |ui| {
                        widgets::shortcut_pair_hint(
                            ui,
                            &image_area,
                            &image_full,
                            i18n::t("settings.screen.read_now_desc"),
                        );
                    },
                    |ui| {
                        if ui.button(i18n::t("settings.screen.full_screen")).clicked() {
                            shared.send(Command::Toggle(Role::ImageFull));
                        }
                        if ui.button(i18n::t("settings.screen.area")).clicked() {
                            shared.send(Command::Toggle(Role::Image));
                        }
                    },
                );
                rows.row(
                    i18n::t("settings.screen.auto_copy"),
                    Some(i18n::t("settings.screen.auto_copy_desc")),
                    |ui| {
                        if widgets::switch(ui, &mut self.draft.image.auto_copy) {
                            self.commit = true;
                        }
                    },
                );
                rows.row_sub(
                    i18n::t("settings.screen.image_window"),
                    |ui| {
                        if ask.is_empty() {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text(i18n::t(
                                        "settings.screen.image_window_hint_start",
                                    )),
                                    HintPart::Keys(&[super::CMD_LABEL, "V"]),
                                    HintPart::Text(i18n::t(
                                        "settings.screen.image_window_hint_end",
                                    )),
                                ],
                            );
                        } else {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text(i18n::t(
                                        "settings.screen.image_window_hint_start",
                                    )),
                                    HintPart::Keys(&[super::CMD_LABEL, "V"]),
                                    HintPart::Text(i18n::t(
                                        "settings.screen.image_window_hint_mid",
                                    )),
                                    HintPart::Hotkey(&ask),
                                    HintPart::Text(i18n::t(
                                        "settings.screen.image_window_hint_after_ask",
                                    )),
                                ],
                            );
                        }
                    },
                    |ui| {
                        if ui.button(i18n::t("common.actions.open")).clicked() {
                            shared.request_ui(UiRequest::ShowImage);
                        }
                    },
                );
            },
        );

        let after_options = widgets::options(&[
            (
                AfterScreenshot::Nothing,
                i18n::t("settings.screen.after_nothing"),
            ),
            (
                AfterScreenshot::OpenFile,
                i18n::t("settings.screen.after_open_file"),
            ),
            (
                AfterScreenshot::OpenFolder,
                i18n::t("common.actions.open_folder"),
            ),
        ]);
        let save_dir = self.draft.screenshot_save_dir();
        let dir_label = save_dir
            .as_deref()
            .map(home_relative)
            .unwrap_or_else(|| i18n::t("settings.not_set").into());
        let dir_exists = save_dir.as_deref().is_some_and(Path::is_dir);
        let dir_sub = if dir_exists || save_dir.is_none() {
            dir_label.clone()
        } else {
            i18n::tf(
                "settings.screen.folder_created_on_use",
                &[("path", &dir_label)],
            )
        };

        widgets::group(
            ui,
            Some(i18n::t("settings.screen.group_screenshots")),
            |rows| {
                rows.row_sub(
                    i18n::t("settings.screen.take_now"),
                    |ui| {
                        widgets::shortcut_pair_hint(
                            ui,
                            &shot_area,
                            &shot_full,
                            i18n::t("settings.screen.take_now_desc"),
                        );
                    },
                    |ui| {
                        if ui.button(i18n::t("settings.screen.full_screen")).clicked() {
                            shared.send(Command::Toggle(Role::ScreenshotFull));
                        }
                        if ui.button(i18n::t("settings.screen.area")).clicked() {
                            shared.send(Command::Toggle(Role::ScreenshotArea));
                        }
                    },
                );
                rows.row(
                    i18n::t("settings.screen.copy_to_clipboard"),
                    Some(i18n::t("settings.screen.copy_to_clipboard_desc")),
                    |ui| {
                        if widgets::switch(ui, &mut self.draft.screenshot.copy_to_clipboard) {
                            self.commit = true;
                        }
                    },
                );
                rows.row(
                    i18n::t("settings.screen.save_to_file"),
                    Some(i18n::t("settings.screen.save_to_file_desc")),
                    |ui| {
                        if widgets::switch(ui, &mut self.draft.screenshot.save_to_file) {
                            self.commit = true;
                        }
                    },
                );
                if !self.draft.screenshot.copy_to_clipboard && !self.draft.screenshot.save_to_file {
                    rows.note(i18n::t("settings.screen.both_off_note"), false);
                }
                if self.draft.screenshot.save_to_file {
                    rows.row_with(
                        true,
                        |ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(i18n::t("settings.screen.save_folder"));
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
                                    widgets::icon_button_labeled(
                                        ui,
                                        widgets::Icon::Folder,
                                        i18n::t("common.actions.open"),
                                    )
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
                                    widgets::icon_button_labeled(
                                        ui,
                                        widgets::Icon::Folder,
                                        i18n::t("settings.choose"),
                                    )
                                })
                                .inner
                                .clicked()
                            {
                                self.folder_pick.spawn(ctx, pick::folder);
                            }
                        },
                    );
                    rows.row(
                        i18n::t("settings.screen.after_save"),
                        Some(i18n::t("settings.screen.after_save_desc")),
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
                            i18n::t("settings.screen.only_if_closed"),
                            Some(i18n::t("settings.screen.only_if_closed_desc")),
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
                                i18n::t("settings.screen.bring_to_front"),
                                Some(i18n::t("settings.screen.bring_to_front_desc")),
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
            },
        );

        if jump_hotkeys {
            self.jump = Some(Section::Hotkeys);
        }
    }

    fn launcher_page(&mut self, ui: &mut Ui, ctx: &egui::Context, shared: &Arc<Shared>) {
        let mut jump_hotkeys = false;
        let launcher_key = self.config.hotkeys.active(Role::Launcher).to_string();
        let app_count_sub = match crate::launcher::indexed_app_count() {
            Some(n) => i18n::tp("settings.launcher.apps_indexed", n as u64, &[]),
            None => i18n::t("settings.launcher.apps_indexing").to_string(),
        };

        widgets::group_with_header(
            ui,
            i18n::t("settings.launcher.group_launcher"),
            |ui| {
                jump_hotkeys |= widgets::quiet_button(ui, i18n::t("settings.edit_hotkeys"));
            },
            |rows| {
                rows.row_sub(
                    i18n::t("settings.launcher.bar"),
                    |ui| {
                        if launcher_key.is_empty() {
                            ui.label(
                                RichText::new(i18n::t("settings.launcher.bar_desc"))
                                    .small()
                                    .color(theme::muted(ui)),
                            );
                        } else {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text(i18n::t("settings.launcher.bar_hint_before")),
                                    HintPart::Hotkey(&launcher_key),
                                    HintPart::Text(i18n::t("settings.launcher.bar_hint_after")),
                                ],
                            );
                        }
                    },
                    |ui| {
                        if ui.button(i18n::t("common.actions.open")).clicked() {
                            shared.request_ui(UiRequest::ToggleLauncher);
                        }
                    },
                );
                rows.row(
                    i18n::t("settings.launcher.installed_apps"),
                    Some(&app_count_sub),
                    |ui| {
                        if widgets::icon_button_labeled(
                            ui,
                            widgets::Icon::Refresh,
                            i18n::t("common.actions.rescan"),
                        )
                        .clicked()
                        {
                            let wake = ctx.clone();
                            crate::launcher::rescan_index_async(move || wake.request_repaint());
                        }
                    },
                );
                rows.row_sub(
                    i18n::t("settings.launcher.ask_ai"),
                    |ui| {
                        widgets::hint_wrapped(
                            ui,
                            &[
                                HintPart::Text(i18n::t("settings.launcher.ask_ai_hint_before")),
                                HintPart::Keys(&["?"]),
                                HintPart::Text(i18n::t("settings.launcher.ask_ai_hint_after")),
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
        widgets::group(
            ui,
            Some(i18n::t("settings.launcher.group_voice_commands")),
            |rows| {
                rows.row_sub(
                    i18n::t("settings.launcher.speak_command"),
                    |ui| {
                        if voice_key.is_empty() {
                            ui.label(
                                RichText::new(i18n::t("settings.launcher.speak_command_desc"))
                                    .small()
                                    .color(theme::muted(ui)),
                            );
                        } else {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text(i18n::t(
                                        "settings.launcher.speak_command_hint_before",
                                    )),
                                    HintPart::Hotkey(&voice_key),
                                    HintPart::Text(i18n::t(
                                        "settings.launcher.speak_command_hint_after",
                                    )),
                                ],
                            );
                        }
                    },
                    |ui| {
                        if widgets::mic_pill_button(
                            ui,
                            i18n::t("settings.launcher.listen_now"),
                            true,
                            false,
                            theme::CONTROL_HEIGHT,
                        )
                        .clicked()
                        {
                            shared.send(Command::Toggle(Role::VoiceCommand));
                        }
                    },
                );
                rows.row(
                    i18n::t("settings.launcher.ai_routing"),
                    Some(i18n::t("settings.launcher.ai_routing_desc")),
                    |ui| {
                        if widgets::switch(ui, &mut self.draft.launcher.ai_routing) {
                            self.commit = true;
                        }
                    },
                );
                let step_problem = problem_for(&self.problems, Field::LauncherVolumeStep);
                rows.row(
                    i18n::t("settings.launcher.volume_step"),
                    Some(i18n::t("settings.launcher.volume_step_desc")),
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
            },
        );

        widgets::group(ui, Some(i18n::t("settings.launcher.group_tools")), |rows| {
            rows.row(
                i18n::t("settings.launcher.allow_apps"),
                Some(i18n::t("settings.launcher.allow_apps_desc")),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.launcher.allow_apps) {
                        self.commit = true;
                    }
                },
            );
            rows.row_sub(
                i18n::t("settings.launcher.allow_close_apps"),
                |ui| {
                    widgets::hint_wrapped(
                        ui,
                        &[
                            HintPart::Text(i18n::t(
                                "settings.launcher.allow_close_apps_hint_before",
                            )),
                            HintPart::Keys(&["Tab"]),
                            HintPart::Text(i18n::t(
                                "settings.launcher.allow_close_apps_hint_after",
                            )),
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
                i18n::t("settings.launcher.allow_volume"),
                Some(i18n::t("settings.launcher.allow_volume_desc")),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.launcher.allow_volume) {
                        self.commit = true;
                    }
                },
            );
            rows.row(
                i18n::t("settings.launcher.allow_lock_screen"),
                Some(i18n::t("settings.launcher.allow_lock_screen_desc")),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.launcher.allow_lock_screen) {
                        self.commit = true;
                    }
                },
            );
            rows.row(
                i18n::t("settings.launcher.allow_power_actions"),
                Some(i18n::t("settings.launcher.allow_power_actions_desc")),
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
            widgets::error(ui, i18n::t("settings.hotkeys.unavailable"));
            ui.add_space(4.0);
        }
        widgets::group(
            ui,
            Some(i18n::t("settings.hotkeys.group_quick_reference")),
            |rows| {
                let key = self.config.hotkeys.active(Role::Shortcuts).to_string();
                rows.row_sub(
                    i18n::t("settings.hotkeys.cheat_sheet"),
                    |ui| {
                        if key.is_empty() {
                            ui.label(
                                RichText::new(i18n::t("settings.hotkeys.cheat_sheet_desc"))
                                    .small()
                                    .color(theme::muted(ui)),
                            );
                        } else {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text(i18n::t(
                                        "settings.hotkeys.cheat_sheet_hint_before",
                                    )),
                                    HintPart::Hotkey(&key),
                                    HintPart::Text(i18n::t(
                                        "settings.hotkeys.cheat_sheet_hint_after",
                                    )),
                                ],
                            );
                        }
                    },
                    |ui| {
                        if ui.button(i18n::t("common.actions.open")).clicked() {
                            shared.request_ui(UiRequest::ToggleShortcuts);
                        }
                    },
                );
            },
        );
        for (group, roles) in HOTKEY_GROUPS {
            widgets::group(ui, Some(group.title()), |rows| {
                for &role in *roles {
                    self.hotkey_row(rows, role, role.label(), None);
                }
            });
        }
        widgets::group(
            ui,
            Some(i18n::t("settings.hotkeys.group_behavior")),
            |rows| {
                rows.row(
                    i18n::t("settings.hotkeys.mode"),
                    Some(mode_help(self.draft.hotkeys.mode)),
                    |ui| {
                        let options = widgets::options(&[
                            (HotkeyMode::Auto, i18n::t("settings.hotkeys.mode_auto")),
                            (HotkeyMode::Toggle, i18n::t("settings.hotkeys.mode_toggle")),
                            (HotkeyMode::Hold, i18n::t("settings.hotkeys.mode_hold")),
                        ]);
                        if widgets::choice(
                            ui,
                            "hotkey-mode",
                            &mut self.draft.hotkeys.mode,
                            &options,
                        ) {
                            self.commit = true;
                        }
                    },
                );
            },
        );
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
        widgets::group(ui, Some(i18n::t("settings.output.group")), |rows| {
            let sub = match self.draft.output.method {
                OutputMethod::Paste => i18n::t("settings.output.method_paste_desc"),
                OutputMethod::Type => i18n::t("settings.output.method_type_desc"),
                OutputMethod::Clipboard => i18n::t("settings.output.method_clipboard_desc"),
            };
            rows.row(i18n::t("settings.output.method"), Some(sub), |ui| {
                let options = widgets::options(&[
                    (OutputMethod::Paste, i18n::t("settings.output.method_paste")),
                    (OutputMethod::Type, i18n::t("settings.output.method_type")),
                    (
                        OutputMethod::Clipboard,
                        i18n::t("settings.output.method_clipboard"),
                    ),
                ]);
                if widgets::choice(ui, "output-method", &mut self.draft.output.method, &options) {
                    self.commit = true;
                }
            });
            if !cfg!(target_os = "macos") {
                rows.row(
                    i18n::t("settings.output.paste_shortcut"),
                    Some(i18n::t("settings.output.paste_shortcut_desc")),
                    |ui| {
                        ui.add_enabled_ui(pastes, |ui| {
                            let options = widgets::options(&[
                                (
                                    PasteShortcut::Auto,
                                    i18n::t("settings.output.shortcut_auto"),
                                ),
                                (
                                    PasteShortcut::CtrlV,
                                    i18n::t("settings.output.shortcut_ctrl_v"),
                                ),
                                (
                                    PasteShortcut::CtrlShiftV,
                                    i18n::t("settings.output.shortcut_ctrl_shift_v"),
                                ),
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
                i18n::t("settings.output.restore_clipboard"),
                Some(i18n::t("settings.output.restore_clipboard_desc")),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeyGroup {
    Launcher,
    Voice,
    SelectedText,
    Inbox,
    ReadScreen,
    Screenshots,
    AudioFiles,
    App,
}

impl HotkeyGroup {
    fn title(self) -> &'static str {
        match self {
            HotkeyGroup::Launcher => i18n::t("settings.hotkeys.group_launcher"),
            HotkeyGroup::Voice => i18n::t("settings.hotkeys.group_voice"),
            HotkeyGroup::SelectedText => i18n::t("settings.hotkeys.group_selected_text"),
            HotkeyGroup::Inbox => i18n::t("settings.hotkeys.group_inbox"),
            HotkeyGroup::ReadScreen => i18n::t("settings.hotkeys.group_read_screen"),
            HotkeyGroup::Screenshots => i18n::t("settings.hotkeys.group_screenshots"),
            HotkeyGroup::AudioFiles => i18n::t("settings.hotkeys.group_audio_files"),
            HotkeyGroup::App => i18n::t("settings.hotkeys.group_app"),
        }
    }
}

const HOTKEY_GROUPS: &[(HotkeyGroup, &[Role])] = &[
    (HotkeyGroup::Launcher, &[Role::Launcher, Role::VoiceCommand]),
    (
        HotkeyGroup::Voice,
        &[
            Role::Dictation,
            Role::Translate,
            Role::Ask,
            Role::SwitchLanguage,
        ],
    ),
    (
        HotkeyGroup::SelectedText,
        &[Role::Polish, Role::VoiceEdit, Role::ReadAloud],
    ),
    (HotkeyGroup::Inbox, &[Role::InboxCapture, Role::Inbox]),
    (HotkeyGroup::ReadScreen, &[Role::ImageFull, Role::Image]),
    (
        HotkeyGroup::Screenshots,
        &[Role::ScreenshotFull, Role::ScreenshotArea],
    ),
    (HotkeyGroup::AudioFiles, &[Role::Transcribe]),
    (HotkeyGroup::App, &[Role::Settings, Role::Shortcuts]),
];

/// Display name and placeholder flag for one connected model row.
fn model_display_label(kind: ModelKind, model: &str) -> (String, bool) {
    let model = model.trim();
    if !model.is_empty() {
        return (model.to_string(), false);
    }
    let placeholder = match kind {
        ModelKind::Voice => i18n::t("settings.models.auto_from_server"),
        ModelKind::Speech | ModelKind::Chat => i18n::t("settings.not_set"),
    };
    (placeholder.to_string(), true)
}

/// Shared-server note shown under the speech server's authentication row.
fn shared_server_note(llm_shares: bool, tts_shares: bool) -> Option<&'static str> {
    match (llm_shares, tts_shares) {
        (true, true) => Some(i18n::t("settings.models.shared_both")),
        (true, false) => Some(i18n::t("settings.models.shared_llm")),
        (false, true) => Some(i18n::t("settings.models.shared_tts")),
        (false, false) => None,
    }
}

fn mode_help(mode: HotkeyMode) -> &'static str {
    match mode {
        HotkeyMode::Auto => i18n::t("settings.hotkeys.mode_auto_desc"),
        HotkeyMode::Toggle => i18n::t("settings.hotkeys.mode_toggle_desc"),
        HotkeyMode::Hold => i18n::t("settings.hotkeys.mode_hold_desc"),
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
            .is_some_and(|n| n.kind.is_error() && notice_is_fresh(n)),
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
        Phase::Recording { .. } => (i18n::t("settings.status.recording"), Tone::Bad),
        Phase::Capturing { .. }
        | Phase::Uploading { .. }
        | Phase::Transcribing { .. }
        | Phase::Working { .. } => (i18n::t("settings.status.working"), Tone::Busy),
        Phase::Idle if error => (i18n::t("settings.status.error"), Tone::Bad),
        Phase::Idle if reading => (i18n::t("settings.status.reading_aloud"), Tone::Busy),
        Phase::Idle => (i18n::t("settings.status.ready"), Tone::Good),
    }
}

/// The dot tone and words of a connection test.
fn connection_summary(busy: bool, result: Option<&Outcome>) -> (Tone, String) {
    if busy {
        return (Tone::Busy, i18n::t("settings.connection.testing").into());
    }
    match result {
        Some(Ok(message)) => (Tone::Good, message.clone()),
        Some(Err(_)) => (Tone::Bad, i18n::t("settings.connection.failed").into()),
        None => (Tone::Idle, i18n::t("settings.connection.not_tested").into()),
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
                .add_enabled(
                    !busy,
                    egui::Button::new(i18n::t("settings.connection.test_button")),
                )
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
        Some(true) => i18n::t("settings.api_key.saved"),
        Some(false) => i18n::t("settings.api_key.optional"),
        None => i18n::t("settings.api_key.reading"),
    };
    rows.row(i18n::t("settings.api_key.label"), Some(sub), |ui| {
        if key.stored == Some(true)
            && widgets::icon_danger_button(
                ui,
                widgets::Icon::Trash,
                i18n::t("settings.api_key.remove"),
            )
            .clicked()
        {
            action = KeyAction::Remove;
        }
        let toggle_label = if key.shown {
            i18n::t("settings.api_key.hide")
        } else {
            i18n::t("settings.api_key.show")
        };
        if ui.button(toggle_label).clicked() {
            key.toggle_shown(ui.ctx());
        }
        let response = ui.add(
            widgets::line_edit(&mut key.input)
                .password(!key.shown)
                .hint_text(match key.stored {
                    Some(true) => i18n::t("settings.api_key.replace_hint"),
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

/// IBM Set 1 scancode for keys whose Windows virtual-key code (`VK_*`) varies
/// by keyboard layout (letters, digits, and OEM punctuation). Matches `winit`'s
/// `physicalkey_to_scancode` table on Windows.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn windows_scancode_for_key(key: egui::Key) -> Option<u32> {
    use egui::Key;
    Some(match key {
        Key::Num1 => 0x02,
        Key::Num2 => 0x03,
        Key::Num3 => 0x04,
        Key::Num4 => 0x05,
        Key::Num5 => 0x06,
        Key::Num6 => 0x07,
        Key::Num7 => 0x08,
        Key::Num8 => 0x09,
        Key::Num9 => 0x0a,
        Key::Num0 => 0x0b,
        Key::Minus => 0x0c,
        Key::Equals => 0x0d,
        Key::Q => 0x10,
        Key::W => 0x11,
        Key::E => 0x12,
        Key::R => 0x13,
        Key::T => 0x14,
        Key::Y => 0x15,
        Key::U => 0x16,
        Key::I => 0x17,
        Key::O => 0x18,
        Key::P => 0x19,
        Key::OpenBracket => 0x1a,
        Key::CloseBracket => 0x1b,
        Key::A => 0x1e,
        Key::S => 0x1f,
        Key::D => 0x20,
        Key::F => 0x21,
        Key::G => 0x22,
        Key::H => 0x23,
        Key::J => 0x24,
        Key::K => 0x25,
        Key::L => 0x26,
        Key::Semicolon => 0x27,
        Key::Quote => 0x28,
        Key::Backtick => 0x29,
        Key::Backslash => 0x2b,
        Key::Z => 0x2c,
        Key::X => 0x2d,
        Key::C => 0x2e,
        Key::V => 0x2f,
        Key::B => 0x30,
        Key::N => 0x31,
        Key::M => 0x32,
        Key::Comma => 0x33,
        Key::Period => 0x34,
        Key::Slash => 0x35,
        _ => return None,
    })
}

/// Inverse of `global-hotkey`'s Windows `key_to_vk` mapping for layout-dependent
/// virtual keys (`VK_0`..`VK_9`, `VK_A`..`VK_Z`, and `VK_OEM_*`).
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn windows_vk_token(vk: u16) -> Option<&'static str> {
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    const LETTERS: [&str; 26] = [
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r",
        "s", "t", "u", "v", "w", "x", "y", "z",
    ];
    match vk {
        0x30..=0x39 => Some(DIGITS[(vk - 0x30) as usize]),
        0x41..=0x5a => Some(LETTERS[(vk - 0x41) as usize]),
        0xba => Some(";"),  // VK_OEM_1
        0xbb => Some("="),  // VK_OEM_PLUS
        0xbc => Some(","),  // VK_OEM_COMMA
        0xbd => Some("-"),  // VK_OEM_MINUS
        0xbe => Some("."),  // VK_OEM_PERIOD
        0xbf => Some("/"),  // VK_OEM_2
        0xc0 => Some("`"),  // VK_OEM_3
        0xdb => Some("["),  // VK_OEM_4
        0xdc => Some("\\"), // VK_OEM_5
        0xdd => Some("]"),  // VK_OEM_6
        0xde => Some("'"),  // VK_OEM_7
        _ => None,
    }
}

#[cfg(target_os = "windows")]
fn windows_scancode_to_vk(scancode: u32) -> u16 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VSC_TO_VK, MapVirtualKeyW};

    // SAFETY: `MapVirtualKeyW` only queries the thread's active keyboard layout.
    unsafe { MapVirtualKeyW(scancode, MAPVK_VSC_TO_VK) as u16 }
}

#[cfg(target_os = "macos")]
fn windows_scancode_to_vk(_scancode: u32) -> u16 {
    0
}

#[cfg(target_os = "windows")]
fn windows_altgr_held() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_LCONTROL, VK_RMENU};

    // On keyboard layouts with AltGr, Windows sets both VK_LCONTROL and VK_RMENU
    // while AltGr is held (matching RegisterHotKey's MOD_CONTROL | MOD_ALT).
    // SAFETY: `GetKeyState` only queries thread virtual-key state.
    unsafe { GetKeyState(i32::from(VK_RMENU)) < 0 && GetKeyState(i32::from(VK_LCONTROL)) < 0 }
}

#[cfg(target_os = "macos")]
fn windows_altgr_held() -> bool {
    false
}

/// Resolves a pressed key to a token accepted by `hotkeys::parse`.
///
/// - On macOS, `global-hotkey` registers physical Carbon keycodes, so the
///   unshifted `physical_key` wins (avoiding shifted punctuation like `?` or
///   Option-composed glyphs like `π`).
/// - On Windows, `global-hotkey` registers layout-dependent virtual keys
///   (`VK_A`..`VK_Z`, `VK_OEM_*`). Translating the physical scancode through
///   `MapVirtualKeyW(..., MAPVK_VSC_TO_VK)` recovers the exact virtual key the
///   active layout assigns to that physical key (such as `Y`/`Z` on QWERTZ,
///   `-` on `Key::Slash`, and `#` -> `VK_OEM_2` on `Key::Backslash`) without
///   being confused by Shift/AltGr character composition.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn resolve_capture_key_token(
    key: egui::Key,
    physical_key: Option<egui::Key>,
    is_windows: bool,
    map_scancode_to_vk: &impl Fn(u32) -> u16,
) -> Option<&'static str> {
    if is_windows
        && let Some(phys) = physical_key
        && let Some(scancode) = windows_scancode_for_key(phys)
    {
        let vk = map_scancode_to_vk(scancode);
        if vk != 0 {
            return windows_vk_token(vk);
        }
    }
    physical_key
        .and_then(event_key_token)
        .or_else(|| event_key_token(key))
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn event_capture_outcome_with(
    key: egui::Key,
    physical_key: Option<egui::Key>,
    modifiers: egui::Modifiers,
    altgr: bool,
    is_windows: bool,
    map_scancode_to_vk: &impl Fn(u32) -> u16,
) -> Option<CaptureOutcome> {
    if is_modifier_key(key) || physical_key.is_some_and(is_modifier_key) {
        return None;
    }
    let ctrl = modifiers.ctrl || altgr;
    let alt = modifiers.alt || altgr;
    let shift = modifiers.shift;
    // On Windows, `modifiers.mac_cmd` is always false and `modifiers.command`
    // mirrors `ctrl`, so only map macOS Cmd to `"Super"`.
    let mac_cmd = !is_windows && modifiers.mac_cmd;
    let any_mod = ctrl || alt || shift || mac_cmd;
    if !any_mod && (physical_key == Some(egui::Key::Escape) || key == egui::Key::Escape) {
        return Some(CaptureOutcome::Cancelled);
    }
    let Some(token) = resolve_capture_key_token(key, physical_key, is_windows, map_scancode_to_vk)
    else {
        let os = if is_windows { "Windows" } else { "macOS" };
        return Some(CaptureOutcome::Failed(i18n::tf(
            "settings.hotkeys.unsupported_key",
            &[("key", key.name()), ("os", os)],
        )));
    };
    let mut parts = Vec::new();
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    if mac_cmd {
        parts.push("Super");
    }
    parts.push(token);
    let text = parts.join("+");
    Some(match crate::hotkeys::parse(&text) {
        Ok(spec) => CaptureOutcome::Hotkey(spec.to_string()),
        Err(e) => CaptureOutcome::Failed(e),
    })
}

/// Returns whether `Key::AltRight` was already down before this frame's events.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn alt_right_initial_state(events: &[egui::Event], alt_right_down_end: bool) -> bool {
    for event in events {
        if let egui::Event::Key {
            key,
            physical_key,
            pressed,
            repeat,
            ..
        } = event
            && (*key == egui::Key::AltRight || *physical_key == Some(egui::Key::AltRight))
        {
            return !pressed || *repeat;
        }
    }
    alt_right_down_end
}

/// Processes this frame's key events to capture a hotkey chord.
///
/// On Windows layouts with AltGr, `winit` intentionally clears both `ctrl` and
/// `alt` from `ModifiersChanged` while `AltRight` (AltGr) is held, even though
/// `RegisterHotKey` matches AltGr chords as `Ctrl+Alt`. Tracking `AltRight`
/// across the event stream (plus `GetKeyState` fallback) recovers `Ctrl+Alt`
/// when `AltRight` is held without `modifiers.alt` (leaving non-AltGr layouts,
/// where `modifiers.alt` is already set, unchanged).
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn event_capture_from_events(
    events: &[egui::Event],
    alt_right_down_end: bool,
    altgr_held: bool,
    is_windows: bool,
    map_scancode_to_vk: impl Fn(u32) -> u16,
) -> Option<CaptureOutcome> {
    let mut alt_right_down = alt_right_initial_state(events, alt_right_down_end);
    for event in events {
        let egui::Event::Key {
            key,
            physical_key,
            pressed,
            repeat,
            modifiers,
        } = event
        else {
            continue;
        };
        if *key == egui::Key::AltRight || *physical_key == Some(egui::Key::AltRight) {
            alt_right_down = *pressed;
            continue;
        }
        if !pressed || *repeat {
            continue;
        }
        let altgr = is_windows && (alt_right_down || altgr_held) && !modifiers.alt;
        if let Some(outcome) = event_capture_outcome_with(
            *key,
            *physical_key,
            *modifiers,
            altgr,
            is_windows,
            &map_scancode_to_vk,
        ) {
            return Some(outcome);
        }
    }
    None
}

/// macOS and Windows capture a hotkey from the window's own key events.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn event_capture(ui: &Ui) -> Option<CaptureOutcome> {
    ui.input(|input| {
        event_capture_from_events(
            &input.events,
            input.key_down(egui::Key::AltRight),
            windows_altgr_held(),
            cfg!(target_os = "windows"),
            windows_scancode_to_vk,
        )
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
        let outcome = |key, physical_key, modifiers| {
            event_capture_outcome_with(
                key,
                physical_key,
                modifiers,
                false,
                cfg!(target_os = "windows"),
                &|_| 0,
            )
        };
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
            egui::Key::AltRight,
            egui::Key::SuperLeft,
            egui::Key::SuperRight,
            egui::Key::Fn,
        ] {
            assert_eq!(outcome(modifier, Some(modifier), cmd_shift), None);
        }
        assert_eq!(
            outcome(egui::Key::Escape, None, egui::Modifiers::NONE),
            Some(CaptureOutcome::Cancelled)
        );
        assert_eq!(
            outcome(egui::Key::Slash, Some(egui::Key::Slash), ctrl),
            Some(CaptureOutcome::Hotkey("Ctrl+/".into()))
        );
        // Shift+/ emits logical Questionmark on macOS; physical Slash must win.
        assert_eq!(
            outcome(egui::Key::Questionmark, Some(egui::Key::Slash), ctrl_shift),
            Some(CaptureOutcome::Hotkey("Ctrl+Shift+/".into()))
        );
        assert_eq!(
            outcome(egui::Key::Num4, Some(egui::Key::Num4), opt_shift),
            Some(CaptureOutcome::Hotkey("Alt+Shift+4".into()))
        );
        assert_eq!(
            outcome(egui::Key::ArrowUp, Some(egui::Key::ArrowUp), ctrl),
            Some(CaptureOutcome::Hotkey("Ctrl+Up".into()))
        );
        assert_eq!(
            outcome(egui::Key::ArrowDown, Some(egui::Key::ArrowDown), ctrl),
            Some(CaptureOutcome::Hotkey("Ctrl+Down".into()))
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            outcome(egui::Key::PageUp, Some(egui::Key::PageUp), cmd_shift),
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
                outcome(egui::Key::PageUp, Some(egui::Key::PageUp), ctrl_command),
                Some(CaptureOutcome::Hotkey("Ctrl+Page_Up".into()))
            );
        }
        assert_eq!(
            outcome(egui::Key::F18, Some(egui::Key::F18), egui::Modifiers::NONE),
            Some(CaptureOutcome::Hotkey("F18".into()))
        );
        assert!(matches!(
            outcome(egui::Key::A, Some(egui::Key::A), egui::Modifiers::NONE),
            Some(CaptureOutcome::Failed(_))
        ));
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn windows_altgr_and_german_layout_capture_match_register_hotkey() {
        let key_ev = |key, physical_key, pressed, repeat, modifiers| egui::Event::Key {
            key,
            physical_key,
            pressed,
            repeat,
            modifiers,
        };
        let german_scancode_to_vk = |scancode: u32| -> u16 {
            match scancode {
                0x08 => 0x37, // Digit7 -> VK_7
                0x09 => 0x38, // Digit8 -> VK_8
                0x0c => 0xdb, // Minus -> VK_OEM_4 (`ß`)
                0x0d => 0xdd, // Equals -> VK_OEM_6 (`´`)
                0x15 => 0x5a, // KeyY -> VK_Z (QWERTZ)
                0x1a => 0xba, // OpenBracket -> VK_OEM_1 (`Ü`)
                0x1b => 0xbb, // CloseBracket -> VK_OEM_PLUS (`+`)
                0x27 => 0xc0, // Semicolon -> VK_OEM_3 (`Ö`)
                0x28 => 0xde, // Quote -> VK_OEM_7 (`Ä`)
                0x29 => 0xdc, // Backtick -> VK_OEM_5 (`^`)
                0x2b => 0xbf, // Backslash -> VK_OEM_2 (`#`)
                0x2c => 0x59, // KeyZ -> VK_Y (QWERTZ)
                0x35 => 0xbd, // Slash -> VK_OEM_MINUS (`-`)
                _ => 0,
            }
        };

        // AltGr held from a previous frame + Space pressed -> Ctrl+Alt+space.
        assert_eq!(
            event_capture_from_events(
                &[key_ev(
                    egui::Key::Space,
                    Some(egui::Key::Space),
                    true,
                    false,
                    egui::Modifiers::NONE
                )],
                true,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Ctrl+Alt+space".into()))
        );

        // Fast tap: AltGr down, Space down, Space up, AltGr up all in one frame.
        assert_eq!(
            event_capture_from_events(
                &[
                    key_ev(
                        egui::Key::AltRight,
                        Some(egui::Key::AltRight),
                        true,
                        false,
                        egui::Modifiers::NONE
                    ),
                    key_ev(
                        egui::Key::Space,
                        Some(egui::Key::Space),
                        true,
                        false,
                        egui::Modifiers::NONE
                    ),
                    key_ev(
                        egui::Key::Space,
                        Some(egui::Key::Space),
                        false,
                        false,
                        egui::Modifiers::NONE
                    ),
                    key_ev(
                        egui::Key::AltRight,
                        Some(egui::Key::AltRight),
                        false,
                        false,
                        egui::Modifiers::NONE
                    ),
                ],
                false,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Ctrl+Alt+space".into()))
        );

        // AltGr held from previous frame, Space pressed and AltGr released in this frame.
        assert_eq!(
            event_capture_from_events(
                &[
                    key_ev(
                        egui::Key::Space,
                        Some(egui::Key::Space),
                        true,
                        false,
                        egui::Modifiers::NONE
                    ),
                    key_ev(
                        egui::Key::AltRight,
                        Some(egui::Key::AltRight),
                        false,
                        false,
                        egui::Modifiers::NONE
                    ),
                ],
                false,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Ctrl+Alt+space".into()))
        );

        // Shift + AltGr + Space -> Ctrl+Alt+Shift+space.
        let shift = egui::Modifiers {
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            event_capture_from_events(
                &[key_ev(
                    egui::Key::Space,
                    Some(egui::Key::Space),
                    true,
                    false,
                    shift
                )],
                true,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Ctrl+Alt+Shift+space".into()))
        );

        // AltGr + 8 (produces `[` on German keyboards) must bind physical Digit8 -> Ctrl+Alt+8.
        assert_eq!(
            event_capture_from_events(
                &[key_ev(
                    egui::Key::OpenBracket,
                    Some(egui::Key::Num8),
                    true,
                    false,
                    egui::Modifiers::NONE
                )],
                true,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Ctrl+Alt+8".into()))
        );

        // Non-AltGr (US) layout: Right Alt sets modifiers.alt = true, so it stays Alt+space.
        let alt = egui::Modifiers {
            alt: true,
            ..Default::default()
        };
        assert_eq!(
            event_capture_from_events(
                &[key_ev(
                    egui::Key::Space,
                    Some(egui::Key::Space),
                    true,
                    false,
                    alt
                )],
                true,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Alt+space".into()))
        );

        // AltGr + Escape is a real chord, not Cancel; bare Escape still cancels.
        assert_eq!(
            event_capture_from_events(
                &[key_ev(
                    egui::Key::Escape,
                    Some(egui::Key::Escape),
                    true,
                    false,
                    egui::Modifiers::NONE
                )],
                true,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Ctrl+Alt+Escape".into()))
        );
        assert_eq!(
            event_capture_from_events(
                &[key_ev(
                    egui::Key::Escape,
                    Some(egui::Key::Escape),
                    true,
                    false,
                    egui::Modifiers::NONE
                )],
                false,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Cancelled)
        );

        // German QWERTZ keys map through scancode -> VK -> canonical token:
        let ctrl = egui::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        // Ctrl + Y (physical Z) -> Ctrl+Y; Ctrl + Z (physical Y) -> Ctrl+Z.
        assert_eq!(
            event_capture_from_events(
                &[key_ev(egui::Key::Y, Some(egui::Key::Z), true, false, ctrl)],
                false,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Ctrl+Y".into()))
        );
        assert_eq!(
            event_capture_from_events(
                &[key_ev(egui::Key::Z, Some(egui::Key::Y), true, false, ctrl)],
                false,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Ctrl+Z".into()))
        );
        // Ctrl + - (physical Slash) -> Ctrl+- (VK_OEM_MINUS).
        assert_eq!(
            event_capture_from_events(
                &[key_ev(
                    egui::Key::Minus,
                    Some(egui::Key::Slash),
                    true,
                    false,
                    ctrl
                )],
                false,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Ctrl+-".into()))
        );
        // Ctrl + # (physical Backslash) -> Ctrl+/ (VK_OEM_2, displayed as `#` on DE).
        assert_eq!(
            event_capture_from_events(
                &[key_ev(
                    egui::Key::Backslash,
                    Some(egui::Key::Backslash),
                    true,
                    false,
                    ctrl
                )],
                false,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Ctrl+/".into()))
        );
        // Ctrl + Shift + 7 (produces `/` on DE) -> Ctrl+Shift+7 (VK_7, not VK_OEM_2).
        let ctrl_shift = egui::Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            event_capture_from_events(
                &[key_ev(
                    egui::Key::Slash,
                    Some(egui::Key::Num7),
                    true,
                    false,
                    ctrl_shift
                )],
                false,
                false,
                true,
                german_scancode_to_vk,
            ),
            Some(CaptureOutcome::Hotkey("Ctrl+Shift+7".into()))
        );
        // Unregistrable VK (such as UK VK_OEM_8 = 0xDF on Backtick) must fail honestly
        // rather than silently binding to the wrong US key.
        assert!(matches!(
            event_capture_from_events(
                &[key_ev(
                    egui::Key::Backtick,
                    Some(egui::Key::Backtick),
                    true,
                    false,
                    ctrl
                )],
                false,
                false,
                true,
                |_| 0xdf,
            ),
            Some(CaptureOutcome::Failed(_))
        ));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_vk_token_matches_win32_constants() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            VK_0, VK_9, VK_A, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7,
            VK_OEM_8, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_Y, VK_Z,
        };

        assert_eq!(windows_vk_token(VK_0), Some("0"));
        assert_eq!(windows_vk_token(VK_9), Some("9"));
        assert_eq!(windows_vk_token(VK_A), Some("a"));
        assert_eq!(windows_vk_token(VK_Y), Some("y"));
        assert_eq!(windows_vk_token(VK_Z), Some("z"));
        assert_eq!(windows_vk_token(VK_OEM_1), Some(";"));
        assert_eq!(windows_vk_token(VK_OEM_PLUS), Some("="));
        assert_eq!(windows_vk_token(VK_OEM_COMMA), Some(","));
        assert_eq!(windows_vk_token(VK_OEM_MINUS), Some("-"));
        assert_eq!(windows_vk_token(VK_OEM_PERIOD), Some("."));
        assert_eq!(windows_vk_token(VK_OEM_2), Some("/"));
        assert_eq!(windows_vk_token(VK_OEM_3), Some("`"));
        assert_eq!(windows_vk_token(VK_OEM_4), Some("["));
        assert_eq!(windows_vk_token(VK_OEM_5), Some("\\"));
        assert_eq!(windows_vk_token(VK_OEM_6), Some("]"));
        assert_eq!(windows_vk_token(VK_OEM_7), Some("'"));
        assert_eq!(windows_vk_token(VK_OEM_8), None);
    }
}

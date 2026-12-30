//! The state machine behind every job: record, transcribe, process, deliver.
//!
//! One engine thread owns all state. Hotkeys, the tray, and the UI send it
//! [`Command`]s; it publishes what the UI needs through [`Shared`]. Network and
//! output work runs on a job thread that can be abandoned, so a stuck server
//! never blocks the engine and Cancel always works.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::audio::{self, Recorder};
use crate::audio_file;
use crate::config::{Config, HotkeyMode, SttConfig};
use crate::http::Timeouts;
use crate::output::{self, Delivery};
use crate::pick;
#[cfg(target_os = "macos")]
use crate::picture;
use crate::picture::Picture;
use crate::reader::{self, Progress};
use crate::secrets::{self, Account};
use crate::stats;
use crate::{capture, history, hotkeys, i18n, inbox, languages, launcher, llm, stt};

/// What a hotkey does. New kinds of job slot in here and in `run_job`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Dictation,
    Ask,
    Translate,
    /// Switches to the next spoken language, also while recording. Runs no job.
    SwitchLanguage,
    /// Captures a screen area and reads/describes it with a vision model.
    Image,
    /// Captures the full desktop and reads/describes it with a vision model.
    ImageFull,
    /// Polishes selected written text in a before/after review window.
    Polish,
    /// Records a spoken editing instruction and applies it to the selected text (or active Polish draft).
    VoiceEdit,
    /// Captures a quick voice note directly into the Voice Inbox without stealing focus.
    InboxCapture,
    /// Opens or toggles the Voice Inbox triage window. Runs no job.
    Inbox,
    /// Captures a screen area as a general screenshot (clipboard and/or file).
    ScreenshotArea,
    /// Captures the full desktop as a general screenshot (clipboard and/or file).
    ScreenshotFull,
    /// Reads the selected text aloud. Runs no job: the reader plays alongside them.
    ReadAloud,
    /// Opens the Transcribe window. Runs no job.
    Transcribe,
    /// Opens the fast Spotlight-style app & AI launcher. Runs no job.
    Launcher,
    /// Records a spoken command to control apps or OS actions directly.
    VoiceCommand,
    /// Opens or focuses the Settings window. Runs no job.
    Settings,
    /// Toggles the floating keyboard shortcuts cheat sheet. Runs no job.
    Shortcuts,
}

impl Role {
    /// Every role with a hotkey, in the order Settings lists them.
    pub const ALL: [Role; 18] = [
        Role::Launcher,
        Role::VoiceCommand,
        Role::Dictation,
        Role::Ask,
        Role::Translate,
        Role::SwitchLanguage,
        Role::Polish,
        Role::VoiceEdit,
        Role::InboxCapture,
        Role::Inbox,
        Role::Image,
        Role::ImageFull,
        Role::ScreenshotArea,
        Role::ScreenshotFull,
        Role::ReadAloud,
        Role::Transcribe,
        Role::Settings,
        Role::Shortcuts,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Role::Dictation => i18n::t("engine.roles.dictation"),
            Role::Ask => i18n::t("engine.roles.ask"),
            Role::Translate => i18n::t("engine.roles.translate"),
            Role::SwitchLanguage => i18n::t("engine.roles.switch_language"),
            Role::Polish => i18n::t("engine.roles.polish"),
            Role::VoiceEdit => i18n::t("engine.roles.voice_edit"),
            Role::InboxCapture => i18n::t("engine.roles.inbox_capture"),
            Role::Inbox => i18n::t("engine.roles.inbox"),
            Role::Image => i18n::t("engine.roles.image"),
            Role::ImageFull => i18n::t("engine.roles.image_full"),
            Role::ScreenshotArea => i18n::t("engine.roles.screenshot_area"),
            Role::ScreenshotFull => i18n::t("engine.roles.screenshot_full"),
            Role::ReadAloud => i18n::t("common.actions.read_aloud"),
            Role::Transcribe => i18n::t("engine.roles.transcribe"),
            Role::Launcher => i18n::t("engine.roles.launcher"),
            Role::VoiceCommand => i18n::t("engine.roles.voice_command"),
            Role::Settings => i18n::t("engine.roles.settings"),
            Role::Shortcuts => i18n::t("engine.roles.shortcuts"),
        }
    }

    pub fn hotkey(self, config: &Config) -> &str {
        config.hotkeys.active(self)
    }

    /// What the pill and the tray say while the language model works.
    pub fn working_label(self) -> &'static str {
        match self {
            Role::Dictation | Role::Polish => i18n::t("engine.working.polishing"),
            Role::VoiceEdit => i18n::t("engine.working.applying_edit"),
            Role::InboxCapture => i18n::t("engine.working.saving_note"),
            Role::Inbox => i18n::t("engine.working.opening_inbox"),
            Role::Translate => i18n::t("engine.working.translating"),
            Role::SwitchLanguage => i18n::t("engine.working.switching_language"),
            Role::Ask => i18n::t("engine.working.thinking"),
            Role::Image | Role::ImageFull => i18n::t("engine.working.reading_image"),
            Role::ScreenshotArea | Role::ScreenshotFull => {
                i18n::t("engine.working.saving_screenshot")
            }
            Role::ReadAloud => i18n::t("engine.working.reading_aloud"),
            Role::Transcribe => i18n::t("engine.working.transcribing"),
            Role::Launcher => i18n::t("engine.working.launching"),
            Role::VoiceCommand => i18n::t("engine.working.understanding"),
            Role::Settings => i18n::t("engine.working.opening_settings"),
            Role::Shortcuts => i18n::t("engine.working.opening_shortcuts"),
        }
    }
}

/// What the built-in capture path is capturing for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureTarget {
    ReadImage,
    ReadImageFull,
    ScreenshotArea,
}

/// Output produced by the built-in area selector overlay.
pub enum CapturedInput {
    Picture(Arc<Picture>),
    Shot(capture::ScreenShot),
}

pub enum Command {
    Press(Role),
    Release(Role),
    /// Start or stop from a menu: ignores the hotkey mode.
    Toggle(Role),
    Cancel,
    /// Sends the newest recording that gave no result again.
    RetryRecording,
    Config(Box<Config>),
    /// Speak this language from now on (a code, or empty to detect it).
    SpeakLanguage(String),
    /// API keys changed in the keychain: read them again.
    ReloadKeys,
    Keys(Keys),
    Notice(String),
    /// A short positive confirmation shown on the status pill (e.g. "Started Firefox").
    ShowInfo(String),
    /// Executes an already-confirmed or safe launcher action off the UI thread.
    ExecuteLauncherAction(launcher::Action),
    /// Executes a confirmed or clarified voice command action off the UI thread.
    ExecuteVoiceAction {
        action: launcher::Action,
        spoken: String,
    },
    /// Counts an opening of the shortcuts cheat sheet in local stats.
    RecordShortcutsOpened,
    /// Opens an inline launcher AI answer in the full Ask window.
    OpenAskAnswer {
        question: String,
        answer: String,
    },
    /// The hotkeys that could not be registered, after the set changed on its own
    /// (a hotkey another program held became free, or the keyboard layout changed).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    HotkeyErrors(Vec<(Role, String)>),
    JobStage(u64, Stage),
    JobDone(u64, Result<Outcome, JobError>),
    /// A capture job has its picture: it becomes the image window's picture.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    ImageCaptured(u64, Arc<Picture>),
    /// Outcome of the built-in region selector overlay for AI image reading (Linux and Windows).
    CaptureResult(Result<Option<CapturedInput>, String>),
    /// Outcome of the built-in region selector overlay for a general screenshot (Linux and Windows).
    ScreenshotCaptured(Result<Option<capture::ScreenShot>, String>),
    /// Outcome of delivering a general screenshot (area or full screen).
    ScreenshotDone(Result<capture::ScreenshotOutcome, String>),
    /// A job about the picture knows what it asks (a spoken question, transcribed).
    ImagePending(u64, String),
    /// From the image window: read a picture the user pasted, dropped, or opened.
    ImageNew(Arc<Picture>),
    /// From History: reopen a saved picture in the image window without running a new read.
    ImageOpen(Arc<Picture>),
    /// From the image window: one more request about its picture.
    ImageAsk(llm::ImageRequest),
    /// The image window closed: its picture and conversation are dropped.
    ImageClosed,
    /// From the image window: paste the text into the app focus returns to.
    Insert(String),
    /// Selection capture finished for the Voice edit shortcut (before recording starts).
    VoiceEditCaptured {
        id: u64,
        text: Option<String>,
        pressed_at: Instant,
    },
    /// Selection capture finished for the Polish selected text shortcut.
    PolishCaptured(Option<String>),
    /// From the Polish window: start polishing this original text.
    PolishStart {
        text: String,
        from_selection: bool,
    },
    /// From the Polish window: refine the latest polished draft with an instruction.
    PolishRefine {
        instruction: String,
        current_text: Option<String>,
    },
    /// From the Polish window: toggle voice recording to speak a refinement instruction.
    PolishVoiceRefine {
        current_text: Option<String>,
    },
    /// Updates the pending label on the active Polish session once speech is transcribed.
    PolishPending(u64, String),
    /// From a job: what the recording says, kept so a retry need not transcribe again.
    Transcribed(u64, Transcribed),
    /// Copies the last text written into an app (tray).
    CopyLastText,
    /// Records an archived Voice Inbox note in local stats.
    RecordInboxArchived,
    /// From the Voice Inbox window: toggle voice recording to speak edits for a specific note.
    InboxVoiceEdit {
        note_id: String,
    },
    /// Reports a saved Voice Inbox note on the Status Pill.
    InboxNotice {
        note_id: String,
        title: String,
    },
    /// From the Polish window: apply (replace or copy) the chosen polished text
    /// and record the before/after pair in History when enabled.
    PolishApply {
        text: String,
        replace: bool,
    },
    /// From History: reopen a past Polish entry in the Polish window.
    PolishOpen {
        original: String,
        polished: String,
    },
    /// The Polish window closed: cancel any in-flight polish and drop the session.
    PolishClosed,
    /// Read this text aloud, replacing any reading in progress.
    Read(String),
    /// Read this text aloud with a specific voice id/preset (e.g. voice preview).
    ReadWithVoice {
        text: String,
        voice: String,
    },
    TogglePauseReading,
    SeekReading(reader::Seek),
    /// Updates playback volume live without writing config on every slider frame.
    SetReadVolume(f32),
    StopReading,
    ReadProgress(u64, Progress),
    ReadDone(u64, ReadEnd),
    Shutdown,
}

#[derive(Debug, Clone, Default)]
pub struct Keys {
    pub stt: Option<String>,
    pub llm: Option<String>,
    pub tts: Option<String>,
}

impl Keys {
    /// The key for the voice model, following `tts.same_server`.
    fn for_tts(&self, config: &Config) -> Option<String> {
        if config.tts.same_server {
            self.stt.clone()
        } else {
            self.tts.clone()
        }
    }
}

/// How a reading ended.
#[derive(Debug)]
pub enum ReadEnd {
    Finished(reader::Summary),
    /// The hotkey found no selected text and nothing on the clipboard.
    NothingSelected,
    Failed(String),
}

/// What is being read aloud, for the pill, the tray, and the windows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    /// The piece playing or awaited, from 1; 0 before the first is ready.
    pub part: usize,
    pub parts: usize,
    /// Nothing plays yet: the voice model is rendering.
    pub waiting: bool,
    pub paused: bool,
    pub since: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Uploading,
    Transcribing,
    Working,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    Idle,
    /// The area selector is open for the user to pick part of the screen.
    Capturing {
        since: Instant,
    },
    Recording {
        role: Role,
        since: Instant,
    },
    Uploading {
        role: Role,
        since: Instant,
    },
    Transcribing {
        role: Role,
        since: Instant,
    },
    Working {
        role: Role,
        since: Instant,
    },
}

impl Phase {
    pub fn is_idle(&self) -> bool {
        matches!(self, Phase::Idle)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoticeKind {
    Error,
    Info,
    /// The spoken language changed; the pill shows the ones to switch between.
    Language,
    Screenshot {
        saved: Option<PathBuf>,
    },
    Inbox {
        note_id: String,
    },
    /// A recording gave no result but is kept, so the notice offers Retry.
    Kept {
        failed: bool,
    },
}

impl NoticeKind {
    pub fn is_error(&self) -> bool {
        matches!(self, NoticeKind::Error | NoticeKind::Kept { failed: true })
    }
}

#[derive(Debug, Clone)]
pub struct Notice {
    pub text: String,
    pub at: Instant,
    pub kind: NoticeKind,
}

/// The languages the user switches between and the one spoken now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpokenLanguages {
    pub list: Vec<String>,
    pub current: String,
}

impl SpokenLanguages {
    fn of(stt: &SttConfig) -> Self {
        Self {
            list: stt.spoken_languages(),
            current: stt.spoken_language(),
        }
    }

    /// Whether there is more than one, so that showing the current one helps.
    pub fn can_switch(&self) -> bool {
        self.list.len() > 1
    }
}

/// What an Ask job produced, shown in the Ask window.
#[derive(Debug, Clone)]
pub struct AskContent {
    pub question: Option<String>,
    pub answer: Result<String, String>,
}

/// The picture in the image window and the conversation about it. Lives only
/// in memory and goes when the window closes.
#[derive(Debug, Clone)]
pub struct ImageSession {
    /// New for every picture, so the window knows to replace its preview.
    pub id: u64,
    pub picture: Arc<Picture>,
    pub turns: Vec<ImageTurn>,
    /// What is being worked on, shown while waiting.
    pub pending: Option<String>,
    /// Why the last request failed, until the next one.
    pub error: Option<String>,
    /// Saved history filename for this picture once written, so follow-ups reuse it.
    pub history_image: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ImageTurn {
    /// The request as people read it ("Read the image", or the question).
    pub request: String,
    /// The message the model got for it, sent again as the conversation grows.
    pub instruction: String,
    pub spoken: bool,
    pub reply: llm::ImageReply,
    /// The reply went to the clipboard on its own (`image.auto_copy`).
    pub copied: bool,
    /// Saved history filename when history kept the picture on this turn.
    pub history_image: Option<String>,
}

impl ImageTurn {
    /// The reply as the model wrote it, marker included, for later requests.
    fn reply_for_model(&self) -> String {
        match self.reply.kind {
            Some(kind) => format!("[{}]\n{}", kind.label().to_lowercase(), self.reply.text),
            None => self.reply.text.clone(),
        }
    }
}

/// One polished draft produced during a Polish session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolishRevision {
    /// Follow-up instruction that produced this revision (`None` for the initial polish).
    pub instruction: Option<String>,
    pub text: String,
}

/// Selected text being polished and iteratively refined in the Polish window.
#[derive(Debug, Clone)]
pub struct PolishSession {
    /// New for every polish session, so the window resets its draft state cleanly.
    pub id: u64,
    pub original: String,
    pub revisions: Vec<PolishRevision>,
    /// Shown while waiting for the language model.
    pub pending: Option<String>,
    /// Why the last polish request failed, until the next one.
    pub error: Option<String>,
    /// True when triggered from selected text in another app (offers Replace).
    pub from_selection: bool,
    /// Latest model and LLM duration, recorded to History when applied.
    pub llm_model: Option<String>,
    pub llm_ms: u64,
    /// Avoids writing duplicate history entries if Copy is clicked repeatedly on the same draft.
    pub last_recorded: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub phase: Phase,
    /// The language the next (or running) recording is heard in.
    pub spoken: SpokenLanguages,
    /// The latest error, shown in the pill for a few seconds.
    pub notice: Option<Notice>,
    /// The latest error, shown in Settings with its age. A later success keeps
    /// it: a problem that comes and goes must stay findable.
    pub last_error: Option<String>,
    /// When `last_error` happened (Unix seconds).
    pub last_error_at: u64,
    /// Recordings without a result that Retry can send again.
    pub kept_recordings: usize,
    /// Cancelling the running job would keep its recording for Retry.
    pub cancel_keeps: bool,
    pub ask: Option<AskContent>,
    /// Bumped for every new Ask result so the window can reopen.
    pub ask_seq: u64,
    /// The image window's picture and conversation, while it has one.
    pub image: Option<ImageSession>,
    /// Bumped when a new picture arrives, so the image window opens and comes forward.
    pub image_seq: u64,
    /// The Polish window's active before/after session, while it has one.
    pub polish: Option<PolishSession>,
    /// Bumped when a new Polish session starts, so the Polish window opens and comes forward.
    pub polish_seq: u64,
    /// Bumped whenever the stored history changes, so an open History page reloads.
    pub data_rev: u64,
    pub hotkey_errors: Vec<(Role, String)>,
    /// Text being read aloud, alongside whatever job runs.
    pub reading: Option<Reading>,
    /// True while a general screenshot capture (area or full screen) is running
    /// independently of AI jobs, so the status pill stays out of the frame.
    pub capturing_screenshot: bool,
    /// Note id currently being voice-edited inside the Voice Inbox window.
    pub inbox_editing_note: Option<String>,
}

impl Status {
    pub fn set_last_error(&mut self, message: String) {
        self.last_error = Some(message);
        self.last_error_at = history::unix_now();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndicatorKind {
    Idle,
    Recording,
    Busy,
    Error,
}

/// What the tray shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Indicator {
    pub kind: IndicatorKind,
    pub tooltip: String,
}

pub enum UiRequest {
    ShowSettings,
    /// Open Settings directly on the Hotkeys page.
    ShowHotkeysSettings,
    /// Open Settings where the spoken languages are chosen.
    ShowLanguageSettings,
    /// The engine switched the spoken language: save it.
    SaveSpokenLanguage(String),
    /// Toggle the floating keyboard shortcuts cheat sheet overlay.
    ToggleShortcuts,
    /// Open the image window without a picture, to paste, drop, or open one.
    ShowImage,
    /// Open the Transcribe window, with an audio file to transcribe when one is given.
    ShowTranscribe(Option<PathBuf>),
    /// Open the Polish window (for pasting/typing text when opened from Settings/tray).
    ShowPolish,
    /// Toggle the floating Voice Inbox triage window.
    ToggleInbox,
    /// Open the Voice Inbox window, optionally highlighting a specific note id.
    OpenInbox(Option<String>),
    /// Open the built-in screen region selector overlay (Linux and Windows).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    StartCapture(CaptureTarget),
    /// Open the Read aloud window, to paste text to read.
    ShowReader,
    /// Toggle the Spotlight-style launcher window.
    ToggleLauncher,
    /// Open the launcher in confirmation mode for a guarded OS command.
    OpenLauncherConfirm {
        action: launcher::Action,
        spoken: Option<String>,
    },
    /// Open the launcher in clarification mode for an ambiguous voice command.
    OpenLauncherClarify {
        spoken: String,
        question: String,
        candidates: Vec<launcher::Action>,
    },
    Quit,
}

type Subscriber = Box<dyn Fn(&Indicator) + Send + Sync>;

/// State shared between the engine thread and the UI.
pub struct Shared {
    status: Mutex<Status>,
    /// Loudest audio buffer (RMS) since the UI last took it (`f32` bits).
    pub level: Arc<AtomicU32>,
    commands: OnceLock<Sender<Command>>,
    waker: OnceLock<Box<dyn Fn() + Send + Sync>>,
    subscribers: Mutex<Vec<Subscriber>>,
    indicator: Mutex<Option<Indicator>>,
    ui_requests: Mutex<Vec<UiRequest>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Shared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            status: Mutex::new(Status {
                phase: Phase::Idle,
                spoken: SpokenLanguages::default(),
                notice: None,
                last_error: None,
                last_error_at: 0,
                kept_recordings: 0,
                cancel_keeps: false,
                ask: None,
                ask_seq: 0,
                image: None,
                image_seq: 0,
                polish: None,
                polish_seq: 0,
                data_rev: 0,
                hotkey_errors: Vec::new(),
                reading: None,
                capturing_screenshot: false,
                inbox_editing_note: None,
            }),
            level: Arc::new(AtomicU32::new(0)),
            commands: OnceLock::new(),
            waker: OnceLock::new(),
            subscribers: Mutex::new(Vec::new()),
            indicator: Mutex::new(None),
            ui_requests: Mutex::new(Vec::new()),
        })
    }

    pub fn status(&self) -> Status {
        lock(&self.status).clone()
    }

    pub fn data_rev(&self) -> u64 {
        lock(&self.status).data_rev
    }

    /// Records that the stored history or stats changed and wakes the UI.
    pub fn bump_data_rev(&self) {
        self.update(|s| s.data_rev += 1);
    }

    /// The loudest level since the last call, resetting it.
    pub fn take_level(&self) -> f32 {
        f32::from_bits(self.level.swap(0, Ordering::Relaxed))
    }

    pub fn update<R>(&self, change: impl FnOnce(&mut Status) -> R) -> R {
        let result = change(&mut lock(&self.status));
        self.wake();
        result
    }

    /// Makes the UI run a frame.
    pub fn wake(&self) {
        if let Some(waker) = self.waker.get() {
            waker();
        }
    }

    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        let _ = self.waker.set(Box::new(waker));
    }

    pub fn send(&self, command: Command) {
        if let Some(tx) = self.commands.get() {
            let _ = tx.send(command);
        }
    }

    /// Calls `subscriber` with the current indicator now and on every change.
    pub fn subscribe(&self, subscriber: impl Fn(&Indicator) + Send + Sync + 'static) {
        if let Some(current) = lock(&self.indicator).as_ref() {
            subscriber(current);
        }
        lock(&self.subscribers).push(Box::new(subscriber));
    }

    fn publish(&self, indicator: &Indicator) {
        *lock(&self.indicator) = Some(indicator.clone());
        for subscriber in lock(&self.subscribers).iter() {
            subscriber(indicator);
        }
    }

    pub fn request_ui(&self, request: UiRequest) {
        lock(&self.ui_requests).push(request);
        self.wake();
    }

    pub fn take_ui_requests(&self) -> Vec<UiRequest> {
        std::mem::take(&mut *lock(&self.ui_requests))
    }
}

// ---------------------------------------------------------------- jobs

#[derive(Debug)]
pub enum Outcome {
    Delivered(Delivery),
    /// Dictation delivered as spoken, because the language model failed.
    Unpolished {
        error: String,
    },
    Answer {
        question: String,
        answer: String,
    },
    Image(ImageTurn),
    Polish {
        revision: PolishRevision,
        llm_model: Option<String>,
        llm_ms: u64,
    },
    /// Global voice-directed edit ready for diff review in the Polish window.
    VoiceEditReview {
        original: String,
        instruction: String,
        edited: String,
        llm_model: Option<String>,
        llm_ms: u64,
    },
    /// A Voice Inbox capture finished and was written to disk.
    InboxSaved {
        note_id: String,
        title: String,
    },
    /// Nothing to show: the user backed out of the screenshot tool (macOS).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Quiet,
    /// Outcome of a VoiceCommand job: execute immediately, confirm, clarify, or reject.
    VoiceCommand {
        spoken: String,
        resolution: launcher::VoiceResolution,
        timings: history::Timings,
        upload: history::Upload,
        usage: llm::Usage,
        stt_model: String,
        llm_model: Option<String>,
        used_llm: bool,
    },
}

#[derive(Debug)]
pub struct JobError {
    pub message: String,
    pub question: Option<String>,
}

impl From<String> for JobError {
    fn from(message: String) -> Self {
        Self {
            message,
            question: None,
        }
    }
}

struct Job {
    /// Length of the recording, for the history timings.
    audio_ms: u64,
    /// When recording stopped; the total time is measured from here.
    stopped_at: Instant,
    role: Role,
    config: Config,
    keys: Keys,
    samples: Arc<[i16]>,
    /// From an earlier try.
    transcript: Option<Transcribed>,
    cancel: Arc<AtomicBool>,
}

/// The keys the engine already has, or `load()` run by the caller. The keychain
/// can block on an unlock prompt, so only job threads call this with a loader.
fn resolve_keys(known: Option<Keys>, load: impl FnOnce() -> Keys) -> Keys {
    known.unwrap_or_else(load)
}

/// The hotkey was pressed at `pressed_at`; how long it has been held by `now`.
fn held_for(pressed_at: Instant, now: Instant) -> Duration {
    now.saturating_duration_since(pressed_at)
}

/// A short, content-free label for an error, safe to log: the service and the
/// HTTP status or failure kind, never the message text (which may echo server replies).
fn error_category(message: &str) -> String {
    let service = if message.starts_with(crate::stt::SERVICE) {
        "stt"
    } else if message.starts_with(crate::llm::SERVICE) {
        "llm"
    } else if message.starts_with(crate::tts::SERVICE) {
        "tts"
    } else if message.starts_with(crate::tts::LIBRARY) {
        "voice library"
    } else {
        "app"
    };
    let kind = if let Some(status) = message
        .split_once("HTTP ")
        .map(|(_, rest)| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .filter(|digits| !digits.is_empty())
    {
        format!("http {status}")
    } else if message.contains("timed out") {
        "timeout".into()
    } else if message.contains("connection refused") {
        "connection refused".into()
    } else if message.contains("host not found") {
        "host not found".into()
    } else {
        "failed".into()
    };
    format!("{service} {kind}")
}

/// The language model's name when one ran for the job.
fn llm_model_used(config: &Config, timings: history::Timings) -> Option<&str> {
    timings
        .llm_ms
        .is_some()
        .then_some(config.llm.model.as_str())
}

/// A finished job as the history and stats keep it.
struct Record<'a> {
    role: Role,
    /// What was said, or for a picture what was asked of it.
    transcript: &'a str,
    output: &'a str,
    timings: history::Timings,
    /// The recording as it was sent; `None` when nothing was spoken, such as
    /// an image request from a button.
    upload: Option<history::Upload>,
    /// Explicit translation target (used by image translations; voice
    /// translations default to `config.translate.target_language`).
    target_language: Option<&'a str>,
    image: Option<stats::ImageInfo>,
    history_image: Option<&'a str>,
}

impl<'a> Record<'a> {
    fn stt_model<'c>(&self, config: &'c Config) -> Option<&'c str> {
        self.upload.is_some().then_some(config.stt.model.as_str())
    }

    fn target_language<'c>(&'a self, config: &'c Config) -> Option<&'c str>
    where
        'a: 'c,
    {
        self.target_language.or_else(|| {
            (self.role == Role::Translate).then_some(config.translate.target_language.as_str())
        })
    }
}

/// Counts a finished job in the stats and, when enabled, stores it in the
/// history. Runs on the job thread; failures are logged as a category and never
/// fail the job.
fn record_job(config: &Config, record: &Record, usage: llm::Usage) {
    record_history(config, record);
    let Record {
        role,
        transcript,
        output,
        timings,
        image,
        ..
    } = *record;
    let job = stats::Job {
        role,
        transcript,
        output,
        uploaded_bytes: record.upload.map_or(0, |u| u.bytes),
        timings,
        usage,
        stt_model: record.stt_model(config),
        llm_model: llm_model_used(config, timings),
        target_language: record.target_language(config),
        image,
    };
    if stats::Store::open()
        .and_then(|store| store.record(&job, history::unix_now()))
        .is_err()
    {
        log::warn!("stats write failed");
    }
}

/// The history entry for a finished job: what was said and produced, how long
/// it took, and the models that ran (the language model only if it did).
fn history_entry(config: &Config, record: &Record) -> Option<history::Entry> {
    let Record {
        role,
        transcript,
        output,
        timings,
        ..
    } = *record;
    let mut entry = history::Entry::now(
        history::Kind::of(role)?,
        transcript.to_string(),
        output.to_string(),
    )
    .with_timings(timings)
    .with_upload(record.upload)
    .with_models(
        record.stt_model(config).unwrap_or(""),
        llm_model_used(config, timings),
    );
    if let Some(language) = record.target_language(config) {
        entry = entry.with_target_language(language.to_string());
    }
    if let Some(image) = record.history_image {
        entry = entry.with_image(image.to_string());
    }
    Some(entry)
}

/// Saves a finished job to the history when the user enabled it. Runs on the
/// job thread; a failure is logged as a category and never fails the job.
/// Returns whether an entry was stored.
fn record_history(config: &Config, record: &Record) -> bool {
    if !config.history.enabled {
        return false;
    }
    let Some(entry) = history_entry(config, record) else {
        return false;
    };
    let result = history::Store::open()
        .and_then(|store| store.append(&entry, config.history.max_entries as usize));
    if result.is_err() {
        log::warn!("history write failed");
    }
    result.is_ok()
}

/// Builds a `History` entry for a general screenshot (area or full screen).
fn screenshot_history_entry(
    width: u32,
    height: u32,
    full: bool,
    outcome: &capture::ScreenshotOutcome,
    image: Option<String>,
) -> history::Entry {
    let kind_label = if full {
        i18n::t("engine.history.full_screen")
    } else {
        i18n::t("engine.history.area")
    };
    let transcript = format!("{kind_label} \u{b7} {width} \u{d7} {height}");
    let detail = match (&outcome.saved, outcome.copied) {
        (Some(path), _) => path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| i18n::t("engine.history.saved").into()),
        (None, true) => i18n::t("engine.history.copied_to_clipboard").into(),
        (None, false) => i18n::t("engine.history.captured").into(),
    };
    let output = format!("{transcript} \u{b7} {detail}");
    let mut entry = history::Entry::now(history::Kind::Screenshot, transcript, output);
    if let Some(name) = image {
        entry = entry.with_image(name);
    }
    if let Some(path) = &outcome.saved {
        entry = entry.with_file(path);
    }
    entry
}

/// Saves a general screenshot (with its compact 1280 px preview) to local
/// History when the user opted in. Never fails the screenshot itself.
fn record_screenshot_history(
    shot: &capture::ScreenShot,
    full: bool,
    outcome: &capture::ScreenshotOutcome,
    history_cfg: &crate::config::HistoryConfig,
) {
    let Ok(store) = history::Store::open() else {
        log::warn!("history write failed");
        return;
    };
    let image = crate::picture::encode_history_jpeg(shot.width, shot.height, &shot.rgba)
        .ok()
        .and_then(|jpeg| store.save_image(&jpeg).ok());
    let entry = screenshot_history_entry(shot.width, shot.height, full, outcome, image);
    if store
        .append(&entry, history_cfg.max_entries as usize)
        .is_err()
    {
        log::warn!("history write failed");
    }
}

/// Context attached when a launcher action originated from a Voice command.
struct VoiceExecution {
    spoken: String,
    timings: Option<history::Timings>,
    upload: Option<history::Upload>,
    stt_model: Option<String>,
    llm_model: Option<String>,
    confirmed: bool,
}

fn stats_kind_for_action(action: &launcher::Action) -> Option<stats::LauncherActionKind> {
    match action {
        launcher::Action::LaunchApp { name, .. } => {
            Some(stats::LauncherActionKind::AppLaunch(name.clone()))
        }
        launcher::Action::FocusApp { name, .. } => {
            Some(stats::LauncherActionKind::AppSwitch(name.clone()))
        }
        launcher::Action::CloseApp { .. } => Some(stats::LauncherActionKind::AppClose),
        launcher::Action::SetVolume(_)
        | launcher::Action::AdjustVolume(_)
        | launcher::Action::ToggleMute
        | launcher::Action::Mute
        | launcher::Action::Unmute => Some(stats::LauncherActionKind::Volume),
        launcher::Action::LockScreen
        | launcher::Action::Sleep
        | launcher::Action::Reboot
        | launcher::Action::Shutdown
        | launcher::Action::LogOut => Some(stats::LauncherActionKind::System),
        launcher::Action::RunTool(_)
        | launcher::Action::AddInboxNote(_)
        | launcher::Action::AskAi(_) => None,
    }
}

fn launcher_history_entry(
    action: &launcher::Action,
    message: &str,
    voice: Option<&VoiceExecution>,
) -> history::Entry {
    match voice {
        Some(v) => {
            let mut entry = history::Entry::now(
                history::Kind::VoiceCommand,
                v.spoken.clone(),
                message.to_string(),
            );
            if let Some(timings) = v.timings {
                entry = entry.with_timings(timings);
            }
            entry = entry.with_upload(v.upload);
            entry = entry.with_models(v.stt_model.as_deref().unwrap_or(""), v.llm_model.as_deref());
            entry
        }
        None => history::Entry::now(history::Kind::Launcher, action.title(), message.to_string()),
    }
}

fn record_launcher_outcome(
    action: &launcher::Action,
    message: &str,
    voice: Option<&VoiceExecution>,
    history_cfg: &crate::config::HistoryConfig,
    shared: &Shared,
) {
    let now = history::unix_now();
    if let Some(kind) = stats_kind_for_action(action) {
        let from_voice = voice.is_some();
        let confirmed = voice.is_some_and(|v| v.confirmed);
        if stats::Store::open()
            .and_then(|s| s.record_launcher_action(&kind, from_voice, confirmed, now))
            .is_err()
        {
            log::warn!("stats write failed");
        }
    }
    if history_cfg.enabled {
        let entry = launcher_history_entry(action, message, voice);
        if history::Store::open()
            .and_then(|s| s.append(&entry, history_cfg.max_entries as usize))
            .is_err()
        {
            log::warn!("history write failed");
        }
    }
    shared.bump_data_rev();
}

/// The audio file named by a copied path, if accepted.
fn accepted_audio_path(path: Option<PathBuf>) -> Option<PathBuf> {
    let path = path?;
    audio_file::is_audio_path(&path).then_some(path)
}

/// The audio file named by the clipboard text, if it names one that is accepted.
#[cfg_attr(not(test), allow(dead_code))]
fn audio_path_to_transcribe(clipboard: Option<&str>) -> Option<PathBuf> {
    accepted_audio_path(pick::path_from_text(clipboard?))
}

fn llm_server<'a>(config: &'a Config, keys: &'a Keys) -> llm::Server<'a> {
    let key = if config.llm_shares_stt_server() {
        &keys.stt
    } else {
        &keys.llm
    };
    llm::Server {
        api: config.llm.api,
        base_url: config.llm_base_url(),
        model: &config.llm.model,
        api_key: key.as_deref(),
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// What a recording says, with how it was sent and the settings that read it.
#[derive(Debug, Clone)]
pub struct Transcribed {
    text: String,
    upload: history::Upload,
    took: Duration,
    by: SttConfig,
}

impl Transcribed {
    /// Whether `stt` would ask the same model the same thing. The upload format
    /// does not matter: both are lossless.
    fn still_valid(&self, stt: &SttConfig) -> bool {
        self.by.base_url == stt.base_url
            && self.by.model == stt.model
            && self.by.language == stt.language
    }
}

/// Transcribes a recording, or returns `known` when an earlier try already did.
/// A new transcript goes to the engine at once, so it outlives a later failure.
fn transcribe(
    link: &JobLink,
    config: &Config,
    keys: &Keys,
    samples: &[i16],
    known: Option<&Transcribed>,
    on_uploaded: impl FnOnce(),
) -> Result<Transcribed, String> {
    if let Some(known) = known.filter(|known| known.still_valid(&config.stt)) {
        log::info!("reusing the transcript of an earlier try");
        return Ok(known.clone());
    }
    link.stage(Stage::Uploading);
    let started = Instant::now();
    let uploaded_at = std::cell::Cell::new(None::<Instant>);
    let (text, upload) = stt::transcribe_recording(
        &stt::Server {
            base_url: &config.stt.base_url,
            model: &config.stt.model,
            language: &config.stt.language,
            api_key: keys.stt.as_deref(),
        },
        samples,
        config.stt.upload_format,
        || {
            uploaded_at.set(Some(Instant::now()));
            on_uploaded();
            link.stage(Stage::Transcribing);
        },
    )?;
    let took = started.elapsed();
    let upload_took = uploaded_at
        .get()
        .map(|at| at.saturating_duration_since(started))
        .unwrap_or(Duration::ZERO);
    log::info!(
        "transcription finished in {took:?} (upload {upload_took:?}, server {:?}, {} chars)",
        took.saturating_sub(upload_took),
        text.chars().count()
    );
    let transcribed = Transcribed {
        text,
        upload,
        took,
        by: config.stt.clone(),
    };
    if !transcribed.text.trim().is_empty() {
        link.send(Command::Transcribed(link.id, transcribed.clone()));
    }
    Ok(transcribed)
}

/// What to deliver when the language model fails: dictation as it was spoken,
/// with the reason. A translation has nothing to fall back on.
fn without_model(role: Role, transcript: &str, error: String) -> Result<(String, String), String> {
    if role == Role::Dictation {
        Ok((transcript.to_string(), error))
    } else {
        Err(error)
    }
}

fn run_job(job: &Job, link: &JobLink) -> Result<Outcome, JobError> {
    let cancelled = || job.cancel.load(Ordering::Relaxed);
    let stage = |stage| link.stage(stage);
    let timings = |transcribe: Duration, llm: Option<Duration>| history::Timings {
        audio_ms: job.audio_ms,
        transcribe_ms: millis(transcribe),
        llm_ms: llm.map(millis),
        total_ms: millis(job.stopped_at.elapsed()),
    };
    let Transcribed {
        text: transcript,
        upload,
        took: transcribe_took,
        ..
    } = transcribe(
        link,
        &job.config,
        &job.keys,
        &job.samples,
        job.transcript.as_ref(),
        || {},
    )?;
    if transcript.is_empty() {
        return Err(i18n::t("engine.errors.no_speech").to_string().into());
    }
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let server = llm_server(&job.config, &job.keys);
    let style = job.config.polish_style();
    let mut llm_took = None;
    let mut unpolished = None;
    let mut usage = llm::Usage::default();
    let text = match job.role {
        Role::Dictation if !job.config.polish.enabled => transcript.clone(),
        Role::Dictation | Role::Translate => {
            stage(Stage::Working);
            let target = (job.role == Role::Translate)
                .then_some(job.config.translate.target_language.as_str());
            let started = Instant::now();
            match llm::complete(
                &server,
                &llm::polish_system_prompt(style, target),
                &llm::polish_user_message(&transcript, target),
                Timeouts::LLM,
            ) {
                Ok(completion) => {
                    llm_took = Some(started.elapsed());
                    log::info!("language model finished in {:?}", started.elapsed());
                    usage = completion.usage;
                    completion.text
                }
                Err(error) => {
                    let (spoken, error) = without_model(job.role, &transcript, error)?;
                    unpolished = Some(error);
                    spoken
                }
            }
        }
        Role::ReadAloud
        | Role::Transcribe
        | Role::Launcher
        | Role::Settings
        | Role::Shortcuts
        | Role::SwitchLanguage
        | Role::ScreenshotArea
        | Role::ScreenshotFull
        | Role::Polish
        | Role::Inbox => {
            return Err(i18n::t("engine.errors.internal_role_no_voice_job")
                .to_string()
                .into());
        }
        Role::VoiceEdit => {
            return Err(i18n::t("engine.errors.internal_voice_edit_dedicated")
                .to_string()
                .into());
        }
        Role::InboxCapture => {
            let organized = if job.config.inbox.organize
                && !server.base_url.trim().is_empty()
                && !job.config.llm.model.trim().is_empty()
            {
                stage(Stage::Working);
                let started = Instant::now();
                let completion = llm::complete(
                    &server,
                    &llm::inbox_organize_system_prompt(&job.config.inbox.prompt),
                    &llm::inbox_organize_user_message(&transcript),
                    Timeouts::LLM,
                )?;
                llm_took = Some(started.elapsed());
                log::info!("inbox organize model finished in {:?}", started.elapsed());
                usage = completion.usage;
                Some(llm::parse_organized_note(&completion.text, &transcript))
            } else {
                None
            };
            if cancelled() {
                return Err("Cancelled".to_string().into());
            }
            let (title, body, tags, raw_transcript, llm_model) = match organized {
                Some(org) => (
                    org.title,
                    org.body,
                    org.tags,
                    Some(transcript.clone()),
                    Some(job.config.llm.model.as_str()),
                ),
                None => (String::new(), transcript.clone(), Vec::new(), None, None),
            };
            let store = inbox::Store::open(&job.config)?;
            let note = store.create(inbox::NewNote {
                title,
                body,
                transcript: raw_transcript,
                tags,
                source: inbox::NoteSource::Voice,
                created: history::unix_now(),
            })?;
            let note_words = note.body.split_whitespace().count() as u64;
            let spoken_words = transcript.split_whitespace().count() as u64;
            let job_timings = timings(transcribe_took, llm_took);
            let now = history::unix_now();
            let event = stats::InboxNoteEvent {
                voice: true,
                note_words,
                spoken_words,
                uploaded_bytes: upload.bytes,
                timings: job_timings,
                usage,
                stt_model: Some(job.config.stt.model.as_str()),
                llm_model,
            };
            if stats::Store::open()
                .and_then(|s| s.record_inbox_note(&event, now))
                .is_err()
            {
                log::warn!("stats write failed");
            }
            if job.config.history.enabled {
                let entry = history::Entry::now(
                    history::Kind::Inbox,
                    transcript.clone(),
                    note.plain_markdown(),
                )
                .with_models(&job.config.stt.model, llm_model)
                .with_timings(job_timings)
                .with_upload(Some(upload))
                .with_file(&note.file);
                let _ = history::Store::open()
                    .and_then(|s| s.append(&entry, job.config.history.max_entries as usize));
            }
            link.data_changed();
            return Ok(Outcome::InboxSaved {
                note_id: note.id,
                title: note.title,
            });
        }
        Role::VoiceCommand => {
            let apps = launcher::installed_apps();
            let running = launcher::apps::list_running_apps();
            let cfg = &job.config.launcher;
            if let Some(resolution) =
                launcher::parse_voice_command_local(&transcript, &apps, &running, cfg)
            {
                return Ok(Outcome::VoiceCommand {
                    spoken: transcript,
                    resolution,
                    timings: timings(transcribe_took, None),
                    upload,
                    usage: llm::Usage::default(),
                    stt_model: job.config.stt.model.clone(),
                    llm_model: None,
                    used_llm: false,
                });
            }
            if cancelled() {
                return Err("Cancelled".to_string().into());
            }
            // Fall back to the safe allowlisted LLM intent router when enabled & configured.
            if !cfg.ai_routing || server.base_url.trim().is_empty() {
                return Ok(Outcome::VoiceCommand {
                    spoken: transcript,
                    resolution: launcher::VoiceResolution::Reject(
                        i18n::t("engine.errors.no_matching_command").into(),
                    ),
                    timings: timings(transcribe_took, None),
                    upload,
                    usage: llm::Usage::default(),
                    stt_model: job.config.stt.model.clone(),
                    llm_model: None,
                    used_llm: false,
                });
            }
            stage(Stage::Working);
            let started = Instant::now();
            let (app_list, running_list) =
                launcher::llm_context_lists(&transcript, &apps, &running);
            let user_msg = llm::voice_command_user_message(&transcript, &app_list, &running_list);
            let completion = llm::complete(
                &server,
                llm::voice_command_system_prompt(),
                &user_msg,
                Timeouts::LLM,
            )
            .map_err(|message| JobError {
                message,
                question: None,
            })?;
            let llm_took = started.elapsed();
            log::info!("voice command router finished in {:?}", llm_took);
            let resolution =
                launcher::parse_llm_command_response(&completion.text, &apps, &running, cfg);
            return Ok(Outcome::VoiceCommand {
                spoken: transcript,
                resolution,
                timings: timings(transcribe_took, Some(llm_took)),
                upload,
                usage: completion.usage,
                stt_model: job.config.stt.model.clone(),
                llm_model: Some(job.config.llm.model.clone()),
                used_llm: true,
            });
        }
        Role::Image | Role::ImageFull => {
            return Err(i18n::t("engine.errors.internal_image_no_picture")
                .to_string()
                .into());
        }
        Role::Ask => {
            stage(Stage::Working);
            let started = Instant::now();
            let completion = llm::complete(
                &server,
                llm::ask_system_prompt(),
                &transcript,
                Timeouts::LLM,
            )
            .map_err(|message| JobError {
                message,
                question: Some(transcript.clone()),
            })?;
            log::info!("language model finished in {:?}", started.elapsed());
            let answer = completion.text;
            record_job(
                &job.config,
                &Record {
                    role: job.role,
                    transcript: &transcript,
                    output: &answer,
                    timings: timings(transcribe_took, Some(started.elapsed())),
                    upload: Some(upload),
                    target_language: None,
                    image: None,
                    history_image: None,
                },
                completion.usage,
            );
            link.data_changed();
            return Ok(Outcome::Answer {
                question: transcript,
                answer,
            });
        }
    };
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let delivery = output::deliver(&text, &job.config.output, &job.cancel);
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    // Before the paste's outcome counts: when it failed, the history is where
    // the finished text can still be found.
    record_job(
        &job.config,
        &Record {
            role: job.role,
            transcript: &transcript,
            output: &text,
            timings: timings(transcribe_took, llm_took),
            upload: Some(upload),
            target_language: None,
            image: None,
            history_image: None,
        },
        usage,
    );
    link.data_changed();
    let delivery = delivery?;
    Ok(match unpolished {
        Some(error) => Outcome::Unpolished { error },
        None => Outcome::Delivered(delivery),
    })
}

enum ImageSource {
    /// Open the platform's screenshot tool (macOS) and read the selected area or full screen.
    #[cfg(target_os = "macos")]
    Capture {
        full: bool,
    },
    Picture(Arc<Picture>),
}

enum ImageAsk {
    Request(llm::ImageRequest),
    /// The user spoke a question about the picture.
    Spoken {
        samples: Arc<[i16]>,
        audio_ms: u64,
        /// From an earlier try.
        transcript: Option<Box<Transcribed>>,
    },
}

struct ImageJob {
    source: ImageSource,
    ask: ImageAsk,
    /// The conversation so far.
    turns: Vec<ImageTurn>,
    /// Saved history filename for this picture, if an earlier turn wrote it.
    history_image: Option<String>,
    config: Config,
    keys: Keys,
    cancel: Arc<AtomicBool>,
}

fn save_history_image(picture: &Picture) -> Option<String> {
    let bytes = match picture.history_jpeg() {
        Ok(bytes) => bytes,
        Err(_) => {
            log::warn!("history image encode failed");
            return None;
        }
    };
    match history::Store::open().and_then(|store| store.save_image(&bytes)) {
        Ok(name) => Some(name),
        Err(_) => {
            log::warn!("history image write failed");
            None
        }
    }
}

/// The messages for the model: every earlier request and reply, then `instruction`.
fn image_conversation(turns: &[ImageTurn], instruction: String) -> Vec<llm::Turn> {
    let mut conversation: Vec<llm::Turn> = turns
        .iter()
        .flat_map(|turn| {
            [
                llm::Turn {
                    speaker: llm::Speaker::User,
                    text: turn.instruction.clone(),
                },
                llm::Turn {
                    speaker: llm::Speaker::Assistant,
                    text: turn.reply_for_model(),
                },
            ]
        })
        .collect();
    conversation.push(llm::Turn {
        speaker: llm::Speaker::User,
        text: instruction,
    });
    conversation
}

/// Whether a reply goes to the clipboard on its own: text or a table the user
/// asked to read, never a description or an answer to a question.
fn copies_itself(config: &Config, request: &llm::ImageRequest, reply: &llm::ImageReply) -> bool {
    config.image.auto_copy
        && matches!(
            request,
            llm::ImageRequest::Read | llm::ImageRequest::Text | llm::ImageRequest::Translate(_)
        )
        && matches!(
            reply.kind,
            Some(llm::ReplyKind::Text | llm::ReplyKind::Table)
        )
}

fn run_image_job(job: &ImageJob, link: &JobLink) -> Result<Outcome, JobError> {
    let cancelled = || job.cancel.load(Ordering::Relaxed);
    let picture = match &job.source {
        ImageSource::Picture(picture) => Arc::clone(picture),
        #[cfg(target_os = "macos")]
        ImageSource::Capture { full } => {
            // Brief settle so the Image window / pill unmap before screencapture runs.
            thread::sleep(Duration::from_millis(70));
            let captured = if *full {
                capture::capture_full(&job.cancel)?
            } else {
                capture::capture_region(&job.cancel)?
            };
            match captured {
                capture::Captured::Cancelled => return Ok(Outcome::Quiet),
                capture::Captured::Image(bytes) => {
                    let picture = Arc::new(picture::from_encoded(&bytes)?);
                    link.send(Command::ImageCaptured(link.id, Arc::clone(&picture)));
                    picture
                }
            }
        }
    };
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let started = Instant::now();
    let (request, audio_ms, transcribe_took, upload) = match &job.ask {
        ImageAsk::Request(request) => (request.clone(), 0, Duration::ZERO, None),
        ImageAsk::Spoken {
            samples,
            audio_ms,
            transcript,
        } => {
            let Transcribed {
                text: question,
                upload,
                took,
                ..
            } = transcribe(
                link,
                &job.config,
                &job.keys,
                samples,
                transcript.as_deref(),
                || {
                    link.send(Command::ImagePending(
                        link.id,
                        i18n::t("engine.pending.transcribing_question").into(),
                    ));
                },
            )?;
            if question.is_empty() {
                return Err(i18n::t("engine.errors.no_speech").to_string().into());
            }
            (
                llm::ImageRequest::Question(question),
                *audio_ms,
                took,
                Some(upload),
            )
        }
    };
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let summary = request.summary();
    link.send(Command::ImagePending(link.id, summary.clone()));
    link.stage(Stage::Uploading);
    let instruction = request.instruction();
    let conversation = image_conversation(&job.turns, instruction.clone());
    let encoded = picture.encoded()?;
    let base64 = encoded.base64();
    let asked_at = Instant::now();
    let uploaded_at = std::cell::Cell::new(None::<Instant>);
    let completion = llm::complete_image_with_progress(
        &llm_server(&job.config, &job.keys),
        &llm::ImageInput {
            media_type: encoded.media_type,
            base64: &base64,
        },
        &conversation,
        Timeouts::VISION,
        || {
            uploaded_at.set(Some(Instant::now()));
            link.stage(Stage::Working);
        },
    )?;
    let llm_took = asked_at.elapsed();
    let upload_took = uploaded_at
        .get()
        .map(|at| at.saturating_duration_since(asked_at))
        .unwrap_or(Duration::ZERO);
    let server_took = llm_took.saturating_sub(upload_took);
    log::info!(
        "image read in {llm_took:?} (upload {upload_took:?}, server {server_took:?}, {}x{} {})",
        encoded.width,
        encoded.height,
        encoded.media_type
    );
    let reply = llm::parse_image_reply(&completion.text);
    if reply.text.trim().is_empty() {
        return Err(i18n::t("engine.errors.empty_model_answer")
            .to_string()
            .into());
    }
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let copied = copies_itself(&job.config, &request, &reply)
        && output::copy_text(&reply.text)
            .inspect_err(|_| log::warn!("auto-copy failed"))
            .is_ok();
    let spoken = matches!(job.ask, ImageAsk::Spoken { .. });
    let target_language = match &request {
        llm::ImageRequest::Translate(language) => Some(language.as_str()),
        _ => None,
    };
    let history_image = if job.config.history.enabled {
        job.history_image
            .clone()
            .or_else(|| save_history_image(&picture))
    } else {
        None
    };
    record_job(
        &job.config,
        &Record {
            role: Role::Image,
            transcript: &summary,
            output: &reply.text,
            timings: history::Timings {
                audio_ms,
                transcribe_ms: millis(transcribe_took),
                llm_ms: Some(millis(llm_took)),
                total_ms: millis(started.elapsed()),
            },
            upload,
            target_language,
            image: Some(stats::ImageInfo {
                first_turn: job.turns.is_empty(),
                kind: reply.kind,
                auto_copied: copied,
            }),
            history_image: history_image.as_deref(),
        },
        completion.usage,
    );
    link.data_changed();
    Ok(Outcome::Image(ImageTurn {
        request: summary,
        instruction,
        spoken,
        reply,
        copied,
        history_image,
    }))
}

/// Builds the multi-turn LLM conversation for a Polish request.
fn polish_conversation(
    original: &str,
    revisions: &[PolishRevision],
    instruction: Option<&str>,
    current_text: Option<&str>,
) -> Vec<llm::Turn> {
    let mut turns = vec![llm::Turn {
        speaker: llm::Speaker::User,
        text: llm::rewrite_user_message(original),
    }];
    let last_idx = revisions.len().saturating_sub(1);
    for (idx, rev) in revisions.iter().enumerate() {
        if let Some(inst) = &rev.instruction {
            turns.push(llm::Turn {
                speaker: llm::Speaker::User,
                text: inst.clone(),
            });
        }
        let assistant_text = if idx == last_idx
            && let Some(edited) = current_text
            && !edited.trim().is_empty()
        {
            edited.to_string()
        } else {
            rev.text.clone()
        };
        turns.push(llm::Turn {
            speaker: llm::Speaker::Assistant,
            text: assistant_text,
        });
    }
    if let Some(inst) = instruction.map(str::trim).filter(|s| !s.is_empty()) {
        turns.push(llm::Turn {
            speaker: llm::Speaker::User,
            text: inst.to_string(),
        });
    }
    turns
}

struct PolishJob {
    original: String,
    revisions: Vec<PolishRevision>,
    instruction: Option<String>,
    current_text: Option<String>,
    config: Config,
    keys: Keys,
    cancel: Arc<AtomicBool>,
}

fn run_polish_job(job: &PolishJob, link: &JobLink) -> Result<Outcome, JobError> {
    let cancelled = || job.cancel.load(Ordering::Relaxed);
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let server = llm_server(&job.config, &job.keys);
    let system = llm::rewrite_system_prompt(&job.config.polish.prompt);
    let turns = polish_conversation(
        &job.original,
        &job.revisions,
        job.instruction.as_deref(),
        job.current_text.as_deref(),
    );
    let started = Instant::now();
    let completion = llm::complete_turns(&server, &system, &turns, Timeouts::LLM)?;
    let llm_took = started.elapsed();
    log::info!("polish language model finished in {llm_took:?}");
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let llm_ms = millis(llm_took);
    let timings = history::Timings {
        audio_ms: 0,
        transcribe_ms: 0,
        llm_ms: Some(llm_ms),
        total_ms: llm_ms,
    };
    let stats_entry = stats::Job {
        role: Role::Polish,
        transcript: &job.original,
        output: &completion.text,
        uploaded_bytes: 0,
        timings,
        usage: completion.usage,
        stt_model: None,
        llm_model: Some(job.config.llm.model.as_str()),
        target_language: None,
        image: None,
    };
    if stats::Store::open()
        .and_then(|store| store.record(&stats_entry, history::unix_now()))
        .is_err()
    {
        log::warn!("stats write failed");
    }
    link.data_changed();
    Ok(Outcome::Polish {
        revision: PolishRevision {
            instruction: job.instruction.clone(),
            text: completion.text,
        },
        llm_model: history::known_name(&job.config.llm.model),
        llm_ms,
    })
}

struct VoiceEditJob {
    selected: String,
    samples: Arc<[i16]>,
    /// From an earlier try.
    transcript: Option<Transcribed>,
    audio_ms: u64,
    stopped_at: Instant,
    config: Config,
    keys: Keys,
    cancel: Arc<AtomicBool>,
}

/// Global voice-directed edit: transcribes the spoken instruction, transforms
/// the already-captured selection, and either delivers in place or returns a Polish diff review.
fn run_voice_edit_job(job: &VoiceEditJob, link: &JobLink) -> Result<Outcome, JobError> {
    let cancelled = || job.cancel.load(Ordering::Relaxed);
    let selected = job.selected.clone();
    if selected.trim().is_empty() {
        return Err(i18n::t("engine.errors.select_text_for_voice_edit")
            .to_string()
            .into());
    }
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let Transcribed {
        text: instruction,
        upload,
        took: transcribe_took,
        ..
    } = transcribe(
        link,
        &job.config,
        &job.keys,
        &job.samples,
        job.transcript.as_ref(),
        || {},
    )?;
    if instruction.trim().is_empty() {
        return Err(i18n::t("engine.errors.no_edit_instruction")
            .to_string()
            .into());
    }
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    link.stage(Stage::Working);
    let server = llm_server(&job.config, &job.keys);
    let system = llm::voice_edit_system_prompt(job.config.polish_style());
    let user_msg = llm::voice_edit_user_message(&selected, &instruction);
    let llm_started = Instant::now();
    let completion = llm::complete(&server, &system, &user_msg, Timeouts::LLM)?;
    let llm_took = llm_started.elapsed();
    log::info!("voice edit language model finished in {llm_took:?}");
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let llm_ms = millis(llm_took);
    let timings = history::Timings {
        audio_ms: job.audio_ms,
        transcribe_ms: millis(transcribe_took),
        llm_ms: Some(llm_ms),
        total_ms: millis(job.stopped_at.elapsed()),
    };
    let stats_entry = stats::Job {
        role: Role::VoiceEdit,
        transcript: &instruction,
        output: &completion.text,
        uploaded_bytes: upload.bytes,
        timings,
        usage: completion.usage,
        stt_model: Some(job.config.stt.model.as_str()),
        llm_model: Some(job.config.llm.model.as_str()),
        target_language: None,
        image: None,
    };
    if stats::Store::open()
        .and_then(|store| store.record(&stats_entry, history::unix_now()))
        .is_err()
    {
        log::warn!("stats write failed");
    }
    if job.config.polish.voice_edit_instant {
        let delivery = output::deliver(&completion.text, &job.config.output, &job.cancel);
        if cancelled() {
            return Err("Cancelled".to_string().into());
        }
        if job.config.history.enabled {
            let mut entry =
                history::Entry::now(history::Kind::Polish, selected, completion.text.clone());
            entry = entry
                .with_models(&job.config.stt.model, Some(job.config.llm.model.as_str()))
                .with_timings(timings)
                .with_upload(Some(upload));
            if history::Store::open()
                .and_then(|store| store.append(&entry, job.config.history.max_entries as usize))
                .is_err()
            {
                log::warn!("history write failed");
            }
        }
        link.data_changed();
        return Ok(Outcome::Delivered(delivery?));
    }
    link.data_changed();
    Ok(Outcome::VoiceEditReview {
        original: selected,
        instruction,
        edited: completion.text,
        llm_model: history::known_name(&job.config.llm.model),
        llm_ms,
    })
}

struct PolishVoiceRefineJob {
    original: String,
    revisions: Vec<PolishRevision>,
    current_text: Option<String>,
    samples: Arc<[i16]>,
    /// From an earlier try.
    transcript: Option<Transcribed>,
    audio_ms: u64,
    stopped_at: Instant,
    config: Config,
    keys: Keys,
    cancel: Arc<AtomicBool>,
}

/// Spoken follow-up refinement inside an already open Polish session.
fn run_polish_voice_refine_job(
    job: &PolishVoiceRefineJob,
    link: &JobLink,
) -> Result<Outcome, JobError> {
    let cancelled = || job.cancel.load(Ordering::Relaxed);
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let Transcribed {
        text: instruction,
        upload,
        took: transcribe_took,
        ..
    } = transcribe(
        link,
        &job.config,
        &job.keys,
        &job.samples,
        job.transcript.as_ref(),
        || {},
    )?;
    let instruction = instruction.trim().to_string();
    if instruction.is_empty() {
        return Err(i18n::t("engine.errors.no_edit_instruction")
            .to_string()
            .into());
    }
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    link.send(Command::PolishPending(link.id, instruction.clone()));
    link.stage(Stage::Working);
    let server = llm_server(&job.config, &job.keys);
    let system = llm::rewrite_system_prompt(&job.config.polish.prompt);
    let turns = polish_conversation(
        &job.original,
        &job.revisions,
        Some(&instruction),
        job.current_text.as_deref(),
    );
    let llm_started = Instant::now();
    let completion = llm::complete_turns(&server, &system, &turns, Timeouts::LLM)?;
    let llm_took = llm_started.elapsed();
    log::info!("polish voice refine finished in {llm_took:?}");
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let llm_ms = millis(llm_took);
    let timings = history::Timings {
        audio_ms: job.audio_ms,
        transcribe_ms: millis(transcribe_took),
        llm_ms: Some(llm_ms),
        total_ms: millis(job.stopped_at.elapsed()),
    };
    let stats_entry = stats::Job {
        role: Role::VoiceEdit,
        transcript: &instruction,
        output: &completion.text,
        uploaded_bytes: upload.bytes,
        timings,
        usage: completion.usage,
        stt_model: Some(job.config.stt.model.as_str()),
        llm_model: Some(job.config.llm.model.as_str()),
        target_language: None,
        image: None,
    };
    if stats::Store::open()
        .and_then(|store| store.record(&stats_entry, history::unix_now()))
        .is_err()
    {
        log::warn!("stats write failed");
    }
    link.data_changed();
    Ok(Outcome::Polish {
        revision: PolishRevision {
            instruction: Some(instruction),
            text: completion.text,
        },
        llm_model: history::known_name(&job.config.llm.model),
        llm_ms,
    })
}

struct InboxVoiceEditJob {
    note_id: String,
    samples: Arc<[i16]>,
    /// From an earlier try.
    transcript: Option<Transcribed>,
    audio_ms: u64,
    stopped_at: Instant,
    config: Config,
    keys: Keys,
    cancel: Arc<AtomicBool>,
}

/// Applies a spoken editing instruction to an existing Voice Inbox note and writes it back atomically.
fn run_inbox_voice_edit_job(job: &InboxVoiceEditJob, link: &JobLink) -> Result<Outcome, JobError> {
    let cancelled = || job.cancel.load(Ordering::Relaxed);
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let Transcribed {
        text: instruction,
        upload,
        took: transcribe_took,
        ..
    } = transcribe(
        link,
        &job.config,
        &job.keys,
        &job.samples,
        job.transcript.as_ref(),
        || {},
    )?;
    let instruction = instruction.trim().to_string();
    if instruction.is_empty() {
        return Err(i18n::t("engine.errors.no_edit_instruction")
            .to_string()
            .into());
    }
    if cancelled() {
        return Err("Cancelled".to_string().into());
    }
    let store = inbox::Store::open(&job.config)?;
    let mut note = store
        .list()?
        .into_iter()
        .find(|n| n.id == job.note_id)
        .ok_or_else(|| i18n::t("engine.errors.inbox_note_missing").to_string())?;

    let server = llm_server(&job.config, &job.keys);
    let mut llm_took = None;
    let mut usage = llm::Usage::default();
    let mut llm_model = None;
    if !server.base_url.trim().is_empty() && !job.config.llm.model.trim().is_empty() {
        link.stage(Stage::Working);
        let llm_started = Instant::now();
        let system = llm::inbox_edit_system_prompt(&job.config.inbox.prompt);
        let user_msg =
            llm::inbox_edit_user_message(&note.title, &note.tags, &note.body, &instruction);
        let completion = llm::complete(&server, &system, &user_msg, Timeouts::LLM)?;
        llm_took = Some(llm_started.elapsed());
        usage = completion.usage;
        llm_model = Some(job.config.llm.model.as_str());
        if cancelled() {
            return Err("Cancelled".to_string().into());
        }
        let updated = llm::parse_organized_note(&completion.text, &note.body);
        let now = history::unix_now();
        note.push_revision(
            inbox::RevisionKind::VoiceEdit,
            Some(instruction.clone()),
            now,
        );
        note.title = updated.title;
        note.body = updated.body;
        if !updated.tags.is_empty() || completion.text.contains("TAGS:") {
            note.tags = updated.tags;
        }
    } else {
        // Without a configured LLM, append the spoken update cleanly to the note body.
        note.push_revision(
            inbox::RevisionKind::VoiceEdit,
            Some(instruction.clone()),
            history::unix_now(),
        );
        let is_checklist = note
            .body
            .lines()
            .any(|l| inbox::checkbox_state(l).is_some());
        let addition = if is_checklist {
            format!("- [ ] {instruction}")
        } else {
            instruction.clone()
        };
        if note.body.trim().is_empty() {
            note.body = addition;
        } else {
            note.body = format!("{}\n{addition}", note.body.trim_end());
        }
    }
    store.save(&note)?;

    let timings = history::Timings {
        audio_ms: job.audio_ms,
        transcribe_ms: millis(transcribe_took),
        llm_ms: llm_took.map(millis),
        total_ms: millis(job.stopped_at.elapsed()),
    };
    let stats_entry = stats::Job {
        role: Role::VoiceEdit,
        transcript: &instruction,
        output: &note.body,
        uploaded_bytes: upload.bytes,
        timings,
        usage,
        stt_model: Some(job.config.stt.model.as_str()),
        llm_model,
        target_language: None,
        image: None,
    };
    let now = history::unix_now();
    let _ = stats::Store::open().and_then(|s| s.record(&stats_entry, now));
    if job.config.history.enabled {
        let entry = history::Entry::now(
            history::Kind::Inbox,
            i18n::tf(
                "engine.history.voice_edit",
                &[("instruction", &instruction)],
            ),
            note.plain_markdown(),
        )
        .with_models(&job.config.stt.model, llm_model)
        .with_timings(timings)
        .with_upload(Some(upload))
        .with_file(&note.file);
        let _ = history::Store::open()
            .and_then(|s| s.append(&entry, job.config.history.max_entries as usize));
    }
    link.data_changed();
    Ok(Outcome::InboxSaved {
        note_id: note.id,
        title: i18n::tf("engine.notices.note_updated", &[("title", &note.title)]),
    })
}

/// A job thread's way back to the engine.
struct JobLink {
    id: u64,
    tx: Sender<Command>,
    shared: Arc<Shared>,
}

impl JobLink {
    fn send(&self, command: Command) {
        let _ = self.tx.send(command);
    }

    fn stage(&self, stage: Stage) {
        self.send(Command::JobStage(self.id, stage));
    }

    /// Wakes the History and Stats views after a job is saved.
    fn data_changed(&self) {
        self.shared.bump_data_rev();
    }
}

// -------------------------------------------------------------- engine

enum State {
    Idle,
    /// Built-in region selector overlay is open on Linux and Windows.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Capturing,
    Recording {
        role: Role,
        // Boxed: far larger than the other states.
        recorder: Box<Recorder>,
        since: Instant,
    },
    Busy {
        id: u64,
        role: Role,
        cancel: Arc<AtomicBool>,
        /// The image session the job adds to, once it has one.
        session: Option<u64>,
    },
}

const NOTICE_SHOWN: Duration = Duration::from_secs(4);
const ERROR_TINT: Duration = Duration::from_secs(3);
/// Longer than other notices: there is a button to reach for.
const KEPT_NOTICE_SHOWN: Duration = Duration::from_secs(12);
/// Recordings without a result kept for Retry; the oldest goes first.
const MAX_KEPT: usize = 3;
/// A cancelled recording shorter than this is quicker to say again.
const KEEP_CANCELLED_MS: u64 = 5000;

/// A finished recording and what it was for, so it can be sent again. In
/// memory only: it goes with its result, or when the app quits.
#[derive(Clone)]
struct Take {
    role: Role,
    samples: Arc<[i16]>,
    /// What it says, once a try got that far.
    transcript: Option<Transcribed>,
    /// The hand-edited draft a spoken Polish refinement works on.
    draft: Option<String>,
    /// The text a voice edit changes.
    selection: Option<String>,
    /// The Voice Inbox note a spoken edit changes.
    note: Option<String>,
    /// The time limit ended it, perhaps in the middle of a sentence.
    hit_limit: bool,
}

impl Take {
    fn audio_ms(&self) -> u64 {
        self.samples.len() as u64 * 1000 / u64::from(audio::TARGET_RATE)
    }

    /// Whether Cancel keeps it.
    fn worth_keeping(&self) -> bool {
        self.audio_ms() >= KEEP_CANCELLED_MS
    }

    /// A spoken refinement means nothing once its Polish session is gone.
    fn needs_polish_session(&self) -> bool {
        self.role == Role::VoiceEdit && self.selection.is_none()
    }
}

struct Engine {
    shared: Arc<Shared>,
    config: Config,
    /// `None` until the keychain has been read.
    keys: Option<Keys>,
    tx: Sender<Command>,
    state: State,
    next_job: u64,
    next_session: u64,
    last_indicator: Option<Indicator>,
    error_since: Option<Instant>,
    /// The reading in progress: its id and live controls (cancel, pause, volume, seek).
    reading: Option<(u64, Arc<reader::ReadControl>)>,
    next_read: u64,
    /// True while a general screenshot (area or full screen) is capturing or
    /// saving; kept separate from `state` so screenshots still work while an AI
    /// job is processing.
    screenshot_active: bool,
    /// Optional hand-edited Polish draft held while recording a spoken refinement from the Polish window.
    voice_edit_polish_draft: Option<String>,
    /// Selected text captured right before starting a global Voice edit recording.
    voice_edit_selection: Option<String>,
    /// In-flight pre-recording selection grab for Voice edit (`(id, released_early)`).
    voice_edit_pending: Option<(u64, bool)>,
    /// Note id currently targeted by a Voice Inbox spoken edit.
    inbox_edit_note: Option<String>,
    /// The recording the running job works on, until its result is in.
    in_flight: Option<Take>,
    /// Recordings that failed or were cancelled, newest last.
    kept: Vec<Take>,
}

/// Starts the engine thread and returns its command channel.
pub fn spawn(shared: &Arc<Shared>, config: Config) -> Result<Sender<Command>, String> {
    let (tx, rx) = mpsc::channel();
    let _ = shared.commands.set(tx.clone());
    let mut engine = Engine {
        shared: Arc::clone(shared),
        config,
        keys: None,
        tx: tx.clone(),
        state: State::Idle,
        next_job: 1,
        next_session: 1,
        last_indicator: None,
        error_since: None,
        reading: None,
        next_read: 1,
        screenshot_active: false,
        voice_edit_polish_draft: None,
        voice_edit_selection: None,
        voice_edit_pending: None,
        inbox_edit_note: None,
        in_flight: None,
        kept: Vec::new(),
    };
    engine.load_keys();
    engine.publish_languages();
    engine.publish_indicator();
    thread::Builder::new()
        .name("engine".into())
        .spawn(move || engine.run(&rx))
        .map_err(|e| i18n::tf("engine.errors.start_engine", &[("error", &e.to_string())]))?;
    Ok(tx)
}

impl Engine {
    fn run(&mut self, rx: &Receiver<Command>) {
        loop {
            let command = match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let keep_going = catch_unwind(AssertUnwindSafe(|| match command {
                Some(command) => self.handle(command),
                None => {
                    self.tick();
                    true
                }
            }));
            match keep_going {
                Ok(true) => {}
                Ok(false) => return,
                Err(_) => {
                    log::error!("engine recovered from an internal error");
                    let take = catch_unwind(AssertUnwindSafe(|| self.take_back()))
                        .ok()
                        .flatten();
                    self.cancel();
                    self.set_phase(Phase::Idle);
                    let message = i18n::t("engine.errors.internal_job_dropped");
                    self.fail(message.into());
                    if let Some(take) = take {
                        self.keep(take, message.into(), true);
                    }
                }
            }
        }
    }

    fn handle(&mut self, command: Command) -> bool {
        match command {
            Command::Toggle(Role::Image) | Command::Press(Role::Image) => match self.state {
                State::Idle if !self.screenshot_active => {
                    self.start_capture(CaptureTarget::ReadImage);
                }
                State::Capturing => self.cancel(),
                _ => {}
            },
            Command::Toggle(Role::ImageFull) | Command::Press(Role::ImageFull) => {
                if matches!(self.state, State::Idle) && !self.screenshot_active {
                    self.start_capture(CaptureTarget::ReadImageFull);
                }
            }
            Command::Toggle(Role::ScreenshotArea) | Command::Press(Role::ScreenshotArea) => {
                if self.screenshot_active {
                    self.set_screenshot_active(false);
                } else if !matches!(self.state, State::Capturing) {
                    self.start_screenshot_area();
                }
            }
            Command::Toggle(Role::ScreenshotFull) | Command::Press(Role::ScreenshotFull) => {
                if !self.screenshot_active && !matches!(self.state, State::Capturing) {
                    self.start_full_screenshot();
                }
            }
            Command::Toggle(Role::Polish) | Command::Press(Role::Polish) => {
                if matches!(self.state, State::Idle) {
                    self.start_polish_from_selection();
                }
            }
            Command::Release(
                Role::Image
                | Role::ImageFull
                | Role::Polish
                | Role::Inbox
                | Role::ScreenshotArea
                | Role::ScreenshotFull
                | Role::ReadAloud
                | Role::Transcribe
                | Role::Launcher
                | Role::Settings
                | Role::Shortcuts
                | Role::SwitchLanguage,
            ) => {}
            Command::Toggle(Role::SwitchLanguage) | Command::Press(Role::SwitchLanguage) => {
                self.switch_language();
            }
            Command::SpeakLanguage(code) => self.speak_language(&code),
            Command::Toggle(Role::Inbox) | Command::Press(Role::Inbox) => {
                self.shared.request_ui(UiRequest::ToggleInbox);
            }
            Command::Toggle(Role::ReadAloud) | Command::Press(Role::ReadAloud) => {
                if self.reading.is_some() {
                    self.stop_reading();
                } else {
                    self.start_reading(None, None);
                }
            }
            Command::Toggle(Role::Transcribe) | Command::Press(Role::Transcribe) => {
                self.open_transcribe();
            }
            Command::Toggle(Role::Launcher) | Command::Press(Role::Launcher) => {
                self.shared.request_ui(UiRequest::ToggleLauncher);
            }
            Command::Toggle(Role::Settings) | Command::Press(Role::Settings) => {
                self.shared.request_ui(UiRequest::ShowSettings);
            }
            Command::Toggle(Role::Shortcuts) | Command::Press(Role::Shortcuts) => {
                self.shared.request_ui(UiRequest::ToggleShortcuts);
            }
            Command::Press(role) => self.on_press(role),
            Command::Release(role) => self.on_release(role),
            Command::Toggle(role) => match &self.state {
                State::Idle => self.begin_voice_role(role, Instant::now()),
                State::Recording { role: active, .. } if *active == role => {
                    self.stop_recording(false)
                }
                _ => {}
            },
            Command::Cancel => {
                let take = self.take_back().filter(Take::worth_keeping);
                self.cancel();
                self.stop_reading();
                if let Some(take) = take {
                    let text = i18n::t("engine.notices.cancelled_kept");
                    self.keep(take, text.into(), false);
                }
            }
            Command::RetryRecording => self.retry_recording(),
            Command::Transcribed(id, transcript) => {
                if matches!(self.state, State::Busy { id: current, .. } if current == id)
                    && let Some(take) = &mut self.in_flight
                {
                    take.transcript = Some(transcript);
                }
            }
            Command::CopyLastText => self.copy_last_text(),
            Command::Config(config) => {
                let need_keys = (self.config.llm_shares_stt_server()
                    && !config.llm_shares_stt_server())
                    || (self.config.tts.same_server && !config.tts.same_server);
                self.config = *config;
                if need_keys {
                    self.load_keys();
                }
                if let Some((_, control)) = &self.reading {
                    control.set_gain(self.config.tts.volume);
                }
                self.publish_languages();
                self.publish_indicator();
            }
            Command::ReloadKeys => self.load_keys(),
            Command::Keys(keys) => self.keys = Some(keys),
            Command::Notice(message) => self.fail(message),
            Command::ShowInfo(message) => {
                self.shared.update(|s| {
                    s.notice = Some(Notice {
                        text: message,
                        at: Instant::now(),
                        kind: NoticeKind::Info,
                    });
                });
            }
            Command::ExecuteLauncherAction(action) => self.execute_launcher_action(action, None),
            Command::ExecuteVoiceAction { action, spoken } => {
                self.execute_launcher_action(
                    action,
                    Some(VoiceExecution {
                        spoken,
                        timings: None,
                        upload: None,
                        stt_model: None,
                        llm_model: None,
                        confirmed: true,
                    }),
                );
            }
            Command::RecordShortcutsOpened => {
                let shared = Arc::clone(&self.shared);
                let _ = thread::Builder::new()
                    .name("stats-shortcuts".into())
                    .spawn(move || {
                        if stats::Store::open()
                            .and_then(|s| s.record_shortcuts_opened())
                            .is_ok()
                        {
                            shared.bump_data_rev();
                        }
                    });
            }
            Command::OpenAskAnswer { question, answer } => {
                self.shared.update(|s| {
                    s.ask = Some(AskContent {
                        question: Some(question),
                        answer: Ok(answer),
                    });
                    s.ask_seq += 1;
                });
            }
            Command::HotkeyErrors(errors) => self.shared.update(|s| s.hotkey_errors = errors),
            Command::JobStage(id, stage) => self.on_stage(id, stage),
            Command::JobDone(id, result) => self.on_done(id, result),
            Command::ImageCaptured(id, picture) => self.on_captured(id, picture),
            Command::CaptureResult(result) => self.on_capture_result(result),
            Command::ScreenshotCaptured(result) => self.on_screenshot_captured(result),
            Command::ScreenshotDone(result) => self.on_screenshot_done(result),
            Command::ImagePending(id, request) => {
                if let Some(session) = self.job_session(id) {
                    self.update_session(session, |s| s.pending = Some(request));
                }
            }
            Command::ImageNew(picture) => self.on_new_picture(picture, true),
            Command::ImageOpen(picture) => self.on_new_picture(picture, false),
            Command::ImageAsk(request) => self.on_image_ask(request),
            Command::ImageClosed => {
                if matches!(
                    self.state,
                    State::Busy {
                        role: Role::Image,
                        ..
                    }
                ) {
                    self.cancel();
                }
                self.shared.update(|s| s.image = None);
            }
            Command::Insert(text) => self.insert(text),
            Command::VoiceEditCaptured {
                id,
                text,
                pressed_at,
            } => self.on_voice_edit_captured(id, text, pressed_at),
            Command::PolishCaptured(text) => self.on_polish_captured(text),
            Command::PolishStart {
                text,
                from_selection,
            } => self.on_polish_start(text, from_selection),
            Command::PolishRefine {
                instruction,
                current_text,
            } => self.on_polish_refine(instruction, current_text),
            Command::PolishVoiceRefine { current_text } => match &self.state {
                State::Idle => {
                    if self.shared.status().polish.is_some() {
                        self.voice_edit_polish_draft = current_text;
                        self.start_recording(Role::VoiceEdit, Instant::now());
                    }
                }
                State::Recording {
                    role: Role::VoiceEdit,
                    ..
                } => self.stop_recording(false),
                _ => {}
            },
            Command::PolishPending(id, request) => {
                if let Some(session) = self.job_session(id) {
                    self.update_polish_session(session, |s| s.pending = Some(request));
                }
            }
            Command::RecordInboxArchived => {
                let shared = Arc::clone(&self.shared);
                let _ = thread::Builder::new()
                    .name("stats-inbox-archive".into())
                    .spawn(move || {
                        if stats::Store::open()
                            .and_then(|s| s.record_inbox_archived())
                            .is_ok()
                        {
                            shared.bump_data_rev();
                        }
                    });
            }
            Command::InboxVoiceEdit { note_id } => match &self.state {
                State::Idle => {
                    self.inbox_edit_note = Some(note_id.clone());
                    self.shared.update(|s| s.inbox_editing_note = Some(note_id));
                    self.start_recording(Role::InboxCapture, Instant::now());
                }
                State::Recording {
                    role: Role::InboxCapture,
                    ..
                } => self.stop_recording(false),
                _ => {}
            },
            Command::InboxNotice { note_id, title } => {
                self.shared.update(|s| {
                    s.notice = Some(Notice {
                        text: title,
                        at: Instant::now(),
                        kind: NoticeKind::Inbox { note_id },
                    });
                });
            }
            Command::PolishApply { text, replace } => self.on_polish_apply(text, replace),
            Command::PolishOpen { original, polished } => self.on_polish_open(original, polished),
            Command::PolishClosed => {
                self.voice_edit_polish_draft = None;
                if matches!(
                    self.state,
                    State::Busy {
                        role: Role::Polish | Role::VoiceEdit,
                        session: Some(_),
                        ..
                    }
                ) {
                    self.cancel();
                }
                self.kept.retain(|take| !take.needs_polish_session());
                let kept = self.kept.len();
                self.shared.update(|s| {
                    s.polish = None;
                    s.kept_recordings = kept;
                });
            }
            Command::Read(text) => self.start_reading(Some(text), None),
            Command::ReadWithVoice { text, voice } => self.start_reading(Some(text), Some(voice)),
            Command::TogglePauseReading => self.toggle_pause_reading(),
            Command::SeekReading(seek) => {
                if let Some((_, control)) = &self.reading {
                    control.request_seek(seek);
                }
            }
            Command::SetReadVolume(volume) => {
                if volume.is_finite() && crate::config::VOLUME_RANGE.contains(&volume) {
                    self.config.tts.volume = volume;
                    if let Some((_, control)) = &self.reading {
                        control.set_gain(volume);
                    }
                }
            }
            Command::StopReading => self.stop_reading(),
            Command::ReadProgress(id, progress) => self.on_read_progress(id, progress),
            Command::ReadDone(id, end) => self.on_read_done(id, end),
            Command::Shutdown => {
                self.cancel();
                self.stop_reading();
                return false;
            }
        }
        true
    }

    /// Steps to the next spoken language. A recording is sent with the language
    /// set when it ends, so this also corrects one that is already running.
    fn switch_language(&mut self) {
        match self.config.stt.next_language() {
            Some(code) => self.speak_language(&code),
            // Nothing to switch to yet: offer to add a language, but never open
            // a window over the app a running job will write into.
            None if matches!(self.state, State::Idle) => {
                self.shared.request_ui(UiRequest::ShowLanguageSettings);
            }
            None => {}
        }
    }

    /// Applies the language here at once, so that a recording stopped right
    /// after the switch already uses it; the UI thread owns the file and saves.
    fn speak_language(&mut self, code: &str) {
        self.config.stt.speak(code);
        self.publish_languages();
        // While recording the pill shows the language itself.
        if !matches!(self.state, State::Recording { .. }) {
            self.shared.update(|s| {
                s.notice = Some(Notice {
                    text: languages::spoken_name(&s.spoken.current),
                    at: Instant::now(),
                    kind: NoticeKind::Language,
                });
            });
        }
        self.publish_indicator();
        self.shared.request_ui(UiRequest::SaveSpokenLanguage(
            self.config.stt.spoken_language(),
        ));
    }

    fn publish_languages(&self) {
        let spoken = SpokenLanguages::of(&self.config.stt);
        if self.shared.status().spoken != spoken {
            self.shared.update(|s| s.spoken = spoken);
        }
    }

    fn on_press(&mut self, role: Role) {
        // The hold is measured from here: opening the microphone can take 150 to
        // 400 ms and must count, or a 700 ms hold would read as a tap.
        let pressed_at = Instant::now();
        let mode = self.config.hotkeys.mode;
        match &self.state {
            State::Idle => {
                if hotkeys::on_press(mode, false) == hotkeys::PressAction::Start {
                    self.begin_voice_role(role, pressed_at);
                }
            }
            State::Recording { role: active, .. }
                if *active == role
                    && hotkeys::on_press(mode, true) == hotkeys::PressAction::Stop =>
            {
                self.stop_recording(false);
            }
            _ => {}
        }
    }

    fn on_release(&mut self, role: Role) {
        if role == Role::VoiceEdit
            && let Some((_, released)) = &mut self.voice_edit_pending
        {
            *released = true;
            return;
        }
        if let State::Recording {
            role: active,
            since,
            ..
        } = &self.state
            && *active == role
            && hotkeys::on_release(self.config.hotkeys.mode, held_for(*since, Instant::now()))
                == hotkeys::ReleaseAction::Stop
        {
            self.stop_recording(false);
        }
    }

    fn begin_voice_role(&mut self, role: Role, pressed_at: Instant) {
        if role == Role::VoiceEdit && self.shared.status().polish.is_none() {
            if self.voice_edit_pending.is_some() {
                return;
            }
            output::remember_frontmost_app();
            self.shared.update(|s| s.notice = None);
            let id = self.next_job;
            self.next_job += 1;
            self.voice_edit_pending = Some((id, false));
            let tx = self.tx.clone();
            let spawned = thread::Builder::new()
                .name("voice-edit-select".into())
                .spawn(move || {
                    let text = output::grab_active_selection();
                    let _ = tx.send(Command::VoiceEditCaptured {
                        id,
                        text,
                        pressed_at,
                    });
                });
            if let Err(e) = spawned {
                self.voice_edit_pending = None;
                self.fail(i18n::tf(
                    "engine.errors.read_selected_text",
                    &[("error", &e.to_string())],
                ));
            }
            return;
        }
        self.start_recording(role, pressed_at);
    }

    fn on_voice_edit_captured(&mut self, id: u64, text: Option<String>, pressed_at: Instant) {
        let Some((pending_id, released_early)) = self.voice_edit_pending else {
            return;
        };
        if pending_id != id {
            return;
        }
        self.voice_edit_pending = None;
        if !matches!(self.state, State::Idle) {
            return;
        }
        let Some(selected) = text.filter(|t| !t.trim().is_empty()) else {
            self.fail(i18n::t("engine.errors.select_text_for_voice_edit").into());
            return;
        };
        if released_early && self.config.hotkeys.mode == HotkeyMode::Hold {
            return;
        }
        self.voice_edit_selection = Some(selected);
        self.start_recording(Role::VoiceEdit, pressed_at);
    }

    fn tick(&mut self) {
        let limit = Duration::from_secs(u64::from(self.config.recording.max_seconds));
        let recording = match &mut self.state {
            State::Recording {
                recorder, since, ..
            } => Some((
                recorder.keep_alive(Instant::now()).err(),
                since.elapsed() >= limit,
            )),
            _ => None,
        };
        match recording {
            Some((Some(failure), _)) => {
                // What was said before the microphone went away still counts.
                self.stop_recording(false);
                if !matches!(self.state, State::Idle) {
                    self.fail(failure);
                }
            }
            Some((None, true)) => {
                log::info!("recording stopped at the time limit");
                self.stop_recording(true);
            }
            _ => {}
        }
        let tint_over = self
            .error_since
            .is_some_and(|at| at.elapsed() >= ERROR_TINT);
        if tint_over {
            self.error_since = None;
            self.publish_indicator();
        }
    }

    fn start_recording(&mut self, role: Role, pressed_at: Instant) {
        output::remember_frontmost_app();
        // The microphone would hear the reading.
        self.stop_reading();
        let began = Instant::now();
        match Recorder::start(self.config.recording.max_seconds, &self.shared.level) {
            Ok(recorder) => {
                log::debug!("recording started in {:?}", began.elapsed());
                let since = pressed_at;
                self.state = State::Recording {
                    role,
                    recorder: Box::new(recorder),
                    since,
                };
                self.shared.level.store(0, Ordering::Relaxed);
                self.shared.update(|s| s.notice = None);
                self.set_phase(Phase::Recording { role, since });
            }
            Err(message) => self.fail(message),
        }
    }

    fn stop_recording(&mut self, hit_limit: bool) {
        let State::Recording { role, recorder, .. } =
            std::mem::replace(&mut self.state, State::Idle)
        else {
            return;
        };
        let samples = match recorder.finish() {
            Ok(samples) => samples,
            Err(message) => {
                self.set_phase(Phase::Idle);
                self.fail(message);
                return;
            }
        };
        log::info!(
            "recorded {:.1}s",
            samples.len() as f32 / audio::TARGET_RATE as f32
        );
        let take = self.new_take(role, samples, hit_limit);
        self.send_take(take);
    }

    /// Starts the job a recording was made for, with the settings of now.
    fn send_take(&mut self, take: Take) {
        self.in_flight = Some(take.clone());
        let audio_ms = take.audio_ms();
        let Take {
            role,
            samples,
            draft,
            selection,
            note,
            transcript,
            ..
        } = take;
        // A reused transcript still took its time: without it the totals, and the
        // fastest turnaround in the stats, would be too short.
        let reused = transcript
            .as_ref()
            .filter(|t| t.still_valid(&self.config.stt))
            .map_or(Duration::ZERO, |t| t.took);
        let now = Instant::now();
        let stopped_at = now.checked_sub(reused).unwrap_or(now);
        let since = Instant::now();
        // While the image window shows a picture, Ask is about that picture.
        if role == Role::Ask
            && let Some(session) = self.shared.status().image
        {
            self.update_session(session.id, |s| {
                s.pending = Some(i18n::t("engine.pending.uploading_question").into());
                s.error = None;
            });
            self.start_image_job(
                ImageSource::Picture(Arc::clone(&session.picture)),
                ImageAsk::Spoken {
                    samples,
                    audio_ms,
                    transcript: transcript.map(Box::new),
                },
                session,
                Phase::Uploading {
                    role: Role::Image,
                    since,
                },
            );
            return;
        }
        // Voice edit: refine the active Polish session if one is open, else edit selected text.
        if role == Role::VoiceEdit {
            let config = self.config.clone();
            if selection.is_none()
                && let Some(session) = self.shared.status().polish
            {
                self.update_polish_session(session.id, |s| {
                    s.pending = Some(i18n::t("engine.pending.listening_edit").into());
                    s.error = None;
                });
                self.spawn_job(
                    Role::VoiceEdit,
                    Some(session.id),
                    Phase::Uploading {
                        role: Role::VoiceEdit,
                        since,
                    },
                    move |keys, cancel, link| {
                        let job = PolishVoiceRefineJob {
                            original: session.original,
                            revisions: session.revisions,
                            current_text: draft,
                            samples,
                            transcript,
                            audio_ms,
                            stopped_at,
                            config,
                            keys,
                            cancel,
                        };
                        run_polish_voice_refine_job(&job, link)
                    },
                );
                return;
            }
            let Some(selected) = selection else {
                self.in_flight = None;
                self.set_phase(Phase::Idle);
                self.fail(i18n::t("engine.errors.select_text_for_voice_edit").into());
                return;
            };
            self.spawn_job(
                Role::VoiceEdit,
                None,
                Phase::Uploading {
                    role: Role::VoiceEdit,
                    since,
                },
                move |keys, cancel, link| {
                    let job = VoiceEditJob {
                        selected,
                        samples,
                        transcript,
                        audio_ms,
                        stopped_at,
                        config,
                        keys,
                        cancel,
                    };
                    run_voice_edit_job(&job, link)
                },
            );
            return;
        }
        // Voice Inbox spoken edit targeting a specific existing note.
        if role == Role::InboxCapture
            && let Some(note_id) = note
        {
            let config = self.config.clone();
            self.spawn_job(
                Role::InboxCapture,
                None,
                Phase::Uploading {
                    role: Role::InboxCapture,
                    since,
                },
                move |keys, cancel, link| {
                    let job = InboxVoiceEditJob {
                        note_id,
                        samples,
                        transcript,
                        audio_ms,
                        stopped_at,
                        config,
                        keys,
                        cancel,
                    };
                    run_inbox_voice_edit_job(&job, link)
                },
            );
            return;
        }
        let config = self.config.clone();
        self.spawn_job(
            role,
            None,
            Phase::Uploading { role, since },
            move |keys, cancel, link| {
                let job = Job {
                    audio_ms,
                    stopped_at,
                    role,
                    config,
                    keys,
                    samples,
                    transcript,
                    cancel,
                };
                run_job(&job, link)
            },
        );
    }

    /// Runs `work` on a job thread and marks the engine busy with it. The work
    /// gets the API keys (read there: a locked keyring may wait for the user),
    /// its cancel flag, and a link back to the engine.
    fn spawn_job(
        &mut self,
        role: Role,
        session: Option<u64>,
        phase: Phase,
        work: impl FnOnce(Keys, Arc<AtomicBool>, &JobLink) -> Result<Outcome, JobError> + Send + 'static,
    ) {
        let known_keys = self.keys.clone();
        let config_for_keys = self.config.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let job_cancel = Arc::clone(&cancel);
        let id = self.next_job;
        self.next_job += 1;
        let link = JobLink {
            id,
            tx: self.tx.clone(),
            shared: Arc::clone(&self.shared),
        };
        let spawned = thread::Builder::new().name("job".into()).spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                work(
                    resolve_keys(known_keys, || read_keys_for(&config_for_keys)),
                    job_cancel,
                    &link,
                )
            }))
            .unwrap_or_else(|_| {
                Err(i18n::t("engine.errors.internal_processing")
                    .to_string()
                    .into())
            });
            link.send(Command::JobDone(id, result));
        });
        match spawned {
            Ok(_) => {
                self.state = State::Busy {
                    id,
                    role,
                    cancel,
                    session,
                };
                self.set_phase(phase);
            }
            Err(e) => {
                self.set_phase(Phase::Idle);
                let message = i18n::tf("engine.errors.start_job", &[("error", &e.to_string())]);
                self.fail(message.clone());
                if let Some(take) = self.in_flight.take() {
                    self.keep(take, message, true);
                }
            }
        }
    }

    /// Opens the built-in area selector on Linux and Windows, or `screencapture` on macOS.
    fn start_capture(&mut self, target: CaptureTarget) {
        output::remember_frontmost_app();
        self.shared.update(|s| s.notice = None);
        #[cfg(target_os = "macos")]
        {
            match target {
                CaptureTarget::ReadImage | CaptureTarget::ReadImageFull => {
                    let config = self.config.clone();
                    let full = target == CaptureTarget::ReadImageFull;
                    self.spawn_job(
                        Role::Image,
                        None,
                        Phase::Capturing {
                            since: Instant::now(),
                        },
                        move |keys, cancel, link| {
                            let job = ImageJob {
                                source: ImageSource::Capture { full },
                                ask: ImageAsk::Request(llm::ImageRequest::Read),
                                turns: Vec::new(),
                                history_image: None,
                                config,
                                keys,
                                cancel,
                            };
                            run_image_job(&job, link)
                        },
                    );
                }
                CaptureTarget::ScreenshotArea => self.spawn_screenshot_worker(false, None),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.state = State::Capturing;
            self.set_phase(Phase::Capturing {
                since: Instant::now(),
            });
            self.shared.request_ui(UiRequest::StartCapture(target));
        }
    }

    fn set_screenshot_active(&mut self, active: bool) {
        self.screenshot_active = active;
        self.shared.update(|s| s.capturing_screenshot = active);
    }

    fn start_screenshot_area(&mut self) {
        self.shared.update(|s| s.notice = None);
        #[cfg(target_os = "macos")]
        {
            self.spawn_screenshot_worker(false, None);
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.set_screenshot_active(true);
            self.shared
                .request_ui(UiRequest::StartCapture(CaptureTarget::ScreenshotArea));
        }
    }

    fn start_full_screenshot(&mut self) {
        self.shared.update(|s| s.notice = None);
        self.spawn_screenshot_worker(true, None);
    }

    /// Runs a general screenshot capture (when `shot` is `None`) and/or delivery
    /// on a background thread so clipboard, PNG encoding, and disk I/O never
    /// block the engine, UI, or an in-flight AI job.
    fn spawn_screenshot_worker(&mut self, full: bool, shot: Option<capture::ScreenShot>) {
        let had_pill = !matches!(self.state, State::Idle)
            || self.reading.is_some()
            || self.shared.status().notice.is_some();
        self.set_screenshot_active(true);
        let config = self.config.clone();
        let tx = self.tx.clone();
        let shared = Arc::clone(&self.shared);
        let spawned = thread::Builder::new()
            .name("screenshot".into())
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(
                    || -> Result<Option<capture::ScreenshotOutcome>, String> {
                        let shot = match shot {
                            Some(shot) => shot,
                            None => {
                                // Only wait for the pill to unmap when something may have been on screen.
                                if had_pill {
                                    thread::sleep(Duration::from_millis(70));
                                }
                                #[cfg(any(target_os = "linux", target_os = "windows"))]
                                {
                                    let _ = full;
                                    capture::grab_screen()?
                                }
                                #[cfg(target_os = "macos")]
                                {
                                    let cancel = AtomicBool::new(false);
                                    let captured = if full {
                                        capture::capture_full(&cancel)?
                                    } else {
                                        capture::capture_region(&cancel)?
                                    };
                                    match captured {
                                        capture::Captured::Cancelled => return Ok(None),
                                        capture::Captured::Image(bytes) => {
                                            capture::ScreenShot::from_encoded(&bytes)?
                                        }
                                    }
                                }
                            }
                        };
                        let outcome = capture::deliver_screenshot(&shot, &config)?;
                        if stats::Store::open()
                            .and_then(|s| {
                                s.record_screenshot(
                                    full,
                                    outcome.saved.is_some(),
                                    history::unix_now(),
                                )
                            })
                            .is_err()
                        {
                            log::warn!("stats write failed");
                        }
                        if config.history.enabled {
                            record_screenshot_history(&shot, full, &outcome, &config.history);
                        }
                        shared.bump_data_rev();
                        Ok(Some(outcome))
                    },
                ))
                .unwrap_or_else(|_| Err(i18n::t("engine.errors.internal_screenshot").into()));
                match result {
                    Ok(Some(outcome)) => {
                        let _ = tx.send(Command::ScreenshotDone(Ok(outcome)));
                    }
                    Ok(None) => {
                        let _ = tx.send(Command::ScreenshotCaptured(Ok(None)));
                    }
                    Err(message) => {
                        let _ = tx.send(Command::ScreenshotDone(Err(message)));
                    }
                }
            });
        if let Err(e) = spawned {
            self.set_screenshot_active(false);
            self.fail(i18n::tf(
                "engine.errors.take_screenshot",
                &[("error", &e.to_string())],
            ));
        }
    }

    fn on_capture_result(&mut self, result: Result<Option<CapturedInput>, String>) {
        if !matches!(self.state, State::Capturing) {
            return;
        }
        self.state = State::Idle;
        self.set_phase(Phase::Idle);
        match result {
            Ok(Some(CapturedInput::Picture(picture))) => self.on_new_picture(picture, true),
            Ok(Some(CapturedInput::Shot(shot))) => self.spawn_screenshot_worker(false, Some(shot)),
            Ok(None) => {}
            Err(message) => self.fail(message),
        }
    }

    fn on_screenshot_captured(&mut self, result: Result<Option<capture::ScreenShot>, String>) {
        if !self.screenshot_active {
            return;
        }
        match result {
            Ok(Some(shot)) => self.spawn_screenshot_worker(false, Some(shot)),
            Ok(None) => self.set_screenshot_active(false),
            Err(message) => {
                self.set_screenshot_active(false);
                self.screenshot_error(message);
            }
        }
    }

    fn on_screenshot_done(&mut self, result: Result<capture::ScreenshotOutcome, String>) {
        if !self.screenshot_active {
            return;
        }
        self.set_screenshot_active(false);
        match result {
            Ok(outcome) => {
                let text = match (outcome.copied, outcome.saved.is_some()) {
                    (true, true) => i18n::t("engine.notices.screenshot_copied_saved"),
                    (true, false) => i18n::t("engine.notices.screenshot_copied"),
                    (false, true) => i18n::t("engine.notices.screenshot_saved"),
                    (false, false) => i18n::t("engine.notices.screenshot_captured"),
                };
                self.shared.update(|s| {
                    s.notice = Some(Notice {
                        text: text.into(),
                        at: Instant::now(),
                        kind: NoticeKind::Screenshot {
                            saved: outcome.saved,
                        },
                    });
                });
            }
            Err(message) => self.screenshot_error(message),
        }
    }

    /// Reports a screenshot error without cancelling or overwriting a running AI job.
    fn screenshot_error(&mut self, message: String) {
        if matches!(self.state, State::Idle) {
            self.fail(message);
        } else {
            self.shared.update(|s| {
                s.notice = Some(Notice {
                    text: message,
                    at: Instant::now(),
                    kind: NoticeKind::Error,
                });
            });
        }
    }

    /// Starts a request about the picture of `session`.
    fn start_image_job(
        &mut self,
        source: ImageSource,
        ask: ImageAsk,
        session: ImageSession,
        phase: Phase,
    ) {
        let config = self.config.clone();
        let turns = session.turns;
        let history_image = session.history_image;
        self.spawn_job(
            Role::Image,
            Some(session.id),
            phase,
            move |keys, cancel, link| {
                let job = ImageJob {
                    source,
                    ask,
                    turns,
                    history_image,
                    config,
                    keys,
                    cancel,
                };
                run_image_job(&job, link)
            },
        );
    }

    /// Makes `picture` the image window's picture, with no conversation yet.
    fn new_session(&mut self, picture: Arc<Picture>) -> ImageSession {
        let session = ImageSession {
            id: self.next_session,
            picture,
            turns: Vec::new(),
            pending: None,
            error: None,
            history_image: None,
        };
        self.next_session += 1;
        let shown = session.clone();
        self.shared.update(|s| {
            s.image = Some(shown);
            s.image_seq += 1;
        });
        session
    }

    fn on_captured(&mut self, id: u64, picture: Arc<Picture>) {
        if !matches!(self.state, State::Busy { id: current, .. } if current == id) {
            return;
        }
        let created = self.new_session(picture);
        self.update_session(created.id, |s| {
            s.pending = Some(llm::ImageRequest::Read.summary());
        });
        if let State::Busy { session, .. } = &mut self.state {
            *session = Some(created.id);
        }
    }

    fn on_new_picture(&mut self, picture: Arc<Picture>, read_now: bool) {
        if matches!(
            self.state,
            State::Capturing
                | State::Busy {
                    role: Role::Image,
                    ..
                }
        ) {
            self.cancel();
        }
        let session = self.new_session(picture);
        // Busy with dictation: the picture waits, and Read in the window starts it.
        if read_now && matches!(self.state, State::Idle) {
            self.request_about(session, llm::ImageRequest::Read);
        }
    }

    fn on_image_ask(&mut self, request: llm::ImageRequest) {
        if !matches!(self.state, State::Idle) {
            return;
        }
        if let Some(session) = self.shared.status().image {
            self.request_about(session, request);
        }
    }

    fn request_about(&mut self, session: ImageSession, request: llm::ImageRequest) {
        let summary = request.summary();
        self.update_session(session.id, |s| {
            s.pending = Some(summary);
            s.error = None;
        });
        self.start_image_job(
            ImageSource::Picture(Arc::clone(&session.picture)),
            ImageAsk::Request(request),
            session,
            Phase::Uploading {
                role: Role::Image,
                since: Instant::now(),
            },
        );
    }

    /// The session a running job belongs to, if `id` is the running job.
    fn job_session(&self, id: u64) -> Option<u64> {
        match &self.state {
            State::Busy {
                id: current,
                session,
                ..
            } if *current == id => *session,
            _ => None,
        }
    }

    /// Changes the image session if it is still `id` (the window may have
    /// closed, or a new picture replaced it).
    fn update_session(&self, id: u64, change: impl FnOnce(&mut ImageSession)) {
        self.shared.update(|s| {
            if let Some(session) = s.image.as_mut().filter(|session| session.id == id) {
                change(session);
            }
        });
    }

    /// Changes the polish session if it is still `id`.
    fn update_polish_session(&self, id: u64, change: impl FnOnce(&mut PolishSession)) {
        self.shared.update(|s| {
            if let Some(session) = s.polish.as_mut().filter(|session| session.id == id) {
                change(session);
            }
        });
    }

    /// Opens the Transcribe window; an audio file copied to the clipboard
    /// starts at once. The clipboard is read off the engine thread.
    fn open_transcribe(&mut self) {
        let shared = Arc::clone(&self.shared);
        let spawned = thread::Builder::new()
            .name("transcribe-open".into())
            .spawn(move || {
                let path = accepted_audio_path(output::clipboard_file());
                shared.request_ui(UiRequest::ShowTranscribe(path));
            });
        if let Err(e) = spawned {
            self.fail(i18n::tf(
                "engine.errors.open_transcribe",
                &[("error", &e.to_string())],
            ));
        }
    }

    /// Grabs the currently selected text on a worker thread, then starts a Polish session.
    fn start_polish_from_selection(&mut self) {
        output::remember_frontmost_app();
        self.shared.update(|s| s.notice = None);
        let tx = self.tx.clone();
        let spawned = thread::Builder::new()
            .name("polish-select".into())
            .spawn(move || {
                let text = output::grab_selection();
                let _ = tx.send(Command::PolishCaptured(text));
            });
        if let Err(e) = spawned {
            self.fail(i18n::tf(
                "engine.errors.read_selected_text",
                &[("error", &e.to_string())],
            ));
        }
    }

    fn on_polish_captured(&mut self, text: Option<String>) {
        match text.filter(|t| !t.trim().is_empty()) {
            Some(text) => self.on_polish_start(text, true),
            None => self.shared.request_ui(UiRequest::ShowPolish),
        }
    }

    fn on_polish_start(&mut self, text: String, from_selection: bool) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if matches!(
            self.state,
            State::Busy {
                role: Role::Polish,
                ..
            }
        ) {
            self.cancel();
        }
        if !matches!(self.state, State::Idle) {
            return;
        }
        let id = self.next_session;
        self.next_session += 1;
        let session = PolishSession {
            id,
            original: text,
            revisions: Vec::new(),
            pending: Some(i18n::t("engine.pending.polishing").into()),
            error: None,
            from_selection,
            llm_model: None,
            llm_ms: 0,
            last_recorded: None,
        };
        self.shared.update(|s| {
            s.polish = Some(session.clone());
            s.polish_seq += 1;
            s.notice = None;
        });
        self.start_polish_job(session, None, None);
    }

    fn on_polish_refine(&mut self, instruction: String, current_text: Option<String>) {
        let instruction = instruction.trim().to_string();
        if instruction.is_empty() || !matches!(self.state, State::Idle) {
            return;
        }
        let Some(session) = self.shared.status().polish else {
            return;
        };
        if session.original.trim().is_empty() {
            return;
        }
        self.update_polish_session(session.id, |s| {
            s.pending = Some(instruction.clone());
            s.error = None;
        });
        self.start_polish_job(session, Some(instruction), current_text);
    }

    fn start_polish_job(
        &mut self,
        session: PolishSession,
        instruction: Option<String>,
        current_text: Option<String>,
    ) {
        let config = self.config.clone();
        self.spawn_job(
            Role::Polish,
            Some(session.id),
            Phase::Working {
                role: Role::Polish,
                since: Instant::now(),
            },
            move |keys, cancel, link| {
                let job = PolishJob {
                    original: session.original,
                    revisions: session.revisions,
                    instruction,
                    current_text,
                    config,
                    keys,
                    cancel,
                };
                run_polish_job(&job, link)
            },
        );
    }

    fn on_polish_apply(&mut self, text: String, replace: bool) {
        let Some(session) = self.shared.status().polish else {
            return;
        };
        let should_record = self.config.history.enabled
            && !session.original.trim().is_empty()
            && !text.trim().is_empty()
            && session.last_recorded.as_deref() != Some(text.as_str());
        if should_record {
            let mut entry = history::Entry::now(
                history::Kind::Polish,
                session.original.clone(),
                text.clone(),
            );
            if let Some(model) = session.llm_model.as_deref() {
                entry = entry.with_models("", Some(model));
            }
            if session.llm_ms > 0 {
                entry = entry.with_timings(history::Timings {
                    audio_ms: 0,
                    transcribe_ms: 0,
                    llm_ms: Some(session.llm_ms),
                    total_ms: session.llm_ms,
                });
            }
            if history::Store::open()
                .and_then(|store| store.append(&entry, self.config.history.max_entries as usize))
                .is_err()
            {
                log::warn!("history write failed");
            } else {
                self.update_polish_session(session.id, |s| {
                    s.last_recorded = Some(text.clone());
                });
                self.shared.bump_data_rev();
            }
        }
        if replace {
            self.insert(text);
        }
    }

    fn on_polish_open(&mut self, original: String, polished: String) {
        let id = self.next_session;
        self.next_session += 1;
        let session = PolishSession {
            id,
            original,
            revisions: vec![PolishRevision {
                instruction: None,
                text: polished.clone(),
            }],
            pending: None,
            error: None,
            from_selection: false,
            llm_model: None,
            llm_ms: 0,
            last_recorded: Some(polished),
        };
        self.shared.update(|s| {
            s.polish = Some(session);
            s.polish_seq += 1;
        });
    }

    fn on_inbox_quick_add(&mut self, text: String) {
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let config = self.config.clone();
        let tx = self.tx.clone();
        let shared = Arc::clone(&self.shared);
        let spawned = thread::Builder::new()
            .name("inbox-quick-add".into())
            .spawn(move || {
                let now = history::unix_now();
                match inbox::Store::open(&config).and_then(|store| {
                    store.create(inbox::NewNote {
                        title: String::new(),
                        body: trimmed.clone(),
                        transcript: None,
                        tags: Vec::new(),
                        source: inbox::NoteSource::Typed,
                        created: now,
                    })
                }) {
                    Ok(note) => {
                        let event = stats::InboxNoteEvent {
                            voice: false,
                            note_words: note.body.split_whitespace().count() as u64,
                            spoken_words: 0,
                            uploaded_bytes: 0,
                            timings: history::Timings {
                                audio_ms: 0,
                                transcribe_ms: 0,
                                llm_ms: None,
                                total_ms: 0,
                            },
                            usage: llm::Usage::default(),
                            stt_model: None,
                            llm_model: None,
                        };
                        let _ = stats::Store::open().and_then(|s| s.record_inbox_note(&event, now));
                        shared.bump_data_rev();
                        let _ = tx.send(Command::InboxNotice {
                            note_id: note.id,
                            title: note.title,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(Command::Notice(e));
                    }
                }
            });
        if let Err(e) = spawned {
            self.fail(i18n::tf(
                "engine.errors.save_inbox_note",
                &[("error", &e.to_string())],
            ));
        }
    }

    /// Pastes text from the image window into the app the user goes back to.
    fn insert(&mut self, text: String) {
        let config = self.config.output.clone();
        let tx = self.tx.clone();
        let spawned = thread::Builder::new().name("insert".into()).spawn(move || {
            if let Err(message) = output::deliver_after_focus_leaves(&text, &config) {
                let _ = tx.send(Command::Notice(message));
            }
        });
        if let Err(e) = spawned {
            self.fail(i18n::tf(
                "engine.errors.start_pasting",
                &[("error", &e.to_string())],
            ));
        }
    }

    /// Takes the recording back out of the microphone or the running job before
    /// `cancel` drops it.
    fn take_back(&mut self) -> Option<Take> {
        if !matches!(self.state, State::Recording { .. }) {
            return self.in_flight.take();
        }
        let State::Recording { role, recorder, .. } =
            std::mem::replace(&mut self.state, State::Idle)
        else {
            return None;
        };
        log::info!("recording cancelled");
        self.set_phase(Phase::Idle);
        let samples = recorder.finish().ok()?;
        Some(self.new_take(role, samples, false))
    }

    /// A recording with what it was started for.
    fn new_take(&mut self, role: Role, samples: Vec<i16>, hit_limit: bool) -> Take {
        Take {
            role,
            samples: samples.into(),
            transcript: None,
            draft: self.voice_edit_polish_draft.take(),
            selection: self.voice_edit_selection.take(),
            note: self.inbox_edit_note.take(),
            hit_limit,
        }
    }

    /// Keeps a recording that gave no result and offers to send it again.
    fn keep(&mut self, take: Take, text: String, failed: bool) {
        self.kept.push(take);
        if self.kept.len() > MAX_KEPT {
            self.kept.remove(0);
        }
        let kept = self.kept.len();
        self.shared.update(|s| {
            s.kept_recordings = kept;
            s.notice = Some(Notice {
                text,
                at: Instant::now(),
                kind: NoticeKind::Kept { failed },
            });
        });
    }

    fn retry_recording(&mut self) {
        if !matches!(self.state, State::Idle) {
            return;
        }
        let take = self.kept.pop();
        let kept = self.kept.len();
        let notice = take.is_none().then(|| Notice {
            text: i18n::t("engine.notices.nothing_to_retry").into(),
            at: Instant::now(),
            kind: NoticeKind::Info,
        });
        self.shared.update(|s| {
            s.kept_recordings = kept;
            s.notice = notice;
        });
        if let Some(take) = take {
            output::remember_frontmost_app();
            if take.note.is_some() {
                let note = take.note.clone();
                self.shared.update(|s| s.inbox_editing_note = note);
            }
            self.send_take(take);
        }
    }

    /// The way back to a text that was pasted into nothing: an app cannot see
    /// whether its paste arrived.
    fn copy_last_text(&mut self) {
        let text = match output::copy_last() {
            Ok(true) => i18n::t("engine.notices.last_text_copied"),
            Ok(false) => i18n::t("engine.notices.no_last_text"),
            Err(e) => return self.fail(e),
        };
        self.shared.update(|s| {
            s.notice = Some(Notice {
                text: text.into(),
                at: Instant::now(),
                kind: NoticeKind::Info,
            });
        });
    }

    /// Stops whatever runs and drops its recording.
    fn cancel(&mut self) {
        self.in_flight = None;
        self.voice_edit_polish_draft = None;
        self.voice_edit_selection = None;
        self.voice_edit_pending = None;
        self.inbox_edit_note = None;
        self.shared.update(|s| s.inbox_editing_note = None);
        if self.screenshot_active {
            self.set_screenshot_active(false);
        }
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Capturing => log::info!("capture cancelled"),
            State::Recording { .. } => log::info!("recording cancelled"),
            State::Busy {
                role,
                cancel,
                session,
                ..
            } => {
                cancel.store(true, Ordering::Relaxed);
                log::info!("job cancelled");
                if let Some(session) = session {
                    if matches!(role, Role::Polish | Role::VoiceEdit) {
                        self.update_polish_session(session, |s| s.pending = None);
                    } else {
                        self.update_session(session, |s| s.pending = None);
                    }
                }
            }
            State::Idle => return,
        }
        self.set_phase(Phase::Idle);
    }

    fn on_stage(&mut self, id: u64, stage: Stage) {
        if let State::Busy {
            id: current, role, ..
        } = &self.state
            && *current == id
        {
            let (role, since) = (*role, Instant::now());
            self.set_phase(match stage {
                Stage::Uploading => Phase::Uploading { role, since },
                Stage::Transcribing => Phase::Transcribing { role, since },
                Stage::Working => Phase::Working { role, since },
            });
        }
    }

    fn on_done(&mut self, id: u64, result: Result<Outcome, JobError>) {
        let State::Busy {
            id: current,
            role,
            session,
            ..
        } = &self.state
        else {
            return;
        };
        if *current != id {
            return; // a cancelled job finishing late
        }
        let (role, session) = (*role, *session);
        self.state = State::Idle;
        self.set_phase(Phase::Idle);
        if role == Role::InboxCapture {
            self.inbox_edit_note = None;
            self.shared.update(|s| s.inbox_editing_note = None);
        }
        let take = self.in_flight.take();
        let failure = result.as_ref().err().map(|error| error.message.clone());
        self.show_result(role, session, result);
        match (take, failure) {
            (Some(take), Some(message)) => self.keep(take, message, true),
            (Some(take), None) if take.hit_limit => self.tell_limit(take.audio_ms()),
            _ => {}
        }
    }

    /// Says why a recording ended by itself, unless a result needs the pill.
    fn tell_limit(&self, audio_ms: u64) {
        let secs = (audio_ms + 500) / 1000;
        let length = format!("{}:{:02}", secs / 60, secs % 60);
        self.shared.update(|s| {
            s.notice.get_or_insert_with(|| Notice {
                text: i18n::tf("engine.notices.limit_reached", &[("length", &length)]),
                at: Instant::now(),
                kind: NoticeKind::Info,
            });
        });
    }

    fn show_result(&mut self, role: Role, session: Option<u64>, result: Result<Outcome, JobError>) {
        if role == Role::Image {
            self.on_image_done(session, result);
            return;
        }
        if role == Role::Polish || (role == Role::VoiceEdit && session.is_some()) {
            self.on_polish_done(session, result);
            return;
        }
        match result {
            Ok(Outcome::Delivered(delivery)) => {
                log::info!("delivered: {delivery:?}");
                self.shared.update(|s| {
                    if role == Role::VoiceEdit {
                        s.notice = Some(Notice {
                            text: i18n::t("engine.notices.edit_applied").into(),
                            at: Instant::now(),
                            kind: NoticeKind::Info,
                        });
                    }
                });
            }
            Ok(Outcome::VoiceEditReview {
                original,
                instruction,
                edited,
                llm_model,
                llm_ms,
            }) => {
                let read = self
                    .config
                    .tts
                    .read_polish_results
                    .then(|| edited.clone())
                    .filter(|t| !t.trim().is_empty());
                let id = self.next_session;
                self.next_session += 1;
                let session = PolishSession {
                    id,
                    original,
                    revisions: vec![PolishRevision {
                        instruction: Some(instruction),
                        text: edited,
                    }],
                    pending: None,
                    error: None,
                    from_selection: true,
                    llm_model,
                    llm_ms,
                    last_recorded: None,
                };
                self.shared.update(|s| {
                    s.polish = Some(session);
                    s.polish_seq += 1;
                    s.notice = None;
                });
                if let Some(text) = read {
                    self.start_reading(Some(text), None);
                }
            }
            Ok(Outcome::Unpolished { error }) => {
                self.fail(i18n::tf("engine.errors.not_polished", &[("error", &error)]));
            }
            Ok(Outcome::InboxSaved { note_id, title }) => {
                self.shared.update(|s| {
                    s.notice = Some(Notice {
                        text: title,
                        at: Instant::now(),
                        kind: NoticeKind::Inbox { note_id },
                    });
                });
            }
            Ok(Outcome::Answer { question, answer }) => {
                let read = self.config.tts.read_answers.then(|| answer.clone());
                self.shared.update(|s| {
                    s.ask = Some(AskContent {
                        question: Some(question),
                        answer: Ok(answer),
                    });
                    s.ask_seq += 1;
                });
                if let Some(answer) = read {
                    self.start_reading(Some(answer), None);
                }
            }
            Ok(Outcome::VoiceCommand {
                spoken,
                resolution,
                timings,
                upload,
                usage,
                stt_model,
                llm_model,
                used_llm,
            }) => {
                if !matches!(resolution, launcher::VoiceResolution::Reject(_)) {
                    let spoken_words = spoken.split_whitespace().count() as u64;
                    let shared = Arc::clone(&self.shared);
                    let stt_for_stats = stt_model.clone();
                    let llm_for_stats = llm_model.clone();
                    let _ =
                        thread::Builder::new()
                            .name("stats-voice-cmd".into())
                            .spawn(move || {
                                let event = stats::VoiceCommandEvent {
                                    timings,
                                    usage,
                                    stt_model: &stt_for_stats,
                                    llm_model: llm_for_stats.as_deref(),
                                    used_llm,
                                    spoken_words,
                                    uploaded_bytes: upload.bytes,
                                };
                                if stats::Store::open()
                                    .and_then(|s| {
                                        s.record_voice_command(&event, history::unix_now())
                                    })
                                    .is_err()
                                {
                                    log::warn!("stats write failed");
                                }
                                shared.bump_data_rev();
                            });
                }
                match resolution {
                    launcher::VoiceResolution::Execute(action) => {
                        if action.requires_confirmation() {
                            self.shared.request_ui(UiRequest::OpenLauncherConfirm {
                                action,
                                spoken: Some(spoken),
                            });
                        } else {
                            self.execute_launcher_action(
                                action,
                                Some(VoiceExecution {
                                    spoken,
                                    timings: Some(timings),
                                    upload: Some(upload),
                                    stt_model: Some(stt_model),
                                    llm_model,
                                    confirmed: false,
                                }),
                            );
                        }
                    }
                    launcher::VoiceResolution::Confirm(action) => {
                        self.shared.request_ui(UiRequest::OpenLauncherConfirm {
                            action,
                            spoken: Some(spoken),
                        });
                    }
                    launcher::VoiceResolution::Clarify {
                        question,
                        candidates,
                    } => {
                        self.shared.request_ui(UiRequest::OpenLauncherClarify {
                            spoken,
                            question,
                            candidates,
                        });
                    }
                    launcher::VoiceResolution::Reject(reason) => {
                        self.fail(reason);
                    }
                }
            }
            // Only image and polish jobs produce these, and they return above.
            Ok(Outcome::Image(_) | Outcome::Polish { .. } | Outcome::Quiet) => {}
            Err(error) => {
                if role == Role::Ask {
                    let message = error.message.clone();
                    self.shared.update(|s| {
                        s.ask = Some(AskContent {
                            question: error.question,
                            answer: Err(message),
                        });
                        s.ask_seq += 1;
                    });
                }
                self.fail(error.message);
            }
        }
    }

    fn on_polish_done(&mut self, session: Option<u64>, result: Result<Outcome, JobError>) {
        let shown = session.is_some_and(|id| {
            self.shared
                .status()
                .polish
                .is_some_and(|polish| polish.id == id)
        });
        match (result, session) {
            (
                Ok(Outcome::Polish {
                    revision,
                    llm_model,
                    llm_ms,
                }),
                Some(id),
            ) => {
                let read = self
                    .config
                    .tts
                    .read_polish_results
                    .then(|| revision.text.clone())
                    .filter(|t| !t.trim().is_empty());
                self.update_polish_session(id, |s| {
                    s.pending = None;
                    s.error = None;
                    s.llm_model = llm_model;
                    s.llm_ms = llm_ms;
                    s.revisions.push(revision);
                });
                if let Some(text) = read {
                    self.start_reading(Some(text), None);
                }
            }
            (Err(error), Some(id)) if shown => {
                log::error!("polish failed: {}", error_category(&error.message));
                let message = error.message;
                self.shared.update(|s| s.set_last_error(message.clone()));
                self.update_polish_session(id, |s| {
                    s.pending = None;
                    s.error = Some(message);
                });
            }
            (Err(error), _) => self.fail(error.message),
            _ => {}
        }
    }

    fn on_image_done(&mut self, session: Option<u64>, result: Result<Outcome, JobError>) {
        let shown = session.is_some_and(|id| {
            self.shared
                .status()
                .image
                .is_some_and(|image| image.id == id)
        });
        match (result, session) {
            (Ok(Outcome::Image(turn)), Some(id)) => {
                let read = self
                    .config
                    .tts
                    .read_image_results
                    .then(|| turn.reply.text.clone())
                    .filter(|t| !t.trim().is_empty());
                self.update_session(id, |s| {
                    s.pending = None;
                    s.error = None;
                    if s.history_image.is_none() {
                        s.history_image = turn.history_image.clone();
                    }
                    s.turns.push(turn);
                });
                if let Some(text) = read {
                    self.start_reading(Some(text), None);
                }
            }
            (Ok(_), _) => {}
            // The window shows the error beside the picture; the pill stays away.
            (Err(error), Some(id)) if shown => {
                self.update_session(id, |s| {
                    s.pending = None;
                    s.error = Some(error.message.clone());
                });
                self.report(error.message, false);
            }
            (Err(error), _) => self.fail(error.message),
        }
    }

    /// Dispatches a launcher or voice-command action. Built-in tools route straight
    /// into the engine; OS/app actions run on a short-lived thread so the engine
    /// never blocks.
    fn execute_launcher_action(&mut self, action: launcher::Action, voice: Option<VoiceExecution>) {
        if let Err(reason) = launcher::action_allowed(&action, &self.config.launcher) {
            self.fail(reason);
            return;
        }
        match action {
            launcher::Action::RunTool(tool) => match tool {
                launcher::ToolAction::Dictation => {
                    self.handle(Command::Toggle(Role::Dictation));
                }
                launcher::ToolAction::Ask => {
                    self.handle(Command::Toggle(Role::Ask));
                }
                launcher::ToolAction::Translate => {
                    self.handle(Command::Toggle(Role::Translate));
                }
                launcher::ToolAction::SwitchLanguage => {
                    self.handle(Command::Toggle(Role::SwitchLanguage));
                }
                launcher::ToolAction::Polish => {
                    self.shared.request_ui(UiRequest::ShowPolish);
                }
                launcher::ToolAction::VoiceEdit => {
                    self.handle(Command::Toggle(Role::VoiceEdit));
                }
                launcher::ToolAction::InboxCapture => {
                    self.handle(Command::Toggle(Role::InboxCapture));
                }
                launcher::ToolAction::Inbox => {
                    self.shared.request_ui(UiRequest::ToggleInbox);
                }
                launcher::ToolAction::ReadScreenArea => {
                    self.handle(Command::Toggle(Role::Image));
                }
                launcher::ToolAction::ReadScreenFull => {
                    self.handle(Command::Toggle(Role::ImageFull));
                }
                launcher::ToolAction::ScreenshotArea => {
                    self.handle(Command::Toggle(Role::ScreenshotArea));
                }
                launcher::ToolAction::ScreenshotFull => {
                    self.handle(Command::Toggle(Role::ScreenshotFull));
                }
                launcher::ToolAction::ReadAloud => {
                    self.handle(Command::Toggle(Role::ReadAloud));
                }
                launcher::ToolAction::Transcribe => {
                    self.shared.request_ui(UiRequest::ShowTranscribe(None));
                }
                launcher::ToolAction::Settings => {
                    self.shared.request_ui(UiRequest::ShowSettings);
                }
                launcher::ToolAction::Shortcuts => {
                    self.shared.request_ui(UiRequest::ToggleShortcuts);
                }
            },
            launcher::Action::AskAi(question) => {
                self.shared.update(|s| {
                    s.ask = Some(AskContent {
                        question: Some(question),
                        answer: Err(i18n::t("engine.errors.use_launcher_for_ask").into()),
                    });
                    s.ask_seq += 1;
                });
            }
            launcher::Action::AddInboxNote(text) => {
                self.on_inbox_quick_add(text);
            }
            os_action => {
                let tx = self.tx.clone();
                let shared = Arc::clone(&self.shared);
                let history_cfg = self.config.history.clone();
                let _ = thread::Builder::new()
                    .name("launcher-exec".into())
                    .spawn(move || {
                        let apps = launcher::installed_apps();
                        match launcher::execute_os_action(&os_action, &apps) {
                            Ok(message) => {
                                record_launcher_outcome(
                                    &os_action,
                                    &message,
                                    voice.as_ref(),
                                    &history_cfg,
                                    &shared,
                                );
                                let _ = tx.send(Command::ShowInfo(message));
                            }
                            Err(err) => {
                                let _ = tx.send(Command::Notice(err));
                            }
                        }
                    });
            }
        }
    }

    /// Reports an error to the pill, the tray, and Settings.
    fn fail(&mut self, message: String) {
        self.report(message, true);
    }

    /// Reports an error to the tray and Settings, and to the pill when `notice`.
    fn report(&mut self, message: String, notice: bool) {
        log::warn!("error: {}", error_category(&message));
        self.shared.update(|s| {
            s.set_last_error(message.clone());
            s.notice = notice.then(|| Notice {
                text: message,
                at: Instant::now(),
                kind: NoticeKind::Error,
            });
        });
        self.error_since = Some(Instant::now());
        self.publish_indicator();
    }

    /// Reads `text`, or the selection (else the clipboard) when `None`.
    fn start_reading(&mut self, text: Option<String>, voice_override: Option<String>) {
        if matches!(self.state, State::Recording { .. }) {
            // The microphone would hear it.
            return self.fail(i18n::t("engine.errors.read_waits_for_recording").into());
        }
        self.stop_reading();
        let keys = self.keys.clone();
        let voice = match reader::Voice::from_config_with_voice(
            &self.config,
            voice_override,
            keys.as_ref().and_then(|k| k.for_tts(&self.config)),
        ) {
            Ok(voice) => voice,
            Err(message) => return self.fail(message),
        };
        let id = self.next_read;
        self.next_read += 1;
        let control = reader::ReadControl::new(voice.volume);
        let thread_control = Arc::clone(&control);
        let tx = self.tx.clone();
        let shared = Arc::clone(&self.shared);
        let config = self.config.clone();
        let spawned = thread::Builder::new().name("reader".into()).spawn(move || {
            // A panic must still end the reading, or the pill would say "Reading" forever.
            let end = catch_unwind(AssertUnwindSafe(|| {
                read_aloud(text, voice, keys.is_none(), &config, &thread_control, |p| {
                    let _ = tx.send(Command::ReadProgress(id, p));
                })
            }))
            .unwrap_or_else(|_| {
                log::error!("reader recovered from an internal error");
                ReadEnd::Failed(i18n::t("engine.errors.reading_internal_error").into())
            });
            if let ReadEnd::Finished(summary) = &end {
                record_reading(&config, summary, &shared);
            }
            let _ = tx.send(Command::ReadDone(id, end));
        });
        if let Err(e) = spawned {
            return self.fail(i18n::tf(
                "engine.errors.start_reading",
                &[("error", &e.to_string())],
            ));
        }
        self.reading = Some((id, control));
        let since = Instant::now();
        self.shared.update(|s| {
            s.notice = None;
            s.reading = Some(Reading {
                part: 0,
                parts: 0,
                waiting: true,
                paused: false,
                since,
            });
        });
        self.publish_indicator();
    }

    fn toggle_pause_reading(&mut self) {
        if let Some((_, control)) = &self.reading {
            let paused = control.toggle_paused();
            self.shared.update(|s| {
                if let Some(reading) = &mut s.reading {
                    reading.paused = paused;
                }
            });
            self.publish_indicator();
        }
    }

    fn stop_reading(&mut self) {
        if let Some((_, control)) = self.reading.take() {
            control.cancel();
            log::info!("reading stopped");
            self.shared.update(|s| s.reading = None);
            self.publish_indicator();
        }
    }

    fn on_read_progress(&mut self, id: u64, progress: Progress) {
        if self
            .reading
            .as_ref()
            .is_some_and(|(current, _)| *current == id)
        {
            self.shared.update(|s| {
                if let Some(reading) = &mut s.reading {
                    reading.part = progress.part;
                    reading.parts = progress.parts;
                    reading.waiting = progress.waiting;
                    reading.paused = progress.paused;
                }
            });
            self.publish_indicator();
        }
    }

    fn on_read_done(&mut self, id: u64, end: ReadEnd) {
        if !self
            .reading
            .as_ref()
            .is_some_and(|(current, _)| *current == id)
        {
            return; // stopped, or replaced by a newer reading
        }
        self.reading = None;
        self.shared.update(|s| s.reading = None);
        self.publish_indicator();
        match end {
            ReadEnd::Finished(_) => {}
            ReadEnd::NothingSelected => self.shared.request_ui(UiRequest::ShowReader),
            ReadEnd::Failed(message) => self.fail(message),
        }
    }

    fn set_phase(&mut self, phase: Phase) {
        let cancel_keeps = self.in_flight.as_ref().is_some_and(Take::worth_keeping);
        self.shared.update(|s| {
            s.phase = phase;
            s.cancel_keeps = cancel_keeps;
        });
        self.publish_indicator();
    }

    fn load_keys(&self) {
        let tx = self.tx.clone();
        let config = self.config.clone();
        let spawned = thread::Builder::new().name("keys".into()).spawn(move || {
            let _ = tx.send(Command::Keys(read_keys_for(&config)));
        });
        if let Err(e) = spawned {
            log::warn!("could not start the key loader: {e}");
        }
    }

    fn publish_indicator(&mut self) {
        let phase = lock(&self.shared.status).phase;
        let tooltip = |action: String| format!(concat!(display_name!(), ": {}"), action);
        let (kind, text) = match phase {
            Phase::Recording { role, .. } => {
                let key = hotkeys::label(role.hotkey(&self.config));
                let text = if key.is_empty() {
                    i18n::t("engine.tooltip.recording").to_string()
                } else if self.config.hotkeys.mode == HotkeyMode::Hold {
                    i18n::tf("engine.tooltip.recording_release", &[("key", &key)])
                } else {
                    i18n::tf("engine.tooltip.recording_toggle", &[("key", &key)])
                };
                (IndicatorKind::Recording, text)
            }
            Phase::Capturing { .. } => (
                IndicatorKind::Busy,
                i18n::t("engine.tooltip.capturing").into(),
            ),
            Phase::Uploading { .. } => (
                IndicatorKind::Busy,
                i18n::t("engine.tooltip.uploading").into(),
            ),
            Phase::Transcribing { .. } => (
                IndicatorKind::Busy,
                i18n::t("engine.working.transcribing").into(),
            ),
            Phase::Working { role, .. } => (IndicatorKind::Busy, role.working_label().into()),
            Phase::Idle if self.error_since.is_none() && self.reading.is_some() => {
                let reading = lock(&self.shared.status).reading;
                let text = match reading {
                    Some(r) if r.paused && r.parts > 1 => {
                        let part = r.part.max(1).to_string();
                        let parts = r.parts.to_string();
                        i18n::tf(
                            "engine.tooltip.paused_part",
                            &[("part", &part), ("parts", &parts)],
                        )
                    }
                    Some(r) if r.paused => i18n::t("engine.tooltip.paused").to_string(),
                    Some(r) if r.parts > 1 => {
                        let part = r.part.max(1).to_string();
                        let parts = r.parts.to_string();
                        i18n::tf(
                            "engine.tooltip.reading_part",
                            &[("part", &part), ("parts", &parts)],
                        )
                    }
                    _ => i18n::t("engine.tooltip.reading").to_string(),
                };
                (IndicatorKind::Busy, text)
            }
            Phase::Idle if self.error_since.is_some() => {
                (IndicatorKind::Error, i18n::t("engine.tooltip.error").into())
            }
            Phase::Idle => {
                let key = hotkeys::label(self.config.hotkeys.active(Role::Dictation));
                let text = if key.is_empty() {
                    i18n::t("engine.tooltip.idle").to_string()
                } else {
                    i18n::tf("engine.tooltip.idle_hotkey", &[("key", &key)])
                };
                let spoken = SpokenLanguages::of(&self.config.stt);
                let text = if spoken.can_switch() {
                    format!("{text} \u{b7} {}", languages::spoken_name(&spoken.current))
                } else {
                    text
                };
                (IndicatorKind::Idle, text)
            }
        };
        let indicator = Indicator {
            kind,
            tooltip: tooltip(text),
        };
        if self.last_indicator.as_ref() != Some(&indicator) {
            self.shared.publish(&indicator);
            self.last_indicator = Some(indicator);
        }
    }
}

/// Reads only the API keys currently in use (skipping `Llm` / `Tts` when they
/// share the speech server so unused keychain entries are never prompted for).
fn read_keys_for(config: &Config) -> Keys {
    let read = |account| match secrets::get(account) {
        Ok(key) => key,
        Err(e) => {
            log::warn!("{e}");
            None
        }
    };
    Keys {
        stt: read(Account::Stt),
        llm: (!config.llm_shares_stt_server())
            .then(|| read(Account::Llm))
            .flatten(),
        tts: (!config.tts.same_server)
            .then(|| read(Account::Tts))
            .flatten(),
    }
}

/// The reader thread: finds the text, reads it, and says how it ended. Reads
/// the keychain itself when the engine has not loaded the keys yet.
fn read_aloud(
    text: Option<String>,
    mut voice: reader::Voice,
    keys_unknown: bool,
    config: &Config,
    control: &Arc<reader::ReadControl>,
    progress: impl FnMut(Progress),
) -> ReadEnd {
    let Some(text) = text.or_else(|| {
        // On macOS and Windows there is no X11 PRIMARY selection, so capture
        // the highlighted text via Cmd+C / Ctrl+C (restoring the clipboard,
        // falling back to clipboard).
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            output::grab_selection()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            output::selected_text()
        }
    }) else {
        return ReadEnd::NothingSelected;
    };
    if keys_unknown {
        let account = if config.tts.same_server {
            Account::Stt
        } else {
            Account::Tts
        };
        voice.api_key = secrets::get(account).ok().flatten();
    }
    match reader::read(&text, &voice, control, progress) {
        Ok(summary) => ReadEnd::Finished(summary),
        Err(message) => ReadEnd::Failed(message),
    }
}

/// Counts a finished reading in the stats: words, time, and model, never text.
fn record_reading(config: &Config, summary: &reader::Summary, shared: &Shared) {
    if summary.words == 0 {
        return;
    }
    let reading = stats::Reading {
        words: summary.words,
        played_ms: summary.played_ms,
        model: &config.tts.model,
    };
    if stats::Store::open()
        .and_then(|store| store.record_reading(&reading, history::unix_now()))
        .is_err()
    {
        log::warn!("stats write failed");
    }
    shared.bump_data_rev();
}

pub fn notice_is_fresh(notice: &Notice) -> bool {
    let shown = match notice.kind {
        NoticeKind::Kept { .. } => KEPT_NOTICE_SHOWN,
        _ => NOTICE_SHOWN,
    };
    notice.at.elapsed() < shown
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_transcribe_hotkey_starts_only_a_copied_audio_file() {
        use super::audio_path_to_transcribe;
        use std::path::PathBuf;
        assert_eq!(
            audio_path_to_transcribe(Some("/tmp/talk.mp3")),
            Some(PathBuf::from("/tmp/talk.mp3"))
        );
        assert_eq!(audio_path_to_transcribe(Some("/tmp/notes.txt")), None);
        assert_eq!(audio_path_to_transcribe(Some("just some words")), None);
        assert_eq!(audio_path_to_transcribe(None), None);
    }

    use super::*;

    #[test]
    fn roles_know_their_hotkeys() {
        let config = Config::default();
        assert_eq!(Role::Dictation.hotkey(&config), "Ctrl+/");
        assert_eq!(Role::Ask.hotkey(&config), "Ctrl+.");
        assert_eq!(Role::Translate.hotkey(&config), "Ctrl+Shift+/");
    }

    #[test]
    fn shared_status_updates_and_wakes() {
        let shared = Shared::new();
        let woken = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&woken);
        shared.set_waker(move || flag.store(true, Ordering::SeqCst));
        shared.update(|s| s.last_error = Some("x".into()));
        assert!(woken.load(Ordering::SeqCst));
        assert_eq!(shared.status().last_error.as_deref(), Some("x"));
        shared.request_ui(UiRequest::ShowSettings);
        assert_eq!(shared.take_ui_requests().len(), 1);
        assert!(shared.take_ui_requests().is_empty());
    }

    const UPLOAD: history::Upload = history::Upload {
        format: crate::config::UploadFormat::Wav,
        bytes: 64_044,
    };

    fn engine() -> (Engine, Receiver<Command>) {
        let shared = Shared::new();
        let (tx, rx) = mpsc::channel();
        let engine = Engine {
            shared,
            config: Config::default(),
            keys: Some(Keys::default()),
            tx,
            state: State::Idle,
            next_job: 1,
            next_session: 1,
            last_indicator: None,
            error_since: None,
            reading: None,
            next_read: 1,
            screenshot_active: false,
            voice_edit_polish_draft: None,
            voice_edit_selection: None,
            voice_edit_pending: None,
            inbox_edit_note: None,
            in_flight: None,
            kept: Vec::new(),
        };
        (engine, rx)
    }

    fn tiny_picture() -> Arc<Picture> {
        Arc::new(crate::picture::from_rgba(2, 2, vec![255; 16]).unwrap())
    }

    fn reply(kind: llm::ReplyKind, text: &str) -> llm::ImageReply {
        llm::ImageReply {
            kind: Some(kind),
            text: text.into(),
        }
    }

    fn turn(request: &str, kind: llm::ReplyKind, text: &str) -> ImageTurn {
        ImageTurn {
            request: request.into(),
            instruction: format!("instruction for {request}"),
            spoken: false,
            reply: reply(kind, text),
            copied: false,
            history_image: None,
        }
    }

    fn busy_image_job(engine: &mut Engine, id: u64) -> Arc<AtomicBool> {
        let cancel = Arc::new(AtomicBool::new(false));
        engine.state = State::Busy {
            id,
            role: Role::Image,
            cancel: Arc::clone(&cancel),
            session: None,
        };
        cancel
    }

    /// An engine in the middle of reading `id`, without a reader thread, audio
    /// device, or clipboard.
    fn reading_engine(id: u64) -> (Engine, Receiver<Command>, Arc<reader::ReadControl>) {
        let (mut engine, rx) = engine();
        let control = reader::ReadControl::new(1.0);
        engine.reading = Some((id, Arc::clone(&control)));
        engine.shared.update(|s| {
            s.reading = Some(Reading {
                part: 0,
                parts: 0,
                waiting: true,
                paused: false,
                since: Instant::now(),
            });
        });
        (engine, rx, control)
    }

    #[test]
    fn reading_without_a_voice_model_says_where_to_set_one() {
        let (mut engine, _rx) = engine();
        engine.handle(Command::Read("hello".into()));
        assert!(engine.reading.is_none());
        let status = engine.shared.status();
        assert!(status.reading.is_none());
        let notice = status.notice.expect("a notice");
        assert!(notice.text.contains("Settings"), "{}", notice.text);
    }

    #[test]
    fn progress_reaches_the_status_and_stale_readings_are_ignored() {
        let (mut engine, _rx, _control) = reading_engine(7);
        let progress = Progress {
            part: 2,
            parts: 5,
            waiting: false,
            paused: false,
        };
        engine.handle(Command::ReadProgress(7, progress));
        let reading = engine.shared.status().reading.unwrap();
        assert_eq!(
            (reading.part, reading.parts, reading.waiting, reading.paused),
            (2, 5, false, false)
        );
        assert!(
            engine
                .last_indicator
                .as_ref()
                .unwrap()
                .tooltip
                .contains("part 2 of 5")
        );

        engine.handle(Command::ReadProgress(
            6,
            Progress {
                part: 4,
                ..progress
            },
        ));
        engine.handle(Command::ReadDone(6, ReadEnd::Failed("old".into())));
        assert_eq!(engine.shared.status().reading.unwrap().part, 2);
        assert!(engine.shared.status().notice.is_none());
    }

    #[test]
    fn pause_and_live_volume_update_the_running_reading() {
        let (mut engine, _rx, control) = reading_engine(9);
        engine.handle(Command::TogglePauseReading);
        assert!(control.is_paused());
        assert!(engine.shared.status().reading.unwrap().paused);
        assert!(
            engine
                .last_indicator
                .as_ref()
                .unwrap()
                .tooltip
                .contains("Paused")
        );
        engine.handle(Command::TogglePauseReading);
        assert!(!control.is_paused());
        assert!(!engine.shared.status().reading.unwrap().paused);

        engine.handle(Command::SetReadVolume(1.85));
        assert!((control.gain() - 1.85).abs() < 1e-4);
        assert!((engine.config.tts.volume - 1.85).abs() < 1e-4);
        // Out-of-range volume is ignored.
        engine.handle(Command::SetReadVolume(9.0));
        assert!((control.gain() - 1.85).abs() < 1e-4);

        // Saving config also updates live gain on the running reading.
        let mut updated = engine.config.clone();
        updated.tts.volume = 2.25;
        engine.handle(Command::Config(Box::new(updated)));
        assert!((control.gain() - 2.25).abs() < 1e-4);
    }

    #[test]
    fn auto_read_options_trigger_reading_for_image_and_polish_results() {
        // Off by default: finishing an image or polish job does not attempt to read.
        let (mut eng, _rx) = engine();
        busy_image_job(&mut eng, 1);
        eng.on_captured(1, tiny_picture());
        eng.on_done(
            1,
            Ok(Outcome::Image(turn("Read", llm::ReplyKind::Text, "hello"))),
        );
        assert!(eng.shared.status().notice.is_none());

        // With read_image_results on (and no voice model configured), reading is triggered.
        eng.config.tts.read_image_results = true;
        busy_image_job(&mut eng, 2);
        eng.on_captured(2, tiny_picture());
        eng.on_done(
            2,
            Ok(Outcome::Image(turn("Read", llm::ReplyKind::Text, "hello"))),
        );
        assert!(
            eng.shared
                .status()
                .notice
                .as_ref()
                .is_some_and(|n| n.text.contains("voice model"))
        );

        // Same for read_polish_results on a polish job.
        let (mut eng, _rx) = engine();
        eng.config.tts.read_polish_results = true;
        eng.handle(Command::PolishOpen {
            original: "raw".into(),
            polished: "clean".into(),
        });
        let session_id = eng.shared.status().polish.unwrap().id;
        eng.state = State::Busy {
            id: 5,
            role: Role::Polish,
            cancel: Arc::new(AtomicBool::new(false)),
            session: Some(session_id),
        };
        eng.on_done(
            5,
            Ok(Outcome::Polish {
                revision: PolishRevision {
                    instruction: None,
                    text: "Polished text".into(),
                },
                llm_model: None,
                llm_ms: 10,
            }),
        );
        assert!(
            eng.shared
                .status()
                .notice
                .as_ref()
                .is_some_and(|n| n.text.contains("voice model"))
        );
    }

    #[test]
    fn a_finished_reading_clears_and_nothing_selected_opens_the_window() {
        let (mut engine, _rx, _control) = reading_engine(3);
        engine.handle(Command::ReadDone(3, ReadEnd::NothingSelected));
        assert!(engine.reading.is_none());
        assert!(engine.shared.status().reading.is_none());
        assert!(matches!(
            engine.shared.take_ui_requests().as_slice(),
            [UiRequest::ShowReader]
        ));

        let (mut engine, _rx, _control) = reading_engine(4);
        engine.handle(Command::ReadDone(4, ReadEnd::Failed("speakers".into())));
        assert_eq!(
            engine.shared.status().last_error.as_deref(),
            Some("speakers")
        );
    }

    #[test]
    fn stop_cancel_and_the_hotkey_stop_a_reading() {
        for command in [
            Command::StopReading,
            Command::Cancel,
            Command::Press(Role::ReadAloud),
            Command::Toggle(Role::ReadAloud),
        ] {
            let (mut engine, _rx, control) = reading_engine(1);
            engine.handle(command);
            assert!(control.is_cancelled());
            assert!(engine.reading.is_none());
            assert!(engine.shared.status().reading.is_none());
        }
    }

    #[test]
    fn the_voice_key_follows_the_same_server_switch() {
        let mut config = Config::default();
        let keys = Keys {
            stt: Some("speech".into()),
            llm: None,
            tts: Some("voice".into()),
        };
        assert_eq!(keys.for_tts(&config).as_deref(), Some("speech"));
        config.tts.same_server = false;
        assert_eq!(keys.for_tts(&config).as_deref(), Some("voice"));
    }

    #[test]
    fn every_hotkey_is_on_by_default() {
        let config = Config::default();
        assert_eq!(Role::Image.hotkey(&config), "Ctrl+Alt+4");
        assert_eq!(Role::Settings.hotkey(&config), "Ctrl+Alt+,");
        assert_eq!(Role::Shortcuts.hotkey(&config), "Ctrl+Alt+/");
        assert!(Role::ALL.iter().all(|r| !r.hotkey(&config).is_empty()));
    }

    #[test]
    fn settings_hotkey_requests_settings_window() {
        let (mut engine, _rx) = engine();
        engine.handle(Command::Press(Role::Settings));
        engine.handle(Command::Release(Role::Settings));
        let requests = engine.shared.take_ui_requests();
        assert!(matches!(requests.as_slice(), [UiRequest::ShowSettings]));
        assert!(matches!(engine.state, State::Idle));
    }

    #[test]
    fn shortcuts_hotkey_toggles_cheat_sheet() {
        let (mut engine, _rx) = engine();
        engine.handle(Command::Press(Role::Shortcuts));
        engine.handle(Command::Release(Role::Shortcuts));
        let requests = engine.shared.take_ui_requests();
        assert!(matches!(requests.as_slice(), [UiRequest::ToggleShortcuts]));
        assert!(matches!(engine.state, State::Idle));
    }

    fn bilingual_engine() -> (Engine, Receiver<Command>) {
        let (mut engine, rx) = engine();
        let mut config = engine.config.clone();
        config.stt.add_language("de");
        engine.handle(Command::Config(Box::new(config)));
        (engine, rx)
    }

    #[test]
    fn the_language_hotkey_switches_shows_and_saves() {
        let (mut engine, _rx) = bilingual_engine();
        assert!(engine.shared.status().spoken.can_switch());
        engine.handle(Command::Press(Role::SwitchLanguage));
        engine.handle(Command::Release(Role::SwitchLanguage));

        assert_eq!(engine.config.stt.language, "de", "applied at once");
        let status = engine.shared.status();
        assert_eq!(status.spoken.current, "de");
        let notice = status.notice.expect("the pill names the language");
        assert_eq!(notice.kind, NoticeKind::Language);
        assert_eq!(notice.text, "German");
        let tooltip = &engine.last_indicator.as_ref().unwrap().tooltip;
        assert!(tooltip.ends_with("German"), "{tooltip}");
        assert!(matches!(
            engine.shared.take_ui_requests().as_slice(),
            [UiRequest::SaveSpokenLanguage(code)] if code == "de"
        ));

        engine.handle(Command::Press(Role::SwitchLanguage));
        assert_eq!(engine.config.stt.language, "en", "and back");
    }

    #[test]
    fn picking_a_language_speaks_that_one() {
        let (mut engine, _rx) = bilingual_engine();
        engine.handle(Command::SpeakLanguage("de".into()));
        engine.handle(Command::SpeakLanguage("de".into()));
        assert_eq!(engine.shared.status().spoken.current, "de");
    }

    #[test]
    fn with_one_language_the_hotkey_offers_to_add_another_unless_busy() {
        let (mut engine, _rx) = engine();
        engine.handle(Command::Press(Role::SwitchLanguage));
        assert_eq!(engine.config.stt.language, "en");
        assert!(matches!(
            engine.shared.take_ui_requests().as_slice(),
            [UiRequest::ShowLanguageSettings]
        ));

        busy_image_job(&mut engine, 1);
        engine.handle(Command::Press(Role::SwitchLanguage));
        assert!(
            engine.shared.take_ui_requests().is_empty(),
            "no window opens over the app a job writes into"
        );
    }

    #[test]
    fn a_captured_picture_opens_a_session_that_collects_the_reply() {
        let (mut engine, _rx) = engine();
        busy_image_job(&mut engine, 4);
        engine.on_captured(4, tiny_picture());
        let status = engine.shared.status();
        let session = status.image.expect("the capture opens a session");
        assert_eq!(status.image_seq, 1, "the window is told to open");
        assert_eq!(session.pending.as_deref(), Some("Read the image"));
        assert!(matches!(engine.state, State::Busy { session: Some(id), .. } if id == session.id));

        engine.on_done(
            4,
            Ok(Outcome::Image(turn(
                "Read the image",
                llm::ReplyKind::Text,
                "Hello",
            ))),
        );
        let session = engine.shared.status().image.unwrap();
        assert_eq!(session.pending, None);
        assert_eq!(session.turns.len(), 1);
        assert_eq!(session.turns[0].reply.text, "Hello");
        assert!(matches!(engine.state, State::Idle));
    }

    #[test]
    fn a_stale_capture_is_ignored() {
        let (mut engine, _rx) = engine();
        busy_image_job(&mut engine, 5);
        engine.on_captured(4, tiny_picture());
        assert!(engine.shared.status().image.is_none());
    }

    #[test]
    fn a_failed_request_shows_in_the_window_not_the_pill() {
        let (mut engine, _rx) = engine();
        busy_image_job(&mut engine, 1);
        engine.on_captured(1, tiny_picture());
        engine.on_done(
            1,
            Err("Language model server returned HTTP 400".to_string().into()),
        );
        let status = engine.shared.status();
        let session = status.image.unwrap();
        assert_eq!(
            session.error.as_deref(),
            Some("Language model server returned HTTP 400")
        );
        assert_eq!(session.pending, None);
        assert!(status.notice.is_none(), "the window shows it; no pill");
        assert!(
            status.last_error.is_some(),
            "Settings and the tray still know"
        );
    }

    #[test]
    fn a_capture_that_fails_before_any_picture_uses_the_pill() {
        let (mut engine, _rx) = engine();
        busy_image_job(&mut engine, 1);
        engine.on_done(1, Err("No screenshot tool found".to_string().into()));
        let status = engine.shared.status();
        assert!(status.image.is_none());
        assert!(status.notice.is_some());
    }

    #[test]
    fn backing_out_of_the_screenshot_tool_is_silent() {
        let (mut engine, _rx) = engine();
        busy_image_job(&mut engine, 1);
        engine.on_done(1, Ok(Outcome::Quiet));
        let status = engine.shared.status();
        assert!(status.notice.is_none() && status.last_error.is_none());
        assert!(matches!(engine.state, State::Idle));
    }

    #[test]
    fn closing_the_window_cancels_its_job_and_drops_the_picture() {
        let (mut engine, _rx) = engine();
        let cancel = busy_image_job(&mut engine, 2);
        engine.on_captured(2, tiny_picture());
        engine.handle(Command::ImageClosed);
        assert!(cancel.load(Ordering::Relaxed));
        assert!(engine.shared.status().image.is_none());
        // The abandoned job finishing later changes nothing.
        engine.on_done(
            2,
            Ok(Outcome::Image(turn(
                "Read the image",
                llm::ReplyKind::Text,
                "late",
            ))),
        );
        assert!(engine.shared.status().image.is_none());
    }

    #[test]
    fn a_closed_window_does_not_cancel_dictation() {
        let (mut engine, _rx) = engine();
        let cancel = Arc::new(AtomicBool::new(false));
        engine.state = State::Busy {
            id: 1,
            role: Role::Dictation,
            cancel: Arc::clone(&cancel),
            session: None,
        };
        engine.handle(Command::ImageClosed);
        assert!(!cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn requests_about_a_picture_wait_while_another_job_runs() {
        let (mut engine, _rx) = engine();
        engine.state = State::Busy {
            id: 1,
            role: Role::Dictation,
            cancel: Arc::new(AtomicBool::new(false)),
            session: None,
        };
        engine.handle(Command::ImageNew(tiny_picture()));
        let session = engine.shared.status().image.unwrap();
        assert_eq!(session.pending, None, "the picture waits for Read");
        engine.handle(Command::ImageAsk(llm::ImageRequest::Describe));
        assert!(matches!(engine.state, State::Busy { id: 1, .. }));
    }

    #[test]
    fn the_conversation_repeats_earlier_turns_with_their_markers() {
        let turns = [turn("Read the image", llm::ReplyKind::Table, "a\tb")];
        let conversation = image_conversation(&turns, "What is b?".into());
        let texts: Vec<_> = conversation
            .iter()
            .map(|t| (t.speaker, t.text.as_str()))
            .collect();
        assert_eq!(
            texts,
            vec![
                (llm::Speaker::User, "instruction for Read the image"),
                (llm::Speaker::Assistant, "[table]\na\tb"),
                (llm::Speaker::User, "What is b?"),
            ]
        );
    }

    #[test]
    fn only_read_text_and_tables_copy_themselves() {
        let mut config = Config::default();
        let text = reply(llm::ReplyKind::Text, "x");
        let table = reply(llm::ReplyKind::Table, "x");
        let description = reply(llm::ReplyKind::Description, "x");
        assert!(copies_itself(&config, &llm::ImageRequest::Read, &text));
        assert!(copies_itself(&config, &llm::ImageRequest::Text, &table));
        assert!(copies_itself(
            &config,
            &llm::ImageRequest::Translate("German".into()),
            &text
        ));
        assert!(!copies_itself(
            &config,
            &llm::ImageRequest::Read,
            &description
        ));
        assert!(!copies_itself(
            &config,
            &llm::ImageRequest::Question("total?".into()),
            &text
        ));
        config.image.auto_copy = false;
        assert!(!copies_itself(&config, &llm::ImageRequest::Read, &text));
    }

    #[test]
    fn errors_reach_status_and_indicator() {
        let (mut engine, _rx) = engine();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        engine.shared.subscribe(move |i| lock(&sink).push(i.kind));
        engine.fail("boom".into());
        let status = engine.shared.status();
        assert_eq!(status.last_error.as_deref(), Some("boom"));
        assert!(status.notice.is_some_and(|n| notice_is_fresh(&n)));
        assert_eq!(lock(&seen).last(), Some(&IndicatorKind::Error));
    }

    #[test]
    fn stale_job_results_are_ignored_and_cancel_is_safe_when_idle() {
        let (mut engine, _rx) = engine();
        engine.cancel();
        engine.on_done(7, Ok(Outcome::Delivered(Delivery::Copied)));
        assert!(matches!(engine.state, State::Idle));

        let cancel = Arc::new(AtomicBool::new(false));
        engine.state = State::Busy {
            id: 2,
            role: Role::Ask,
            cancel: Arc::clone(&cancel),
            session: None,
        };
        engine.on_done(1, Err("old".to_string().into()));
        assert!(
            matches!(engine.state, State::Busy { .. }),
            "old id must not end the job"
        );
        engine.cancel();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(matches!(engine.state, State::Idle));
    }

    #[test]
    fn ask_results_open_the_ask_window_state() {
        let (mut engine, _rx) = engine();
        engine.state = State::Busy {
            id: 1,
            role: Role::Ask,
            cancel: Arc::new(AtomicBool::new(false)),
            session: None,
        };
        engine.on_done(
            1,
            Ok(Outcome::Answer {
                question: "q".into(),
                answer: "a".into(),
            }),
        );
        let status = engine.shared.status();
        assert_eq!(status.ask_seq, 1);
        assert!(matches!(status.ask, Some(AskContent { answer: Ok(ref a), .. }) if a == "a"));
    }

    /// Marks the engine busy with a recording of `secs` seconds.
    fn busy_with_take(engine: &mut Engine, id: u64, role: Role, secs: usize) {
        engine.state = State::Busy {
            id,
            role,
            cancel: Arc::new(AtomicBool::new(false)),
            session: None,
        };
        let samples = vec![100; secs * audio::TARGET_RATE as usize];
        engine.in_flight = Some(engine.new_take(role, samples, false));
    }

    #[test]
    fn a_failed_recording_is_kept_and_retry_sends_it_again() {
        let (mut engine, rx) = engine();
        // Nothing listens there, so the retry fails too, without a network.
        engine.config.stt.base_url = "http://127.0.0.1:1/v1".into();
        busy_with_take(&mut engine, 1, Role::Dictation, 1);
        engine.next_job = 2;
        engine.on_done(1, Err("server down".to_string().into()));
        let status = engine.shared.status();
        assert_eq!(status.kept_recordings, 1);
        assert_eq!(status.last_error.as_deref(), Some("server down"));
        assert_eq!(
            status.notice.map(|n| n.kind),
            Some(NoticeKind::Kept { failed: true })
        );

        engine.handle(Command::RetryRecording);
        assert!(matches!(
            engine.state,
            State::Busy {
                role: Role::Dictation,
                ..
            }
        ));
        assert_eq!(engine.shared.status().kept_recordings, 0);
        while matches!(engine.state, State::Busy { .. }) {
            let command = rx.recv_timeout(Duration::from_secs(20)).unwrap();
            engine.handle(command);
        }
        assert_eq!(
            engine.kept.first().map(|take| take.samples.len()),
            Some(audio::TARGET_RATE as usize),
            "kept again, whole"
        );
    }

    #[test]
    fn retry_reuses_the_transcript_until_the_speech_settings_change() {
        let (mut engine, rx) = engine();
        // Nothing listens there: which server fails tells how far the job got.
        engine.config.stt.base_url = "http://127.0.0.1:1/v1".into();
        engine.config.stt.model = "whisper".into();
        engine.config.llm.same_server = false;
        engine.config.llm.base_url = "http://127.0.0.1:1/v1".into();
        engine.config.llm.model = "qwen".into();
        busy_with_take(&mut engine, 1, Role::Translate, 1);
        engine.next_job = 2;
        let transcript = Transcribed {
            text: "good morning".into(),
            upload: UPLOAD,
            took: Duration::from_millis(500),
            by: engine.config.stt.clone(),
        };
        engine.handle(Command::Transcribed(9, transcript.clone()));
        assert!(
            engine.in_flight.as_ref().unwrap().transcript.is_none(),
            "another job's transcript"
        );
        engine.handle(Command::Transcribed(1, transcript));
        engine.on_done(1, Err("model down".to_string().into()));

        let retry = |engine: &mut Engine| {
            engine.handle(Command::RetryRecording);
            while matches!(engine.state, State::Busy { .. }) {
                let command = rx.recv_timeout(Duration::from_secs(20)).unwrap();
                engine.handle(command);
            }
            engine.shared.status().last_error.unwrap()
        };
        let error = retry(&mut engine);
        assert!(error.contains(llm::SERVICE), "{error}");
        engine.config.stt.language = "de".into();
        let error = retry(&mut engine);
        assert!(error.contains(stt::SERVICE), "{error}");
        assert_eq!(engine.kept.len(), 1, "still kept");
    }

    #[test]
    fn dictation_falls_back_to_the_spoken_words_but_a_translation_fails() {
        assert_eq!(
            without_model(Role::Dictation, "um hello", "down".into()),
            Ok(("um hello".into(), "down".into()))
        );
        assert_eq!(
            without_model(Role::Translate, "um hello", "down".into()),
            Err("down".into())
        );
        let (mut engine, _rx) = engine();
        busy_with_take(&mut engine, 1, Role::Dictation, 6);
        engine.on_done(
            1,
            Ok(Outcome::Unpolished {
                error: "down".into(),
            }),
        );
        assert!(engine.kept.is_empty(), "the text arrived");
        let status = engine.shared.status();
        assert_eq!(status.last_error.as_deref(), Some("Not polished: down"));
        assert_eq!(status.notice.map(|n| n.kind), Some(NoticeKind::Error));
    }

    #[test]
    fn a_delivered_recording_is_dropped_and_the_last_problem_stays() {
        let (mut engine, _rx) = engine();
        engine.fail("earlier".into());
        engine.shared.update(|s| s.notice = None);
        busy_with_take(&mut engine, 1, Role::Dictation, 6);
        engine.on_done(1, Ok(Outcome::Delivered(Delivery::Pasted)));
        assert!(engine.in_flight.is_none() && engine.kept.is_empty());
        let status = engine.shared.status();
        assert_eq!(status.last_error.as_deref(), Some("earlier"));
        assert!(status.notice.is_none());
    }

    #[test]
    fn cancel_keeps_a_long_recording_but_not_a_short_one() {
        let (mut engine, _rx) = engine();
        busy_with_take(&mut engine, 1, Role::Dictation, 2);
        engine.handle(Command::Cancel);
        assert!(engine.kept.is_empty());
        busy_with_take(&mut engine, 2, Role::Dictation, 6);
        engine.handle(Command::Cancel);
        assert_eq!(engine.kept.len(), 1);
        assert_eq!(
            engine.shared.status().notice.map(|n| n.kind),
            Some(NoticeKind::Kept { failed: false })
        );
        // The cancelled job finishing late changes nothing.
        engine.on_done(2, Err("late".to_string().into()));
        assert_eq!(engine.kept.len(), 1);
    }

    #[test]
    fn the_status_says_whether_cancel_keeps_the_recording() {
        let (mut engine, _rx) = engine();
        for (secs, keeps) in [(6, true), (2, false)] {
            busy_with_take(&mut engine, 1, Role::Dictation, secs);
            engine.on_stage(1, Stage::Transcribing);
            assert_eq!(engine.shared.status().cancel_keeps, keeps, "{secs} s");
            engine.handle(Command::Cancel);
        }
        busy_image_job(&mut engine, 2);
        engine.on_stage(2, Stage::Working);
        assert!(!engine.shared.status().cancel_keeps, "no recording");
    }

    #[test]
    fn only_the_newest_recordings_are_kept() {
        let (mut engine, _rx) = engine();
        for secs in 1..=MAX_KEPT + 2 {
            busy_with_take(&mut engine, 1, Role::Dictation, secs);
            engine.on_done(1, Err("down".to_string().into()));
        }
        let lengths: Vec<u64> = engine.kept.iter().map(Take::audio_ms).collect();
        assert_eq!(lengths, [3000, 4000, 5000]);
        assert_eq!(engine.shared.status().kept_recordings, MAX_KEPT);
    }

    #[test]
    fn retry_with_nothing_kept_says_so_and_leaves_the_engine_idle() {
        let (mut engine, _rx) = engine();
        engine.handle(Command::RetryRecording);
        assert!(matches!(engine.state, State::Idle));
        assert_eq!(
            engine.shared.status().notice.map(|n| n.kind),
            Some(NoticeKind::Info)
        );
    }

    #[test]
    fn a_spoken_refinement_goes_with_its_polish_window() {
        let (mut engine, _rx) = engine();
        busy_with_take(&mut engine, 1, Role::VoiceEdit, 6);
        engine.on_done(1, Err("down".to_string().into()));
        assert_eq!(engine.kept.len(), 1);
        engine.handle(Command::PolishClosed);
        assert!(engine.kept.is_empty());
        assert_eq!(engine.shared.status().kept_recordings, 0);
    }

    #[test]
    fn a_recording_ended_by_the_time_limit_says_so() {
        let (mut engine, _rx) = engine();
        busy_with_take(&mut engine, 1, Role::Dictation, 65);
        engine.in_flight.as_mut().unwrap().hit_limit = true;
        engine.on_done(1, Ok(Outcome::Delivered(Delivery::Pasted)));
        let notice = engine.shared.status().notice.unwrap();
        assert!(notice.text.contains("1:05"), "{}", notice.text);
    }

    #[test]
    fn failed_ask_jobs_show_the_error_in_the_ask_window() {
        let (mut engine, _rx) = engine();
        engine.state = State::Busy {
            id: 1,
            role: Role::Ask,
            cancel: Arc::new(AtomicBool::new(false)),
            session: None,
        };
        engine.on_done(
            1,
            Err(JobError {
                message: "server down".into(),
                question: Some("q".into()),
            }),
        );
        let status = engine.shared.status();
        assert!(
            matches!(status.ask, Some(AskContent { answer: Err(ref e), .. }) if e == "server down")
        );
        assert_eq!(status.last_error.as_deref(), Some("server down"));
    }

    #[test]
    fn known_keys_skip_the_keychain_and_missing_ones_load_it() {
        let known = Keys {
            stt: Some("a".into()),
            ..Keys::default()
        };
        let used = resolve_keys(Some(known), || panic!("must not read the keychain"));
        assert_eq!(used.stt.as_deref(), Some("a"));
        let loaded = resolve_keys(None, || Keys {
            llm: Some("b".into()),
            ..Keys::default()
        });
        assert_eq!(loaded.llm.as_deref(), Some("b"));
    }

    #[test]
    fn hold_time_includes_the_time_spent_opening_the_microphone() {
        let pressed_at = Instant::now();
        let after_open = pressed_at + Duration::from_millis(700);
        let held = held_for(pressed_at, after_open);
        assert_eq!(
            hotkeys::on_release(HotkeyMode::Auto, held),
            hotkeys::ReleaseAction::Stop
        );
        // measured from after the microphone opened (about 300 ms later) it would be a tap
        let late_start = pressed_at + Duration::from_millis(300);
        assert_eq!(
            hotkeys::on_release(HotkeyMode::Auto, held_for(late_start, after_open)),
            hotkeys::ReleaseAction::Ignore
        );
        assert_eq!(held_for(after_open, pressed_at), Duration::ZERO);
    }

    #[test]
    fn error_categories_carry_no_message_text() {
        assert_eq!(
            error_category("Speech model server returned HTTP 401: secret reply text"),
            "stt http 401"
        );
        assert_eq!(
            error_category("Language model server at http://h/v1: timed out (global)"),
            "llm timeout"
        );
        assert_eq!(
            error_category(
                "Speech model server at http://h: connection refused (is the server running?)"
            ),
            "stt connection refused"
        );
        assert_eq!(
            error_category("Voice model server returned HTTP 429: busy"),
            "tts http 429"
        );
        let other = error_category("Could not open the microphone: my transcript words");
        assert_eq!(other, "app failed");
        assert!(!other.contains("transcript"));
    }

    #[test]
    fn history_entries_record_the_job_and_the_models_that_ran() {
        let mut config = Config::default();
        config.stt.model = "whisper-large-v3-turbo".into();
        config.llm.model = "Qwen/Qwen3.8-27B".into();
        config.translate.target_language = "English".into();
        let timings = history::Timings {
            audio_ms: 7000,
            transcribe_ms: 300,
            llm_ms: Some(620),
            total_ms: 950,
        };
        let record = |role, transcript, output, timings, spoken: bool| Record {
            role,
            transcript,
            output,
            timings,
            upload: spoken.then_some(UPLOAD),
            target_language: None,
            image: None,
            history_image: None,
        };
        let entry = history_entry(
            &config,
            &record(Role::Translate, "hola", "hello", timings, true),
        )
        .unwrap();
        assert_eq!(
            (entry.transcript.as_str(), entry.output.as_str()),
            ("hola", "hello")
        );
        assert_eq!(entry.target_language.as_deref(), Some("English"));
        assert_eq!(entry.timings, Some(timings));
        assert_eq!(entry.upload, Some(UPLOAD));
        assert_eq!(entry.stt_model.as_deref(), Some("whisper-large-v3-turbo"));
        assert_eq!(entry.llm_model.as_deref(), Some("Qwen/Qwen3.8-27B"));

        // Dictation without polish: no language model ran, so none is named.
        let raw = history::Timings {
            llm_ms: None,
            ..timings
        };
        let entry =
            history_entry(&config, &record(Role::Dictation, "hi", "hi", raw, true)).unwrap();
        assert_eq!(entry.target_language, None);
        assert_eq!(entry.stt_model.as_deref(), Some("whisper-large-v3-turbo"));
        assert_eq!(entry.llm_model, None);

        // A picture read from a button: no speech, so no speech model.
        let entry = history_entry(
            &config,
            &record(Role::Image, "Read the image", "Total 5", timings, false),
        )
        .unwrap();
        assert_eq!(entry.kind, history::Kind::Image);
        assert_eq!((entry.stt_model, entry.upload), (None, None));
        assert_eq!(entry.llm_model.as_deref(), Some("Qwen/Qwen3.8-27B"));

        let entry = history_entry(
            &config,
            &Record {
                target_language: Some("German"),
                ..record(
                    Role::Image,
                    "Translate into German",
                    "Gesamt 5",
                    timings,
                    false,
                )
            },
        )
        .unwrap();
        assert_eq!(entry.kind, history::Kind::Image);
        assert_eq!(entry.target_language.as_deref(), Some("German"));

        let read = record(Role::ReadAloud, "", "some text", timings, false);
        assert!(
            history_entry(&config, &read).is_none(),
            "reading aloud is never stored"
        );
    }

    #[test]
    fn history_is_skipped_when_disabled() {
        // Disabled by default: record_history must return before touching any file.
        let config = Config::default();
        assert!(!config.history.enabled);
        assert!(!record_history(
            &config,
            &Record {
                role: Role::Dictation,
                transcript: "x",
                output: "y",
                timings: history::Timings {
                    audio_ms: 0,
                    transcribe_ms: 0,
                    llm_ms: None,
                    total_ms: 0
                },
                upload: Some(UPLOAD),
                target_language: None,
                image: None,
                history_image: None,
            }
        ));
    }

    #[test]
    fn stt_failures_in_an_ask_job_reach_the_ask_window() {
        let (mut engine, _rx) = engine();
        engine.state = State::Busy {
            id: 1,
            role: Role::Ask,
            cancel: Arc::new(AtomicBool::new(false)),
            session: None,
        };
        engine.on_done(1, Err("No speech was detected".to_string().into()));
        let status = engine.shared.status();
        assert_eq!(status.ask_seq, 1);
        assert!(matches!(
            status.ask,
            Some(AskContent { question: None, answer: Err(ref e) }) if e == "No speech was detected"
        ));
        // other roles do not open the Ask window
        engine.state = State::Busy {
            id: 2,
            role: Role::Dictation,
            cancel: Arc::new(AtomicBool::new(false)),
            session: None,
        };
        engine.on_done(2, Err("boom".to_string().into()));
        assert_eq!(engine.shared.status().ask_seq, 1);
    }

    #[test]
    fn the_language_model_uses_the_speech_server_and_key_when_shared() {
        let mut config = Config::default();
        config.stt.base_url = "http://speech/v1".into();
        config.llm.base_url = "http://chat/v1".into();
        let keys = Keys {
            stt: Some("speech-key".into()),
            llm: Some("chat-key".into()),
            tts: None,
        };
        let server = llm_server(&config, &keys);
        assert_eq!(
            (server.base_url, server.api_key),
            ("http://chat/v1", Some("chat-key"))
        );

        config.llm.same_server = true;
        let server = llm_server(&config, &keys);
        assert_eq!(
            (server.base_url, server.api_key),
            ("http://speech/v1", Some("speech-key"))
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn builtin_capture_requests_overlay_and_handles_cancel_and_reopen() {
        let (mut engine, _rx) = engine();
        engine.handle(Command::Toggle(Role::Image));
        assert!(matches!(
            engine.shared.status().phase,
            Phase::Capturing { .. }
        ));
        let requests = engine.shared.take_ui_requests();
        assert!(matches!(
            requests.as_slice(),
            [UiRequest::StartCapture(CaptureTarget::ReadImage)]
        ));

        // Quiet cancel returns to Idle with no notice.
        engine.handle(Command::CaptureResult(Ok(None)));
        assert!(engine.shared.status().phase.is_idle());
        assert!(engine.shared.status().notice.is_none());

        // Full-screen image reading routes through StartCapture(ReadImageFull).
        engine.handle(Command::Toggle(Role::ImageFull));
        let requests = engine.shared.take_ui_requests();
        assert!(matches!(
            requests.as_slice(),
            [UiRequest::StartCapture(CaptureTarget::ReadImageFull)]
        ));
        engine.handle(Command::CaptureResult(Ok(None)));
        assert!(engine.shared.status().phase.is_idle());

        // Area screenshot routes through the exact same overlay with ScreenshotArea target.
        engine.handle(Command::Toggle(Role::ScreenshotArea));
        let requests = engine.shared.take_ui_requests();
        assert!(matches!(
            requests.as_slice(),
            [UiRequest::StartCapture(CaptureTarget::ScreenshotArea)]
        ));
        engine.handle(Command::ScreenshotDone(Ok(capture::ScreenshotOutcome {
            copied: true,
            saved: Some(PathBuf::from("/tmp/shot.png")),
        })));
        let status = engine.shared.status();
        assert!(status.phase.is_idle());
        assert_eq!(
            status.notice.as_ref().map(|n| n.text.as_str()),
            Some("Screenshot copied & saved")
        );

        // Reopening a saved history picture opens the Image window without starting a job.
        engine.handle(Command::ImageOpen(tiny_picture()));
        assert!(engine.shared.status().phase.is_idle());
        assert!(engine.shared.status().image.is_some());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn screenshots_work_while_an_ai_job_is_processing() {
        let (mut engine, _rx) = engine();
        // Simulate an active AI image read job (e.g. Ctrl+Alt+3).
        let cancel = Arc::new(AtomicBool::new(false));
        engine.state = State::Busy {
            id: 42,
            role: Role::Image,
            cancel: Arc::clone(&cancel),
            session: Some(1),
        };
        engine.set_phase(Phase::Working {
            role: Role::Image,
            since: Instant::now(),
        });

        // Area screenshot (Alt+Shift+4) still opens the capture overlay without cancelling the AI job.
        engine.handle(Command::Toggle(Role::ScreenshotArea));
        assert!(engine.shared.status().capturing_screenshot);
        assert!(!cancel.load(Ordering::Relaxed));
        assert!(matches!(
            engine.shared.status().phase,
            Phase::Working {
                role: Role::Image,
                ..
            }
        ));
        let requests = engine.shared.take_ui_requests();
        assert!(matches!(
            requests.as_slice(),
            [UiRequest::StartCapture(CaptureTarget::ScreenshotArea)]
        ));

        // Finishing the screenshot publishes the notice and leaves the AI job running.
        engine.handle(Command::ScreenshotDone(Ok(capture::ScreenshotOutcome {
            copied: true,
            saved: Some(PathBuf::from("/tmp/shot.png")),
        })));
        let status = engine.shared.status();
        assert!(!status.capturing_screenshot);
        assert!(matches!(
            status.phase,
            Phase::Working {
                role: Role::Image,
                ..
            }
        ));
        assert_eq!(
            status.notice.as_ref().map(|n| n.text.as_str()),
            Some("Screenshot copied & saved")
        );
    }

    #[test]
    fn screenshot_history_entry_records_dimensions_and_destination() {
        let saved = screenshot_history_entry(
            1280,
            720,
            false,
            &capture::ScreenshotOutcome {
                copied: true,
                saved: Some(PathBuf::from("/tmp/Screenshot-2026-12-02-140000.png")),
            },
            Some("1733100000-1-0.jpg".into()),
        );
        assert_eq!(saved.kind, history::Kind::Screenshot);
        assert_eq!(saved.transcript, "Area · 1280 × 720");
        assert!(saved.output.contains("Screenshot-2026-12-02-140000.png"));
        assert_eq!(saved.image.as_deref(), Some("1733100000-1-0.jpg"));
        assert_eq!(
            saved.file.as_deref(),
            Some("/tmp/Screenshot-2026-12-02-140000.png")
        );

        let clipboard_only = screenshot_history_entry(
            1920,
            1080,
            true,
            &capture::ScreenshotOutcome {
                copied: true,
                saved: None,
            },
            None,
        );
        assert_eq!(clipboard_only.kind, history::Kind::Screenshot);
        assert_eq!(
            clipboard_only.output,
            "Full screen · 1920 × 1080 · Copied to clipboard"
        );
        assert!(clipboard_only.file.is_none());
    }

    #[test]
    fn polish_conversation_tracks_revisions_manual_edits_and_instructions() {
        let initial = polish_conversation("i am late", &[], None, None);
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].speaker, llm::Speaker::User);
        assert!(
            initial[0]
                .text
                .contains("original language without translating")
        );
        assert!(initial[0].text.contains("<text>\ni am late\n</text>"));

        let rev1 = PolishRevision {
            instruction: None,
            text: "I am running late.".into(),
        };
        let refined = polish_conversation(
            "i am late",
            &[rev1],
            Some("make it friendlier"),
            Some("I'm running a bit late."),
        );
        assert_eq!(refined.len(), 3);
        assert_eq!(refined[1].speaker, llm::Speaker::Assistant);
        assert_eq!(refined[1].text, "I'm running a bit late.");
        assert_eq!(refined[2].speaker, llm::Speaker::User);
        assert_eq!(refined[2].text, "make it friendlier");
    }

    #[test]
    fn polish_session_lifecycle_and_reopen_from_history() {
        let (mut engine, _rx) = engine();
        // Empty selection opens the Polish window without starting a job.
        engine.handle(Command::PolishCaptured(None));
        let requests = engine.shared.take_ui_requests();
        assert!(matches!(requests.as_slice(), [UiRequest::ShowPolish]));
        assert!(engine.shared.status().polish.is_none());

        // Reopening a past polish entry from History loads original + polished without calling LLM.
        engine.handle(Command::PolishOpen {
            original: "thx for help".into(),
            polished: "Thanks for your help!".into(),
        });
        let status = engine.shared.status();
        let session = status.polish.expect("polish session opened");
        assert_eq!(session.original, "thx for help");
        assert_eq!(session.revisions.len(), 1);
        assert_eq!(session.revisions[0].text, "Thanks for your help!");
        assert!(!session.from_selection);

        // Closing drops the session.
        engine.handle(Command::PolishClosed);
        assert!(engine.shared.status().polish.is_none());
    }

    #[test]
    fn inbox_toggle_and_voice_edit_review_outcomes_route_cleanly() {
        let (mut engine, _rx) = engine();
        engine.handle(Command::Toggle(Role::Inbox));
        let requests = engine.shared.take_ui_requests();
        assert!(matches!(requests.as_slice(), [UiRequest::ToggleInbox]));

        // Simulate a finished global VoiceEdit review job.
        engine.state = State::Busy {
            id: 42,
            role: Role::VoiceEdit,
            cancel: Arc::new(AtomicBool::new(false)),
            session: None,
        };
        engine.handle(Command::JobDone(
            42,
            Ok(Outcome::VoiceEditReview {
                original: "hello world".into(),
                instruction: "make it formal".into(),
                edited: "Good afternoon.".into(),
                llm_model: Some("test-llm".into()),
                llm_ms: 210,
            }),
        ));
        let polish = engine
            .shared
            .status()
            .polish
            .expect("polish session opened");
        assert!(polish.from_selection);
        assert_eq!(polish.original, "hello world");
        assert_eq!(polish.revisions.len(), 1);
        assert_eq!(
            polish.revisions[0].instruction.as_deref(),
            Some("make it formal")
        );
        assert_eq!(polish.revisions[0].text, "Good afternoon.");

        // Simulate a finished Voice Inbox capture job.
        engine.state = State::Busy {
            id: 43,
            role: Role::InboxCapture,
            cancel: Arc::new(AtomicBool::new(false)),
            session: None,
        };
        engine.handle(Command::JobDone(
            43,
            Ok(Outcome::InboxSaved {
                note_id: "note-1".into(),
                title: "Ask Alex about invoice".into(),
            }),
        ));
        let notice = engine.shared.status().notice.expect("inbox notice set");
        assert_eq!(notice.text, "Ask Alex about invoice");
        assert_eq!(
            notice.kind,
            NoticeKind::Inbox {
                note_id: "note-1".into()
            }
        );

        // Voice edit fails fast BEFORE recording when nothing is selected.
        engine.voice_edit_pending = Some((77, false));
        engine.handle(Command::VoiceEditCaptured {
            id: 77,
            text: None,
            pressed_at: Instant::now(),
        });
        assert!(engine.shared.status().phase.is_idle());
        assert_eq!(
            engine
                .shared
                .status()
                .notice
                .as_ref()
                .map(|n| n.text.as_str()),
            Some("Select some text first, then use Voice edit.")
        );
    }
}

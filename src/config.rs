//! The user's settings: one JSON file, no secrets.

use std::path::PathBuf;

use directories::{ProjectDirs, UserDirs};
use serde::{Deserialize, Serialize};

use crate::engine::Role;
use crate::hotkeys;

/// The technical id for the config and data folders; the visible name is
/// `display_name!()`.
pub const APP_NAME: &str = "my-ai-buddy";

pub const DEFAULT_POLISH_PROMPT: &str = "Preserve my natural tone, voice, and writing style. Keep the output friendly, professional, human, and polished. Correct grammar, remove unnecessary filler, and improve clarity and flow without changing my intent or over-polishing. Avoid AI telltales such as em dashes, en dashes, curly brackets, overly formal phrasing, and unnecessary punctuation. Make it sound like something I would naturally say or write.";

pub const DEFAULT_INBOX_PROMPT: &str = "Keep my natural voice and keep every concrete detail, name, date, and number. Turn action items into concise Markdown checkboxes (- [ ] ...) and keep free-form ideas as clean prose or short bullets.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub stt: SttConfig,
    pub llm: LlmConfig,
    pub polish: PolishConfig,
    pub translate: TranslateConfig,
    pub image: ImageConfig,
    pub transcribe: TranscribeConfig,
    pub screenshot: ScreenshotConfig,
    pub tts: TtsConfig,
    pub inbox: InboxConfig,
    pub launcher: LauncherConfig,
    pub hotkeys: HotkeyConfig,
    pub output: OutputConfig,
    pub recording: RecordingConfig,
    pub history: HistoryConfig,
    pub app: AppConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SttProvider {
    Whisper,
}

/// How recordings are packed for the speech model; both are lossless.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UploadFormat {
    /// Read by every server.
    Wav,
    /// About a third smaller.
    Flac,
}

impl UploadFormat {
    pub fn label(self) -> &'static str {
        match self {
            UploadFormat::Wav => "WAV",
            UploadFormat::Flac => "FLAC",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SttConfig {
    pub provider: SttProvider,
    pub base_url: String,
    pub model: String,
    /// ISO 639-1 code; empty lets the server detect the language.
    pub language: String,
    /// The languages the switch hotkey steps through (same codes, empty for
    /// auto-detect). Fewer than two means there is nothing to switch.
    pub languages: Vec<String>,
    pub upload_format: UploadFormat,
}

/// Languages the switch holds at most, so that all of them fit on the pill.
pub const MAX_SPOKEN_LANGUAGES: usize = 6;

/// Whether `code` can be a speech language: two letters, or empty for auto-detect.
fn is_language_code(code: &str) -> bool {
    code.is_empty() || (code.len() == 2 && code.chars().all(|c| c.is_ascii_alphabetic()))
}

impl SttConfig {
    /// The language spoken now, as the switch lists it.
    pub fn spoken_language(&self) -> String {
        self.language.trim().to_ascii_lowercase()
    }

    /// The languages to switch between, always with the one spoken now. Entries
    /// that are no language codes (a hand-edited file) and repeats are left out.
    pub fn spoken_languages(&self) -> Vec<String> {
        let mut list: Vec<String> = Vec::new();
        for code in &self.languages {
            let code = code.trim().to_ascii_lowercase();
            if is_language_code(&code) && !list.contains(&code) {
                list.push(code);
            }
        }
        list.truncate(MAX_SPOKEN_LANGUAGES);
        let current = self.spoken_language();
        if is_language_code(&current) && !list.contains(&current) {
            list.truncate(MAX_SPOKEN_LANGUAGES - 1);
            list.insert(0, current);
        }
        list
    }

    /// The language after the one spoken now; `None` when there is only one.
    pub fn next_language(&self) -> Option<String> {
        let list = self.spoken_languages();
        if list.len() < 2 {
            return None;
        }
        let current = self.spoken_language();
        let at = list.iter().position(|code| *code == current)?;
        Some(list[(at + 1) % list.len()].clone())
    }

    /// Speaks `code` from now on. With a switch set up, a language that is not
    /// in it joins it (in place of the current one when it is full).
    pub fn speak(&mut self, code: &str) {
        let code = code.trim().to_ascii_lowercase();
        let mut list = self.spoken_languages();
        if list.len() >= 2 {
            if !list.contains(&code) {
                if list.len() >= MAX_SPOKEN_LANGUAGES {
                    let current = self.spoken_language();
                    list.retain(|c| *c != current);
                }
                list.push(code.clone());
            }
            self.languages = list;
        }
        self.language = code;
    }

    /// Adds a language to the switch, keeping the one spoken now.
    pub fn add_language(&mut self, code: &str) {
        let code = code.trim().to_ascii_lowercase();
        let mut list = self.spoken_languages();
        if list.len() < MAX_SPOKEN_LANGUAGES && !list.contains(&code) {
            list.push(code);
        }
        self.languages = list;
    }

    /// Takes a language out of the switch. Without the one spoken now, the next
    /// in the list is spoken; the last language always stays.
    pub fn remove_language(&mut self, code: &str) {
        if self.spoken_language() == code {
            let Some(next) = self.next_language() else {
                return;
            };
            self.speak(&next);
        }
        let mut list = self.spoken_languages();
        list.retain(|c| c != code);
        if list.len() < 2 {
            list.clear();
        }
        self.languages = list;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LlmApi {
    Openai,
    Anthropic,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    pub api: LlmApi,
    pub base_url: String,
    pub model: String,
    /// Use the speech-to-text server's URL and API key instead of `base_url`
    /// and the LLM key. Only for the OpenAI-compatible API style.
    pub same_server: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PolishConfig {
    pub enabled: bool,
    pub prompt: String,
    /// When true, Voice edit replaces selected text in place instead of opening the Polish review window.
    pub voice_edit_instant: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranslateConfig {
    pub target_language: String,
}

/// Reading text aloud through an OpenAI-compatible `/audio/speech` server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsConfig {
    /// Use the speech-to-text server's URL and API key instead of `base_url`
    /// and the voice key.
    pub same_server: bool,
    pub base_url: String,
    /// Empty until chosen; Settings fills it from the server's model list.
    pub model: String,
    /// A preset name, or a cloned voice's id (`voice_…`). Empty until chosen.
    pub voice: String,
    /// 0.25 to 4.0.
    pub speed: f32,
    /// Playback gain multiplier: 0.0 (muted) to 3.0 (300% boost), default 1.0.
    pub volume: f32,
    /// Automatically level active-speech loudness so quiet voices match desktop volume.
    pub normalize: bool,
    /// Silence inserted between paragraphs, in milliseconds (0 to 2000).
    pub pause_ms: u32,
    /// Clean Markdown syntax and read bare URLs as "link" before sending to TTS.
    pub clean_text: bool,
    /// The voice library's collection URL for cloned voices; empty means none.
    pub voices_url: String,
    /// Ask answers are read aloud as they arrive.
    pub read_answers: bool,
    /// Screen & image results are read aloud as they arrive.
    pub read_image_results: bool,
    /// Polished text results are read aloud as they arrive.
    pub read_polish_results: bool,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            same_server: true,
            base_url: "http://localhost:8000/v1".into(),
            model: String::new(),
            voice: String::new(),
            speed: 1.0,
            volume: 1.0,
            normalize: true,
            pause_ms: 300,
            clean_text: true,
            voices_url: String::new(),
            read_answers: false,
            read_image_results: false,
            read_polish_results: false,
        }
    }
}

pub const SPEED_RANGE: std::ops::RangeInclusive<f32> = 0.25..=4.0;
pub const VOLUME_RANGE: std::ops::RangeInclusive<f32> = 0.0..=3.0;
pub const PAUSE_MS_RANGE: std::ops::RangeInclusive<u32> = 0..=2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HotkeyMode {
    /// A tap toggles recording; holding records until release.
    Auto,
    Toggle,
    Hold,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    pub dictation: String,
    pub ask: String,
    pub translate: String,
    /// Switches to the next spoken language, also while recording.
    pub switch_language: String,
    /// Polishes the currently selected text in a before/after review window.
    pub polish: String,
    /// Records a spoken edit instruction and applies it to the selected text.
    pub voice_edit: String,
    /// Captures a quick voice note directly into the Voice Inbox without stealing focus.
    pub inbox_capture: String,
    /// Opens or toggles the Voice Inbox triage window.
    pub inbox: String,
    /// Captures a screen area and reads it with the vision model.
    pub image: String,
    /// Captures the whole screen and reads it with the vision model.
    pub image_full: String,
    /// Captures a screen area as a screenshot (clipboard and/or file).
    pub screenshot_area: String,
    /// Captures the whole screen as a screenshot (clipboard and/or file).
    pub screenshot_full: String,
    /// Reads the selected text aloud.
    pub read_aloud: String,
    /// Opens the Transcribe window (and transcribes an audio file copied to the clipboard).
    pub transcribe: String,
    /// Opens the quick app & AI launcher.
    pub launcher: String,
    /// Records a spoken command to launch/close apps or control the OS directly.
    pub voice_command: String,
    /// Opens or focuses the Settings window.
    pub settings: String,
    /// Toggles the floating keyboard shortcuts cheat sheet.
    pub shortcuts: String,
    pub mode: HotkeyMode,
    /// Hotkeys switched off, by name ("dictation", "ask", "translate", "polish",
    /// "image", "image_full", "screenshot_area", "screenshot_full", "read_aloud",
    /// "transcribe", "launcher", "voice_command", "settings", "shortcuts",
    /// "switch_language").
    /// Their keys stay above, so switching one back on restores it.
    /// An empty key is off too.
    pub off: Vec<String>,
}

impl HotkeyConfig {
    fn name(role: Role) -> &'static str {
        match role {
            Role::Dictation => "dictation",
            Role::Ask => "ask",
            Role::Translate => "translate",
            Role::SwitchLanguage => "switch_language",
            Role::Polish => "polish",
            Role::VoiceEdit => "voice_edit",
            Role::InboxCapture => "inbox_capture",
            Role::Inbox => "inbox",
            Role::Image => "image",
            Role::ImageFull => "image_full",
            Role::ScreenshotArea => "screenshot_area",
            Role::ScreenshotFull => "screenshot_full",
            Role::ReadAloud => "read_aloud",
            Role::Transcribe => "transcribe",
            Role::Launcher => "launcher",
            Role::VoiceCommand => "voice_command",
            Role::Settings => "settings",
            Role::Shortcuts => "shortcuts",
        }
    }

    /// The hotkey in effect: empty when it is switched off or has no keys.
    pub fn active(&self, role: Role) -> &str {
        if self.is_on(role) {
            self.keys(role)
        } else {
            ""
        }
    }

    pub fn is_on(&self, role: Role) -> bool {
        !self.keys(role).is_empty() && !self.off.iter().any(|n| n == Self::name(role))
    }

    /// Switches a hotkey on or off, keeping its keys; one without keys gets its default.
    pub fn set_on(&mut self, role: Role, on: bool) {
        let name = Self::name(role);
        self.off.retain(|n| n != name);
        if !on {
            self.off.push(name.to_string());
        } else if self.keys(role).is_empty() {
            *self.get_mut(role) = HotkeyConfig::default().keys(role).to_string();
        }
    }

    /// Copies one hotkey's keys and on/off state from `src`.
    pub fn copy_role(&mut self, src: &HotkeyConfig, role: Role) {
        let name = Self::name(role);
        *self.get_mut(role) = src.keys(role).to_string();
        self.off.retain(|n| n != name);
        if src.off.iter().any(|n| n == name) {
            self.off.push(name.to_string());
        }
    }

    /// The keys set for a hotkey, whether or not it is on.
    pub fn keys(&self, role: Role) -> &str {
        match role {
            Role::Dictation => &self.dictation,
            Role::Ask => &self.ask,
            Role::Translate => &self.translate,
            Role::SwitchLanguage => &self.switch_language,
            Role::Polish => &self.polish,
            Role::VoiceEdit => &self.voice_edit,
            Role::InboxCapture => &self.inbox_capture,
            Role::Inbox => &self.inbox,
            Role::Image => &self.image,
            Role::ImageFull => &self.image_full,
            Role::ScreenshotArea => &self.screenshot_area,
            Role::ScreenshotFull => &self.screenshot_full,
            Role::ReadAloud => &self.read_aloud,
            Role::Transcribe => &self.transcribe,
            Role::Launcher => &self.launcher,
            Role::VoiceCommand => &self.voice_command,
            Role::Settings => &self.settings,
            Role::Shortcuts => &self.shortcuts,
        }
    }

    pub fn get_mut(&mut self, role: Role) -> &mut String {
        match role {
            Role::Dictation => &mut self.dictation,
            Role::Ask => &mut self.ask,
            Role::Translate => &mut self.translate,
            Role::SwitchLanguage => &mut self.switch_language,
            Role::Polish => &mut self.polish,
            Role::VoiceEdit => &mut self.voice_edit,
            Role::InboxCapture => &mut self.inbox_capture,
            Role::Inbox => &mut self.inbox,
            Role::Image => &mut self.image,
            Role::ImageFull => &mut self.image_full,
            Role::ScreenshotArea => &mut self.screenshot_area,
            Role::ScreenshotFull => &mut self.screenshot_full,
            Role::ReadAloud => &mut self.read_aloud,
            Role::Transcribe => &mut self.transcribe,
            Role::Launcher => &mut self.launcher,
            Role::VoiceCommand => &mut self.voice_command,
            Role::Settings => &mut self.settings,
            Role::Shortcuts => &mut self.shortcuts,
        }
    }
}

/// Reading images: screenshots, pasted or opened pictures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageConfig {
    /// Puts text read from an image on the clipboard as soon as it arrives.
    pub auto_copy: bool,
}

impl Default for ImageConfig {
    fn default() -> Self {
        Self { auto_copy: true }
    }
}

/// Transcribing audio files.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscribeConfig {
    /// ISO 639-1 code of the files' language; empty lets the server detect it.
    /// Separate from `stt.language`, which is the language you dictate in.
    pub language: String,
}

/// What to do automatically once a general screenshot has been saved to disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterScreenshot {
    Nothing,
    OpenFile,
    OpenFolder,
}

/// General screenshots (area or full screen, without sending to an AI model).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenshotConfig {
    /// Copy captured pixels to the system clipboard (on by default).
    pub copy_to_clipboard: bool,
    /// Save captured screenshots as PNG files in `save_dir` (on by default).
    pub save_to_file: bool,
    /// Destination folder; empty uses `~/Pictures/Screenshots`.
    pub save_dir: String,
    /// Automatic action once a screenshot is saved.
    pub after_save: AfterScreenshot,
    /// When `after_save` is `OpenFolder`, skip opening a new window if that
    /// folder is already open in a file manager window (on by default).
    pub open_folder_only_if_closed: bool,
    /// When `open_folder_only_if_closed` skips a duplicate window, bring the
    /// existing folder window to the front (on by default).
    pub bring_folder_to_front: bool,
}

impl Default for ScreenshotConfig {
    fn default() -> Self {
        Self {
            copy_to_clipboard: true,
            save_to_file: true,
            save_dir: String::new(),
            after_save: AfterScreenshot::Nothing,
            open_folder_only_if_closed: true,
            bring_folder_to_front: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputMethod {
    Paste,
    Type,
    Clipboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PasteShortcut {
    /// The paste keys the focused window understands: a terminal's own paste
    /// (Ctrl+Shift+V, or Shift+Insert for the xterm family), Ctrl+V otherwise.
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "ctrl+v")]
    CtrlV,
    #[serde(rename = "ctrl+shift+v")]
    CtrlShiftV,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputConfig {
    pub method: OutputMethod,
    pub paste_shortcut: PasteShortcut,
    pub restore_clipboard: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingConfig {
    pub max_seconds: u32,
}

/// Local history of finished jobs. Off by default: it is the only place the app
/// keeps dictated text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryConfig {
    pub enabled: bool,
    pub max_entries: u32,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_entries: 1000,
        }
    }
}

/// Local-first Voice Inbox: plain Markdown notes in a user-owned folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InboxConfig {
    /// Folder for `.md` inbox notes; empty uses `~/Documents/MyAIBuddy`.
    pub dir: String,
    /// Use the configured language model to tidy voice captures into a title, clean note/tasks, and tags.
    pub organize: bool,
    /// Style guidance for organizing voice inbox notes.
    pub prompt: String,
}

impl Default for InboxConfig {
    fn default() -> Self {
        Self {
            dir: String::new(),
            organize: true,
            prompt: DEFAULT_INBOX_PROMPT.into(),
        }
    }
}

/// Settings and capability allowlist for the Spotlight-style launcher and OS voice commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    /// Allow asking the language model inline from the launcher (`?` or fallback row).
    pub allow_ai: bool,
    /// Use the language model as a safe allowlisted fallback when local voice command
    /// matching does not recognize phrasing literally.
    pub ai_routing: bool,
    /// Default percentage step for relative volume commands without a number (1..=50).
    pub volume_step: u8,
    /// Allow launching installed apps and switching to running windows.
    pub allow_apps: bool,
    /// Allow gracefully closing running application windows.
    pub allow_close_apps: bool,
    /// Allow setting, raising, lowering, and muting system output volume.
    pub allow_volume: bool,
    /// Allow locking the desktop screen.
    pub allow_lock_screen: bool,
    /// Allow Sleep, Restart, Shut down, and Log out (always guarded by confirmation).
    pub allow_power_actions: bool,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            allow_ai: true,
            ai_routing: true,
            volume_step: 10,
            allow_apps: true,
            allow_close_apps: true,
            allow_volume: true,
            allow_lock_screen: true,
            allow_power_actions: true,
        }
    }
}

pub const LAUNCHER_VOLUME_STEP_RANGE: std::ops::RangeInclusive<u8> = 1..=50;

/// Visual theme applied across every window, the Launcher, and the Status Pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppTheme {
    /// Follow the desktop's Light/Dark setting live.
    #[default]
    System,
    /// Crisp frosted light surfaces.
    Light,
    /// Charcoal translucent dark surfaces.
    Dark,
    /// Pitch-black OLED dark surfaces.
    DeadDark,
}

/// UI language preference applied across every window, the Launcher, the status pill, and the tray.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AppLanguage {
    /// Follow the operating system's preferred language.
    #[default]
    System,
    /// Explicit BCP 47 language code (e.g. `"en"`, `"de"`). Unknown future codes
    /// stay intact in `config.json` and safely fall back to the OS language / English.
    Code(String),
}

impl AppLanguage {
    /// Serialized string form used in `config.json`.
    pub fn as_str(&self) -> &str {
        match self {
            AppLanguage::System => "system",
            AppLanguage::Code(code) => code.as_str(),
        }
    }
}

impl Serialize for AppLanguage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AppLanguage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("system")
            || trimmed.eq_ignore_ascii_case("auto")
        {
            return Ok(AppLanguage::System);
        }
        let normalized = trimmed.to_ascii_lowercase().replace('_', "-");
        if let Some(known) = crate::i18n::Locale::from_tag(&normalized) {
            Ok(AppLanguage::Code(known.code().to_string()))
        } else {
            Ok(AppLanguage::Code(normalized))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub autostart: bool,
    pub theme: AppTheme,
    pub language: AppLanguage,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: 1,
            stt: SttConfig::default(),
            llm: LlmConfig::default(),
            polish: PolishConfig::default(),
            translate: TranslateConfig::default(),
            image: ImageConfig::default(),
            transcribe: TranscribeConfig::default(),
            screenshot: ScreenshotConfig::default(),
            tts: TtsConfig::default(),
            inbox: InboxConfig::default(),
            launcher: LauncherConfig::default(),
            hotkeys: HotkeyConfig::default(),
            output: OutputConfig::default(),
            recording: RecordingConfig::default(),
            history: HistoryConfig::default(),
            app: AppConfig::default(),
        }
    }
}

impl Default for SttConfig {
    fn default() -> Self {
        Self {
            provider: SttProvider::Whisper,
            base_url: "http://localhost:8000/v1".into(),
            model: "whisper-large-v3-turbo".into(),
            language: "en".into(),
            languages: Vec::new(),
            upload_format: UploadFormat::Wav,
        }
    }
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            api: LlmApi::Openai,
            base_url: "http://localhost:11434/v1".into(),
            model: String::new(),
            same_server: false,
        }
    }
}

impl Default for PolishConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            prompt: DEFAULT_POLISH_PROMPT.into(),
            voice_edit_instant: false,
        }
    }
}

impl Default for TranslateConfig {
    fn default() -> Self {
        Self {
            target_language: "English".into(),
        }
    }
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            dictation: "Ctrl+/".into(),
            ask: "Ctrl+.".into(),
            translate: "Ctrl+Shift+/".into(),
            switch_language: "Ctrl+Alt+K".into(),
            polish: "Ctrl+Alt+P".into(),
            voice_edit: "Ctrl+Alt+E".into(),
            inbox_capture: "Ctrl+Alt+N".into(),
            inbox: "Ctrl+Alt+I".into(),
            image: "Ctrl+Alt+4".into(),
            image_full: "Ctrl+Alt+3".into(),
            screenshot_area: "Alt+Shift+4".into(),
            screenshot_full: "Alt+Shift+3".into(),
            read_aloud: "Ctrl+Alt+R".into(),
            transcribe: "Ctrl+Alt+F".into(),
            launcher: "Ctrl+Space".into(),
            voice_command: "Ctrl+Shift+Space".into(),
            settings: "Ctrl+Alt+,".into(),
            shortcuts: "Ctrl+Alt+/".into(),
            mode: HotkeyMode::Auto,
            off: Vec::new(),
        }
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            method: OutputMethod::Paste,
            paste_shortcut: PasteShortcut::Auto,
            restore_clipboard: true,
        }
    }
}

impl Default for RecordingConfig {
    fn default() -> Self {
        Self { max_seconds: 300 }
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            autostart: true,
            theme: AppTheme::System,
            language: AppLanguage::System,
        }
    }
}

impl Config {
    /// Trims the text fields so stray whitespace never reaches a URL or a model name.
    pub fn trimmed(mut self) -> Self {
        for field in [
            &mut self.stt.base_url,
            &mut self.stt.model,
            &mut self.stt.language,
            &mut self.transcribe.language,
            &mut self.llm.base_url,
            &mut self.llm.model,
            &mut self.translate.target_language,
            &mut self.hotkeys.dictation,
            &mut self.hotkeys.ask,
            &mut self.hotkeys.translate,
            &mut self.hotkeys.switch_language,
            &mut self.hotkeys.polish,
            &mut self.hotkeys.voice_edit,
            &mut self.hotkeys.inbox_capture,
            &mut self.hotkeys.inbox,
            &mut self.hotkeys.image,
            &mut self.hotkeys.image_full,
            &mut self.hotkeys.screenshot_area,
            &mut self.hotkeys.screenshot_full,
            &mut self.hotkeys.read_aloud,
            &mut self.hotkeys.transcribe,
            &mut self.hotkeys.launcher,
            &mut self.hotkeys.voice_command,
            &mut self.hotkeys.settings,
            &mut self.hotkeys.shortcuts,
            &mut self.screenshot.save_dir,
            &mut self.inbox.dir,
            &mut self.tts.base_url,
            &mut self.tts.model,
            &mut self.tts.voice,
            &mut self.tts.voices_url,
        ] {
            *field = field.trim().to_string();
        }
        self.polish.prompt = self.polish.prompt.trim().to_string();
        self
    }

    /// Whether the language model runs on the speech-to-text server, with its key.
    pub fn llm_shares_stt_server(&self) -> bool {
        self.llm.same_server && self.llm.api == LlmApi::Openai
    }

    /// The user's polish style for dictation and transcripts; empty when polish is off.
    pub fn polish_style(&self) -> &str {
        if self.polish.enabled {
            &self.polish.prompt
        } else {
            ""
        }
    }

    /// The language model's base URL, following `llm.same_server`.
    pub fn llm_base_url(&self) -> &str {
        if self.llm_shares_stt_server() {
            &self.stt.base_url
        } else {
            &self.llm.base_url
        }
    }

    /// The voice model's base URL, following `tts.same_server`.
    pub fn tts_base_url(&self) -> &str {
        if self.tts.same_server {
            &self.stt.base_url
        } else {
            &self.tts.base_url
        }
    }

    /// Every problem found, each tied to the field it belongs to.
    pub fn validate(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        let mut add = |field, message: String| problems.push(Problem { field, message });
        if let Err(e) = validate_http_url(&self.stt.base_url) {
            add(Field::SttUrl, format!("URL {e}"));
        }
        if self.stt.model.is_empty() {
            add(Field::SttModel, "Model must not be empty".into());
        }
        let language = &self.stt.language;
        if !is_language_code(language) {
            add(
                Field::SttLanguage,
                "Use a two-letter code such as en, or leave empty".into(),
            );
        }
        let language = &self.transcribe.language;
        if !is_language_code(language) {
            add(
                Field::TranscribeLanguage,
                "Use a two-letter code such as de, or leave empty".into(),
            );
        }
        if !self.llm_shares_stt_server()
            && let Err(e) = validate_http_url(&self.llm.base_url)
        {
            add(Field::LlmUrl, format!("URL {e}"));
        }
        if self.translate.target_language.is_empty() {
            add(
                Field::TranslateTarget,
                "Target language must not be empty".into(),
            );
        }
        if !self.tts.same_server
            && let Err(e) = validate_http_url(&self.tts.base_url)
        {
            add(Field::TtsUrl, format!("URL {e}"));
        }
        if !self.tts.voices_url.is_empty()
            && let Err(e) = validate_http_url(&self.tts.voices_url)
        {
            add(Field::VoicesUrl, format!("URL {e}"));
        }
        if !SPEED_RANGE.contains(&self.tts.speed) {
            add(Field::TtsSpeed, "Must be between 0.25 and 4".into());
        }
        if !self.tts.volume.is_finite() || !VOLUME_RANGE.contains(&self.tts.volume) {
            add(Field::TtsVolume, "Must be between 0% and 300%".into());
        }
        if !PAUSE_MS_RANGE.contains(&self.tts.pause_ms) {
            add(Field::TtsPauseMs, "Must be between 0 and 2000 ms".into());
        }
        if !LAUNCHER_VOLUME_STEP_RANGE.contains(&self.launcher.volume_step) {
            add(
                Field::LauncherVolumeStep,
                "Must be between 1% and 50%".into(),
            );
        }
        if !(5..=600).contains(&self.recording.max_seconds) {
            add(
                Field::MaxSeconds,
                "Must be between 5 and 600 seconds".into(),
            );
        }
        if !(1..=100_000).contains(&self.history.max_entries) {
            add(
                Field::HistoryMaxEntries,
                "Must be between 1 and 100000".into(),
            );
        }
        let mut parsed = Vec::new();
        for role in Role::ALL {
            let (field, name, text) =
                (Field::hotkey(role), role.label(), self.hotkeys.active(role));
            if text.is_empty() {
                continue;
            }
            match hotkeys::parse(text) {
                Ok(spec) => parsed.push((field, name, spec)),
                Err(e) => add(field, format!("Hotkey {e}")),
            }
        }
        for (i, (_, a_name, a)) in parsed.iter().enumerate() {
            for (b_field, _, b) in &parsed[i + 1..] {
                if a == b {
                    add(*b_field, format!("Same hotkey as {a_name}"));
                }
            }
        }
        problems
    }
}

impl Config {
    /// Puts the default back for every field `validate` flags, and returns one
    /// message per reset. Used on load, so a hand-edited file never leaves the app
    /// with an unusable URL, limit, or hotkey.
    pub fn with_invalid_fields_reset(mut self) -> (Self, Vec<String>) {
        let defaults = Config::default();
        let mut notes = Vec::new();
        for problem in self.validate() {
            let name = problem.field.label();
            match problem.field {
                Field::SttUrl => self.stt.base_url = defaults.stt.base_url.clone(),
                Field::SttModel => self.stt.model = defaults.stt.model.clone(),
                Field::SttLanguage => self.stt.language = defaults.stt.language.clone(),
                Field::TranscribeLanguage => {
                    self.transcribe.language = defaults.transcribe.language.clone();
                }
                Field::LlmUrl => self.llm.base_url = defaults.llm.base_url.clone(),
                Field::TranslateTarget => {
                    self.translate.target_language = defaults.translate.target_language.clone();
                }
                Field::MaxSeconds => self.recording.max_seconds = defaults.recording.max_seconds,
                Field::HistoryMaxEntries => {
                    self.history.max_entries = defaults.history.max_entries;
                }
                Field::HotkeyDictation => {
                    self.hotkeys.dictation = defaults.hotkeys.dictation.clone()
                }
                Field::HotkeyAsk => self.hotkeys.ask = defaults.hotkeys.ask.clone(),
                Field::HotkeyTranslate => {
                    self.hotkeys.translate = defaults.hotkeys.translate.clone();
                }
                // The default may be what another hotkey already uses (a file
                // from before the hotkey existed): then that hotkey stays off.
                field @ (Field::HotkeySwitchLanguage
                | Field::HotkeyPolish
                | Field::HotkeyVoiceEdit
                | Field::HotkeyInboxCapture
                | Field::HotkeyInbox
                | Field::HotkeyImage
                | Field::HotkeyImageFull
                | Field::HotkeyScreenshotArea
                | Field::HotkeyScreenshotFull
                | Field::HotkeyReadAloud
                | Field::HotkeyTranscribe
                | Field::HotkeyLauncher
                | Field::HotkeyVoiceCommand
                | Field::HotkeySettings
                | Field::HotkeyShortcuts) => {
                    let role = match field {
                        Field::HotkeySwitchLanguage => Role::SwitchLanguage,
                        Field::HotkeyPolish => Role::Polish,
                        Field::HotkeyVoiceEdit => Role::VoiceEdit,
                        Field::HotkeyInboxCapture => Role::InboxCapture,
                        Field::HotkeyInbox => Role::Inbox,
                        Field::HotkeyImage => Role::Image,
                        Field::HotkeyImageFull => Role::ImageFull,
                        Field::HotkeyScreenshotArea => Role::ScreenshotArea,
                        Field::HotkeyScreenshotFull => Role::ScreenshotFull,
                        Field::HotkeyReadAloud => Role::ReadAloud,
                        Field::HotkeyTranscribe => Role::Transcribe,
                        Field::HotkeyLauncher => Role::Launcher,
                        Field::HotkeyVoiceCommand => Role::VoiceCommand,
                        Field::HotkeySettings => Role::Settings,
                        _ => Role::Shortcuts,
                    };
                    *self.hotkeys.get_mut(role) = defaults.hotkeys.keys(role).to_string();
                    if problem_for(&self.validate(), field).is_some() {
                        self.hotkeys.get_mut(role).clear();
                    }
                }
                Field::TtsUrl => self.tts.base_url = defaults.tts.base_url.clone(),
                Field::TtsSpeed => self.tts.speed = defaults.tts.speed,
                Field::TtsVolume => self.tts.volume = defaults.tts.volume,
                Field::TtsPauseMs => self.tts.pause_ms = defaults.tts.pause_ms,
                Field::LauncherVolumeStep => {
                    self.launcher.volume_step = defaults.launcher.volume_step;
                }
                Field::VoicesUrl => self.tts.voices_url = defaults.tts.voices_url.clone(),
            }
            notes.push(format!("{name}: {} (default restored)", problem.message));
        }
        (self, notes)
    }
}

impl Field {
    /// A short name for messages that are not shown next to the field.
    pub fn label(self) -> &'static str {
        match self {
            Field::SttUrl => "Speech model URL",
            Field::SttModel => "Speech model",
            Field::SttLanguage => "Speech model language",
            Field::TranscribeLanguage => "Transcribe language",
            Field::LlmUrl => "Language model URL",
            Field::TranslateTarget => "Translate target language",
            Field::MaxSeconds => "Maximum recording length",
            Field::HistoryMaxEntries => "History size",
            Field::HotkeyDictation => "Dictation hotkey",
            Field::HotkeyAsk => "Ask hotkey",
            Field::HotkeyTranslate => "Translate hotkey",
            Field::HotkeySwitchLanguage => "Switch language hotkey",
            Field::HotkeyPolish => "Polish selected text hotkey",
            Field::HotkeyVoiceEdit => "Voice edit selection hotkey",
            Field::HotkeyInboxCapture => "Capture voice note hotkey",
            Field::HotkeyInbox => "Voice Inbox hotkey",
            Field::HotkeyImage => "Read image hotkey",
            Field::HotkeyImageFull => "Read full screen hotkey",
            Field::HotkeyScreenshotArea => "Screenshot area hotkey",
            Field::HotkeyScreenshotFull => "Full screen screenshot hotkey",
            Field::HotkeyReadAloud => "Read aloud hotkey",
            Field::HotkeyTranscribe => "Transcribe hotkey",
            Field::HotkeyLauncher => "Launcher hotkey",
            Field::HotkeyVoiceCommand => "Voice command hotkey",
            Field::HotkeySettings => "Settings hotkey",
            Field::HotkeyShortcuts => "Shortcuts cheat sheet hotkey",
            Field::TtsUrl => "Voice model URL",
            Field::TtsSpeed => "Reading speed",
            Field::TtsVolume => "Reading volume",
            Field::TtsPauseMs => "Paragraph pause",
            Field::LauncherVolumeStep => "Default volume step",
            Field::VoicesUrl => "Voice library URL",
        }
    }

    pub fn hotkey(role: Role) -> Field {
        match role {
            Role::Dictation => Field::HotkeyDictation,
            Role::Ask => Field::HotkeyAsk,
            Role::Translate => Field::HotkeyTranslate,
            Role::SwitchLanguage => Field::HotkeySwitchLanguage,
            Role::Polish => Field::HotkeyPolish,
            Role::VoiceEdit => Field::HotkeyVoiceEdit,
            Role::InboxCapture => Field::HotkeyInboxCapture,
            Role::Inbox => Field::HotkeyInbox,
            Role::Image => Field::HotkeyImage,
            Role::ImageFull => Field::HotkeyImageFull,
            Role::ScreenshotArea => Field::HotkeyScreenshotArea,
            Role::ScreenshotFull => Field::HotkeyScreenshotFull,
            Role::ReadAloud => Field::HotkeyReadAloud,
            Role::Transcribe => Field::HotkeyTranscribe,
            Role::Launcher => Field::HotkeyLauncher,
            Role::VoiceCommand => Field::HotkeyVoiceCommand,
            Role::Settings => Field::HotkeySettings,
            Role::Shortcuts => Field::HotkeyShortcuts,
        }
    }
}

/// A setting that can have a validation message next to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    SttUrl,
    SttModel,
    SttLanguage,
    TranscribeLanguage,
    LlmUrl,
    TranslateTarget,
    MaxSeconds,
    HistoryMaxEntries,
    HotkeyDictation,
    HotkeyAsk,
    HotkeyTranslate,
    HotkeySwitchLanguage,
    HotkeyPolish,
    HotkeyVoiceEdit,
    HotkeyInboxCapture,
    HotkeyInbox,
    HotkeyImage,
    HotkeyImageFull,
    HotkeyScreenshotArea,
    HotkeyScreenshotFull,
    HotkeyReadAloud,
    HotkeyTranscribe,
    HotkeyLauncher,
    HotkeyVoiceCommand,
    HotkeySettings,
    HotkeyShortcuts,
    TtsUrl,
    TtsSpeed,
    TtsVolume,
    TtsPauseMs,
    LauncherVolumeStep,
    VoicesUrl,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub field: Field,
    pub message: String,
}

pub fn problem_for(problems: &[Problem], field: Field) -> Option<&str> {
    problems
        .iter()
        .find(|p| p.field == field)
        .map(|p| p.message.as_str())
}

/// Accepts `http(s)://host[:port][/path]` without credentials or spaces.
pub fn validate_http_url(url: &str) -> Result<(), String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or("must start with http:// or https://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("is missing a host".into());
    }
    if url.chars().any(char::is_whitespace) {
        return Err("must not contain spaces".into());
    }
    if authority.contains('@') {
        return Err("must not contain credentials; use the API key field".into());
    }
    if url.contains(['?', '#']) {
        return Err("must not contain a query or fragment".into());
    }
    Ok(())
}

pub fn parse(text: &str) -> Result<Config, String> {
    serde_json::from_str::<Config>(text)
        .map(Config::trimmed)
        .map_err(|e| e.to_string())
}

/// Default destination folder for saved screenshots (`~/Pictures/Screenshots`).
pub fn default_screenshot_dir() -> Option<PathBuf> {
    let user = UserDirs::new()?;
    let pictures = user
        .picture_dir()
        .map(PathBuf::from)
        .unwrap_or_else(|| user.home_dir().join("Pictures"));
    Some(pictures.join("Screenshots"))
}

/// Default destination folder for Voice Inbox Markdown notes (`~/Documents/MyAIBuddy`).
pub fn default_inbox_dir() -> Option<PathBuf> {
    let user = UserDirs::new()?;
    let docs = user
        .document_dir()
        .map(PathBuf::from)
        .unwrap_or_else(|| user.home_dir().join("Documents"));
    Some(docs.join("MyAIBuddy"))
}

impl Config {
    /// Where screenshots are saved: the configured folder, else `~/Pictures/Screenshots`.
    pub fn screenshot_save_dir(&self) -> Option<PathBuf> {
        let custom = self.screenshot.save_dir.trim();
        if !custom.is_empty() {
            Some(expand_tilde(custom))
        } else {
            default_screenshot_dir()
        }
    }

    /// Where Voice Inbox Markdown notes live: the configured folder, else `~/Documents/MyAIBuddy`.
    pub fn inbox_dir(&self) -> Option<PathBuf> {
        let custom = self.inbox.dir.trim();
        if !custom.is_empty() {
            Some(expand_tilde(custom))
        } else {
            default_inbox_dir()
        }
    }
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(user) = UserDirs::new()
    {
        return user.home_dir().join(rest);
    }
    if path == "~"
        && let Some(user) = UserDirs::new()
    {
        return user.home_dir().to_path_buf();
    }
    PathBuf::from(path)
}

/// Optional directory overrides for isolated preview runs (macOS ignores XDG_*).
const CONFIG_DIR_ENV: &str = "MAB_CONFIG_DIR";
const DATA_DIR_ENV: &str = "MAB_DATA_DIR";

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Where the app keeps data other than its config (the history file).
pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = env_dir(DATA_DIR_ENV) {
        return Some(dir);
    }
    ProjectDirs::from("", "", APP_NAME).map(|d| d.data_dir().to_path_buf())
}

pub fn config_path() -> Option<PathBuf> {
    if let Some(dir) = env_dir(CONFIG_DIR_ENV) {
        return Some(dir.join("config.json"));
    }
    ProjectDirs::from("", "", APP_NAME).map(|d| d.config_dir().join("config.json"))
}

pub struct Loaded {
    pub config: Config,
    /// Set when the file exists but cannot be used; the defaults are in effect
    /// and the file is left alone until the user saves.
    pub error: Option<String>,
}

/// The message for settings that were reset on load, or `None` when all were valid.
fn loaded_notice(path: &std::path::Path, notes: &[String]) -> Option<String> {
    (!notes.is_empty()).then(|| {
        format!(
            "Some values in {} were invalid and the defaults are in use: {}. Saving replaces the file.",
            path.display(),
            notes.join("; ")
        )
    })
}

pub fn load() -> Loaded {
    let Some(path) = config_path() else {
        return Loaded {
            config: Config::default(),
            error: Some("Could not find a home directory for the settings file".into()),
        };
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => match parse(&text) {
            Ok(config) => {
                let (config, notes) = config.with_invalid_fields_reset();
                Loaded {
                    config,
                    error: loaded_notice(&path, &notes),
                }
            }
            Err(e) => Loaded {
                config: Config::default(),
                error: Some(format!(
                    "Settings file {} is unreadable ({e}). Defaults are in use; saving replaces the file.",
                    path.display()
                )),
            },
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded {
            config: Config::default(),
            error: None,
        },
        Err(e) => Loaded {
            config: Config::default(),
            error: Some(format!("Could not read {}: {e}", path.display())),
        },
    }
}

pub fn save(config: &Config) -> Result<(), String> {
    let path = config_path().ok_or("Could not find a home directory for the settings file")?;
    let dir = path.parent().ok_or("Invalid settings path")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let json = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|e| format!("Could not write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("Could not replace {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_aloud_settings_are_validated() {
        let mut config = Config::default();
        assert!(config.validate().is_empty(), "the defaults are valid");
        config.tts.base_url = "not a url".into();
        assert!(
            config.validate().is_empty(),
            "the own URL is ignored on the shared server"
        );
        config.tts.same_server = false;
        assert!(problem_for(&config.validate(), Field::TtsUrl).is_some());
        config.tts.base_url = "http://voices/v1".into();
        config.tts.voices_url = "ftp://library".into();
        assert!(problem_for(&config.validate(), Field::VoicesUrl).is_some());
        config.tts.voices_url = "https://host/v1/audio/voices".into();
        config.tts.speed = 5.0;
        assert!(problem_for(&config.validate(), Field::TtsSpeed).is_some());
        config.tts.speed = 0.25;
        config.tts.volume = 4.0;
        assert!(problem_for(&config.validate(), Field::TtsVolume).is_some());
        config.tts.volume = -0.1;
        assert!(problem_for(&config.validate(), Field::TtsVolume).is_some());
        config.tts.volume = 2.5;
        config.tts.pause_ms = 5000;
        assert!(problem_for(&config.validate(), Field::TtsPauseMs).is_some());
        config.tts.pause_ms = 500;
        assert!(config.validate().is_empty());
    }

    #[test]
    fn a_file_from_before_read_aloud_gets_it_with_defaults() {
        let config = parse(r#"{"stt": {"base_url": "http://speech/v1"}}"#).unwrap();
        assert!(config.tts.same_server);
        assert_eq!(config.tts_base_url(), "http://speech/v1");
        assert_eq!(config.tts.speed, 1.0);
        assert_eq!(config.tts.volume, 1.0);
        assert!(config.tts.normalize);
        assert_eq!(config.tts.pause_ms, 300);
        assert!(config.tts.clean_text);
        assert!(!config.tts.read_answers);
        assert!(!config.tts.read_image_results);
        assert!(!config.tts.read_polish_results);
        assert!(config.tts.model.is_empty() && config.tts.voice.is_empty());
        assert_eq!(config.hotkeys.read_aloud, "Ctrl+Alt+R");

        // Its default may already be taken: then Read aloud starts with no keys.
        let taken = parse(r#"{"hotkeys": {"ask": "Ctrl+Alt+R"}}"#).unwrap();
        let (taken, notes) = taken.with_invalid_fields_reset();
        assert_eq!(taken.hotkeys.ask, "Ctrl+Alt+R");
        assert!(!taken.hotkeys.is_on(Role::ReadAloud));
        assert_eq!(notes.len(), 1);
        assert!(taken.validate().is_empty());
    }

    #[test]
    fn transcribe_hotkey_defaults_and_old_files_get_it() {
        assert_eq!(HotkeyConfig::default().transcribe, "Ctrl+Alt+F");
        let old = parse(r#"{"hotkeys": {"ask": "Ctrl+Alt+K"}}"#).unwrap();
        assert_eq!(old.hotkeys.transcribe, "Ctrl+Alt+F");
        assert!(old.hotkeys.is_on(Role::Transcribe));
        let mut off = HotkeyConfig::default();
        off.set_on(Role::Transcribe, false);
        assert_eq!(off.off, ["transcribe"]);
    }

    #[test]
    fn no_default_hotkey_collides_with_another() {
        let defaults = HotkeyConfig::default();
        let keys: Vec<String> = Role::ALL
            .iter()
            .map(|r| defaults.keys(*r).to_ascii_lowercase())
            .collect();
        for (i, key) in keys.iter().enumerate() {
            assert!(!key.is_empty());
            assert!(!keys[i + 1..].contains(key), "{key} is a default twice");
        }
        assert!(Config::default().validate().is_empty());
    }

    #[test]
    fn switching_a_hotkey_off_keeps_its_keys() {
        let mut hotkeys = HotkeyConfig {
            ask: "Ctrl+Alt+K".into(),
            ..HotkeyConfig::default()
        };
        hotkeys.set_on(Role::Ask, false);
        assert!(!hotkeys.is_on(Role::Ask));
        assert_eq!(hotkeys.active(Role::Ask), "");
        assert_eq!(hotkeys.keys(Role::Ask), "Ctrl+Alt+K");
        hotkeys.set_on(Role::Ask, false);
        assert_eq!(hotkeys.off, ["ask"], "switching off twice lists it once");
        hotkeys.set_on(Role::Ask, true);
        assert_eq!(hotkeys.active(Role::Ask), "Ctrl+Alt+K");
        assert!(hotkeys.off.is_empty());
    }

    #[test]
    fn a_hotkey_without_keys_is_off_and_switches_on_to_its_default() {
        // Files from before the switch turned the image hotkey off by emptying it.
        let config = parse(r#"{"hotkeys": {"image": ""}}"#).unwrap();
        let mut hotkeys = config.hotkeys;
        assert!(!hotkeys.is_on(Role::Image));
        hotkeys.set_on(Role::Image, true);
        assert_eq!(hotkeys.active(Role::Image), "Ctrl+Alt+4");
    }

    #[test]
    fn an_off_hotkey_neither_conflicts_nor_is_checked() {
        let mut config = Config::default();
        config.hotkeys.ask = config.hotkeys.dictation.clone();
        assert!(problem_for(&config.validate(), Field::HotkeyAsk).is_some());
        config.hotkeys.set_on(Role::Ask, false);
        assert!(config.validate().is_empty());
    }

    #[test]
    fn copying_a_hotkey_brings_its_keys_and_state() {
        let mut src = HotkeyConfig {
            translate: "Ctrl+T".into(),
            ..HotkeyConfig::default()
        };
        src.set_on(Role::Translate, false);
        let mut dst = HotkeyConfig::default();
        dst.copy_role(&src, Role::Translate);
        assert_eq!(dst.keys(Role::Translate), "Ctrl+T");
        assert!(!dst.is_on(Role::Translate));
        dst.copy_role(&HotkeyConfig::default(), Role::Translate);
        assert!(dst.is_on(Role::Translate));
    }

    #[test]
    fn any_hotkey_may_be_off_but_not_malformed() {
        let mut config = Config::default();
        for role in Role::ALL {
            config.hotkeys.get_mut(role).clear();
        }
        assert!(
            config.validate().is_empty(),
            "every hotkey can be turned off"
        );
        config.hotkeys.ask = "Ctrl+".into();
        assert!(problem_for(&config.validate(), Field::HotkeyAsk).is_some());
    }

    #[test]
    fn an_older_file_using_the_image_default_keeps_its_hotkey_and_turns_images_off() {
        // A file from before images existed, already using Ctrl+Alt+4 for Ask.
        let config = parse(r#"{"hotkeys": {"ask": "Ctrl+Alt+4"}}"#).unwrap();
        assert_eq!(config.hotkeys.image, "Ctrl+Alt+4");
        let (config, notes) = config.with_invalid_fields_reset();
        assert_eq!(config.hotkeys.ask, "Ctrl+Alt+4");
        assert_eq!(config.hotkeys.image, "");
        assert_eq!(notes.len(), 1);
        assert!(config.validate().is_empty());
        assert!(
            config.image.auto_copy,
            "missing sections take their defaults"
        );
    }

    #[test]
    fn defaults_match_the_documented_schema() {
        let c = Config::default();
        assert_eq!(c.version, 1);
        assert_eq!(c.stt.provider, SttProvider::Whisper);
        assert_eq!(c.stt.model, "whisper-large-v3-turbo");
        assert_eq!(c.stt.language, "en");
        assert_eq!(c.llm.api, LlmApi::Openai);
        assert_eq!(c.llm.model, "");
        assert!(c.polish.enabled);
        assert!(!c.polish.voice_edit_instant);
        assert!(c.polish.prompt.starts_with("Preserve my natural tone"));
        assert!(c.inbox.dir.is_empty());
        assert!(c.inbox.organize);
        assert!(c.inbox.prompt.starts_with("Keep my natural voice"));
        assert_eq!(c.translate.target_language, "English");
        assert_eq!(c.hotkeys.dictation, "Ctrl+/");
        assert_eq!(c.hotkeys.ask, "Ctrl+.");
        assert_eq!(c.hotkeys.translate, "Ctrl+Shift+/");
        assert_eq!(c.hotkeys.voice_edit, "Ctrl+Alt+E");
        assert_eq!(c.hotkeys.inbox_capture, "Ctrl+Alt+N");
        assert_eq!(c.hotkeys.inbox, "Ctrl+Alt+I");
        assert_eq!(c.hotkeys.mode, HotkeyMode::Auto);
        assert_eq!(c.output.method, OutputMethod::Paste);
        assert_eq!(c.output.paste_shortcut, PasteShortcut::Auto);
        assert!(c.output.restore_clipboard);
        assert_eq!(c.recording.max_seconds, 300);
        assert_eq!(c.stt.upload_format, UploadFormat::Wav);
        assert!(c.app.autostart);
        assert!(c.validate().is_empty());
    }

    #[test]
    fn partial_and_unknown_fields_are_tolerated() {
        let c = parse(
            r#"{"stt": {"model": "m1", "future_field": 3}, "hotkeys": {"mode": "hold"}, "extra": true}"#,
        )
        .unwrap();
        assert_eq!(c.stt.model, "m1");
        assert_eq!(c.stt.base_url, SttConfig::default().base_url);
        assert_eq!(c.hotkeys.mode, HotkeyMode::Hold);
        assert_eq!(c.hotkeys.dictation, "Ctrl+/");
    }

    #[test]
    fn config_without_a_transcribe_section_detects_the_language() {
        let c = parse(r#"{"stt": {"language": "en"}}"#).unwrap();
        assert_eq!(c.transcribe.language, "");
        assert_eq!(c.stt.language, "en");
        assert!(c.validate().is_empty());
    }

    fn speaking(language: &str, languages: &[&str]) -> SttConfig {
        SttConfig {
            language: language.into(),
            languages: languages.iter().map(|c| (*c).to_string()).collect(),
            ..SttConfig::default()
        }
    }

    #[test]
    fn one_language_leaves_nothing_to_switch() {
        // A file from before the switch existed.
        let mut c = parse(r#"{"stt": {"language": "de"}}"#).unwrap();
        assert_eq!(c.stt.spoken_languages(), ["de"]);
        assert_eq!(c.stt.next_language(), None);
        // Another choice replaces the only language instead of starting a list.
        c.stt.speak("fr");
        assert_eq!(c.stt.spoken_languages(), ["fr"]);
        c.stt.remove_language("fr");
        assert_eq!(c.stt.spoken_languages(), ["fr"], "the last one stays");
    }

    #[test]
    fn the_switch_steps_through_the_list_and_around() {
        let mut stt = speaking("en", &[]);
        stt.add_language("de");
        stt.add_language("");
        stt.add_language("de");
        assert_eq!(stt.language, "en", "adding does not switch");
        let mut heard = Vec::new();
        for _ in 0..4 {
            let next = stt.next_language().unwrap();
            stt.speak(&next);
            heard.push(next);
        }
        assert_eq!(heard, ["de", "", "en", "de"]);
        assert_eq!(stt.spoken_languages(), ["en", "de", ""], "order is kept");
    }

    #[test]
    fn the_spoken_language_is_always_in_the_switch() {
        let mut stt = speaking("en", &["en", "de"]);
        stt.speak("fr");
        assert_eq!(stt.spoken_languages(), ["en", "de", "fr"]);
        stt.remove_language("fr");
        assert_eq!(stt.language, "en", "removing the spoken one moves on");
        assert_eq!(stt.languages, ["en", "de"]);
        stt.remove_language("en");
        assert_eq!((stt.language.as_str(), stt.languages.len()), ("de", 0));
    }

    #[test]
    fn a_hand_edited_language_list_is_cleaned_and_capped() {
        let stt = speaking("de", &["EN", "en", "german", " de ", "1x"]);
        assert_eq!(stt.spoken_languages(), ["en", "de"]);

        let mut full = speaking("en", &["en", "de", "fr", "es", "it", "nl", "pl"]);
        assert_eq!(full.spoken_languages().len(), MAX_SPOKEN_LANGUAGES);
        full.add_language("sv");
        assert!(!full.spoken_languages().contains(&"sv".to_string()));
        full.speak("sv");
        let list = full.spoken_languages();
        assert_eq!(list.len(), MAX_SPOKEN_LANGUAGES);
        assert!(list.contains(&"sv".to_string()));
    }

    #[test]
    fn the_language_hotkey_yields_to_one_already_using_its_keys() {
        let config = parse(r#"{"hotkeys": {"ask": "Ctrl+Alt+K"}}"#).unwrap();
        let (config, _) = config.with_invalid_fields_reset();
        assert_eq!(config.hotkeys.ask, "Ctrl+Alt+K");
        assert_eq!(config.hotkeys.active(Role::SwitchLanguage), "");
    }

    #[test]
    fn transcribe_language_round_trips_and_is_validated() {
        let mut c = Config::default();
        c.transcribe.language = "de".into();
        let text = serde_json::to_string(&c).unwrap();
        assert_eq!(parse(&text).unwrap().transcribe.language, "de");
        c.transcribe.language = "german".into();
        assert!(
            c.validate()
                .iter()
                .any(|p| p.field == Field::TranscribeLanguage)
        );
    }

    #[test]
    fn empty_object_gives_defaults_and_garbage_is_an_error() {
        assert_eq!(parse("{}").unwrap(), Config::default());
        assert!(parse("not json").is_err());
        assert!(parse(r#"{"output": {"method": "carrier-pigeon"}}"#).is_err());
    }

    #[test]
    fn round_trips_through_json() {
        let mut c = Config::default();
        c.output.paste_shortcut = PasteShortcut::CtrlShiftV;
        c.llm.api = LlmApi::Anthropic;
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains("\"ctrl+shift+v\""));
        assert_eq!(parse(&json).unwrap(), c);
    }

    #[test]
    fn validation_reports_each_problem_on_its_field() {
        let mut c = Config::default();
        c.stt.base_url = "ftp://x".into();
        c.llm.base_url = "http://user:pw@host/v1".into();
        c.stt.language = "english".into();
        c.recording.max_seconds = 1;
        c.hotkeys.ask = "Ctrl+/".into();
        c.hotkeys.translate = "nonsense".into();
        let problems = c.validate();
        let on = |f| problem_for(&problems, f).unwrap_or("");
        assert!(on(Field::SttUrl).contains("http"));
        assert!(on(Field::LlmUrl).contains("credentials"));
        assert!(on(Field::SttLanguage).contains("two-letter"));
        assert!(on(Field::MaxSeconds).contains("between 5 and 600"));
        assert!(on(Field::HotkeyAsk).contains("Same hotkey as Dictation"));
        assert!(on(Field::HotkeyTranslate).contains("unknown"));
        assert_eq!(on(Field::SttModel), "");
    }

    #[test]
    fn url_validation() {
        assert!(validate_http_url("http://localhost:8000/v1").is_ok());
        assert!(validate_http_url("https://api.example.test").is_ok());
        assert!(validate_http_url("localhost:8000").is_err());
        assert!(validate_http_url("http://").is_err());
        assert!(validate_http_url("http://a b").is_err());
        assert!(validate_http_url("http://a/v1?x=1").is_err());
    }

    #[test]
    fn trimming_cleans_text_fields() {
        let c = parse(r#"{"llm": {"base_url": "  http://h/v1 \n", "model": " m "}}"#).unwrap();
        assert_eq!(c.llm.base_url, "http://h/v1");
        assert_eq!(c.llm.model, "m");
    }

    #[test]
    fn invalid_loaded_values_fall_back_per_field() {
        let mut c = Config::default();
        c.stt.base_url = "ftp://x".into();
        c.llm.base_url = "http://user:pw@host/v1".into();
        c.recording.max_seconds = 9000;
        c.history.max_entries = 0;
        c.hotkeys.ask = "nonsense".into();
        c.stt.model = "kept-model".into();
        let (fixed, notes) = c.with_invalid_fields_reset();
        let d = Config::default();
        assert_eq!(fixed.stt.base_url, d.stt.base_url);
        assert_eq!(fixed.llm.base_url, d.llm.base_url);
        assert_eq!(fixed.recording.max_seconds, d.recording.max_seconds);
        assert_eq!(fixed.history.max_entries, d.history.max_entries);
        assert_eq!(fixed.hotkeys.ask, d.hotkeys.ask);
        assert_eq!(fixed.stt.model, "kept-model");
        assert!(fixed.validate().is_empty());
        assert_eq!(notes.len(), 5);
        assert!(notes.iter().all(|n| n.contains("default restored")));
        assert!(
            notes
                .iter()
                .any(|n| n.starts_with("Maximum recording length"))
        );
    }

    #[test]
    fn valid_values_and_the_limits_are_kept() {
        let mut c = Config::default();
        c.recording.max_seconds = 5;
        c.history.max_entries = 100_000;
        let (fixed, notes) = c.clone().with_invalid_fields_reset();
        assert_eq!(fixed, c);
        assert!(notes.is_empty());
        c.recording.max_seconds = 601;
        c.history.max_entries = 100_001;
        assert_eq!(c.validate().len(), 2);
    }

    #[test]
    fn the_load_notice_names_the_file_and_the_fields() {
        assert!(loaded_notice(std::path::Path::new("/x/config.json"), &[]).is_none());
        let notice =
            loaded_notice(std::path::Path::new("/x/config.json"), &["A: b".into()]).unwrap();
        assert!(notice.contains("/x/config.json") && notice.contains("A: b"));
    }

    #[test]
    fn the_language_model_can_share_the_speech_server() {
        let mut c = Config::default();
        c.stt.base_url = "http://speech:8000/v1".into();
        c.llm.base_url = "not a url".into();
        assert!(
            !c.llm.same_server,
            "off unless chosen, also for older files"
        );
        assert_eq!(c.llm_base_url(), "not a url");
        assert!(problem_for(&c.validate(), Field::LlmUrl).is_some());

        c.llm.same_server = true;
        assert!(c.llm_shares_stt_server());
        assert_eq!(c.llm_base_url(), "http://speech:8000/v1");
        assert!(
            problem_for(&c.validate(), Field::LlmUrl).is_none(),
            "the unused URL is not checked"
        );

        // Anthropic is never the speech server.
        c.llm.api = LlmApi::Anthropic;
        assert!(!c.llm_shares_stt_server());
        assert_eq!(c.llm_base_url(), "not a url");
        assert!(problem_for(&c.validate(), Field::LlmUrl).is_some());
    }

    #[test]
    fn screenshot_open_folder_options_default_to_on() {
        let c = Config::default();
        assert_eq!(c.hotkeys.screenshot_area, "Alt+Shift+4");
        assert_eq!(c.hotkeys.screenshot_full, "Alt+Shift+3");
        assert!(c.screenshot.open_folder_only_if_closed);
        assert!(c.screenshot.bring_folder_to_front);
        // Older configs without the keys still default to true.
        let parsed: Config = serde_json::from_str(r#"{"screenshot":{"after_save":"open_folder"}}"#)
            .expect("older screenshot config parses");
        assert_eq!(parsed.screenshot.after_save, AfterScreenshot::OpenFolder);
        assert!(parsed.screenshot.open_folder_only_if_closed);
        assert!(parsed.screenshot.bring_folder_to_front);
    }

    #[test]
    fn app_language_defaults_to_system_and_preserves_future_tags() {
        assert_eq!(Config::default().app.language, AppLanguage::System);
        let parsed: Config =
            serde_json::from_str(r#"{"app":{"theme":"dark"}}"#).expect("older app config parses");
        assert_eq!(parsed.app.language, AppLanguage::System);

        let auto: AppLanguage = serde_json::from_str(r#""auto""#).expect("auto parses");
        assert_eq!(auto, AppLanguage::System);
        assert_eq!(serde_json::to_string(&auto).unwrap(), r#""system""#);

        let de: AppLanguage = serde_json::from_str(r#""de_AT""#).expect("de_AT parses");
        assert_eq!(de, AppLanguage::Code("de".into()));
        assert_eq!(serde_json::to_string(&de).unwrap(), r#""de""#);

        let future: AppLanguage = serde_json::from_str(r#""es-MX""#).expect("future tag parses");
        assert_eq!(future, AppLanguage::Code("es-mx".into()));
        assert_eq!(serde_json::to_string(&future).unwrap(), r#""es-mx""#);
    }
}

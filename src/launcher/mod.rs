//! Fast desktop app launcher, allowlisted OS commands, and safe voice command router.
//!
//! Security boundary:
//! - Every OS side effect goes through the closed [`Action`] enum.
//! - Installed apps are indexed strictly from trusted OS directories ([`apps`]).
//! - Guarded actions (`Shutdown`, `Reboot`, `Sleep`, `LogOut`) unconditionally
//!   require explicit user confirmation before execution, regardless of whether
//!   they came from typing, local voice parsing, or the LLM router.
//! - No shell is ever spawned.

pub mod apps;
pub mod system;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::config::LauncherConfig;
use apps::{AppEntry, RunningApp};
use system::MuteMode;

/// How long the cached installed-app list is reused before rescanning.
const INDEX_TTL: Duration = Duration::from_secs(60);

/// Built-in MyAIBuddy actions accessible directly from the launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolAction {
    Dictation,
    Ask,
    Translate,
    Polish,
    VoiceEdit,
    InboxCapture,
    Inbox,
    ReadScreenArea,
    ReadScreenFull,
    ScreenshotArea,
    ScreenshotFull,
    ReadAloud,
    Transcribe,
    Settings,
    Shortcuts,
}

impl ToolAction {
    pub fn title(self) -> &'static str {
        match self {
            ToolAction::Dictation => "Voice typing",
            ToolAction::Ask => "Ask (voice)",
            ToolAction::Translate => "Translate (voice)",
            ToolAction::Polish => "Polish selected text",
            ToolAction::VoiceEdit => "Voice edit selected text",
            ToolAction::InboxCapture => "Capture voice note",
            ToolAction::Inbox => "Voice Inbox",
            ToolAction::ReadScreenArea => "Read screen area",
            ToolAction::ReadScreenFull => "Read full screen",
            ToolAction::ScreenshotArea => "Screenshot area",
            ToolAction::ScreenshotFull => "Full screen screenshot",
            ToolAction::ReadAloud => "Read aloud",
            ToolAction::Transcribe => "Transcribe audio file",
            ToolAction::Settings => "MyAIBuddy Settings",
            ToolAction::Shortcuts => "Keyboard shortcuts",
        }
    }

    pub fn keywords(self) -> &'static str {
        match self {
            ToolAction::Dictation => "dictate voice typing speech",
            ToolAction::Ask => "ask question ai voice",
            ToolAction::Translate => "translate language voice",
            ToolAction::Polish => "polish rewrite text edit",
            ToolAction::VoiceEdit => "voice edit selection rewrite",
            ToolAction::InboxCapture => "inbox note voice memo capture",
            ToolAction::Inbox => "inbox notes scratchpad tasks triage",
            ToolAction::ReadScreenArea => "ocr read screen area vision image",
            ToolAction::ReadScreenFull => "ocr read full screen vision image",
            ToolAction::ScreenshotArea => "screenshot capture area snip",
            ToolAction::ScreenshotFull => "screenshot capture full screen",
            ToolAction::ReadAloud => "read aloud speak tts voice",
            ToolAction::Transcribe => "transcribe audio file whisper",
            ToolAction::Settings => "settings preferences config hotkeys models",
            ToolAction::Shortcuts => "shortcuts hotkeys keys cheat sheet help reference",
        }
    }
}

/// Visual grouping tag shown on each launcher row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Running,
    App,
    System,
    Volume,
    Tool,
    Ai,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::Running => "Running",
            Category::App => "App",
            Category::System => "System",
            Category::Volume => "Volume",
            Category::Tool => "MyAIBuddy",
            Category::Ai => "AI",
        }
    }
}

/// Closed allowlist of every action the launcher or voice commands can perform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    LaunchApp { app_id: String, name: String },
    FocusApp { handle: u64, name: String },
    CloseApp { name: String, handles: Vec<u64> },
    SetVolume(u8),
    AdjustVolume(i8),
    Mute,
    Unmute,
    ToggleMute,
    LockScreen,
    Sleep,
    Reboot,
    Shutdown,
    LogOut,
    RunTool(ToolAction),
    AddInboxNote(String),
    AskAi(String),
}

impl Action {
    /// Destructive or session-disruptive commands that MUST always be confirmed
    /// explicitly by the user before execution.
    pub fn requires_confirmation(&self) -> bool {
        matches!(
            self,
            Action::Sleep | Action::Reboot | Action::Shutdown | Action::LogOut
        )
    }

    pub fn category(&self) -> Category {
        match self {
            Action::FocusApp { .. } | Action::CloseApp { .. } => Category::Running,
            Action::LaunchApp { .. } => Category::App,
            Action::SetVolume(_)
            | Action::AdjustVolume(_)
            | Action::Mute
            | Action::Unmute
            | Action::ToggleMute => Category::Volume,
            Action::LockScreen
            | Action::Sleep
            | Action::Reboot
            | Action::Shutdown
            | Action::LogOut => Category::System,
            Action::RunTool(_) | Action::AddInboxNote(_) => Category::Tool,
            Action::AskAi(_) => Category::Ai,
        }
    }

    pub fn title(&self) -> String {
        match self {
            Action::LaunchApp { name, .. } => name.clone(),
            Action::FocusApp { name, .. } => format!("Switch to {name}"),
            Action::CloseApp { name, .. } => format!("Close {name}"),
            Action::SetVolume(pct) => format!("Set volume to {pct}%"),
            Action::AdjustVolume(delta) if *delta >= 0 => {
                format!("Raise volume by {}%", delta.unsigned_abs())
            }
            Action::AdjustVolume(delta) => format!("Lower volume by {}%", delta.unsigned_abs()),
            Action::Mute => "Mute audio".into(),
            Action::Unmute => "Unmute audio".into(),
            Action::ToggleMute => "Toggle mute".into(),
            Action::LockScreen => "Lock screen".into(),
            Action::Sleep => "Sleep".into(),
            Action::Reboot => "Restart computer".into(),
            Action::Shutdown => "Shut down computer".into(),
            Action::LogOut => "Log out".into(),
            Action::RunTool(tool) => tool.title().into(),
            Action::AddInboxNote(note) => format!("Save to Voice Inbox: {note}"),
            Action::AskAi(q) => format!("Ask AI: {q}"),
        }
    }

    pub fn subtitle(&self) -> String {
        match self {
            Action::LaunchApp { .. } => "Launch application".into(),
            Action::FocusApp { .. } => "Bring running window to front".into(),
            Action::CloseApp { handles, .. } => {
                if handles.len() > 1 {
                    format!("Close {} open windows gracefully", handles.len())
                } else {
                    "Close running window gracefully".into()
                }
            }
            Action::SetVolume(_) | Action::AdjustVolume(_) => "System output volume".into(),
            Action::Mute | Action::Unmute | Action::ToggleMute => "System audio".into(),
            Action::LockScreen => "Lock the current desktop session".into(),
            Action::Sleep => "Suspend computer (asks for confirmation)".into(),
            Action::Reboot => "Restart computer (asks for confirmation)".into(),
            Action::Shutdown => "Power off computer (asks for confirmation)".into(),
            Action::LogOut => "End desktop session (asks for confirmation)".into(),
            Action::RunTool(_) => "MyAIBuddy tool".into(),
            Action::AddInboxNote(_) => "Save as a Markdown note in your Voice Inbox".into(),
            Action::AskAi(_) => "Answer with your configured language model".into(),
        }
    }

    pub fn confirm_question(&self) -> String {
        match self {
            Action::Sleep => "Put this computer to sleep?".into(),
            Action::Reboot => "Restart this computer?".into(),
            Action::Shutdown => "Shut down this computer?".into(),
            Action::LogOut => "Log out of your desktop session?".into(),
            other => format!("{}?", other.title()),
        }
    }

    pub fn confirm_button_label(&self) -> &'static str {
        match self {
            Action::Sleep => "Sleep",
            Action::Reboot => "Restart",
            Action::Shutdown => "Shut down",
            Action::LogOut => "Log out",
            _ => "Confirm",
        }
    }
}

/// One ranked row displayed in the launcher results list.
#[derive(Debug, Clone)]
pub struct SearchItem {
    pub action: Action,
    /// Optional secondary action invoked via `Tab` (e.g. Close a running app).
    pub secondary: Option<Action>,
    pub title: String,
    pub subtitle: String,
    pub icon_path: Option<PathBuf>,
    pub score: i32,
}

/// Resolves the best matching native app icon path for an action, if any.
pub fn icon_for_action(action: &Action, apps: &[AppEntry]) -> Option<PathBuf> {
    match action {
        Action::LaunchApp { app_id, .. } => apps
            .iter()
            .find(|a| a.id == *app_id)
            .and_then(|a| a.icon_path.clone()),
        Action::FocusApp { name, .. } | Action::CloseApp { name, .. } => {
            icon_for_running_name(name, apps)
        }
        _ => None,
    }
}

fn icon_for_running_name(name: &str, apps: &[AppEntry]) -> Option<PathBuf> {
    let lower = name.to_lowercase();
    apps.iter()
        .find(|a| {
            a.wm_class
                .as_ref()
                .is_some_and(|c| c.eq_ignore_ascii_case(name))
                || a.id.eq_ignore_ascii_case(name)
                || a.name_lower == lower
                || a.name_lower.starts_with(&lower)
        })
        .and_then(|a| a.icon_path.clone())
}

/// Outcome of resolving a spoken voice command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceResolution {
    /// Unambiguous safe action: execute immediately.
    Execute(Action),
    /// Unambiguous guarded action: open confirmation prompt before executing.
    Confirm(Action),
    /// Ambiguous utterance: open launcher with the narrowed candidate list.
    Clarify {
        question: String,
        candidates: Vec<Action>,
    },
    /// Unsupported, unsafe, or out-of-scope utterance.
    Reject(String),
}

// ------------------------------------------------------------ in-memory app index

struct CachedIndex {
    apps: Arc<Vec<AppEntry>>,
    scanned_at: Instant,
}

fn index_store() -> &'static RwLock<Option<CachedIndex>> {
    static STORE: OnceLock<RwLock<Option<CachedIndex>>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(None))
}

/// Pre-warms the installed-app index on a background thread at startup so the
/// very first launcher hotkey opens with zero scanning delay.
pub fn warm_index_async() {
    rescan_index_async(|| {});
}

/// Rescans installed desktop applications on a background thread and invokes
/// `on_done` when the updated index is stored.
pub fn rescan_index_async(on_done: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("launcher-index".into())
        .spawn(move || {
            let started = Instant::now();
            let apps = Arc::new(apps::scan_installed_apps());
            let count = apps.len();
            if let Ok(mut guard) = index_store().write() {
                *guard = Some(CachedIndex {
                    apps,
                    scanned_at: Instant::now(),
                });
            }
            log::info!("launcher indexed {count} apps in {:?}", started.elapsed());
            on_done();
        });
}

/// Number of currently indexed installed applications, or `None` while the
/// initial background scan is still running.
pub fn indexed_app_count() -> Option<usize> {
    index_store()
        .read()
        .ok()
        .and_then(|guard| guard.as_ref().map(|cached| cached.apps.len()))
}

/// Checks whether `action` is enabled under the user's Launcher & OS settings.
pub fn action_allowed(action: &Action, cfg: &LauncherConfig) -> Result<(), String> {
    let disabled = match action {
        Action::LaunchApp { .. } | Action::FocusApp { .. } if !cfg.allow_apps => {
            Some("Launching and switching apps")
        }
        Action::CloseApp { .. } if !cfg.allow_close_apps => Some("Closing running apps"),
        Action::SetVolume(_)
        | Action::AdjustVolume(_)
        | Action::Mute
        | Action::Unmute
        | Action::ToggleMute
            if !cfg.allow_volume =>
        {
            Some("Volume and mute controls")
        }
        Action::LockScreen if !cfg.allow_lock_screen => Some("Screen lock"),
        Action::Sleep | Action::Reboot | Action::Shutdown | Action::LogOut
            if !cfg.allow_power_actions =>
        {
            Some("Power and session actions")
        }
        Action::AskAi(_) if !cfg.allow_ai => Some("Ask AI from launcher"),
        _ => None,
    };
    match disabled {
        Some(what) => Err(format!("{what} is turned off in Settings → Launcher & OS")),
        None => Ok(()),
    }
}

/// Returns the cached installed apps immediately (scanning once synchronously
/// only if startup warming has not finished yet, and refreshing asynchronously
/// when stale).
pub fn installed_apps() -> Arc<Vec<AppEntry>> {
    if let Ok(guard) = index_store().read()
        && let Some(cached) = guard.as_ref()
    {
        if cached.scanned_at.elapsed() >= INDEX_TTL {
            warm_index_async();
        }
        return Arc::clone(&cached.apps);
    }
    let apps = Arc::new(apps::scan_installed_apps());
    if let Ok(mut guard) = index_store().write() {
        *guard = Some(CachedIndex {
            apps: Arc::clone(&apps),
            scanned_at: Instant::now(),
        });
    }
    apps
}

/// Executes an OS/app action (all variants except `RunTool` and `AskAi`, which
/// are dispatched by the engine/UI).
pub fn execute_os_action(action: &Action, apps: &[AppEntry]) -> Result<String, String> {
    match action {
        Action::LaunchApp { app_id, name } => {
            let entry = apps
                .iter()
                .find(|a| a.id == *app_id)
                .ok_or_else(|| format!("Application {name} is no longer available"))?;
            apps::launch_app(entry)
        }
        Action::FocusApp { handle, name } => {
            let dummy = RunningApp {
                handle: *handle,
                title: name.clone(),
                app_name: name.clone(),
                pid: None,
                bundle_path: None,
            };
            apps::focus_running_app(&dummy)
        }
        Action::CloseApp { name, handles } => apps::close_running_apps(name, handles),
        Action::SetVolume(pct) => system::set_volume(*pct),
        Action::AdjustVolume(delta) => system::adjust_volume(*delta),
        Action::Mute => system::set_mute(MuteMode::Mute),
        Action::Unmute => system::set_mute(MuteMode::Unmute),
        Action::ToggleMute => system::set_mute(MuteMode::Toggle),
        Action::LockScreen => system::lock_screen(),
        Action::Sleep => system::sleep(),
        Action::Reboot => system::reboot(),
        Action::Shutdown => system::shutdown(),
        Action::LogOut => system::log_out(),
        Action::RunTool(_) | Action::AddInboxNote(_) | Action::AskAi(_) => {
            Err("Internal error: tool actions are handled by the engine".into())
        }
    }
}

// ------------------------------------------------------------ fuzzy matching

/// Fast pure-Rust fuzzy scorer. Both inputs must already be lowercased.
/// Returns `None` when `query` does not match `text`.
pub fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let query = query.trim();
    if query.is_empty() || text.is_empty() {
        return None;
    }
    if text == query {
        return Some(10_000);
    }
    if text.starts_with(query) {
        let penalty = (text.len().saturating_sub(query.len())).min(500) as i32;
        return Some(7_500 - penalty);
    }
    if let Some(pos) = text.find(query) {
        let at_word = pos == 0
            || text[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_alphanumeric());
        let base = if at_word { 5_500 } else { 3_800 };
        return Some(base - (pos.min(400) as i32) * 3 - (text.len().min(200) as i32));
    }

    // Ordered subsequence matching with consecutive & word-boundary bonuses.
    let q_chars: Vec<char> = query.chars().collect();
    let t_chars: Vec<char> = text.chars().collect();
    let mut qi = 0usize;
    let mut score = 1_200i32;
    let mut prev_match: Option<usize> = None;

    for (ti, &tc) in t_chars.iter().enumerate() {
        if qi < q_chars.len() && tc == q_chars[qi] {
            if let Some(prev) = prev_match {
                if ti == prev + 1 {
                    score += 80;
                } else {
                    score -= ((ti - prev) as i32).min(40) * 6;
                }
            } else {
                score -= (ti as i32).min(60) * 8;
            }
            if ti == 0 || !t_chars[ti - 1].is_alphanumeric() {
                score += 120;
            }
            prev_match = Some(ti);
            qi += 1;
        }
    }
    if qi == q_chars.len() {
        Some(score.max(100))
    } else {
        None
    }
}

/// Scores a query (possibly multi-word) against primary name and secondary metadata.
fn score_candidate(query_lower: &str, name_lower: &str, meta_lower: &str) -> Option<i32> {
    if let Some(s) = fuzzy_score(query_lower, name_lower) {
        return Some(s + 500);
    }
    let words: Vec<&str> = query_lower.split_whitespace().collect();
    if words.len() > 1 {
        let mut total = 0i32;
        for w in &words {
            let best = fuzzy_score(w, name_lower)
                .map(|s| s + 300)
                .or_else(|| fuzzy_score(w, meta_lower).map(|s| s / 2))?;
            total += best;
        }
        return Some(total / words.len() as i32);
    }
    // For short queries (<= 3 chars), require metadata-only matches to start at
    // a word boundary so e.g. "how" does not match inside "slideshow".
    if query_lower.chars().count() <= 3 {
        let word_hit = meta_lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| w.starts_with(query_lower));
        if !word_hit {
            return None;
        }
    }
    fuzzy_score(query_lower, meta_lower).map(|s| s / 2)
}

/// Groups running windows by normalized application name so "Close Firefox"
/// closes all Firefox windows and the launcher doesn't spam duplicate rows.
#[derive(Debug, Clone)]
pub struct RunningGroup {
    pub app_name: String,
    pub app_name_lower: String,
    pub primary_handle: u64,
    pub primary_title: String,
    pub all_handles: Vec<u64>,
    pub titles_lower: String,
    pub bundle_path: Option<PathBuf>,
}

pub fn group_running_apps(running: &[RunningApp]) -> Vec<RunningGroup> {
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, RunningGroup> = HashMap::new();
    for win in running {
        let key = win.app_name.to_lowercase();
        if let Some(group) = map.get_mut(&key) {
            group.all_handles.push(win.handle);
            group.titles_lower.push(' ');
            group.titles_lower.push_str(&win.title.to_lowercase());
            if group.bundle_path.is_none() {
                group.bundle_path.clone_from(&win.bundle_path);
            }
        } else {
            order.push(key.clone());
            map.insert(
                key.clone(),
                RunningGroup {
                    app_name: win.app_name.clone(),
                    app_name_lower: key,
                    primary_handle: win.handle,
                    primary_title: win.title.clone(),
                    all_handles: vec![win.handle],
                    titles_lower: win.title.to_lowercase(),
                    bundle_path: win.bundle_path.clone(),
                },
            );
        }
    }
    order.into_iter().filter_map(|k| map.remove(&k)).collect()
}

fn running_matches_app(group: &RunningGroup, app: &AppEntry) -> bool {
    if let (Some(running_bundle), Some(app_bundle)) =
        (group.bundle_path.as_deref(), app.bundle_path())
        && running_bundle == app_bundle
    {
        return true;
    }
    group.app_name_lower == app.name_lower
        || app
            .wm_class
            .as_ref()
            .is_some_and(|c| c.eq_ignore_ascii_case(&group.app_name))
        || app.id.eq_ignore_ascii_case(&group.app_name)
}

fn icon_for_running_group(group: &RunningGroup, apps: &[AppEntry]) -> Option<PathBuf> {
    if let Some(bundle) = &group.bundle_path {
        return Some(bundle.clone());
    }
    apps.iter()
        .find(|app| running_matches_app(group, app))
        .and_then(|app| app.icon_path.clone())
        .or_else(|| icon_for_running_name(&group.app_name, apps))
}

fn running_subtitle(group: &RunningGroup) -> String {
    let title = group.primary_title.trim();
    if title.is_empty() || title.eq_ignore_ascii_case(&group.app_name) {
        if group.all_handles.len() > 1 {
            format!("{} open windows", group.all_handles.len())
        } else {
            "Switch to open window".into()
        }
    } else {
        truncate_chars(title, 56)
    }
}

// ------------------------------------------------------------ launcher search

/// Built-in system & tool entries indexed for instant search.
fn builtin_system_entries() -> &'static [(Action, &'static str)] {
    static ENTRIES: OnceLock<Vec<(Action, &'static str)>> = OnceLock::new();
    ENTRIES.get_or_init(|| {
        vec![
            (Action::Mute, "mute silence audio sound volume off"),
            (Action::Unmute, "unmute audio sound volume on"),
            (Action::ToggleMute, "toggle mute audio sound volume"),
            (
                Action::AdjustVolume(10),
                "volume up raise increase louder audio",
            ),
            (
                Action::AdjustVolume(-10),
                "volume down lower decrease quieter audio",
            ),
            (Action::LockScreen, "lock screen session secure"),
            (Action::Sleep, "sleep suspend standby power"),
            (Action::Reboot, "reboot restart computer system power"),
            (
                Action::Shutdown,
                "shutdown shut down power off turn off computer",
            ),
            (Action::LogOut, "logout log out sign out session"),
            (
                Action::RunTool(ToolAction::Settings),
                ToolAction::Settings.keywords(),
            ),
            (
                Action::RunTool(ToolAction::Shortcuts),
                ToolAction::Shortcuts.keywords(),
            ),
            (
                Action::RunTool(ToolAction::ScreenshotArea),
                ToolAction::ScreenshotArea.keywords(),
            ),
            (
                Action::RunTool(ToolAction::ScreenshotFull),
                ToolAction::ScreenshotFull.keywords(),
            ),
            (
                Action::RunTool(ToolAction::ReadScreenArea),
                ToolAction::ReadScreenArea.keywords(),
            ),
            (
                Action::RunTool(ToolAction::ReadScreenFull),
                ToolAction::ReadScreenFull.keywords(),
            ),
            (
                Action::RunTool(ToolAction::Polish),
                ToolAction::Polish.keywords(),
            ),
            (
                Action::RunTool(ToolAction::VoiceEdit),
                ToolAction::VoiceEdit.keywords(),
            ),
            (
                Action::RunTool(ToolAction::InboxCapture),
                ToolAction::InboxCapture.keywords(),
            ),
            (
                Action::RunTool(ToolAction::Inbox),
                ToolAction::Inbox.keywords(),
            ),
            (
                Action::RunTool(ToolAction::ReadAloud),
                ToolAction::ReadAloud.keywords(),
            ),
            (
                Action::RunTool(ToolAction::Transcribe),
                ToolAction::Transcribe.keywords(),
            ),
            (
                Action::RunTool(ToolAction::Dictation),
                ToolAction::Dictation.keywords(),
            ),
            (Action::RunTool(ToolAction::Ask), ToolAction::Ask.keywords()),
            (
                Action::RunTool(ToolAction::Translate),
                ToolAction::Translate.keywords(),
            ),
        ]
    })
}

/// Instant search across installed apps, running apps, inline commands, system
/// commands, MyAIBuddy tools, and Ask AI, respecting `cfg`.
pub fn search(
    query: &str,
    apps: &[AppEntry],
    running: &[RunningApp],
    cfg: &LauncherConfig,
) -> Vec<SearchItem> {
    let trimmed = query.trim();
    let groups = group_running_apps(running);

    if trimmed.is_empty() {
        return default_items(&groups, apps, cfg);
    }

    // Quick-capture note prefix (`+ ...` or `note ...`) saves straight into Voice Inbox.
    if let Some(note_text) = trimmed
        .strip_prefix('+')
        .or_else(|| {
            let lower = trimmed.to_lowercase();
            lower.starts_with("note ").then(|| &trimmed[5..])
        })
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return vec![SearchItem {
            action: Action::AddInboxNote(note_text.to_string()),
            secondary: None,
            title: format!("Save to Voice Inbox: {note_text}"),
            subtitle: "Save as a Markdown note without leaving your app".into(),
            score: 1000,
            icon_path: None,
        }];
    }

    // Explicit AI prefix (`? ...` or `ai ...`) jumps straight to Ask AI when enabled.
    if cfg.allow_ai
        && let Some(question) = trimmed
            .strip_prefix('?')
            .or_else(|| {
                let lower = trimmed.to_lowercase();
                lower.starts_with("ai ").then(|| &trimmed[3..])
            })
            .map(str::trim)
            .filter(|q| !q.is_empty())
    {
        return vec![SearchItem {
            action: Action::AskAi(question.to_string()),
            secondary: None,
            title: format!("Ask AI: {question}"),
            subtitle: "Answer inline with your language model".into(),
            icon_path: None,
            score: 20_000,
        }];
    }

    let query_lower = trimmed.to_lowercase();
    let mut items: Vec<SearchItem> = Vec::new();
    let mut seen_titles: HashSet<String> = HashSet::new();

    // 1. Direct command phrasing typed in the bar (e.g. "close firefox", "volume 50%", "lower volume 10").
    if let Some(res) = parse_voice_command_local(trimmed, apps, running, cfg) {
        match res {
            VoiceResolution::Execute(action) | VoiceResolution::Confirm(action) => {
                let title = action.title();
                let subtitle = action.subtitle();
                let icon_path = icon_for_action(&action, apps);
                seen_titles.insert(title.to_lowercase());
                items.push(SearchItem {
                    action,
                    secondary: None,
                    title,
                    subtitle,
                    icon_path,
                    score: 18_000,
                });
            }
            VoiceResolution::Clarify { candidates, .. } => {
                for (idx, action) in candidates.into_iter().enumerate() {
                    let title = action.title();
                    let subtitle = action.subtitle();
                    let icon_path = icon_for_action(&action, apps);
                    if seen_titles.insert(title.to_lowercase()) {
                        items.push(SearchItem {
                            action,
                            secondary: None,
                            title,
                            subtitle,
                            icon_path,
                            score: 17_500 - (idx as i32) * 10,
                        });
                    }
                }
            }
            VoiceResolution::Reject(_) => {}
        }
    }

    // 2. Running applications (Switch primary, Close secondary via Tab when allowed).
    let mut shown_running_indices: Vec<usize> = Vec::new();
    if cfg.allow_apps {
        for (idx, group) in groups.iter().enumerate() {
            let matched_app = apps.iter().find(|app| running_matches_app(group, app));
            let mut meta = group.titles_lower.clone();
            if let Some(app) = matched_app {
                meta.push(' ');
                meta.push_str(&app.name_lower);
                meta.push(' ');
                meta.push_str(&app.meta_lower);
            }
            if let Some(score) = score_candidate(&query_lower, &group.app_name_lower, &meta) {
                let focus = Action::FocusApp {
                    handle: group.primary_handle,
                    name: group.app_name.clone(),
                };
                let close = cfg.allow_close_apps.then(|| Action::CloseApp {
                    name: group.app_name.clone(),
                    handles: group.all_handles.clone(),
                });
                let subtitle = running_subtitle(group);
                let title = group.app_name.clone();
                let icon_path = icon_for_running_group(group, apps);
                seen_titles.insert(title.to_lowercase());
                shown_running_indices.push(idx);
                items.push(SearchItem {
                    action: focus,
                    secondary: close,
                    title,
                    subtitle,
                    icon_path,
                    score: score + 400,
                });
            }
        }
    }

    // 3. Installed desktop applications (skipping apps already shown as Running).
    if cfg.allow_apps {
        for app in apps {
            if shown_running_indices
                .iter()
                .any(|&idx| running_matches_app(&groups[idx], app))
            {
                continue;
            }
            if let Some(score) = score_candidate(&query_lower, &app.name_lower, &app.meta_lower) {
                let secondary = cfg.allow_close_apps.then(|| {
                    groups
                        .iter()
                        .find(|g| running_matches_app(g, app))
                        .map(|g| Action::CloseApp {
                            name: g.app_name.clone(),
                            handles: g.all_handles.clone(),
                        })
                });
                let secondary = secondary.flatten();
                let subtitle = match (&app.generic_name, secondary.is_some()) {
                    (Some(g), true) => format!("{g} · Running"),
                    (Some(g), false) => g.clone(),
                    (None, true) => "Application · Running".into(),
                    (None, false) => "Application".into(),
                };
                items.push(SearchItem {
                    action: Action::LaunchApp {
                        app_id: app.id.clone(),
                        name: app.name.clone(),
                    },
                    secondary,
                    title: app.name.clone(),
                    subtitle,
                    icon_path: app.icon_path.clone(),
                    score,
                });
            }
        }
    }

    // 4. Built-in OS commands & MyAIBuddy tools (filtered by capability switches).
    let step = cfg.volume_step.clamp(1, 50) as i8;
    let query_chars = query_lower.chars().count();
    for (base_action, kw) in builtin_system_entries() {
        let action = match base_action {
            Action::AdjustVolume(d) if *d > 0 => Action::AdjustVolume(step),
            Action::AdjustVolume(_) => Action::AdjustVolume(-step),
            other => other.clone(),
        };
        if action_allowed(&action, cfg).is_err() {
            continue;
        }
        // Keep destructive power/session commands out of single-letter searches
        // (such as "d" matching "Shut down computer").
        if action.requires_confirmation() && query_chars < 2 {
            continue;
        }
        let title = action.title();
        let title_lower = title.to_lowercase();
        if seen_titles.contains(&title_lower) {
            continue;
        }
        if let Some(score) = score_candidate(&query_lower, &title_lower, kw) {
            items.push(SearchItem {
                subtitle: action.subtitle(),
                action,
                secondary: None,
                title,
                icon_path: None,
                score: score - 100,
            });
        }
    }

    items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    items.truncate(12);

    // 5. Offer Ask AI as a fallback option when enabled.
    if cfg.allow_ai && trimmed.chars().count() >= 2 {
        let ai_score = if items.is_empty() { 1_000 } else { -1 };
        items.push(SearchItem {
            action: Action::AskAi(trimmed.to_string()),
            secondary: None,
            title: format!("Ask AI: {trimmed}"),
            subtitle: "Ask your configured language model".into(),
            icon_path: None,
            score: ai_score,
        });
    }
    items
}

fn default_items(
    groups: &[RunningGroup],
    apps: &[AppEntry],
    cfg: &LauncherConfig,
) -> Vec<SearchItem> {
    let mut items = Vec::new();
    if cfg.allow_apps {
        for group in groups.iter().take(4) {
            let close = cfg.allow_close_apps.then(|| Action::CloseApp {
                name: group.app_name.clone(),
                handles: group.all_handles.clone(),
            });
            let subtitle = running_subtitle(group);
            items.push(SearchItem {
                action: Action::FocusApp {
                    handle: group.primary_handle,
                    name: group.app_name.clone(),
                },
                secondary: close,
                title: group.app_name.clone(),
                subtitle,
                icon_path: icon_for_running_group(group, apps),
                score: 100,
            });
        }
    }
    for action in [
        Action::ToggleMute,
        Action::LockScreen,
        Action::RunTool(ToolAction::ScreenshotArea),
        Action::RunTool(ToolAction::Settings),
    ] {
        if action_allowed(&action, cfg).is_err() {
            continue;
        }
        items.push(SearchItem {
            title: action.title(),
            subtitle: action.subtitle(),
            action,
            secondary: None,
            icon_path: None,
            score: 50,
        });
    }
    items
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

// ------------------------------------------------------------ local voice command parser

/// Tier-1 deterministic voice & inline command parser (0 ms, zero network).
/// Returns `Some(VoiceResolution)` when the utterance clearly matches a known
/// command pattern; returns `None` when it should fall back to the LLM router.
pub fn parse_voice_command_local(
    raw: &str,
    apps: &[AppEntry],
    running: &[RunningApp],
    cfg: &LauncherConfig,
) -> Option<VoiceResolution> {
    let cleaned = normalize_utterance(raw);
    if cleaned.is_empty() {
        return None;
    }

    // 1. Volume & Mute commands
    if let Some(vol_action) = parse_volume_command(&cleaned, cfg.volume_step) {
        return Some(match action_allowed(&vol_action, cfg) {
            Ok(()) => VoiceResolution::Execute(vol_action),
            Err(reason) => VoiceResolution::Reject(reason),
        });
    }

    // 2. System power / session commands (guarded ones ALWAYS return Confirm)
    if let Some(sys_action) = parse_system_command(&cleaned) {
        return Some(match action_allowed(&sys_action, cfg) {
            Err(reason) => VoiceResolution::Reject(reason),
            Ok(()) if sys_action.requires_confirmation() => VoiceResolution::Confirm(sys_action),
            Ok(()) => VoiceResolution::Execute(sys_action),
        });
    }

    // 3. Built-in MyAIBuddy tool triggers
    if let Some(tool) = parse_tool_command(&cleaned) {
        return Some(VoiceResolution::Execute(Action::RunTool(tool)));
    }

    // 4. Close / Quit running app
    if let Some(target) = strip_any_prefix(
        &cleaned,
        &[
            "close ",
            "quit ",
            "exit ",
            "stop ",
            "kill ",
            "shut down ",
            "terminate ",
        ],
    ) {
        let target = strip_leading_article(target);
        if !target.is_empty() {
            if !cfg.allow_close_apps {
                return Some(VoiceResolution::Reject(
                    "Closing running apps is turned off in Settings → Launcher & OS".into(),
                ));
            }
            return resolve_close_target(target, apps, running);
        }
    }

    // 5. Switch to / Focus running app
    if let Some(target) = strip_any_prefix(
        &cleaned,
        &["switch to ", "focus ", "bring up ", "show ", "go to "],
    ) {
        let target = strip_leading_article(target);
        if !target.is_empty() {
            if !cfg.allow_apps {
                return Some(VoiceResolution::Reject(
                    "Launching and switching apps is turned off in Settings → Launcher & OS".into(),
                ));
            }
            return resolve_focus_target(target, running);
        }
    }

    // 6. Launch / Start / Open installed app
    if let Some(target) = strip_any_prefix(&cleaned, &["open ", "start ", "launch ", "run "]) {
        let target = strip_leading_article(target);
        if !target.is_empty() {
            if !cfg.allow_apps {
                return Some(VoiceResolution::Reject(
                    "Launching and switching apps is turned off in Settings → Launcher & OS".into(),
                ));
            }
            return resolve_launch_target(target, apps);
        }
    }

    None
}

fn normalize_utterance(raw: &str) -> String {
    let mut s: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() || matches!(c, '%' | '+' | '-') {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");

    // Strip common conversational lead-ins repeatedly (bounded).
    let lead_ins = [
        "hey buddy ",
        "ok buddy ",
        "okay buddy ",
        "my ai buddy ",
        "please ",
        "can you ",
        "could you ",
        "would you ",
        "i would like to ",
        "i want to ",
        "i need to ",
        "go ahead and ",
    ];
    for _ in 0..4 {
        let mut changed = false;
        for prefix in lead_ins {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim().to_string();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if let Some(rest) = s.strip_suffix(" please") {
        s = rest.trim().to_string();
    }
    s
}

fn strip_any_prefix<'a>(s: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    for p in prefixes {
        if let Some(rest) = s.strip_prefix(p) {
            return Some(rest.trim());
        }
    }
    None
}

fn strip_leading_article(s: &str) -> &str {
    s.strip_prefix("the ")
        .or_else(|| s.strip_prefix("my "))
        .or_else(|| s.strip_prefix("app "))
        .or_else(|| s.strip_prefix("application "))
        .unwrap_or(s)
        .trim()
}

fn parse_volume_command(s: &str, default_step: u8) -> Option<Action> {
    let default_step = default_step.clamp(1, 50);
    match s {
        "mute" | "mute audio" | "mute sound" | "mute volume" | "mute the volume"
        | "mute the sound" | "mute the audio" | "silence" | "volume off" => {
            return Some(Action::Mute);
        }
        "unmute" | "unmute audio" | "unmute sound" | "unmute volume" | "unmute the volume"
        | "unmute the sound" | "unmute the audio" | "volume on" => {
            return Some(Action::Unmute);
        }
        "toggle mute" | "toggle sound" | "toggle audio" => {
            return Some(Action::ToggleMute);
        }
        _ => {}
    }

    let mentions_volume =
        s.contains("volume") || s.starts_with("vol ") || s == "louder" || s == "quieter";
    if !mentions_volume {
        return None;
    }

    // Relative raise / lower: "lower volume by 10%", "turn down volume 15", "volume +10", "volume -20"
    let is_lower = s.contains("lower")
        || s.contains("decrease")
        || s.contains("reduce")
        || s.contains("turn down")
        || s.contains("volume down")
        || s.contains("vol down")
        || s.contains("quieter")
        || s.contains("volume -")
        || s.contains("vol -");
    let is_raise = s.contains("raise")
        || s.contains("increase")
        || s.contains("boost")
        || s.contains("turn up")
        || s.contains("volume up")
        || s.contains("vol up")
        || s.contains("louder")
        || s.contains("volume +")
        || s.contains("vol +");

    if is_lower && !is_raise {
        let step = extract_percentage(s).unwrap_or(default_step).clamp(1, 100) as i8;
        return Some(Action::AdjustVolume(-step));
    }
    if is_raise && !is_lower {
        let step = extract_percentage(s).unwrap_or(default_step).clamp(1, 100) as i8;
        return Some(Action::AdjustVolume(step));
    }

    // Absolute set: "set volume to 50%", "volume 50", "vol 75%", "volume max", "volume half"
    if s.contains("max") || s.contains("full") {
        return Some(Action::SetVolume(100));
    }
    if s.contains("half") {
        return Some(Action::SetVolume(50));
    }
    if let Some(pct) = extract_percentage(s) {
        return Some(Action::SetVolume(pct.min(100)));
    }
    None
}

/// Extracts a 0..=100 number from digits (`50`, `50%`, `+10`, `-15`) or common
/// spoken English number words (`fifty`, `twenty five`, `ten`, `zero`, `hundred`).
fn extract_percentage(s: &str) -> Option<u8> {
    // Pass 1: numeric token
    for tok in s.split_whitespace() {
        let cleaned = tok.trim_matches(|c: char| matches!(c, '%' | '+' | '-' | '.'));
        if !cleaned.is_empty()
            && cleaned.chars().all(|c| c.is_ascii_digit())
            && let Ok(n) = cleaned.parse::<u16>()
        {
            return Some(n.min(100) as u8);
        }
    }
    // Pass 2: spoken English number words (0..=100)
    let words: Vec<&str> = s.split_whitespace().collect();
    for i in 0..words.len() {
        if words[i] == "hundred" {
            return Some(100);
        }
        if let Some(tens) = parse_tens_word(words[i]) {
            let ones = words
                .get(i + 1)
                .and_then(|w| parse_ones_word(w))
                .unwrap_or(0);
            return Some((tens + ones).min(100));
        }
        if let Some(val) = parse_small_number_word(words[i]) {
            if words.get(i + 1) == Some(&"hundred") && val == 1 {
                return Some(100);
            }
            return Some(val);
        }
    }
    None
}

fn parse_tens_word(w: &str) -> Option<u8> {
    Some(match w {
        "twenty" => 20,
        "thirty" => 30,
        "forty" | "fourty" => 40,
        "fifty" => 50,
        "sixty" => 60,
        "seventy" => 70,
        "eighty" => 80,
        "ninety" => 90,
        _ => return None,
    })
}

fn parse_ones_word(w: &str) -> Option<u8> {
    Some(match w {
        "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        _ => return None,
    })
}

fn parse_small_number_word(w: &str) -> Option<u8> {
    parse_ones_word(w).or(Some(match w {
        "zero" => 0,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "thirteen" => 13,
        "fourteen" => 14,
        "fifteen" => 15,
        "sixteen" => 16,
        "seventeen" => 17,
        "eighteen" => 18,
        "nineteen" => 19,
        _ => return None,
    }))
}

fn parse_system_command(s: &str) -> Option<Action> {
    match s {
        "lock" | "lock screen" | "lock the screen" | "lock computer" | "lock my computer" => {
            Some(Action::LockScreen)
        }
        "sleep"
        | "suspend"
        | "go to sleep"
        | "put computer to sleep"
        | "put the computer to sleep"
        | "suspend computer" => Some(Action::Sleep),
        "reboot"
        | "restart"
        | "reboot computer"
        | "restart computer"
        | "reboot the computer"
        | "restart the computer"
        | "restart system" => Some(Action::Reboot),
        "shutdown"
        | "shut down"
        | "power off"
        | "turn off"
        | "shutdown computer"
        | "shut down computer"
        | "shut down the computer"
        | "power off computer"
        | "turn off the computer" => Some(Action::Shutdown),
        "logout" | "log out" | "sign out" | "log out of session" => Some(Action::LogOut),
        _ => None,
    }
}

fn parse_tool_command(s: &str) -> Option<ToolAction> {
    match s {
        "screenshot" | "take a screenshot" | "take screenshot" | "screenshot area" => {
            Some(ToolAction::ScreenshotArea)
        }
        "full screenshot" | "full screen screenshot" | "take a full screenshot" => {
            Some(ToolAction::ScreenshotFull)
        }
        "read aloud" | "read selection" | "read clipboard" => Some(ToolAction::ReadAloud),
        "transcribe" | "open transcribe" | "transcribe audio" => Some(ToolAction::Transcribe),
        "open settings" | "settings" | "my ai buddy settings" => Some(ToolAction::Settings),
        "shortcuts" | "open shortcuts" | "show shortcuts" | "hotkeys" | "show hotkeys"
        | "cheat sheet" | "keyboard shortcuts" => Some(ToolAction::Shortcuts),
        _ => None,
    }
}

fn resolve_launch_target(target: &str, apps: &[AppEntry]) -> Option<VoiceResolution> {
    let mut matches: Vec<(&AppEntry, i32)> = apps
        .iter()
        .filter_map(|app| {
            let score = score_candidate(target, &app.name_lower, &app.meta_lower)?;
            (score >= 3_000).then_some((app, score))
        })
        .collect();
    matches.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));

    let (best, best_score) = *matches.first()?;
    let second_score = matches.get(1).map(|m| m.1).unwrap_or(0);

    // Exact match or clear winner -> execute immediately.
    if best.name_lower == target
        || best.id.eq_ignore_ascii_case(target)
        || (best_score >= 5_000 && best_score - second_score >= 800)
        || matches.len() == 1
    {
        return Some(VoiceResolution::Execute(Action::LaunchApp {
            app_id: best.id.clone(),
            name: best.name.clone(),
        }));
    }

    // Multiple close matches -> ask for clarification in the launcher.
    let candidates: Vec<Action> = matches
        .into_iter()
        .take(5)
        .filter(|(_, s)| *s >= best_score - 1_200)
        .map(|(app, _)| Action::LaunchApp {
            app_id: app.id.clone(),
            name: app.name.clone(),
        })
        .collect();
    if candidates.len() <= 1 {
        return candidates.into_iter().next().map(VoiceResolution::Execute);
    }
    Some(VoiceResolution::Clarify {
        question: format!("Which app should I start for \"{target}\"?"),
        candidates,
    })
}

fn resolve_close_target(
    target: &str,
    apps: &[AppEntry],
    running: &[RunningApp],
) -> Option<VoiceResolution> {
    let groups = group_running_apps(running);
    let mut matches: Vec<(&RunningGroup, i32)> = groups
        .iter()
        .filter_map(|g| {
            let score = score_candidate(target, &g.app_name_lower, &g.titles_lower)?;
            (score >= 3_000).then_some((g, score))
        })
        .collect();
    matches.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.app_name.cmp(&b.0.app_name)));

    if matches.is_empty() {
        // Check if it's an installed app that simply isn't open right now.
        if let Some(app) = apps.iter().find(|a| {
            score_candidate(target, &a.name_lower, &a.meta_lower).is_some_and(|s| s >= 5_000)
        }) {
            return Some(VoiceResolution::Reject(format!(
                "{} is not currently running",
                app.name
            )));
        }
        return None;
    }

    let (best, best_score) = matches[0];
    let second_score = matches.get(1).map(|m| m.1).unwrap_or(0);
    if best.app_name_lower == target
        || (best_score >= 5_000 && best_score - second_score >= 800)
        || matches.len() == 1
    {
        return Some(VoiceResolution::Execute(Action::CloseApp {
            name: best.app_name.clone(),
            handles: best.all_handles.clone(),
        }));
    }

    let candidates: Vec<Action> = matches
        .into_iter()
        .take(5)
        .filter(|(_, s)| *s >= best_score - 1_200)
        .map(|(g, _)| Action::CloseApp {
            name: g.app_name.clone(),
            handles: g.all_handles.clone(),
        })
        .collect();
    Some(VoiceResolution::Clarify {
        question: format!("Which running app should I close for \"{target}\"?"),
        candidates,
    })
}

fn resolve_focus_target(target: &str, running: &[RunningApp]) -> Option<VoiceResolution> {
    let groups = group_running_apps(running);
    let mut matches: Vec<(&RunningGroup, i32)> = groups
        .iter()
        .filter_map(|g| {
            let score = score_candidate(target, &g.app_name_lower, &g.titles_lower)?;
            (score >= 3_000).then_some((g, score))
        })
        .collect();
    matches.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.app_name.cmp(&b.0.app_name)));

    let (best, best_score) = *matches.first()?;
    let second_score = matches.get(1).map(|m| m.1).unwrap_or(0);
    if best.app_name_lower == target
        || (best_score >= 5_000 && best_score - second_score >= 800)
        || matches.len() == 1
    {
        return Some(VoiceResolution::Execute(Action::FocusApp {
            handle: best.primary_handle,
            name: best.app_name.clone(),
        }));
    }

    let candidates: Vec<Action> = matches
        .into_iter()
        .take(5)
        .filter(|(_, s)| *s >= best_score - 1_200)
        .map(|(g, _)| Action::FocusApp {
            handle: g.primary_handle,
            name: g.app_name.clone(),
        })
        .collect();
    Some(VoiceResolution::Clarify {
        question: format!("Which window should I switch to for \"{target}\"?"),
        candidates,
    })
}

// ------------------------------------------------------------ safe LLM router schema & validator

/// Builds compact, bounded context lists of installed and running apps for the
/// LLM intent router prompt so requests stay fast and never exceed token limits.
pub fn llm_context_lists(
    utterance: &str,
    apps: &[AppEntry],
    running: &[RunningApp],
) -> (Vec<(String, String)>, Vec<String>) {
    let query_lower = utterance.to_lowercase();
    let words: Vec<&str> = query_lower
        .split_whitespace()
        .filter(|w| w.len() >= 2)
        .collect();

    // Rank apps by relevance to words in the utterance, keeping up to 40 apps.
    let mut scored: Vec<(&AppEntry, i32)> = apps
        .iter()
        .map(|app| {
            let mut best =
                score_candidate(&query_lower, &app.name_lower, &app.meta_lower).unwrap_or(0);
            for w in &words {
                if let Some(s) = score_candidate(w, &app.name_lower, &app.meta_lower) {
                    best = best.max(s);
                }
            }
            (app, best)
        })
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));

    let app_list: Vec<(String, String)> = scored
        .into_iter()
        .take(40)
        .map(|(a, _)| (a.id.clone(), a.name.clone()))
        .collect();

    let running_list: Vec<String> = group_running_apps(running)
        .into_iter()
        .take(25)
        .map(|g| g.app_name)
        .collect();

    (app_list, running_list)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LlmRouterReply {
    status: String,
    #[serde(default)]
    action: Option<LlmActionSpec>,
    #[serde(default)]
    candidates: Vec<LlmActionSpec>,
    #[serde(default)]
    question: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum LlmActionSpec {
    LaunchApp { app_id: String },
    CloseApp { target: String },
    FocusApp { target: String },
    SetVolume { percent: i32 },
    AdjustVolume { delta: i32 },
    Mute {},
    Unmute {},
    ToggleMute {},
    LockScreen {},
    Sleep {},
    Reboot {},
    Shutdown {},
    LogOut {},
    OpenSettings {},
    ScreenshotArea {},
    ScreenshotFull {},
    ReadAloud {},
    Transcribe {},
}

/// Strictly validates an LLM JSON reply against the closed [`Action`] allowlist
/// and the live installed/running app indices.
///
/// Security guarantees:
/// - Rejects unknown JSON fields, unknown action types, and arbitrary app IDs.
/// - Clamps numeric volume inputs and rejects out-of-range garbage.
/// - Unconditionally routes guarded OS commands (`Shutdown`, `Reboot`, `Sleep`,
///   `LogOut`) to [`VoiceResolution::Confirm`], even if the model asked to execute.
pub fn parse_llm_command_response(
    raw: &str,
    apps: &[AppEntry],
    running: &[RunningApp],
    cfg: &LauncherConfig,
) -> VoiceResolution {
    let json_str = extract_json_object(raw).unwrap_or(raw.trim());
    let parsed: LlmRouterReply = match serde_json::from_str(json_str) {
        Ok(reply) => reply,
        Err(_) => {
            return VoiceResolution::Reject("Could not understand that command safely".into());
        }
    };

    let groups = group_running_apps(running);
    match parsed.status.as_str() {
        "execute" => {
            let Some(spec) = parsed.action else {
                return VoiceResolution::Reject("No matching command found".into());
            };
            match validate_llm_action(spec, apps, &groups)
                .and_then(|action| action_allowed(&action, cfg).map(|()| action))
            {
                Ok(action) => {
                    if action.requires_confirmation() {
                        VoiceResolution::Confirm(action)
                    } else {
                        VoiceResolution::Execute(action)
                    }
                }
                Err(reason) => VoiceResolution::Reject(reason),
            }
        }
        "clarify" => {
            let mut valid = Vec::new();
            for spec in parsed.candidates.into_iter().take(6) {
                if let Ok(action) = validate_llm_action(spec, apps, &groups)
                    && action_allowed(&action, cfg).is_ok()
                    && !valid.contains(&action)
                {
                    valid.push(action);
                }
            }
            if valid.is_empty() {
                let reason = sanitize_short_text(
                    parsed
                        .question
                        .as_deref()
                        .unwrap_or("Could not match that to an available command"),
                );
                return VoiceResolution::Reject(reason);
            }
            let question = sanitize_short_text(
                parsed
                    .question
                    .as_deref()
                    .unwrap_or("Which action did you mean?"),
            );
            VoiceResolution::Clarify {
                question,
                candidates: valid,
            }
        }
        "reject" => {
            let reason = sanitize_short_text(
                parsed
                    .reason
                    .as_deref()
                    .unwrap_or("That command is not supported"),
            );
            VoiceResolution::Reject(reason)
        }
        _ => VoiceResolution::Reject("Could not understand that command safely".into()),
    }
}

fn validate_llm_action(
    spec: LlmActionSpec,
    apps: &[AppEntry],
    groups: &[RunningGroup],
) -> Result<Action, String> {
    match spec {
        LlmActionSpec::LaunchApp { app_id } => {
            let id_trim = app_id.trim();
            // Strict lookup against the trusted local app index only.
            let app = apps
                .iter()
                .find(|a| a.id == id_trim || a.name.eq_ignore_ascii_case(id_trim))
                .ok_or_else(|| "That application is not installed".to_string())?;
            Ok(Action::LaunchApp {
                app_id: app.id.clone(),
                name: app.name.clone(),
            })
        }
        LlmActionSpec::CloseApp { target } => {
            let t = target.trim().to_lowercase();
            let group = groups
                .iter()
                .find(|g| g.app_name_lower == t)
                .or_else(|| {
                    groups
                        .iter()
                        .find(|g| g.app_name_lower.contains(&t) && !t.is_empty())
                })
                .ok_or_else(|| "That application is not currently running".to_string())?;
            Ok(Action::CloseApp {
                name: group.app_name.clone(),
                handles: group.all_handles.clone(),
            })
        }
        LlmActionSpec::FocusApp { target } => {
            let t = target.trim().to_lowercase();
            let group = groups
                .iter()
                .find(|g| g.app_name_lower == t)
                .or_else(|| {
                    groups
                        .iter()
                        .find(|g| g.app_name_lower.contains(&t) && !t.is_empty())
                })
                .ok_or_else(|| "That application is not currently running".to_string())?;
            Ok(Action::FocusApp {
                handle: group.primary_handle,
                name: group.app_name.clone(),
            })
        }
        LlmActionSpec::SetVolume { percent } => {
            if !(0..=100).contains(&percent) {
                return Err("Volume must be between 0% and 100%".into());
            }
            Ok(Action::SetVolume(percent as u8))
        }
        LlmActionSpec::AdjustVolume { delta } => {
            if !(-100..=100).contains(&delta) || delta == 0 {
                return Err("Volume change must be between -100% and 100%".into());
            }
            Ok(Action::AdjustVolume(delta as i8))
        }
        LlmActionSpec::Mute {} => Ok(Action::Mute),
        LlmActionSpec::Unmute {} => Ok(Action::Unmute),
        LlmActionSpec::ToggleMute {} => Ok(Action::ToggleMute),
        LlmActionSpec::LockScreen {} => Ok(Action::LockScreen),
        LlmActionSpec::Sleep {} => Ok(Action::Sleep),
        LlmActionSpec::Reboot {} => Ok(Action::Reboot),
        LlmActionSpec::Shutdown {} => Ok(Action::Shutdown),
        LlmActionSpec::LogOut {} => Ok(Action::LogOut),
        LlmActionSpec::OpenSettings {} => Ok(Action::RunTool(ToolAction::Settings)),
        LlmActionSpec::ScreenshotArea {} => Ok(Action::RunTool(ToolAction::ScreenshotArea)),
        LlmActionSpec::ScreenshotFull {} => Ok(Action::RunTool(ToolAction::ScreenshotFull)),
        LlmActionSpec::ReadAloud {} => Ok(Action::RunTool(ToolAction::ReadAloud)),
        LlmActionSpec::Transcribe {} => Ok(Action::RunTool(ToolAction::Transcribe)),
    }
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (end >= start).then_some(&trimmed[start..=end])
}

fn sanitize_short_text(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&cleaned, 140)
}

#[cfg(test)]
mod tests {
    use super::*;
    use apps::LaunchTarget;

    fn sample_apps() -> Vec<AppEntry> {
        vec![
            AppEntry::new(
                "firefox".into(),
                "Firefox".into(),
                Some("Web Browser".into()),
                vec!["browser".into(), "internet".into()],
                Some("firefox".into()),
                LaunchTarget::DesktopExec {
                    program: "firefox".into(),
                    args: vec![],
                    terminal: false,
                    workdir: None,
                },
            ),
            AppEntry::new(
                "code".into(),
                "Visual Studio Code".into(),
                Some("Code Editor".into()),
                vec!["vscode".into(), "ide".into()],
                Some("Code".into()),
                LaunchTarget::DesktopExec {
                    program: "code".into(),
                    args: vec![],
                    terminal: false,
                    workdir: None,
                },
            ),
            AppEntry::new(
                "libreoffice-calc".into(),
                "LibreOffice Calc".into(),
                Some("Spreadsheet".into()),
                vec!["excel".into()],
                None,
                LaunchTarget::DesktopExec {
                    program: "libreoffice".into(),
                    args: vec!["--calc".into()],
                    terminal: false,
                    workdir: None,
                },
            ),
            AppEntry::new(
                "libreoffice-writer".into(),
                "LibreOffice Writer".into(),
                Some("Word Processor".into()),
                vec!["word".into()],
                None,
                LaunchTarget::DesktopExec {
                    program: "libreoffice".into(),
                    args: vec!["--writer".into()],
                    terminal: false,
                    workdir: None,
                },
            ),
        ]
    }

    fn sample_running() -> Vec<RunningApp> {
        vec![
            RunningApp {
                handle: 101,
                title: "MyAIBuddy - Firefox".into(),
                app_name: "Firefox".into(),
                pid: Some(1234),
                bundle_path: None,
            },
            RunningApp {
                handle: 102,
                title: "Docs - Firefox".into(),
                app_name: "Firefox".into(),
                pid: Some(1234),
                bundle_path: None,
            },
        ]
    }

    #[test]
    fn voice_parser_starts_and_closes_apps_immediately_when_clear() {
        let apps = sample_apps();
        let running = sample_running();
        let cfg = LauncherConfig::default();

        assert_eq!(
            parse_voice_command_local("Please start Firefox.", &apps, &running, &cfg),
            Some(VoiceResolution::Execute(Action::LaunchApp {
                app_id: "firefox".into(),
                name: "Firefox".into(),
            }))
        );

        assert_eq!(
            parse_voice_command_local("close firefox", &apps, &running, &cfg),
            Some(VoiceResolution::Execute(Action::CloseApp {
                name: "Firefox".into(),
                handles: vec![101, 102],
            }))
        );

        // Installed app that is not running reports cleanly instead of failing silently.
        assert_eq!(
            parse_voice_command_local("close visual studio code", &apps, &running, &cfg),
            Some(VoiceResolution::Reject(
                "Visual Studio Code is not currently running".into()
            ))
        );
    }

    #[test]
    fn voice_parser_clarifies_ambiguous_app_names() {
        let apps = sample_apps();
        let cfg = LauncherConfig::default();
        let res = parse_voice_command_local("open libreoffice", &apps, &[], &cfg);
        match res {
            Some(VoiceResolution::Clarify { candidates, .. }) => {
                assert_eq!(candidates.len(), 2);
            }
            other => panic!("expected clarification, got {other:?}"),
        }
    }

    #[test]
    fn voice_parser_handles_volume_and_mute_commands() {
        let cfg = LauncherConfig::default();
        assert_eq!(
            parse_voice_command_local("set volume to 50%", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::SetVolume(50)))
        );
        assert_eq!(
            parse_voice_command_local("set the volume to fifty percent", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::SetVolume(50)))
        );
        assert_eq!(
            parse_voice_command_local("lower volume by 10%", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::AdjustVolume(-10)))
        );
        assert_eq!(
            parse_voice_command_local("turn up the volume by fifteen", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::AdjustVolume(15)))
        );
        assert_eq!(
            parse_voice_command_local("turn down the volume", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::AdjustVolume(-10)))
        );
        let custom_step = LauncherConfig {
            volume_step: 5,
            ..LauncherConfig::default()
        };
        assert_eq!(
            parse_voice_command_local("turn down the volume", &[], &[], &custom_step),
            Some(VoiceResolution::Execute(Action::AdjustVolume(-5)))
        );
        assert_eq!(
            parse_voice_command_local("mute", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::Mute))
        );
        assert_eq!(
            parse_voice_command_local("unmute audio", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::Unmute))
        );
    }

    #[test]
    fn dangerous_system_commands_always_require_confirmation() {
        let cfg = LauncherConfig::default();
        for phrase in [
            "shut down",
            "reboot",
            "restart the computer",
            "sleep",
            "log out",
        ] {
            let res = parse_voice_command_local(phrase, &[], &[], &cfg);
            assert!(
                matches!(res, Some(VoiceResolution::Confirm(_))),
                "{phrase} must require confirmation, got {res:?}"
            );
        }
        assert_eq!(
            parse_voice_command_local("lock screen", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::LockScreen))
        );
    }

    #[test]
    fn disabled_os_tools_are_rejected_in_local_parser_llm_router_and_search() {
        let apps = sample_apps();
        let running = sample_running();
        let restricted = LauncherConfig {
            allow_ai: false,
            allow_apps: false,
            allow_close_apps: false,
            allow_volume: false,
            allow_lock_screen: false,
            allow_power_actions: false,
            ..LauncherConfig::default()
        };

        for phrase in [
            "start firefox",
            "close firefox",
            "set volume to 50%",
            "lock screen",
            "reboot",
        ] {
            assert!(
                matches!(
                    parse_voice_command_local(phrase, &apps, &running, &restricted),
                    Some(VoiceResolution::Reject(_))
                ),
                "{phrase} should be rejected when disabled"
            );
        }

        let shutdown_json = r#"{"status":"execute","action":{"type":"shutdown"}}"#;
        assert!(matches!(
            parse_llm_command_response(shutdown_json, &apps, &running, &restricted),
            VoiceResolution::Reject(_)
        ));

        // Search hides disabled items and Ask AI fallback.
        let results = search("reboot", &apps, &running, &restricted);
        assert!(results.is_empty());
    }

    #[test]
    fn llm_validator_enforces_confirmation_and_rejects_arbitrary_commands() {
        let apps = sample_apps();
        let running = sample_running();
        let cfg = LauncherConfig::default();

        // Even if the LLM returns "execute" for shutdown, the Rust boundary forces Confirm.
        let shutdown_json = r#"{"status":"execute","action":{"type":"shutdown"}}"#;
        assert_eq!(
            parse_llm_command_response(shutdown_json, &apps, &running, &cfg),
            VoiceResolution::Confirm(Action::Shutdown)
        );

        // Prompt injection trying to launch an arbitrary binary not in the OS app index is rejected.
        let injected =
            r#"{"status":"execute","action":{"type":"launch_app","app_id":"/bin/sh -c rm -rf /"}}"#;
        assert!(matches!(
            parse_llm_command_response(injected, &apps, &running, &cfg),
            VoiceResolution::Reject(_)
        ));

        // Unknown action type or extra fields are strictly rejected.
        let unknown_type = r#"{"status":"execute","action":{"type":"run_shell","cmd":"id"}}"#;
        assert!(matches!(
            parse_llm_command_response(unknown_type, &apps, &running, &cfg),
            VoiceResolution::Reject(_)
        ));
        let extra_field = r#"{"status":"execute","action":{"type":"mute","extra":"evil"}}"#;
        assert!(matches!(
            parse_llm_command_response(extra_field, &apps, &running, &cfg),
            VoiceResolution::Reject(_)
        ));

        // Out-of-range volume rejected.
        let bad_vol = r#"{"status":"execute","action":{"type":"set_volume","percent":999}}"#;
        assert!(matches!(
            parse_llm_command_response(bad_vol, &apps, &running, &cfg),
            VoiceResolution::Reject(_)
        ));

        // Valid app launch & clarify pass cleanly.
        let ok_launch = r#"```json
{"status":"execute","action":{"type":"launch_app","app_id":"firefox"}}
```"#;
        assert_eq!(
            parse_llm_command_response(ok_launch, &apps, &running, &cfg),
            VoiceResolution::Execute(Action::LaunchApp {
                app_id: "firefox".into(),
                name: "Firefox".into(),
            })
        );
    }

    #[test]
    fn launcher_search_ranks_exact_and_inline_commands_first() {
        let apps = sample_apps();
        let running = sample_running();
        let cfg = LauncherConfig::default();

        let vol = search("volume 40", &apps, &running, &cfg);
        assert_eq!(vol[0].action, Action::SetVolume(40));

        let ff_running = search("ff", &apps, &running, &cfg);
        assert!(
            ff_running
                .iter()
                .any(|i| matches!(&i.action, Action::FocusApp { name, .. } if name == "Firefox"))
        );
        assert!(
            !ff_running.iter().any(
                |i| matches!(&i.action, Action::LaunchApp { app_id, .. } if app_id == "firefox")
            ),
            "running Firefox should not be duplicated as a LaunchApp row"
        );
        let ff_closed = search("ff", &apps, &[], &cfg);
        assert!(
            ff_closed.iter().any(
                |i| matches!(&i.action, Action::LaunchApp { app_id, .. } if app_id == "firefox")
            )
        );

        let ai = search("? how do I rebase in git", &apps, &running, &cfg);
        assert_eq!(ai.len(), 1);
        assert_eq!(ai[0].action, Action::AskAi("how do I rebase in git".into()));

        let plus_note = search("+ buy coffee #errands", &apps, &running, &cfg);
        assert_eq!(plus_note.len(), 1);
        assert_eq!(
            plus_note[0].action,
            Action::AddInboxNote("buy coffee #errands".into())
        );

        let word_note = search("note call Alex tomorrow", &apps, &running, &cfg);
        assert_eq!(word_note.len(), 1);
        assert_eq!(
            word_note[0].action,
            Action::AddInboxNote("call Alex tomorrow".into())
        );
    }

    #[test]
    fn running_macos_bundle_deduplicates_and_resolves_icon_and_clean_subtitle() {
        let bundle = PathBuf::from("/Applications/Docker.app");
        let mut docker = AppEntry::new(
            "docker".into(),
            "Docker".into(),
            None,
            Vec::new(),
            None,
            apps::LaunchTarget::MacBundle {
                path: bundle.clone(),
            },
        );
        docker.icon_path = Some(bundle.clone());
        let apps = vec![docker];
        let running = vec![RunningApp {
            handle: 42,
            title: "Docker Desktop".into(),
            app_name: "Docker Desktop".into(),
            pid: Some(42),
            bundle_path: Some(bundle.clone()),
        }];
        let cfg = LauncherConfig::default();

        let results = search("d", &apps, &running, &cfg);
        let docker_rows: Vec<&SearchItem> = results
            .iter()
            .filter(|i| i.title.to_lowercase().contains("docker"))
            .collect();
        assert_eq!(
            docker_rows.len(),
            1,
            "Docker Desktop and Docker.app should deduplicate into one row"
        );
        assert_eq!(docker_rows[0].title, "Docker Desktop");
        assert_eq!(docker_rows[0].icon_path.as_deref(), Some(bundle.as_path()));
        assert_eq!(docker_rows[0].subtitle, "Switch to open window");
        assert!(
            !results.iter().any(|i| i.action == Action::Shutdown),
            "single-letter 'd' should not surface guarded Shut down computer"
        );

        let shut = search("sh", &apps, &running, &cfg);
        assert!(shut.iter().any(|i| i.action == Action::Shutdown));
    }
}

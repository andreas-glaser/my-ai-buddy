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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::config::LauncherConfig;
use crate::i18n;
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
    SwitchLanguage,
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
            ToolAction::Dictation => i18n::t("launcher.tools.dictation"),
            ToolAction::Ask => i18n::t("launcher.tools.ask"),
            ToolAction::Translate => i18n::t("launcher.tools.translate"),
            ToolAction::SwitchLanguage => i18n::t("launcher.tools.switch_language"),
            ToolAction::Polish => i18n::t("launcher.tools.polish"),
            ToolAction::VoiceEdit => i18n::t("launcher.tools.voice_edit"),
            ToolAction::InboxCapture => i18n::t("launcher.tools.inbox_capture"),
            ToolAction::Inbox => i18n::t("launcher.tools.inbox"),
            ToolAction::ReadScreenArea => i18n::t("launcher.tools.read_screen_area"),
            ToolAction::ReadScreenFull => i18n::t("launcher.tools.read_screen_full"),
            ToolAction::ScreenshotArea => i18n::t("launcher.tools.screenshot_area"),
            ToolAction::ScreenshotFull => i18n::t("launcher.tools.screenshot_full"),
            ToolAction::ReadAloud => i18n::t("common.actions.read_aloud"),
            ToolAction::Transcribe => i18n::t("launcher.tools.transcribe"),
            ToolAction::Settings => i18n::t("common.titles.settings"),
            ToolAction::Shortcuts => i18n::t("launcher.tools.shortcuts"),
        }
    }

    pub fn keywords(self) -> &'static str {
        match self {
            ToolAction::Dictation => {
                "dictate voice typing speech diktat diktieren spracheingabe sprache dictée dicter saisie vocale"
            }
            ToolAction::Ask => {
                "ask question ai voice fragen frage ki sprache demander poser ia voix"
            }
            ToolAction::Translate => {
                "translate language voice übersetzen uebersetzen sprache traduire traduction langue"
            }
            ToolAction::SwitchLanguage => {
                "switch spoken language speak dictation input english german sprache wechseln umschalten gesprochene deutsch englisch changer de langue parlée français anglais allemand"
            }
            ToolAction::Polish => {
                "polish rewrite text edit feinschliff überarbeiten umschreiben text bearbeiten peaufiner reformuler corriger texte"
            }
            ToolAction::VoiceEdit => {
                "voice edit selection rewrite sprachbearbeitung auswahl bearbeiten umschreiben modifier sélection à la voix"
            }
            ToolAction::InboxCapture => {
                "inbox note voice memo capture posteingang notiz sprachnotiz erfassen créer note vocale mémo"
            }
            ToolAction::Inbox => {
                "inbox notes scratchpad tasks triage posteingang sprach-posteingang notizen aufgaben notes vocales tâches"
            }
            ToolAction::ReadScreenArea => {
                "ocr read screen area vision image bildschirm bereich vorlesen lesen bild lire zone écran image"
            }
            ToolAction::ReadScreenFull => {
                "ocr read full screen vision image bildschirm vollbild vorlesen lesen bild lire tout écran image"
            }
            ToolAction::ScreenshotArea => {
                "screenshot capture area snip bildschirmfoto bereich schnappschuss capture d'écran zone"
            }
            ToolAction::ScreenshotFull => {
                "screenshot capture full screen bildschirmfoto vollbild schnappschuss capture d'écran plein écran"
            }
            ToolAction::ReadAloud => {
                "read aloud speak tts voice vorlesen lesen sprache sprachausgabe lire à voix haute lecture"
            }
            ToolAction::Transcribe => {
                "transcribe audio file whisper transkribieren audio datei transcrire transcription fichier"
            }
            ToolAction::Settings => {
                "settings preferences config hotkeys models einstellungen konfiguration tastenkürzel modelle paramètres réglages préférences raccourcis modèles"
            }
            ToolAction::Shortcuts => {
                "shortcuts hotkeys keys cheat sheet help reference tastenkürzel tastenkurzel kürzel übersicht hilfe raccourcis clavier aide aide-mémoire"
            }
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
            Category::Running => i18n::t("launcher.category.running"),
            Category::App => i18n::t("launcher.category.app"),
            Category::System => i18n::t("launcher.category.system"),
            Category::Volume => i18n::t("launcher.category.volume"),
            Category::Tool => i18n::t("common.app_name"),
            Category::Ai => i18n::t("launcher.category.ai"),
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
            Action::FocusApp { name, .. } => {
                i18n::tf("launcher.action.focus_app", &[("name", name)])
            }
            Action::CloseApp { name, .. } => {
                i18n::tf("launcher.action.close_app", &[("name", name)])
            }
            Action::SetVolume(pct) => {
                let pct = pct.to_string();
                i18n::tf("launcher.action.set_volume", &[("percent", &pct)])
            }
            Action::AdjustVolume(delta) if *delta >= 0 => {
                let pct = delta.unsigned_abs().to_string();
                i18n::tf("launcher.action.raise_volume", &[("percent", &pct)])
            }
            Action::AdjustVolume(delta) => {
                let pct = delta.unsigned_abs().to_string();
                i18n::tf("launcher.action.lower_volume", &[("percent", &pct)])
            }
            Action::Mute => i18n::t("launcher.action.mute").into(),
            Action::Unmute => i18n::t("launcher.action.unmute").into(),
            Action::ToggleMute => i18n::t("launcher.action.toggle_mute").into(),
            Action::LockScreen => i18n::t("launcher.action.lock_screen").into(),
            Action::Sleep => i18n::t("launcher.action.sleep").into(),
            Action::Reboot => i18n::t("launcher.action.reboot").into(),
            Action::Shutdown => i18n::t("launcher.action.shutdown").into(),
            Action::LogOut => i18n::t("launcher.action.logout").into(),
            Action::RunTool(tool) => tool.title().into(),
            Action::AddInboxNote(note) => i18n::tf("launcher.action.add_note", &[("note", note)]),
            Action::AskAi(q) => i18n::tf("launcher.action.ask_ai", &[("question", q)]),
        }
    }

    pub fn subtitle(&self) -> String {
        match self {
            Action::LaunchApp { .. } => i18n::t("launcher.action.sub.launch_app").into(),
            Action::FocusApp { .. } => i18n::t("launcher.action.sub.focus_app").into(),
            Action::CloseApp { handles, .. } => i18n::tp(
                "launcher.action.sub.close_app",
                handles.len().max(1) as u64,
                &[],
            ),
            Action::SetVolume(_) | Action::AdjustVolume(_) => {
                i18n::t("launcher.action.sub.volume").into()
            }
            Action::Mute | Action::Unmute | Action::ToggleMute => {
                i18n::t("launcher.action.sub.audio").into()
            }
            Action::LockScreen => i18n::t("launcher.action.sub.lock_screen").into(),
            Action::Sleep => i18n::t("launcher.action.sub.sleep").into(),
            Action::Reboot => i18n::t("launcher.action.sub.reboot").into(),
            Action::Shutdown => i18n::t("launcher.action.sub.shutdown").into(),
            Action::LogOut => i18n::t("launcher.action.sub.logout").into(),
            Action::RunTool(_) => i18n::t("launcher.action.sub.tool").into(),
            Action::AddInboxNote(_) => i18n::t("launcher.action.sub.add_note").into(),
            Action::AskAi(_) => i18n::t("launcher.action.sub.ask_ai").into(),
        }
    }

    pub fn confirm_question(&self) -> String {
        match self {
            Action::Sleep => i18n::t("launcher.confirm.question.sleep").into(),
            Action::Reboot => i18n::t("launcher.confirm.question.reboot").into(),
            Action::Shutdown => i18n::t("launcher.confirm.question.shutdown").into(),
            Action::LogOut => i18n::t("launcher.confirm.question.logout").into(),
            other => format!("{}?", other.title()),
        }
    }

    pub fn confirm_button_label(&self) -> &'static str {
        match self {
            Action::Sleep => i18n::t("launcher.confirm.button.sleep"),
            Action::Reboot => i18n::t("launcher.confirm.button.reboot"),
            Action::Shutdown => i18n::t("launcher.confirm.button.shutdown"),
            Action::LogOut => i18n::t("launcher.confirm.button.logout"),
            _ => i18n::t("common.actions.confirm"),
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

type Waiter = Box<dyn FnOnce() + Send>;

struct CachedIndex {
    apps: Arc<Vec<AppEntry>>,
    scanned_at: Instant,
    fingerprint: apps::DirFingerprint,
}

struct IndexState {
    cached: Option<CachedIndex>,
    generation: u64,
    in_flight: bool,
    rescan_again: bool,
    waiters: Vec<Waiter>,
}

struct IndexStore {
    state: Mutex<IndexState>,
    generation: AtomicU64,
    in_flight: AtomicBool,
}

impl IndexStore {
    fn new() -> Self {
        Self {
            state: Mutex::new(IndexState {
                cached: None,
                generation: 0,
                in_flight: false,
                rescan_again: false,
                waiters: Vec::new(),
            }),
            generation: AtomicU64::new(0),
            in_flight: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, IndexState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn is_indexing(&self) -> bool {
        self.in_flight.load(Ordering::Acquire)
    }

    fn indexed_app_count(&self) -> Option<usize> {
        self.lock().cached.as_ref().map(|c| c.apps.len())
    }

    fn cached_apps(&self) -> (Arc<Vec<AppEntry>>, u64) {
        let guard = self.lock();
        let apps = guard
            .cached
            .as_ref()
            .map(|c| Arc::clone(&c.apps))
            .unwrap_or_else(|| Arc::new(Vec::new()));
        (apps, guard.generation)
    }

    fn store_snapshot(
        &self,
        apps: Arc<Vec<AppEntry>>,
        fingerprint: apps::DirFingerprint,
        finish_if_idle: bool,
    ) -> (bool, Vec<Waiter>) {
        let mut guard = self.lock();
        guard.cached = Some(CachedIndex {
            apps,
            scanned_at: Instant::now(),
            fingerprint,
        });
        guard.generation += 1;
        self.generation.store(guard.generation, Ordering::Release);
        if finish_if_idle {
            let rerun = std::mem::take(&mut guard.rescan_again);
            if rerun {
                (true, Vec::new())
            } else {
                guard.in_flight = false;
                self.in_flight.store(false, Ordering::Release);
                (false, std::mem::take(&mut guard.waiters))
            }
        } else {
            (false, Vec::new())
        }
    }

    fn refresh_if_needed<S, F>(&self, ttl: Duration, scan: S, fingerprint: F) -> Arc<Vec<AppEntry>>
    where
        S: FnOnce() -> Vec<AppEntry>,
        F: FnOnce() -> apps::DirFingerprint,
    {
        // Capture directory mtimes before reading so changes during a scan are caught next time.
        let current_fp = fingerprint();
        {
            let guard = self.lock();
            if let Some(cached) = guard.cached.as_ref()
                && cached.scanned_at.elapsed() < ttl
                && cached.fingerprint == current_fp
            {
                return Arc::clone(&cached.apps);
            }
        }
        let apps = Arc::new(scan());
        let _ = self.store_snapshot(Arc::clone(&apps), current_fp, false);
        apps
    }

    fn begin_rescan(&self, force_rerun: bool, on_done: Waiter) -> bool {
        let mut guard = self.lock();
        guard.waiters.push(on_done);
        if guard.in_flight {
            if force_rerun {
                guard.rescan_again = true;
            }
            false
        } else {
            guard.in_flight = true;
            self.in_flight.store(true, Ordering::Release);
            guard.rescan_again = false;
            true
        }
    }

    fn rescan_async<S, F>(
        &'static self,
        force_rerun: bool,
        on_done: impl FnOnce() + Send + 'static,
        scan: S,
        fingerprint: F,
    ) where
        S: Fn() -> Vec<AppEntry> + Send + 'static,
        F: Fn() -> apps::DirFingerprint + Send + 'static,
    {
        if !self.begin_rescan(force_rerun, Box::new(on_done)) {
            return;
        }
        let spawn = std::thread::Builder::new()
            .name("launcher-index".into())
            .spawn(move || self.run_rescan_worker(scan, fingerprint));
        if spawn.is_err() {
            let waiters = self.finish_aborted_scan();
            notify_waiters(waiters);
        }
    }

    fn run_rescan_worker<S, F>(&self, scan: S, fingerprint: F)
    where
        S: Fn() -> Vec<AppEntry>,
        F: Fn() -> apps::DirFingerprint,
    {
        struct ResetGuard<'a> {
            store: &'a IndexStore,
            active: bool,
        }
        impl Drop for ResetGuard<'_> {
            fn drop(&mut self) {
                if self.active {
                    let waiters = self.store.finish_aborted_scan();
                    notify_waiters(waiters);
                }
            }
        }

        let mut guard = ResetGuard {
            store: self,
            active: true,
        };
        loop {
            let started = Instant::now();
            // Capture directory mtimes before reading so changes during a scan are caught next time.
            let fp_before = fingerprint();
            let apps = Arc::new(scan());
            let count = apps.len();
            let (rerun, waiters) = self.store_snapshot(apps, fp_before, true);
            log::info!("launcher indexed {count} apps in {:?}", started.elapsed());
            if !rerun {
                guard.active = false;
                notify_waiters(waiters);
                break;
            }
        }
    }

    fn finish_aborted_scan(&self) -> Vec<Waiter> {
        let mut guard = self.lock();
        guard.in_flight = false;
        guard.rescan_again = false;
        self.in_flight.store(false, Ordering::Release);
        std::mem::take(&mut guard.waiters)
    }
}

fn notify_waiters(waiters: Vec<Waiter>) {
    for waiter in waiters {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(waiter));
    }
}

fn index_store() -> &'static IndexStore {
    static STORE: OnceLock<IndexStore> = OnceLock::new();
    STORE.get_or_init(IndexStore::new)
}

/// Pre-warms the installed-app index on a background thread at startup so the
/// very first launcher hotkey opens with zero scanning delay.
pub fn warm_index_async() {
    index_store().rescan_async(
        false,
        || {},
        apps::scan_installed_apps,
        apps::app_dirs_fingerprint,
    );
}

/// Rescans installed desktop applications on a background thread and invokes
/// `on_done` when the updated index is stored. Concurrent calls coalesce into
/// one active worker thread (with at most one queued rerun) so callbacks are
/// never dropped and threads never pile up.
pub fn rescan_index_async(on_done: impl FnOnce() + Send + 'static) {
    index_store().rescan_async(
        true,
        on_done,
        apps::scan_installed_apps,
        apps::app_dirs_fingerprint,
    );
}

/// Monotonic generation bumped each time a fresh installed-app index is stored.
pub fn index_generation() -> u64 {
    index_store().generation()
}

/// Returns `true` while a background app scan is currently running.
pub fn is_indexing() -> bool {
    index_store().is_indexing()
}

/// Returns the currently cached app list immediately without touching disk.
pub fn cached_apps() -> (Arc<Vec<AppEntry>>, u64) {
    index_store().cached_apps()
}

/// Number of currently indexed installed applications, or `None` while the
/// initial background scan is still running.
pub fn indexed_app_count() -> Option<usize> {
    index_store().indexed_app_count()
}

fn disabled_error(what_key: &'static str) -> String {
    i18n::tf("launcher.errors.disabled", &[("what", i18n::t(what_key))])
}

/// Checks whether `action` is enabled under the user's Launcher & OS settings.
pub fn action_allowed(action: &Action, cfg: &LauncherConfig) -> Result<(), String> {
    let disabled = match action {
        Action::LaunchApp { .. } | Action::FocusApp { .. } if !cfg.allow_apps => {
            Some("launcher.disabled.apps")
        }
        Action::CloseApp { .. } if !cfg.allow_close_apps => Some("launcher.disabled.close_apps"),
        Action::SetVolume(_)
        | Action::AdjustVolume(_)
        | Action::Mute
        | Action::Unmute
        | Action::ToggleMute
            if !cfg.allow_volume =>
        {
            Some("launcher.disabled.volume")
        }
        Action::LockScreen if !cfg.allow_lock_screen => Some("launcher.disabled.lock_screen"),
        Action::Sleep | Action::Reboot | Action::Shutdown | Action::LogOut
            if !cfg.allow_power_actions =>
        {
            Some("launcher.disabled.power")
        }
        Action::AskAi(_) if !cfg.allow_ai => Some("launcher.disabled.ai"),
        _ => None,
    };
    match disabled {
        Some(what_key) => Err(disabled_error(what_key)),
        None => Ok(()),
    }
}

/// Returns the installed apps, refreshing synchronously if the cache is empty,
/// older than [`INDEX_TTL`], or any watched app directory changed on disk.
/// Call from background worker threads; UI code should use [`cached_apps`]
/// plus [`rescan_index_async`].
pub fn installed_apps() -> Arc<Vec<AppEntry>> {
    index_store().refresh_if_needed(
        INDEX_TTL,
        apps::scan_installed_apps,
        apps::app_dirs_fingerprint,
    )
}

/// Executes an OS/app action (all variants except `RunTool` and `AskAi`, which
/// are dispatched by the engine/UI).
pub fn execute_os_action(action: &Action, apps: &[AppEntry]) -> Result<String, String> {
    match action {
        Action::LaunchApp { app_id, name } => {
            let entry = apps
                .iter()
                .find(|a| a.id == *app_id)
                .ok_or_else(|| i18n::tf("launcher.errors.app_unavailable", &[("name", name)]))?;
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
            Err(i18n::t("launcher.errors.tool_internal").into())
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

/// Scores one query word against secondary metadata. Scattered letters only count
/// within a single word: spread over a whole keyword list they match by accident.
fn meta_score(query: &str, meta_lower: &str) -> Option<i32> {
    let score = if meta_lower.contains(query) {
        fuzzy_score(query, meta_lower)
    } else {
        meta_lower
            .split_whitespace()
            .filter_map(|word| fuzzy_score(query, word))
            .max()
    };
    score.map(|s| s / 2)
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
                .or_else(|| meta_score(w, meta_lower))?;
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
    meta_score(query_lower, meta_lower)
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
        i18n::tp(
            "launcher.running.open_windows",
            group.all_handles.len().max(1) as u64,
            &[],
        )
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
            (
                Action::Mute,
                "mute silence audio sound volume off stumm stummschalten ton aus lautstärke aus lautstaerke aus couper le son muet sourdine",
            ),
            (
                Action::Unmute,
                "unmute audio sound volume on ton an lautstärke an lautstaerke an stummschaltung aufheben rétablir remettre le son",
            ),
            (
                Action::ToggleMute,
                "toggle mute audio sound volume stumm umschalten ton lautstärke lautstaerke couper rétablir le son",
            ),
            (
                Action::AdjustVolume(10),
                "volume up raise increase louder audio lautstärke lautstaerke höher hoeher lauter ton augmenter monter le son plus fort",
            ),
            (
                Action::AdjustVolume(-10),
                "volume down lower decrease quieter audio lautstärke lautstaerke leiser niedriger ton baisser diminuer le son moins fort",
            ),
            (
                Action::LockScreen,
                "lock screen session secure bildschirm sperren sperren sitzung verrouiller écran",
            ),
            (
                Action::Sleep,
                "sleep suspend standby power ruhezustand energie sparen standby mettre en veille",
            ),
            (
                Action::Reboot,
                "reboot restart computer system power neustart neu starten computer system redémarrer ordinateur",
            ),
            (
                Action::Shutdown,
                "shutdown shut down power off turn off computer herunterfahren ausschalten computer éteindre arrêter ordinateur",
            ),
            (
                Action::LogOut,
                "logout log out sign out session abmelden sitzung beenden se déconnecter fermer la session déconnexion",
            ),
            (
                Action::RunTool(ToolAction::Settings),
                ToolAction::Settings.keywords(),
            ),
            (
                Action::RunTool(ToolAction::Shortcuts),
                ToolAction::Shortcuts.keywords(),
            ),
            (
                Action::RunTool(ToolAction::SwitchLanguage),
                ToolAction::SwitchLanguage.keywords(),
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

    // Quick-capture note prefix (`+ ...`, `note ...`, or `notiz ...`) saves straight into Voice Inbox.
    if let Some(note_text) = trimmed
        .strip_prefix('+')
        .or_else(|| strip_ascii_ci_prefix(trimmed, "note "))
        .or_else(|| strip_ascii_ci_prefix(trimmed, "notiz "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return vec![SearchItem {
            action: Action::AddInboxNote(note_text.to_string()),
            secondary: None,
            title: i18n::tf("launcher.action.add_note", &[("note", note_text)]),
            subtitle: i18n::t("launcher.search.note_sub").into(),
            score: 1000,
            icon_path: None,
        }];
    }

    // Explicit AI prefix (`? ...` or `ai ...`) jumps straight to Ask AI when enabled.
    if cfg.allow_ai
        && let Some(question) = trimmed
            .strip_prefix('?')
            .or_else(|| strip_ascii_ci_prefix(trimmed, "ai "))
            .map(str::trim)
            .filter(|q| !q.is_empty())
    {
        return vec![SearchItem {
            action: Action::AskAi(question.to_string()),
            secondary: None,
            title: i18n::tf("launcher.action.ask_ai", &[("question", question)]),
            subtitle: i18n::t("launcher.search.ai_inline_sub").into(),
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
                    (Some(g), true) => i18n::tf("launcher.search.generic_running", &[("name", g)]),
                    (Some(g), false) => g.clone(),
                    (None, true) => i18n::t("launcher.search.app_running").into(),
                    (None, false) => i18n::t("launcher.search.app").into(),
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
            title: i18n::tf("launcher.action.ask_ai", &[("question", trimmed)]),
            subtitle: i18n::t("launcher.search.ai_fallback_sub").into(),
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
            "schließe ",
            "schliesse ",
            "schließ ",
            "beende ",
            "zumachen ",
            "ferme ",
            "fermer ",
            "quitte ",
            "quitter ",
            "arrête ",
            "arrêter ",
        ],
    ) {
        let target = strip_leading_article(target);
        if !target.is_empty() {
            if !cfg.allow_close_apps {
                return Some(VoiceResolution::Reject(disabled_error(
                    "launcher.disabled.close_apps",
                )));
            }
            return resolve_close_target(target, apps, running);
        }
    }

    // 5. Switch to / Focus running app
    if let Some(target) = strip_any_prefix(
        &cleaned,
        &[
            "switch to ",
            "focus ",
            "bring up ",
            "show ",
            "go to ",
            "wechsle zu ",
            "wechsel zu ",
            "zeige ",
            "passe à ",
            "passer à ",
            "bascule vers ",
            "basculer vers ",
            "va sur ",
            "aller sur ",
            "affiche ",
            "afficher ",
            "montre ",
        ],
    ) {
        let target = strip_leading_article(target);
        if !target.is_empty() {
            if !cfg.allow_apps {
                return Some(VoiceResolution::Reject(disabled_error(
                    "launcher.disabled.apps",
                )));
            }
            return resolve_focus_target(target, running);
        }
    }

    // 6. Launch / Start / Open installed app
    if let Some(target) = strip_any_prefix(
        &cleaned,
        &[
            "open ",
            "start ",
            "launch ",
            "run ",
            "öffne ",
            "oeffne ",
            "starte ",
            "ouvre ",
            "ouvrir ",
            "lance ",
            "lancer ",
            "démarre ",
            "démarrer ",
        ],
    ) {
        let target = strip_leading_article(target);
        if !target.is_empty() {
            if !cfg.allow_apps {
                return Some(VoiceResolution::Reject(disabled_error(
                    "launcher.disabled.apps",
                )));
            }
            return resolve_launch_target(target, apps);
        }
    }

    None
}

fn strip_ascii_ci_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

fn normalize_utterance(raw: &str) -> String {
    let mut s = String::with_capacity(raw.len());
    for c in raw.trim().chars() {
        if c.is_alphanumeric() || c.is_whitespace() || matches!(c, '%' | '+' | '-') {
            for lc in c.to_lowercase() {
                s.push(lc);
            }
        } else {
            s.push(' ');
        }
    }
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
        "bitte ",
        "kannst du ",
        "könntest du ",
        "würdest du ",
        "ich möchte ",
        "s il te plaît ",
        "s il vous plaît ",
        "est-ce que tu peux ",
        "peux-tu ",
        "peux tu ",
        "tu peux ",
        "pourrais-tu ",
        "pouvez-vous ",
        "pourriez-vous ",
        "veuillez ",
        "je voudrais ",
        "je veux ",
        "j aimerais ",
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
    let courtesies = [
        " please",
        " bitte",
        " s il te plaît",
        " s il vous plaît",
        " merci",
    ];
    if let Some(rest) = courtesies.iter().find_map(|c| s.strip_suffix(c)) {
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
    // Apostrophes are spaces by now, so the French "l'" is "l ".
    const ARTICLES: &[&str] = &[
        "the ",
        "my ",
        "app ",
        "application ",
        "die ",
        "der ",
        "das ",
        "den ",
        "mein ",
        "meine ",
        "l application ",
        "l appli ",
        "l ",
        "le ",
        "la ",
        "les ",
        "mon ",
        "ma ",
        "mes ",
    ];
    ARTICLES
        .iter()
        .find_map(|article| s.strip_prefix(article))
        .unwrap_or(s)
        .trim()
}

fn parse_volume_command(s: &str, default_step: u8) -> Option<Action> {
    let default_step = default_step.clamp(1, 50);
    match s {
        "mute" | "mute audio" | "mute sound" | "mute volume" | "mute the volume"
        | "mute the sound" | "mute the audio" | "silence" | "volume off" | "stumm"
        | "stummschalten" | "stumm schalten" | "ton aus" | "audio aus" | "lautstärke aus"
        | "lautstaerke aus" | "coupe le son" | "couper le son" | "coupe le volume"
        | "désactive le son" | "muet" | "sourdine" | "mode muet" => {
            return Some(Action::Mute);
        }
        "unmute"
        | "unmute audio"
        | "unmute sound"
        | "unmute volume"
        | "unmute the volume"
        | "unmute the sound"
        | "unmute the audio"
        | "volume on"
        | "ton an"
        | "audio an"
        | "lautstärke an"
        | "lautstaerke an"
        | "stummschaltung aufheben"
        | "nicht stumm"
        | "rétablis le son"
        | "rétablir le son"
        | "remets le son"
        | "remettre le son"
        | "active le son"
        | "réactive le son" => {
            return Some(Action::Unmute);
        }
        "toggle mute"
        | "toggle sound"
        | "toggle audio"
        | "stumm umschalten"
        | "stummschaltung umschalten"
        | "ton umschalten"
        | "couper ou rétablir le son"
        | "bascule le son" => {
            return Some(Action::ToggleMute);
        }
        _ => {}
    }

    // Whole words, so "console songs" does not read as "le son".
    let padded = format!(" {s} ");
    let mentions_volume = s.contains("volume")
        || padded.contains(" le son ")
        || padded.contains(" du son ")
        || s == "plus fort"
        || s == "moins fort"
        || s.starts_with("vol ")
        || s == "louder"
        || s == "quieter"
        || s.contains("lautstärke")
        || s.contains("lautstaerke")
        || s == "lauter"
        || s == "leiser";
    if !mentions_volume {
        return None;
    }

    // A named target wins over the direction: "lower the volume to 30%" sets 30%,
    // while "lower the volume by 30%" takes 30% off.
    if let Some(level) = volume_target(s) {
        return Some(Action::SetVolume(level));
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
        || s.contains("vol -")
        || s.contains("leiser")
        || s.contains("runter")
        || s.contains("niedriger")
        || s.contains("verringern")
        || s.contains("senken")
        || s.contains("lautstärke -")
        || s.contains("lautstaerke -")
        || s.contains("baisse")
        || s.contains("diminue")
        || s.contains("réduis")
        || s.contains("réduire")
        || s.contains("moins fort");
    let is_raise = s.contains("raise")
        || s.contains("increase")
        || s.contains("boost")
        || s.contains("turn up")
        || s.contains("volume up")
        || s.contains("vol up")
        || s.contains("louder")
        || s.contains("volume +")
        || s.contains("vol +")
        || s.contains("lauter")
        || s.contains("höher")
        || s.contains("hoeher")
        || s.contains("erhöhen")
        || s.contains("erhoehen")
        || s.contains("rauf")
        || s.contains("hoch")
        || s.contains("lautstärke +")
        || s.contains("lautstaerke +")
        || s.contains("augmente")
        || s.contains("monte")
        || s.contains("plus fort");

    if is_lower && !is_raise {
        let step = extract_percentage(s).unwrap_or(default_step).clamp(1, 100) as i8;
        return Some(Action::AdjustVolume(-step));
    }
    if is_raise && !is_lower {
        let step = extract_percentage(s).unwrap_or(default_step).clamp(1, 100) as i8;
        return Some(Action::AdjustVolume(step));
    }

    // Absolute set: "volume 50", "vol 75%", "volume max", "volume half"
    volume_level(s).map(Action::SetVolume)
}

/// The level after "to" ("lower the volume to 30%", "auf 30", "à 30 %", "au maximum").
fn volume_target(s: &str) -> Option<u8> {
    let words: Vec<&str> = s.split_whitespace().collect();
    let at = words
        .iter()
        .rposition(|w| matches!(*w, "to" | "auf" | "à" | "au"))?;
    volume_level(&words[at + 1..].join(" "))
}

fn volume_level(s: &str) -> Option<u8> {
    if s.contains("max") || s.contains("full") || s.contains("voll") || s.ends_with("fond") {
        return Some(100);
    }
    if s.contains("half") || s.contains("halb") || s.contains("hälfte") || s.contains("moitié") {
        return Some(50);
    }
    extract_percentage(s)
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
        "lock"
        | "lock screen"
        | "lock the screen"
        | "lock computer"
        | "lock my computer"
        | "bildschirm sperren"
        | "sperre bildschirm"
        | "sperre den bildschirm"
        | "sperren"
        | "computer sperren"
        | "verrouille l écran"
        | "verrouiller l écran"
        | "verrouille l ordinateur"
        | "verrouiller l ordinateur"
        | "verrouille la session"
        | "verrouiller" => Some(Action::LockScreen),
        "sleep"
        | "suspend"
        | "go to sleep"
        | "put computer to sleep"
        | "put the computer to sleep"
        | "suspend computer"
        | "ruhezustand"
        | "in den ruhezustand"
        | "standby"
        | "schlafmodus"
        | "energie sparen"
        | "computer schlafen legen"
        | "veille"
        | "mise en veille"
        | "mets en veille"
        | "mettre en veille"
        | "mets l ordinateur en veille"
        | "mettre l ordinateur en veille" => Some(Action::Sleep),
        "reboot"
        | "restart"
        | "reboot computer"
        | "restart computer"
        | "reboot the computer"
        | "restart the computer"
        | "restart system"
        | "neustart"
        | "neu starten"
        | "computer neu starten"
        | "system neu starten"
        | "redémarre"
        | "redémarrer"
        | "redémarrage"
        | "redémarre l ordinateur"
        | "redémarrer l ordinateur" => Some(Action::Reboot),
        "shutdown"
        | "shut down"
        | "power off"
        | "turn off"
        | "shutdown computer"
        | "shut down computer"
        | "shut down the computer"
        | "power off computer"
        | "turn off the computer"
        | "herunterfahren"
        | "computer herunterfahren"
        | "ausschalten"
        | "computer ausschalten"
        | "runterfahren"
        | "éteindre"
        | "éteins l ordinateur"
        | "éteindre l ordinateur"
        | "arrête l ordinateur"
        | "arrêter l ordinateur" => Some(Action::Shutdown),
        "logout" | "log out" | "sign out" | "log out of session" | "abmelden"
        | "sitzung abmelden" | "ausloggen" | "déconnexion" | "déconnecte-moi"
        | "se déconnecter" | "ferme la session" | "fermer la session" | "ferme ma session" => {
            Some(Action::LogOut)
        }
        _ => None,
    }
}

fn parse_tool_command(s: &str) -> Option<ToolAction> {
    match s {
        "screenshot"
        | "take a screenshot"
        | "take screenshot"
        | "screenshot area"
        | "bildschirmfoto"
        | "bildschirmfoto bereich"
        | "screenshot machen"
        | "capture d écran"
        | "fais une capture d écran"
        | "faire une capture d écran"
        | "prends une capture d écran"
        | "capture d une zone" => Some(ToolAction::ScreenshotArea),
        "full screenshot"
        | "full screen screenshot"
        | "take a full screenshot"
        | "bildschirmfoto vollbild"
        | "ganzer bildschirm screenshot"
        | "capture plein écran"
        | "capture d écran plein écran"
        | "capture tout l écran" => Some(ToolAction::ScreenshotFull),
        "read aloud"
        | "read selection"
        | "read clipboard"
        | "vorlesen"
        | "auswahl vorlesen"
        | "zwischenablage vorlesen"
        | "lis à voix haute"
        | "lire à voix haute"
        | "lis la sélection"
        | "lire la sélection"
        | "lis le presse-papiers" => Some(ToolAction::ReadAloud),
        "switch language"
        | "switch the language"
        | "change language"
        | "next language"
        | "sprache wechseln"
        | "sprache umschalten"
        | "wechsle die sprache"
        | "nächste sprache"
        | "change de langue"
        | "changer de langue"
        | "change la langue"
        | "changer de langue parlée"
        | "langue suivante" => Some(ToolAction::SwitchLanguage),
        "transcribe"
        | "open transcribe"
        | "transcribe audio"
        | "transkribieren"
        | "transkribieren öffnen"
        | "öffne transkribieren"
        | "audio transkribieren"
        | "transcrire"
        | "transcris un fichier audio"
        | "transcrire un fichier audio"
        | "transcription" => Some(ToolAction::Transcribe),
        "open settings"
        | "settings"
        | "my ai buddy settings"
        | "einstellungen"
        | "einstellungen öffnen"
        | "öffne einstellungen"
        | "öffne die einstellungen"
        | "myaibuddy einstellungen"
        | "paramètres"
        | "réglages"
        | "ouvre les paramètres"
        | "ouvrir les paramètres"
        | "ouvre les réglages"
        | "paramètres de myaibuddy" => Some(ToolAction::Settings),
        "shortcuts"
        | "open shortcuts"
        | "show shortcuts"
        | "hotkeys"
        | "show hotkeys"
        | "cheat sheet"
        | "keyboard shortcuts"
        | "tastenkürzel"
        | "tastenkurzel"
        | "tastenkürzel öffnen"
        | "tastenkürzel anzeigen"
        | "öffne tastenkürzel"
        | "kürzel"
        | "raccourcis"
        | "raccourcis clavier"
        | "affiche les raccourcis"
        | "afficher les raccourcis"
        | "ouvre les raccourcis" => Some(ToolAction::Shortcuts),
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
        question: i18n::tf("launcher.clarify.launch", &[("target", target)]),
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
            return Some(VoiceResolution::Reject(i18n::tf(
                "launcher.errors.not_running",
                &[("name", &app.name)],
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
        question: i18n::tf("launcher.clarify.close", &[("target", target)]),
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
        question: i18n::tf("launcher.clarify.focus", &[("target", target)]),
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
            return VoiceResolution::Reject(i18n::t("launcher.errors.llm_parse").into());
        }
    };

    let groups = group_running_apps(running);
    match parsed.status.as_str() {
        "execute" => {
            let Some(spec) = parsed.action else {
                return VoiceResolution::Reject(i18n::t("launcher.errors.llm_no_command").into());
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
                        .unwrap_or_else(|| i18n::t("launcher.errors.llm_no_match")),
                );
                return VoiceResolution::Reject(reason);
            }
            let question = sanitize_short_text(
                parsed
                    .question
                    .as_deref()
                    .unwrap_or_else(|| i18n::t("launcher.clarify.fallback_question")),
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
                    .unwrap_or_else(|| i18n::t("launcher.errors.llm_unsupported")),
            );
            VoiceResolution::Reject(reason)
        }
        _ => VoiceResolution::Reject(i18n::t("launcher.errors.llm_parse").into()),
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
                .ok_or_else(|| i18n::t("launcher.errors.app_not_installed").to_string())?;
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
                .ok_or_else(|| i18n::t("launcher.errors.app_not_running").to_string())?;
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
                .ok_or_else(|| i18n::t("launcher.errors.app_not_running").to_string())?;
            Ok(Action::FocusApp {
                handle: group.primary_handle,
                name: group.app_name.clone(),
            })
        }
        LlmActionSpec::SetVolume { percent } => {
            if !(0..=100).contains(&percent) {
                return Err(i18n::t("launcher.errors.volume_range").into());
            }
            Ok(Action::SetVolume(percent as u8))
        }
        LlmActionSpec::AdjustVolume { delta } => {
            if !(-100..=100).contains(&delta) || delta == 0 {
                return Err(i18n::t("launcher.errors.volume_delta_range").into());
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
    fn french_voice_commands_and_search_keywords_work() {
        let apps = sample_apps();
        let running = sample_running();
        let cfg = LauncherConfig::default();
        let parse = |phrase| parse_voice_command_local(phrase, &apps, &running, &cfg);
        let run = |action| Some(VoiceResolution::Execute(action));
        let tool = |tool| run(Action::RunTool(tool));

        for phrase in [
            "Ouvre Firefox.",
            "Lance l’application Firefox",
            "Peux-tu ouvrir Firefox, s’il te plaît ?",
            "Je voudrais démarrer Firefox",
        ] {
            let launch = Action::LaunchApp {
                app_id: "firefox".into(),
                name: "Firefox".into(),
            };
            assert_eq!(parse(phrase), run(launch), "{phrase}");
        }
        let focus = Action::FocusApp {
            handle: 101,
            name: "Firefox".into(),
        };
        assert_eq!(parse("Passe à Firefox"), run(focus));
        for phrase in ["Ferme Firefox", "Quitter Firefox"] {
            let close = Action::CloseApp {
                name: "Firefox".into(),
                handles: vec![101, 102],
            };
            assert_eq!(parse(phrase), run(close), "{phrase}");
        }

        for (phrase, action) in [
            ("Coupe le son", Action::Mute),
            ("Rétablir le son", Action::Unmute),
            ("Volume à 50 %", Action::SetVolume(50)),
            ("Mets le son à 40", Action::SetVolume(40)),
            ("Mets le volume à fond", Action::SetVolume(100)),
            ("Volume à la moitié", Action::SetVolume(50)),
            ("Baisse le volume de 15 %", Action::AdjustVolume(-15)),
            ("Baisse le volume à 15 %", Action::SetVolume(15)),
            ("Monte le son", Action::AdjustVolume(10)),
            ("Moins fort", Action::AdjustVolume(-10)),
            ("Verrouille l’écran", Action::LockScreen),
        ] {
            assert_eq!(parse(phrase), run(action), "{phrase}");
        }
        for phrase in [
            "Mets l’ordinateur en veille",
            "Redémarrer",
            "Éteins l’ordinateur",
            "Ferme la session",
        ] {
            assert!(
                matches!(parse(phrase), Some(VoiceResolution::Confirm(_))),
                "{phrase} must require confirmation"
            );
        }

        for (phrase, expected) in [
            ("Ouvre les paramètres", ToolAction::Settings),
            ("Raccourcis clavier", ToolAction::Shortcuts),
            ("Fais une capture d’écran", ToolAction::ScreenshotArea),
            ("Capture plein écran", ToolAction::ScreenshotFull),
            ("Lis à voix haute", ToolAction::ReadAloud),
            ("Transcrire", ToolAction::Transcribe),
            ("Change de langue", ToolAction::SwitchLanguage),
        ] {
            assert_eq!(parse(phrase), tool(expected), "{phrase}");
        }

        for (query, expected) in [
            ("paramètres", Action::RunTool(ToolAction::Settings)),
            ("dictée", Action::RunTool(ToolAction::Dictation)),
            ("traduire", Action::RunTool(ToolAction::Translate)),
            ("peaufiner", Action::RunTool(ToolAction::Polish)),
            ("verrouiller", Action::LockScreen),
            ("redémarrer", Action::Reboot),
            ("éteindre", Action::Shutdown),
        ] {
            let items = search(query, &[], &[], &cfg);
            assert!(
                items.iter().any(|item| item.action == expected),
                "{query} must find {expected:?}"
            );
        }
    }

    #[test]
    fn keywords_match_within_a_word_not_across_them() {
        assert!(meta_score("reboot", "read clipboard area photo").is_none());
        assert!(meta_score("scrn", "lock screen").is_some());
        assert!(meta_score("lock scr", "lock screen").is_some());
    }

    #[test]
    fn a_volume_target_is_not_a_step() {
        let cfg = LauncherConfig::default();
        for (phrase, action) in [
            ("lower the volume to 30%", Action::SetVolume(30)),
            ("lower the volume by 30%", Action::AdjustVolume(-30)),
            ("turn the volume up to 60", Action::SetVolume(60)),
            ("raise the volume to max", Action::SetVolume(100)),
            ("Lautstärke auf 30 senken", Action::SetVolume(30)),
            ("Lautstärke um 30 senken", Action::AdjustVolume(-30)),
        ] {
            assert_eq!(
                parse_voice_command_local(phrase, &[], &[], &cfg),
                Some(VoiceResolution::Execute(action)),
                "{phrase}"
            );
        }
        assert_eq!(
            parse_voice_command_local("find console songs 5", &[], &[], &cfg),
            None
        );
    }

    #[test]
    fn german_voice_commands_and_search_keywords_work() {
        let apps = sample_apps();
        let running = sample_running();
        let cfg = LauncherConfig::default();

        // App launch, focus, close (including uppercase umlauts).
        assert_eq!(
            parse_voice_command_local("Öffne Firefox", &apps, &running, &cfg),
            Some(VoiceResolution::Execute(Action::LaunchApp {
                app_id: "firefox".into(),
                name: "Firefox".into(),
            }))
        );
        assert_eq!(
            parse_voice_command_local("Bitte starte Firefox", &apps, &running, &cfg),
            Some(VoiceResolution::Execute(Action::LaunchApp {
                app_id: "firefox".into(),
                name: "Firefox".into(),
            }))
        );
        assert_eq!(
            parse_voice_command_local("Wechsle zu Firefox", &apps, &running, &cfg),
            Some(VoiceResolution::Execute(Action::FocusApp {
                handle: 101,
                name: "Firefox".into(),
            }))
        );
        assert_eq!(
            parse_voice_command_local("Schließe Firefox", &apps, &running, &cfg),
            Some(VoiceResolution::Execute(Action::CloseApp {
                name: "Firefox".into(),
                handles: vec![101, 102],
            }))
        );
        assert_eq!(
            parse_voice_command_local("Beende Firefox", &apps, &running, &cfg),
            Some(VoiceResolution::Execute(Action::CloseApp {
                name: "Firefox".into(),
                handles: vec![101, 102],
            }))
        );

        // Volume & mute.
        assert_eq!(
            parse_voice_command_local("Stumm", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::Mute))
        );
        assert_eq!(
            parse_voice_command_local("Ton aus", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::Mute))
        );
        assert_eq!(
            parse_voice_command_local("Ton an", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::Unmute))
        );
        assert_eq!(
            parse_voice_command_local("Lautstärke 40", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::SetVolume(40)))
        );
        assert_eq!(
            parse_voice_command_local("Lautstärke leiser 15", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::AdjustVolume(-15)))
        );
        assert_eq!(
            parse_voice_command_local("Lautstärke höher", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::AdjustVolume(10)))
        );

        // System actions (guarded ones must still require confirmation).
        assert_eq!(
            parse_voice_command_local("Bildschirm sperren", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::LockScreen))
        );
        for phrase in ["Ruhezustand", "Neustart", "Herunterfahren", "Abmelden"] {
            assert!(
                matches!(
                    parse_voice_command_local(phrase, &[], &[], &cfg),
                    Some(VoiceResolution::Confirm(_))
                ),
                "{phrase} must require confirmation"
            );
        }

        // Built-in tools.
        assert_eq!(
            parse_voice_command_local("Einstellungen", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::RunTool(
                ToolAction::Settings
            )))
        );
        assert_eq!(
            parse_voice_command_local("Tastenkürzel", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::RunTool(
                ToolAction::Shortcuts
            )))
        );
        assert_eq!(
            parse_voice_command_local("Bildschirmfoto", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::RunTool(
                ToolAction::ScreenshotArea
            )))
        );
        assert_eq!(
            parse_voice_command_local("Vorlesen", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::RunTool(
                ToolAction::ReadAloud
            )))
        );
        assert_eq!(
            parse_voice_command_local("Transkribieren", &[], &[], &cfg),
            Some(VoiceResolution::Execute(Action::RunTool(
                ToolAction::Transcribe
            )))
        );

        for phrase in ["Sprache wechseln", "Switch language"] {
            assert_eq!(
                parse_voice_command_local(phrase, &[], &[], &cfg),
                Some(VoiceResolution::Execute(Action::RunTool(
                    ToolAction::SwitchLanguage
                ))),
                "{phrase}"
            );
        }

        // Search inline prefix `notiz ` and German keywords.
        let note = search("notiz Milch kaufen", &apps, &running, &cfg);
        assert_eq!(note.len(), 1);
        assert_eq!(note[0].action, Action::AddInboxNote("Milch kaufen".into()));

        for (query, expected) in [
            ("einstellungen", Action::RunTool(ToolAction::Settings)),
            ("tastenkürzel", Action::RunTool(ToolAction::Shortcuts)),
            (
                "bildschirmfoto",
                Action::RunTool(ToolAction::ScreenshotArea),
            ),
            ("vorlesen", Action::RunTool(ToolAction::ReadAloud)),
            ("transkribieren", Action::RunTool(ToolAction::Transcribe)),
            (
                "sprache wechseln",
                Action::RunTool(ToolAction::SwitchLanguage),
            ),
            ("feinschliff", Action::RunTool(ToolAction::Polish)),
            ("diktat", Action::RunTool(ToolAction::Dictation)),
            ("übersetzen", Action::RunTool(ToolAction::Translate)),
            ("sperren", Action::LockScreen),
            ("neustart", Action::Reboot),
            ("herunterfahren", Action::Shutdown),
            ("abmelden", Action::LogOut),
            ("ruhezustand", Action::Sleep),
            ("stumm", Action::Mute),
        ] {
            let results = search(query, &apps, &running, &cfg);
            assert!(
                results.iter().any(|i| i.action == expected),
                "German search query `{query}` should match {expected:?}"
            );
        }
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

    #[test]
    fn index_store_refreshes_immediately_when_app_dir_fingerprint_changes() {
        use std::sync::atomic::AtomicUsize;
        use std::time::{Duration, UNIX_EPOCH};

        let store = IndexStore::new();
        let scans = AtomicUsize::new(0);
        let dir = PathBuf::from("/Applications");
        let t1 = UNIX_EPOCH + Duration::from_secs(100);
        let t2 = UNIX_EPOCH + Duration::from_secs(200);

        let make_app = |id: &str, name: &str| {
            AppEntry::new(
                id.into(),
                name.into(),
                None,
                Vec::new(),
                None,
                apps::LaunchTarget::MacBundle {
                    path: dir.join(format!("{name}.app")),
                },
            )
        };

        let first = store.refresh_if_needed(
            Duration::from_secs(60),
            || {
                scans.fetch_add(1, Ordering::SeqCst);
                vec![make_app("firefox", "Firefox")]
            },
            || vec![(dir.clone(), Some(t1))],
        );
        assert_eq!(first.len(), 1);
        assert_eq!(scans.load(Ordering::SeqCst), 1);
        assert_eq!(store.generation(), 1);

        // Unchanged fingerprint within TTL reuses cache.
        let cached = store.refresh_if_needed(
            Duration::from_secs(60),
            || {
                scans.fetch_add(1, Ordering::SeqCst);
                vec![]
            },
            || vec![(dir.clone(), Some(t1))],
        );
        assert_eq!(cached.len(), 1);
        assert_eq!(scans.load(Ordering::SeqCst), 1);
        assert_eq!(store.generation(), 1);

        // New app changes directory mtime: refreshes immediately even within 60s TTL.
        let updated = store.refresh_if_needed(
            Duration::from_secs(60),
            || {
                scans.fetch_add(1, Ordering::SeqCst);
                vec![
                    make_app("brave-browser", "Brave Browser"),
                    make_app("firefox", "Firefox"),
                ]
            },
            || vec![(dir.clone(), Some(t2))],
        );
        assert_eq!(updated.len(), 2);
        assert_eq!(scans.load(Ordering::SeqCst), 2);
        assert_eq!(store.generation(), 2);
        assert!(updated.iter().any(|a| a.name == "Brave Browser"));
    }

    #[test]
    fn index_store_coalesces_rescans_runs_forced_rerun_and_wakes_outside_lock() {
        use std::sync::atomic::AtomicUsize;

        let store = Arc::new(IndexStore::new());
        let scans = AtomicUsize::new(0);
        let woken = Arc::new(AtomicUsize::new(0));
        let seen_gen = Arc::new(AtomicU64::new(0));
        let seen_indexing = Arc::new(AtomicBool::new(true));

        let s1 = Arc::clone(&store);
        let w1 = Arc::clone(&woken);
        let g1 = Arc::clone(&seen_gen);
        let i1 = Arc::clone(&seen_indexing);
        assert!(store.begin_rescan(
            false,
            Box::new(move || {
                // Reading the store inside the waiter proves the lock was released.
                g1.store(s1.generation(), Ordering::SeqCst);
                i1.store(s1.is_indexing(), Ordering::SeqCst);
                let _ = s1.cached_apps();
                w1.fetch_add(1, Ordering::SeqCst);
            }),
        ));
        assert!(store.is_indexing());

        // Second request coalesces into the active worker and schedules one rerun.
        let w2 = Arc::clone(&woken);
        assert!(!store.begin_rescan(
            true,
            Box::new(move || {
                w2.fetch_add(1, Ordering::SeqCst);
            }),
        ));
        // Third non-forced request still registers its waiter without adding extra reruns.
        let w3 = Arc::clone(&woken);
        assert!(!store.begin_rescan(
            false,
            Box::new(move || {
                w3.fetch_add(1, Ordering::SeqCst);
            }),
        ));

        store.run_rescan_worker(
            || {
                let n = scans.fetch_add(1, Ordering::SeqCst) + 1;
                vec![AppEntry::new(
                    format!("app-{n}"),
                    format!("App {n}"),
                    None,
                    Vec::new(),
                    None,
                    apps::LaunchTarget::MacBundle {
                        path: PathBuf::from(format!("/Applications/App {n}.app")),
                    },
                )]
            },
            Vec::new,
        );

        assert!(!store.is_indexing());
        assert_eq!(scans.load(Ordering::SeqCst), 2);
        assert_eq!(store.generation(), 2);
        assert_eq!(woken.load(Ordering::SeqCst), 3);
        assert_eq!(seen_gen.load(Ordering::SeqCst), 2);
        assert!(!seen_indexing.load(Ordering::SeqCst));
        let (apps, generation) = store.cached_apps();
        assert_eq!(generation, 2);
        assert_eq!(apps[0].id, "app-2");
    }

    #[test]
    fn index_store_recovers_if_scan_panics() {
        let store = IndexStore::new();
        let woken = Arc::new(AtomicBool::new(false));
        let w = Arc::clone(&woken);
        assert!(store.begin_rescan(
            true,
            Box::new(move || {
                w.store(true, Ordering::SeqCst);
            }),
        ));
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            store.run_rescan_worker(|| -> Vec<AppEntry> { panic!("boom") }, Vec::new);
        }));
        assert!(res.is_err());
        assert!(!store.is_indexing());
        assert!(woken.load(Ordering::SeqCst));
        assert!(store.begin_rescan(false, Box::new(|| {})));
    }
}

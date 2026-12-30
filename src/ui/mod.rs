//! The windows. eframe's root window is a 1x1 transparent, unmanaged window that
//! only hosts the event loop; Settings, the status pill, and the Ask window are
//! child viewports opened on demand, so they work whether or not Settings is open.

mod ask;
mod capture;
mod focus;
mod history_view;
mod image;
mod inbox;
mod launcher;
mod pill;
mod polish;
mod read_aloud;
mod settings;
mod shortcuts;
mod stats_view;
#[cfg(target_os = "linux")]
mod system_theme;
mod task;
pub mod theme;
mod transcribe;
mod widgets;

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, ViewportBuilder, ViewportCommand, ViewportId, X11WindowType};

use crate::engine::{
    CaptureTarget, CapturedInput, Command, Phase, Role, Shared, SpokenLanguages, UiRequest,
};
use crate::hotkeys::Hotkeys;
use crate::tray::Tray;

use ask::AskState;
use capture::CaptureOverlay;
use image::ImageState;
use inbox::InboxState;
use launcher::LauncherState;
use polish::PolishState;
use read_aloud::ReadWindow;
use settings::Settings;
use shortcuts::ShortcutsWindow;
use transcribe::TranscribeState;

const QUIT_GRACE: Duration = Duration::from_millis(1500);
const PILL_HOVER_GRACE: Duration = Duration::from_millis(800);

/// Platform key labels for in-window shortcuts and tooltips (`⌘`/`⌥`/`⌃`/`↩` on macOS).
#[cfg(target_os = "macos")]
pub(super) const CMD_LABEL: &str = "⌘";
#[cfg(not(target_os = "macos"))]
pub(super) const CMD_LABEL: &str = "Ctrl";

#[cfg(target_os = "macos")]
pub(super) const ALT_LABEL: &str = "⌥";
#[cfg(not(target_os = "macos"))]
pub(super) const ALT_LABEL: &str = "Alt";

#[cfg(target_os = "macos")]
pub(super) const CTRL_LABEL: &str = "⌃";
#[cfg(not(target_os = "macos"))]
pub(super) const CTRL_LABEL: &str = "Ctrl";

#[cfg(target_os = "macos")]
pub(super) const ENTER_LABEL: &str = "↩";
#[cfg(not(target_os = "macos"))]
pub(super) const ENTER_LABEL: &str = "Enter";

#[cfg(target_os = "macos")]
pub(super) const LEFT_LABEL: &str = "←";
#[cfg(not(target_os = "macos"))]
pub(super) const LEFT_LABEL: &str = "Left";

#[cfg(target_os = "macos")]
pub(super) const RIGHT_LABEL: &str = "→";
#[cfg(not(target_os = "macos"))]
pub(super) const RIGHT_LABEL: &str = "Right";

/// Formats an in-window shortcut for plain-text hover tooltips (`⌘V`, `⌘↩`,
/// `⌃ Space` on macOS; `Ctrl+V`, `Ctrl+Enter`, `Ctrl+Space` on Linux).
pub(super) fn shortcut_text(keys: &[&str]) -> String {
    crate::hotkeys::format_parts(keys)
}

/// True when the window's close button was clicked, or `Cmd+W` was pressed on macOS.
pub(super) fn close_requested(ui: &egui::Ui) -> bool {
    ui.input(|i| {
        i.viewport().close_requested()
            || (cfg!(target_os = "macos")
                && i.modifiers.mac_cmd
                && !i.modifiers.ctrl
                && !i.modifiers.alt
                && !i.modifiers.shift
                && i.key_pressed(egui::Key::W))
    })
}

pub struct App {
    shared: Arc<Shared>,
    settings: Settings,
    settings_open: bool,
    focus_settings: bool,
    hotkeys: Option<Hotkeys>,
    tray: Option<Tray>,
    ask: AskState,
    image: ImageState,
    polish: PolishState,
    inbox: InboxState,
    transcribe: TranscribeState,
    capture: CaptureOverlay,
    read_window: ReadWindow,
    launcher: LauncherState,
    shortcuts: ShortcutsWindow,
    waveform: pill::Waveform,
    pill_hold_until: Option<Instant>,
    quitting: Option<Instant>,
    active_locale: crate::i18n::Locale,
    /// The spoken languages the tray menu was built with.
    tray_languages: SpokenLanguages,
    settings_title_dirty: bool,
}

impl App {
    pub fn new(
        ctx: &egui::Context,
        shared: Arc<Shared>,
        settings: Settings,
        hotkeys: Option<Hotkeys>,
        tray: Option<Tray>,
        show_settings: bool,
    ) -> Self {
        theme::apply(ctx, settings.applied().app.theme);
        #[cfg(target_os = "linux")]
        system_theme::start(ctx);
        let wake = ctx.clone();
        shared.set_waker(move || wake.request_repaint());
        let mut app = Self {
            shared,
            settings,
            settings_open: false,
            focus_settings: false,
            hotkeys,
            tray,
            ask: AskState::default(),
            image: ImageState::default(),
            polish: PolishState::default(),
            inbox: InboxState::default(),
            transcribe: TranscribeState::default(),
            capture: CaptureOverlay::default(),
            read_window: ReadWindow::default(),
            launcher: LauncherState::default(),
            shortcuts: ShortcutsWindow::default(),
            waveform: pill::Waveform::default(),
            pill_hold_until: None,
            quitting: None,
            active_locale: crate::i18n::current(),
            tray_languages: SpokenLanguages::default(),
            settings_title_dirty: false,
        };
        if show_settings {
            app.open_settings(ctx);
        }
        app
    }

    fn handle_capture_outcome(&mut self, outcome: capture::Outcome) {
        match outcome {
            capture::Outcome::None => {}
            capture::Outcome::Captured { target, input } => match (target, input) {
                (CaptureTarget::ScreenshotArea, CapturedInput::Shot(shot)) => {
                    self.shared
                        .send(Command::ScreenshotCaptured(Ok(Some(shot))));
                }
                (_, input) => {
                    self.shared.send(Command::CaptureResult(Ok(Some(input))));
                }
            },
            capture::Outcome::Cancelled {
                target,
                restore_image,
            } => {
                if restore_image {
                    self.image.open = true;
                }
                if target == CaptureTarget::ScreenshotArea {
                    self.shared.send(Command::ScreenshotCaptured(Ok(None)));
                } else {
                    self.shared.send(Command::CaptureResult(Ok(None)));
                }
            }
            capture::Outcome::Failed {
                target,
                message,
                restore_image,
            } => {
                if restore_image {
                    self.image.open = true;
                }
                if target == CaptureTarget::ScreenshotArea {
                    self.shared.send(Command::ScreenshotCaptured(Err(message)));
                } else {
                    self.shared.send(Command::CaptureResult(Err(message)));
                }
            }
        }
    }

    fn pill_held(&self) -> bool {
        self.pill_hold_until
            .is_some_and(|until| Instant::now() < until)
    }

    fn open_settings(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            self.settings.on_open(ctx);
            self.settings_open = true;
        }
        self.focus_settings = true;
    }
}

/// X11 WM_CLASS / Wayland app id, so every window groups under one icon.
const APP_ID: &str = "my-ai-buddy";
pub(super) fn ask_title() -> &'static str {
    crate::i18n::t("common.titles.ask")
}
pub(super) fn image_title() -> &'static str {
    crate::i18n::t("common.titles.image")
}
pub(super) fn transcribe_title() -> &'static str {
    crate::i18n::t("common.titles.transcribe")
}
pub(super) fn polish_title() -> &'static str {
    crate::i18n::t("common.titles.polish")
}
pub(super) fn inbox_title() -> &'static str {
    crate::i18n::t("common.titles.inbox")
}
pub(super) fn read_title() -> &'static str {
    crate::i18n::t("common.titles.read_aloud")
}
pub(super) fn launcher_title() -> &'static str {
    crate::i18n::t("common.titles.launcher")
}
pub(super) fn shortcuts_title() -> &'static str {
    crate::i18n::t("common.titles.shortcuts")
}
fn settings_title() -> &'static str {
    crate::i18n::t("common.titles.settings")
}
fn status_title() -> &'static str {
    crate::i18n::t("common.titles.status")
}

/// The options for the root window: invisible to the user and to the window manager.
///
/// Override-redirect makes it unmanaged on X11 (no taskbar entry, no focus, no
/// tiling), 1x1 and transparent so it cannot be seen even where that is ignored.
pub fn root_viewport() -> ViewportBuilder {
    ViewportBuilder::default()
        .with_app_id(APP_ID)
        .with_icon(crate::icon::window_icon())
        .with_title(display_name!())
        .with_inner_size([1.0, 1.0])
        .with_position([0.0, 0.0])
        .with_decorations(false)
        .with_transparent(true)
        .with_has_shadow(false)
        .with_taskbar(false)
        .with_active(false)
        .with_mouse_passthrough(true)
        .with_window_type(X11WindowType::Utility)
        .with_override_redirect(true)
}

/// The pill is also override-redirect: the window manager never gives such a
/// window keyboard focus, so pasted text lands in the app the user was typing in.
fn pill_viewport(monitor: egui::Vec2) -> ViewportBuilder {
    let [width, height] = pill::SIZE;
    ViewportBuilder::default()
        .with_app_id(APP_ID)
        .with_icon(crate::icon::window_icon())
        .with_title(status_title())
        .with_inner_size(pill::SIZE)
        .with_position([(monitor.x - width) / 2.0, monitor.y - height - 96.0])
        .with_decorations(false)
        .with_transparent(true)
        .with_has_shadow(false)
        .with_resizable(false)
        .with_taskbar(false)
        .with_active(false)
        .with_always_on_top()
        .with_window_type(X11WindowType::Notification)
        .with_override_redirect(true)
}

/// Base builder for every regular managed window. Explicitly sets
/// `transparent = false` because eframe child viewports otherwise inherit
/// `root_viewport()`'s `transparent = true`, which makes macOS titlebars
/// see-through.
fn managed_viewport(title: &'static str, size: [f32; 2], min_size: [f32; 2]) -> ViewportBuilder {
    ViewportBuilder::default()
        .with_app_id(APP_ID)
        .with_icon(crate::icon::window_icon())
        .with_title(title)
        .with_transparent(false)
        .with_inner_size(size)
        .with_min_inner_size(min_size)
}

/// Base builder for every borderless floating tool overlay (Ask, Polish, Image,
/// Transcribe, Read aloud). Uses transparent corners and no OS titlebar so the
/// rounded glass shell from `widgets::overlay_window` floats cleanly.
fn overlay_viewport(
    title: &'static str,
    size: [f32; 2],
    min_size: [f32; 2],
    position: [f32; 2],
) -> ViewportBuilder {
    ViewportBuilder::default()
        .with_app_id(APP_ID)
        .with_icon(crate::icon::window_icon())
        .with_title(title)
        .with_inner_size(size)
        .with_min_inner_size(min_size)
        .with_position(position)
        .with_decorations(false)
        .with_transparent(true)
        .with_has_shadow(false)
}

fn ask_viewport(monitor: egui::Vec2) -> ViewportBuilder {
    let [width, height] = ask::SIZE;
    overlay_viewport(
        ask_title(),
        ask::SIZE,
        [380.0, 240.0],
        [
            ((monitor.x - width) / 2.0).max(0.0),
            ((monitor.y - height) / 2.0 - 40.0).max(0.0),
        ],
    )
}

fn image_viewport(monitor: egui::Vec2) -> ViewportBuilder {
    let [width, height] = image::SIZE;
    overlay_viewport(
        image_title(),
        image::SIZE,
        [480.0, 420.0],
        [
            ((monitor.x - width) / 2.0).max(0.0),
            ((monitor.y - height) / 2.0).max(0.0),
        ],
    )
}

fn transcribe_viewport(monitor: egui::Vec2) -> ViewportBuilder {
    let [width, height] = transcribe::SIZE;
    overlay_viewport(
        transcribe_title(),
        transcribe::SIZE,
        transcribe::MIN_SIZE,
        [
            ((monitor.x - width) / 2.0).max(0.0),
            ((monitor.y - height) / 2.0).max(0.0),
        ],
    )
}

fn polish_viewport(monitor: egui::Vec2) -> ViewportBuilder {
    let [width, height] = polish::SIZE;
    overlay_viewport(
        polish_title(),
        polish::SIZE,
        polish::MIN_SIZE,
        [
            ((monitor.x - width) / 2.0).max(0.0),
            ((monitor.y - height) / 2.0).max(0.0),
        ],
    )
}

fn inbox_viewport(monitor: egui::Vec2) -> ViewportBuilder {
    let [width, height] = inbox::SIZE;
    overlay_viewport(
        inbox_title(),
        inbox::SIZE,
        inbox::MIN_SIZE,
        [
            ((monitor.x - width) / 2.0).max(0.0),
            ((monitor.y - height) / 2.0).max(0.0),
        ],
    )
}

fn read_viewport(monitor: egui::Vec2) -> ViewportBuilder {
    let [width, height] = read_aloud::SIZE;
    overlay_viewport(
        read_title(),
        read_aloud::SIZE,
        [440.0, 360.0],
        [
            ((monitor.x - width) / 2.0).max(0.0),
            ((monitor.y - height) / 2.0).max(0.0),
        ],
    )
}

/// Floating dark-glass launcher overlay, styled like the dictation status pill
/// (`transparent = true`, `has_shadow = false`, borderless) while remaining
/// WM-managed so it receives keyboard focus cleanly.
fn launcher_viewport(monitor: egui::Vec2, size: [f32; 2]) -> ViewportBuilder {
    let [width, height] = size;
    ViewportBuilder::default()
        .with_app_id(APP_ID)
        .with_icon(crate::icon::window_icon())
        .with_title(launcher_title())
        .with_inner_size(size)
        .with_position([
            ((monitor.x - width) / 2.0).max(0.0),
            (monitor.y * 0.20)
                .max(48.0)
                .min((monitor.y - height).max(0.0)),
        ])
        .with_decorations(false)
        .with_transparent(true)
        .with_has_shadow(false)
        .with_resizable(false)
        .with_taskbar(false)
        .with_always_on_top()
}

fn shortcuts_viewport(monitor: egui::Vec2) -> ViewportBuilder {
    let [width, height] = shortcuts::SIZE;
    overlay_viewport(
        shortcuts_title(),
        shortcuts::SIZE,
        shortcuts::MIN_SIZE,
        [
            ((monitor.x - width) / 2.0).max(0.0),
            ((monitor.y - height) / 2.0).max(0.0),
        ],
    )
}

fn settings_viewport() -> ViewportBuilder {
    managed_viewport(settings_title(), [820.0, 620.0], [700.0, 480.0])
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.settings.poll(ctx, &self.shared, &mut self.hotkeys);
        let current_locale = crate::i18n::current();
        let mut tray_stale = false;
        if current_locale != self.active_locale {
            self.active_locale = current_locale;
            self.settings_title_dirty = true;
            tray_stale = true;
            ctx.request_repaint();
        }
        if let Some(tray) = &self.tray {
            tray.pump();
        }
        for request in self.shared.take_ui_requests() {
            match request {
                UiRequest::ShowSettings => self.open_settings(ctx),
                UiRequest::ShowHotkeysSettings => {
                    self.settings.open_hotkeys_section();
                    self.open_settings(ctx);
                }
                UiRequest::ShowLanguageSettings => {
                    self.settings.open_languages_section();
                    self.open_settings(ctx);
                }
                UiRequest::SaveSpokenLanguage(code) => {
                    self.settings.save_spoken_language(&code, &self.shared);
                    // Picking the checked language again unchecks its menu item.
                    tray_stale = true;
                }
                UiRequest::ToggleShortcuts => {
                    self.shortcuts.toggle();
                    if self.shortcuts.open {
                        self.shared.send(Command::RecordShortcutsOpened);
                    }
                }
                UiRequest::ShowImage => {
                    let seq = self.image.seen_seq;
                    self.image.reopen(seq);
                }
                UiRequest::ShowTranscribe(path) => self.transcribe.open_with(path),
                UiRequest::ShowPolish => self.polish.open_empty(),
                UiRequest::ToggleInbox => self.inbox.toggle(),
                UiRequest::OpenInbox(note_id) => self.inbox.open_note(note_id),
                UiRequest::StartCapture(target) => {
                    let hide_image = self.image.open
                        && matches!(
                            target,
                            CaptureTarget::ReadImage | CaptureTarget::ReadImageFull
                        );
                    if hide_image {
                        self.image.open = false;
                    }
                    let pill_visible = pill::visible(&self.shared.status(), self.pill_held());
                    self.capture
                        .start(ctx, target, hide_image, hide_image || pill_visible);
                }
                UiRequest::ShowReader => self.read_window.show_window(),
                UiRequest::ToggleLauncher => {
                    let cfg = self.settings.launcher_hints().config;
                    self.launcher.toggle(ctx, &cfg);
                }
                UiRequest::OpenLauncherConfirm { action, spoken } => {
                    self.launcher.open_confirm(action, spoken);
                }
                UiRequest::OpenLauncherClarify {
                    spoken,
                    question,
                    candidates,
                } => {
                    self.launcher.open_clarify(spoken, question, candidates);
                }
                UiRequest::Quit => {
                    self.shared.send(Command::Shutdown);
                    self.quitting = Some(Instant::now());
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        if self.quitting.is_some_and(|at| at.elapsed() >= QUIT_GRACE) {
            // The event loop did not end on its own; do not leave the app half alive.
            std::process::exit(0);
        }
        let status = self.shared.status();
        if status.spoken != self.tray_languages {
            self.tray_languages.clone_from(&status.spoken);
            tray_stale = true;
        }
        if tray_stale && let Some(tray) = &self.tray {
            tray.refresh();
        }
        let engine_capturing = match self.capture.active_target() {
            Some(CaptureTarget::ScreenshotArea) => status.capturing_screenshot,
            Some(_) => matches!(status.phase, Phase::Capturing { .. }),
            None => false,
        };
        if self.capture.active() && !engine_capturing && self.capture.cancel() {
            self.image.open = true;
        }
        let capture_outcome = self.capture.poll(ctx);
        self.handle_capture_outcome(capture_outcome);
        if status.ask_seq != self.ask.seen_seq && status.ask.is_some() {
            self.ask.reopen(status.ask_seq);
        }
        if status.image_seq != self.image.seen_seq && status.image.is_some() {
            self.image.reopen(status.image_seq);
        }
        if status.polish_seq != self.polish.seen_seq && status.polish.is_some() {
            self.polish.reopen(status.polish_seq);
        }
        if let Some(notice) = &status.notice
            && (status.phase.is_idle() || pill::window_handles_phase(&status))
            && (self.pill_held() || crate::engine::notice_is_fresh(notice))
        {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let monitor = ctx
            .input(|i| i.viewport().monitor_size)
            .unwrap_or(egui::vec2(1920.0, 1080.0));
        let status = self.shared.status();

        if matches!(status.phase, Phase::Recording { .. }) {
            self.waveform.push(self.shared.take_level(), Instant::now());
        } else {
            self.waveform = pill::Waveform::default();
        }
        let hold_notice = self.pill_held();
        if pill::visible(&status, hold_notice) {
            let waveform = &self.waveform;
            let shared = Arc::clone(&self.shared);
            let mut hovered = false;
            let mut dismissed = false;
            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("pill"),
                pill_viewport(monitor),
                |ui, _class| {
                    let resp = pill::show(ui, &status, waveform, hold_notice);
                    hovered = resp.hovered;
                    match resp.action {
                        Some(pill::PillAction::Cancel) => shared.send(Command::Cancel),
                        Some(pill::PillAction::SwitchLanguage) => {
                            shared.send(Command::Toggle(Role::SwitchLanguage));
                        }
                        Some(pill::PillAction::Speak(code)) => {
                            shared.send(Command::SpeakLanguage(code));
                        }
                        Some(pill::PillAction::Retry) => {
                            dismissed = true;
                            shared.send(Command::RetryRecording);
                        }
                        Some(pill::PillAction::PauseResume) => {
                            shared.send(Command::TogglePauseReading)
                        }
                        Some(pill::PillAction::PrevPart) => {
                            shared.send(Command::SeekReading(crate::reader::Seek::Prev))
                        }
                        Some(pill::PillAction::NextPart) => {
                            shared.send(Command::SeekReading(crate::reader::Seek::Next))
                        }
                        Some(pill::PillAction::OpenPath(path)) => {
                            dismissed = true;
                            shared.update(|s| s.notice = None);
                            if let Err(err) = crate::folder::open_path(&path) {
                                shared.send(Command::Notice(err));
                            }
                        }
                        Some(pill::PillAction::RevealPath(path)) => {
                            dismissed = true;
                            shared.update(|s| s.notice = None);
                            if let Err(err) = crate::folder::reveal(&path) {
                                shared.send(Command::Notice(err));
                            }
                        }
                        Some(pill::PillAction::OpenInbox(note_id)) => {
                            dismissed = true;
                            shared.update(|s| s.notice = None);
                            shared.request_ui(UiRequest::OpenInbox(Some(note_id)));
                        }
                        None => {}
                    }
                },
            );
            if dismissed {
                self.pill_hold_until = None;
            } else if hovered && status.notice.is_some() {
                self.pill_hold_until = Some(Instant::now() + PILL_HOVER_GRACE);
            }
        } else {
            self.pill_hold_until = None;
        }

        let capture_outcome = self.capture.show(&ctx);
        self.handle_capture_outcome(capture_outcome);

        if self.ask.open {
            let Self { ask, shared, .. } = self;
            let content = status.ask.clone();
            let mut close = content.is_none();
            if let Some(content) = &content {
                ctx.show_viewport_immediate(
                    ViewportId::from_hash_of("ask"),
                    ask_viewport(monitor),
                    |ui, _class| {
                        if ask::show(ui, ask, content, status.reading.is_some(), shared) {
                            close = true;
                        }
                    },
                );
            }
            if close {
                ask.open = false;
                shared.update(|s| s.ask = None);
                ctx.request_repaint();
            }
        }

        // Hide the Image window while macOS `screencapture` is running so it
        // never appears inside a screenshot triggered from the window itself.
        let hide_image_for_capture =
            cfg!(target_os = "macos") && matches!(status.phase, Phase::Capturing { .. });
        if self.image.open && !hide_image_for_capture {
            let hints = self.settings.image_hints();
            let Self { image, shared, .. } = self;
            let mut close = false;
            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("image"),
                image_viewport(monitor),
                |ui, _class| {
                    let (commands, closing) = image::show(ui, image, &status, &hints);
                    for command in commands {
                        shared.send(command);
                    }
                    close = closing;
                },
            );
            // An audio file dropped or pasted here belongs in the Transcribe window.
            if let Some(path) = image.take_audio() {
                shared.request_ui(UiRequest::ShowTranscribe(Some(path)));
                close |= status.image.is_none();
                ctx.request_repaint();
            }
            if close {
                image.closed();
                shared.send(Command::ImageClosed);
                ctx.request_repaint();
            }
        }

        if self.transcribe.open {
            let hints = self.settings.transcribe_hints();
            let Self {
                transcribe,
                shared,
                settings,
                ..
            } = self;
            let mut close = false;
            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("transcribe"),
                transcribe_viewport(monitor),
                |ui, _class| {
                    close = transcribe::show(ui, transcribe, &hints, shared);
                },
            );
            if let Some(language) = transcribe.take_language_choice() {
                settings.set_transcribe_language(&language, shared);
                ctx.request_repaint();
            }
            if close {
                transcribe.closed();
                ctx.request_repaint();
            }
        }

        if self.polish.open {
            let hints = self.settings.polish_hints();
            let Self { polish, shared, .. } = self;
            let mut close = false;
            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("polish"),
                polish_viewport(monitor),
                |ui, _class| {
                    let (commands, closing) = polish::show(ui, polish, &status, &hints);
                    for command in commands {
                        shared.send(command);
                    }
                    close = closing;
                },
            );
            if close {
                polish.closed();
                shared.send(Command::PolishClosed);
                ctx.request_repaint();
            }
        }

        if self.inbox.open {
            let applied = self.settings.applied().clone();
            let Self { inbox, shared, .. } = self;
            let mut close = false;
            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("inbox"),
                inbox_viewport(monitor),
                |ui, _class| {
                    let (commands, closing) = inbox::show(ui, inbox, &status, &applied, shared);
                    for command in commands {
                        shared.send(command);
                    }
                    close = closing;
                },
            );
            if close {
                inbox.closed();
                ctx.request_repaint();
            }
        }

        if self.read_window.open {
            let Self {
                read_window,
                settings,
                shared,
                hotkeys,
                ..
            } = self;
            let mut close = false;
            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("read-aloud"),
                read_viewport(monitor),
                |ui, _class| {
                    close = read_aloud::show(ui, read_window, &status, settings, shared, hotkeys);
                },
            );
            if close {
                read_window.closed();
                ctx.request_repaint();
            }
        }

        if self.launcher.open {
            let hints = self.settings.launcher_hints();
            let size = self.launcher.initial_size();
            let Self {
                launcher, shared, ..
            } = self;
            let mut close = false;
            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("launcher"),
                launcher_viewport(monitor, size),
                |ui, _class| {
                    close = launcher::show(ui, launcher, &hints, status.reading.is_some(), shared);
                },
            );
            if close {
                launcher.close();
                ctx.request_repaint();
            }
        }

        if self.shortcuts.open {
            let hotkeys_cfg = self.settings.applied().hotkeys.clone();
            let Self {
                shortcuts, shared, ..
            } = self;
            let mut close = false;
            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("shortcuts"),
                shortcuts_viewport(monitor),
                |ui, _class| {
                    close = shortcuts::show(ui, shortcuts, &hotkeys_cfg, shared);
                },
            );
            if close {
                shortcuts.closed();
                ctx.request_repaint();
            }
        }

        if self.settings_open {
            let Self {
                settings,
                shared,
                hotkeys,
                settings_open,
                focus_settings,
                settings_title_dirty,
                ..
            } = self;
            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("settings"),
                settings_viewport(),
                |ui, _class| {
                    let closing = ui.input(|i| i.viewport().close_requested())
                        || (!settings.capturing() && close_requested(ui));
                    if closing {
                        ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
                        settings.on_close(ui.ctx(), shared, hotkeys);
                        *settings_open = false;
                        ui.ctx().request_repaint();
                        return;
                    }
                    if std::mem::take(settings_title_dirty) {
                        ui.ctx()
                            .send_viewport_cmd(ViewportCommand::Title(settings_title().into()));
                    }
                    settings.show(ui, shared, hotkeys);
                    if std::mem::take(focus_settings) {
                        focus::activate(ui.ctx(), settings_title());
                    }
                },
            );
        }
    }
}

pub fn new_settings(config: crate::config::Config, load_error: Option<String>) -> Settings {
    Settings::new(config, load_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_windows_override_root_transparency_so_titlebars_stay_opaque() {
        let monitor = egui::vec2(1920.0, 1080.0);
        let root = root_viewport();
        let pill = pill_viewport(monitor);
        assert_eq!(root.transparent, Some(true));
        assert_eq!(root.has_shadow, Some(false));
        assert_eq!(pill.transparent, Some(true));
        assert_eq!(pill.has_shadow, Some(false));
        for (name, builder) in [
            (
                "launcher",
                launcher_viewport(monitor, launcher::COMPACT_SIZE),
            ),
            ("ask", ask_viewport(monitor)),
            ("image", image_viewport(monitor)),
            ("transcribe", transcribe_viewport(monitor)),
            ("polish", polish_viewport(monitor)),
            ("read_aloud", read_viewport(monitor)),
            ("shortcuts", shortcuts_viewport(monitor)),
        ] {
            assert_eq!(
                builder.transparent,
                Some(true),
                "{name} floating overlay should be transparent for rounded glass corners"
            );
            assert_eq!(builder.decorations, Some(false));
            assert_eq!(builder.has_shadow, Some(false));
        }
        assert_eq!(
            settings_viewport().transparent,
            Some(false),
            "settings must explicitly set transparent=false so its native titlebar stays opaque"
        );
    }
}

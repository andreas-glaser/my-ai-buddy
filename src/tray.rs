//! The tray icon: the logo, with a coloured status badge while recording,
//! busy, or after an error.
//!
//! Linux runs the tray on its own GTK thread; on macOS and Windows it lives on
//! the main thread and `Tray::pump` applies changes from the UI loop.

use std::sync::Arc;

use tray_icon::menu::{
    CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::engine::{Command, Indicator, IndicatorKind, Role, Shared, SpokenLanguages, UiRequest};
use crate::{i18n, icon, languages};

const ICON_SIZE: u32 = 64;

const ID_LAUNCHER: &str = "launcher";
const ID_VOICE_COMMAND: &str = "voice-command";
const ID_DICTATION: &str = "dictation";
const ID_ASK: &str = "ask";
const ID_TRANSLATE: &str = "translate";
const ID_POLISH: &str = "polish";
const ID_VOICE_EDIT: &str = "voice-edit";
const ID_INBOX_CAPTURE: &str = "inbox-capture";
const ID_INBOX: &str = "inbox";
const ID_CAPTURE: &str = "capture";
const ID_CAPTURE_FULL: &str = "capture-full";
const ID_IMAGE: &str = "image";
const ID_TRANSCRIBE: &str = "transcribe";
const ID_SHOT_AREA: &str = "screenshot-area";
const ID_SHOT_FULL: &str = "screenshot-full";
const ID_READ: &str = "read";
const ID_READER: &str = "reader";
const ID_CANCEL: &str = "cancel";
const ID_RETRY: &str = "retry";
const ID_COPY_LAST: &str = "copy-last";
const ID_SHORTCUTS: &str = "shortcuts";
const ID_SETTINGS: &str = "settings";
const ID_QUIT: &str = "quit";
/// Followed by the code of the language to speak.
const ID_SPEAK_PREFIX: &str = "speak:";
const ID_ADD_LANGUAGE: &str = "add-language";

/// Where the status badge sits (unit coordinates) and its radius; a ring in
/// the logo's tile colour sets it apart from the logo.
const BADGE_CENTER: (f32, f32) = (0.77, 0.77);
const BADGE_RADIUS: f32 = 0.2;
const BADGE_RING: f32 = 0.06;

/// RGBA pixels of the tray icon for a state, `size` pixels across.
pub fn icon_rgba(kind: IndicatorKind, size: u32) -> Vec<u8> {
    let logo = icon::app_icon_rgba(size);
    let color = match kind {
        IndicatorKind::Idle => return logo,
        IndicatorKind::Recording => icon::rgb(229, 57, 70),
        IndicatorKind::Busy => icon::rgb(59, 130, 246),
        IndicatorKind::Error => icon::rgb(245, 166, 35),
    };
    let badge = icon::render(size, |x, y| {
        let d = icon::circle((x, y), BADGE_CENTER, BADGE_RADIUS);
        let ring = icon::layer(
            icon::rgb(0x16, 0x1B, 0x2E),
            icon::coverage(d - BADGE_RING, size),
        );
        icon::over(icon::layer(color, icon::coverage(d, size)), ring)
    });
    icon::over_bytes(&badge, &logo)
}

fn make_icon(kind: IndicatorKind) -> Result<Icon, String> {
    Icon::from_rgba(icon_rgba(kind, ICON_SIZE), ICON_SIZE, ICON_SIZE).map_err(|e| {
        i18n::tf(
            "common.errors.tray_icon_build",
            &[("error", &e.to_string())],
        )
    })
}

/// "Spoken language: German", opening the languages to switch between.
fn language_menu(spoken: &SpokenLanguages) -> Result<Submenu, tray_icon::menu::Error> {
    let name = languages::spoken_name(&spoken.current);
    let submenu = Submenu::new(
        i18n::tf("common.tray.spoken_language", &[("language", &name)]),
        true,
    );
    for code in &spoken.list {
        submenu.append(&CheckMenuItem::with_id(
            MenuId::new(format!("{ID_SPEAK_PREFIX}{code}")),
            languages::spoken_name(code),
            true,
            *code == spoken.current,
            None,
        ))?;
    }
    submenu.append(&PredefinedMenuItem::separator())?;
    submenu.append(&MenuItem::with_id(
        MenuId::new(ID_ADD_LANGUAGE),
        i18n::t("common.tray.add_language"),
        true,
        None,
    ))?;
    Ok(submenu)
}

fn menu(spoken: &SpokenLanguages) -> Result<Menu, String> {
    let build_error = |e: tray_icon::menu::Error| {
        i18n::tf(
            "common.errors.tray_menu_build",
            &[("error", &e.to_string())],
        )
    };
    let menu = Menu::new();
    let item = |id: &str, text: &str| MenuItem::with_id(MenuId::new(id), text, true, None);
    let launcher = item(ID_LAUNCHER, i18n::t("common.tray.launcher"));
    let voice_command = item(ID_VOICE_COMMAND, i18n::t("common.tray.voice_command"));
    let sep_launcher = PredefinedMenuItem::separator();
    let dictation = item(ID_DICTATION, i18n::t("common.tray.dictation"));
    let ask = item(ID_ASK, i18n::t("common.tray.ask"));
    let translate = item(ID_TRANSLATE, i18n::t("common.tray.translate"));
    let polish = item(ID_POLISH, i18n::t("common.tray.polish"));
    let voice_edit = item(ID_VOICE_EDIT, i18n::t("common.tray.voice_edit"));
    let inbox_capture = item(ID_INBOX_CAPTURE, i18n::t("common.tray.inbox_capture"));
    let inbox = item(ID_INBOX, i18n::t("common.tray.inbox"));
    let capture = item(ID_CAPTURE, i18n::t("common.tray.capture"));
    let capture_full = item(ID_CAPTURE_FULL, i18n::t("common.tray.capture_full"));
    let image = item(ID_IMAGE, i18n::t("common.tray.image"));
    let transcribe = item(ID_TRANSCRIBE, i18n::t("common.tray.transcribe"));
    let shot_area = item(ID_SHOT_AREA, i18n::t("common.tray.screenshot_area"));
    let shot_full = item(ID_SHOT_FULL, i18n::t("common.tray.screenshot_full"));
    let read = item(ID_READ, i18n::t("common.tray.read"));
    let reader = item(ID_READER, i18n::t("common.tray.reader"));
    let cancel = item(ID_CANCEL, i18n::t("common.tray.cancel"));
    let retry = item(ID_RETRY, i18n::t("common.tray.retry"));
    let copy_last = item(ID_COPY_LAST, i18n::t("common.tray.copy_last"));
    let shortcuts = item(ID_SHORTCUTS, i18n::t("common.tray.shortcuts"));
    let settings = item(ID_SETTINGS, i18n::t("common.tray.settings"));
    let quit = item(ID_QUIT, i18n::t("common.tray.quit"));
    let language = language_menu(spoken).map_err(build_error)?;
    let sep_language = PredefinedMenuItem::separator();
    let sep_screen = PredefinedMenuItem::separator();
    let sep_read = PredefinedMenuItem::separator();
    let sep_cancel = PredefinedMenuItem::separator();
    let sep_settings = PredefinedMenuItem::separator();
    let sep_quit = PredefinedMenuItem::separator();
    let items: [&dyn IsMenuItem; 31] = [
        &launcher,
        &voice_command,
        &sep_launcher,
        &dictation,
        &ask,
        &translate,
        &polish,
        &voice_edit,
        &inbox_capture,
        &inbox,
        &sep_language,
        &language,
        &sep_screen,
        &capture,
        &capture_full,
        &image,
        &transcribe,
        &shot_area,
        &shot_full,
        &sep_read,
        &read,
        &reader,
        &sep_cancel,
        &cancel,
        &retry,
        &copy_last,
        &sep_settings,
        &shortcuts,
        &settings,
        &sep_quit,
        &quit,
    ];
    menu.append_items(&items).map_err(build_error)?;
    Ok(menu)
}

fn handle_menu(shared: &Shared, id: &str) {
    match id {
        ID_LAUNCHER => shared.send(Command::Toggle(Role::Launcher)),
        ID_VOICE_COMMAND => shared.send(Command::Toggle(Role::VoiceCommand)),
        ID_DICTATION => shared.send(Command::Toggle(Role::Dictation)),
        ID_ASK => shared.send(Command::Toggle(Role::Ask)),
        ID_TRANSLATE => shared.send(Command::Toggle(Role::Translate)),
        ID_POLISH => shared.send(Command::Toggle(Role::Polish)),
        ID_VOICE_EDIT => shared.send(Command::Toggle(Role::VoiceEdit)),
        ID_INBOX_CAPTURE => shared.send(Command::Toggle(Role::InboxCapture)),
        ID_INBOX => shared.request_ui(UiRequest::ToggleInbox),
        ID_CAPTURE => shared.send(Command::Toggle(Role::Image)),
        ID_CAPTURE_FULL => shared.send(Command::Toggle(Role::ImageFull)),
        ID_IMAGE => shared.request_ui(UiRequest::ShowImage),
        ID_TRANSCRIBE => shared.request_ui(UiRequest::ShowTranscribe(None)),
        ID_SHOT_AREA => shared.send(Command::Toggle(Role::ScreenshotArea)),
        ID_SHOT_FULL => shared.send(Command::Toggle(Role::ScreenshotFull)),
        ID_READ => shared.send(Command::Toggle(Role::ReadAloud)),
        ID_READER => shared.request_ui(UiRequest::ShowReader),
        ID_CANCEL => shared.send(Command::Cancel),
        ID_RETRY => shared.send(Command::RetryRecording),
        ID_COPY_LAST => shared.send(Command::CopyLastText),
        ID_SHORTCUTS => shared.request_ui(UiRequest::ToggleShortcuts),
        ID_SETTINGS => shared.request_ui(UiRequest::ShowSettings),
        ID_QUIT => shared.request_ui(UiRequest::Quit),
        ID_ADD_LANGUAGE => shared.request_ui(UiRequest::ShowLanguageSettings),
        _ => {
            if let Some(code) = id.strip_prefix(ID_SPEAK_PREFIX) {
                shared.send(Command::SpeakLanguage(code.to_string()));
            }
        }
    }
}

fn install_event_handlers(shared: &Arc<Shared>) {
    let menu_shared = Arc::clone(shared);
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        handle_menu(&menu_shared, &event.id.0);
    })));
    // Left click opens Settings where the platform reports clicks (macOS, Windows).
    let click_shared = Arc::clone(shared);
    tray_icon::TrayIconEvent::set_event_handler(Some(move |event: tray_icon::TrayIconEvent| {
        if let tray_icon::TrayIconEvent::Click {
            button: tray_icon::MouseButton::Left,
            button_state: tray_icon::MouseButtonState::Up,
            ..
        } = event
        {
            click_shared.request_ui(UiRequest::ShowSettings);
        }
    }));
}

fn apply(tray: &TrayIcon, indicator: &Indicator) {
    match make_icon(indicator.kind) {
        Ok(icon) => {
            let _ = tray.set_icon(Some(icon));
        }
        Err(e) => log::warn!("{e}"),
    }
    let _ = tray.set_tooltip(Some(&indicator.tooltip));
    #[cfg(target_os = "linux")]
    tray.set_title(Some(&indicator.tooltip));
}

fn build(indicator_kind: IndicatorKind, spoken: &SpokenLanguages) -> Result<TrayIcon, String> {
    let builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu(spoken)?))
        .with_icon(make_icon(indicator_kind)?)
        .with_tooltip(display_name!());
    // AppIndicator has no tooltip; the panel shows the title on hover. (On
    // macOS a title would be text beside the icon in the menu bar.)
    #[cfg(target_os = "linux")]
    let builder = builder.with_title(display_name!());
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let builder = builder.with_menu_on_left_click(false);
    builder.build().map_err(|e| {
        i18n::tf(
            "common.errors.tray_icon_create",
            &[("error", &e.to_string())],
        )
    })
}

/// Keeps the tray alive; on macOS and Windows it also applies indicator changes.
pub struct Tray {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    icon: TrayIcon,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pending: Arc<std::sync::Mutex<Option<Indicator>>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    shared: Arc<Shared>,
    #[cfg(target_os = "linux")]
    refresh_tx: std::sync::mpsc::Sender<()>,
}

#[cfg(target_os = "linux")]
pub fn start(shared: &Arc<Shared>) -> Result<Tray, String> {
    use std::sync::mpsc;
    use std::time::Duration;

    let (indicator_tx, indicator_rx) = mpsc::channel::<Indicator>();
    let (refresh_tx, refresh_rx) = mpsc::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let thread_shared = Arc::clone(shared);
    std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || {
            // The panel names the indicator by the GLib application name,
            // which otherwise falls back to the capitalized binary name.
            gtk::glib::set_application_name(display_name!());
            if let Err(e) = gtk::init() {
                let _ = ready_tx.send(Err(i18n::tf(
                    "common.errors.tray_gtk_start",
                    &[("error", &e.to_string())],
                )));
                return;
            }
            let tray = match build(IndicatorKind::Idle, &thread_shared.status().spoken) {
                Ok(tray) => tray,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            install_event_handlers(&thread_shared);
            let _ = ready_tx.send(Ok(()));
            gtk::glib::timeout_add_local(Duration::from_millis(60), move || {
                // Only the newest state matters.
                let latest = indicator_rx.try_iter().last();
                if let Some(indicator) = latest {
                    apply(&tray, &indicator);
                }
                if refresh_rx.try_iter().last().is_some() {
                    match menu(&thread_shared.status().spoken) {
                        Ok(rebuilt) => tray.set_menu(Some(Box::new(rebuilt))),
                        Err(e) => log::warn!("{e}"),
                    }
                }
                gtk::glib::ControlFlow::Continue
            });
            gtk::main();
        })
        .map_err(|e| {
            i18n::tf(
                "common.errors.tray_thread_start",
                &[("error", &e.to_string())],
            )
        })?;
    ready_rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| i18n::t("common.errors.tray_timeout").to_string())??;
    shared.subscribe(move |indicator| {
        let _ = indicator_tx.send(indicator.clone());
    });
    Ok(Tray { refresh_tx })
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn start(shared: &Arc<Shared>) -> Result<Tray, String> {
    let icon = build(IndicatorKind::Idle, &shared.status().spoken)?;
    install_event_handlers(shared);
    let pending = Arc::new(std::sync::Mutex::new(None));
    let sink = Arc::clone(&pending);
    let wake_shared = Arc::clone(shared);
    shared.subscribe(move |indicator| {
        if let Ok(mut slot) = sink.lock() {
            *slot = Some(indicator.clone());
        }
        wake_shared.wake();
    });
    Ok(Tray {
        icon,
        pending,
        shared: Arc::clone(shared),
    })
}

impl Tray {
    /// Applies a pending indicator change; call from the main thread.
    pub fn pump(&self) {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Some(indicator) = self.pending.lock().ok().and_then(|mut p| p.take()) {
            apply(&self.icon, &indicator);
        }
    }

    /// Rebuilds the tray menu for the active UI language and spoken languages.
    pub fn refresh(&self) {
        #[cfg(target_os = "linux")]
        {
            let _ = self.refresh_tx.send(());
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        match menu(&self.shared.status().spoken) {
            Ok(rebuilt) => self.icon.set_menu(Some(Box::new(rebuilt))),
            Err(e) => log::warn!("{e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
        let i = ((y * ICON_SIZE + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    }

    #[test]
    fn icons_have_the_right_size_for_every_state() {
        for kind in [
            IndicatorKind::Idle,
            IndicatorKind::Recording,
            IndicatorKind::Busy,
            IndicatorKind::Error,
        ] {
            assert_eq!(
                icon_rgba(kind, ICON_SIZE).len(),
                (ICON_SIZE * ICON_SIZE * 4) as usize
            );
            assert!(make_icon(kind).is_ok());
        }
    }

    #[test]
    fn idle_is_the_logo_and_states_add_a_coloured_badge() {
        let idle = icon_rgba(IndicatorKind::Idle, ICON_SIZE);
        assert_eq!(idle, icon::app_icon_rgba(ICON_SIZE));
        let badge = |kind| {
            let pixels = icon_rgba(kind, ICON_SIZE);
            let at = (BADGE_CENTER.0 * ICON_SIZE as f32) as u32;
            (
                pixel(&pixels, at, at),
                pixel(&pixels, 2, 2)[3],
                pixel(&pixels, 32, 8),
            )
        };
        let logo_top = pixel(&idle, 32, 8);
        for (kind, rgb) in [
            (IndicatorKind::Recording, [229, 57, 70]),
            (IndicatorKind::Busy, [59, 130, 246]),
            (IndicatorKind::Error, [245, 166, 35]),
        ] {
            let (center, corner_alpha, top) = badge(kind);
            assert_eq!(center, [rgb[0], rgb[1], rgb[2], 255], "{kind:?} badge");
            assert_eq!(corner_alpha, 0, "corner stays transparent");
            assert_eq!(top, logo_top, "the logo is untouched away from the badge");
        }
    }
}

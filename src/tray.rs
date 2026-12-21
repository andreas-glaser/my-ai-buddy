//! The tray icon: the logo, with a coloured status badge while recording,
//! busy, or after an error.
//!
//! Linux runs the tray on its own GTK thread; on macOS and Windows it lives on
//! the main thread and `Tray::pump` applies changes from the UI loop.

use std::sync::Arc;

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::engine::{Command, Indicator, IndicatorKind, Role, Shared, UiRequest};
use crate::icon;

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
const ID_SHORTCUTS: &str = "shortcuts";
const ID_SETTINGS: &str = "settings";
const ID_QUIT: &str = "quit";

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
    Icon::from_rgba(icon_rgba(kind, ICON_SIZE), ICON_SIZE, ICON_SIZE)
        .map_err(|e| format!("Could not build the tray icon: {e}"))
}

fn menu() -> Result<Menu, String> {
    let menu = Menu::new();
    let item = |id: &str, text: &str| MenuItem::with_id(MenuId::new(id), text, true, None);
    let launcher = item(ID_LAUNCHER, "Launcher");
    let voice_command = item(ID_VOICE_COMMAND, "Voice command");
    let sep_launcher = PredefinedMenuItem::separator();
    let dictation = item(ID_DICTATION, "Dictation (start or stop)");
    let ask = item(ID_ASK, "Ask");
    let translate = item(ID_TRANSLATE, "Translate");
    let polish = item(ID_POLISH, "Polish selected text");
    let voice_edit = item(ID_VOICE_EDIT, "Voice edit selection");
    let inbox_capture = item(ID_INBOX_CAPTURE, "Capture voice note");
    let inbox = item(ID_INBOX, "Voice Inbox");
    let capture = item(ID_CAPTURE, "Read a screen area");
    let capture_full = item(ID_CAPTURE_FULL, "Read full screen");
    let image = item(ID_IMAGE, "Image window");
    let transcribe = item(ID_TRANSCRIBE, "Transcribe an audio file");
    let shot_area = item(ID_SHOT_AREA, "Screenshot area");
    let shot_full = item(ID_SHOT_FULL, "Full screen screenshot");
    let read = item(ID_READ, "Read aloud (start or stop)");
    let reader = item(ID_READER, "Read aloud window");
    let cancel = item(ID_CANCEL, "Cancel");
    let shortcuts = item(ID_SHORTCUTS, "Shortcuts cheat sheet");
    let settings = item(ID_SETTINGS, "Settings");
    let quit = item(ID_QUIT, "Quit");
    let sep_screen = PredefinedMenuItem::separator();
    let sep_read = PredefinedMenuItem::separator();
    let sep_cancel = PredefinedMenuItem::separator();
    let sep_settings = PredefinedMenuItem::separator();
    let sep_quit = PredefinedMenuItem::separator();
    menu.append_items(&[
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
        &sep_settings,
        &shortcuts,
        &settings,
        &sep_quit,
        &quit,
    ])
    .map_err(|e| format!("Could not build the tray menu: {e}"))?;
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
        ID_SHORTCUTS => shared.request_ui(UiRequest::ToggleShortcuts),
        ID_SETTINGS => shared.request_ui(UiRequest::ShowSettings),
        ID_QUIT => shared.request_ui(UiRequest::Quit),
        _ => {}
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

fn build(indicator_kind: IndicatorKind) -> Result<TrayIcon, String> {
    let builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu()?))
        .with_icon(make_icon(indicator_kind)?)
        .with_tooltip(display_name!());
    // AppIndicator has no tooltip; the panel shows the title on hover. (On
    // macOS a title would be text beside the icon in the menu bar.)
    #[cfg(target_os = "linux")]
    let builder = builder.with_title(display_name!());
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let builder = builder.with_menu_on_left_click(false);
    builder
        .build()
        .map_err(|e| format!("Could not create the tray icon: {e}"))
}

/// Keeps the tray alive; on macOS and Windows it also applies indicator changes.
pub struct Tray {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    icon: TrayIcon,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pending: Arc<std::sync::Mutex<Option<Indicator>>>,
}

#[cfg(target_os = "linux")]
pub fn start(shared: &Arc<Shared>) -> Result<Tray, String> {
    use std::sync::mpsc;
    use std::time::Duration;

    let (indicator_tx, indicator_rx) = mpsc::channel::<Indicator>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let thread_shared = Arc::clone(shared);
    std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || {
            // The panel names the indicator by the GLib application name,
            // which otherwise falls back to the capitalized binary name.
            gtk::glib::set_application_name(display_name!());
            if let Err(e) = gtk::init() {
                let _ = ready_tx.send(Err(format!("Could not start GTK for the tray icon: {e}")));
                return;
            }
            let tray = match build(IndicatorKind::Idle) {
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
                gtk::glib::ControlFlow::Continue
            });
            gtk::main();
        })
        .map_err(|e| format!("Could not start the tray thread: {e}"))?;
    ready_rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "The tray icon did not start in time".to_string())??;
    shared.subscribe(move |indicator| {
        let _ = indicator_tx.send(indicator.clone());
    });
    Ok(Tray {})
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn start(shared: &Arc<Shared>) -> Result<Tray, String> {
    let icon = build(IndicatorKind::Idle)?;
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
    Ok(Tray { icon, pending })
}

impl Tray {
    /// Applies a pending indicator change; call from the main thread.
    pub fn pump(&self) {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Some(indicator) = self.pending.lock().ok().and_then(|mut p| p.take()) {
            apply(&self.icon, &indicator);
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

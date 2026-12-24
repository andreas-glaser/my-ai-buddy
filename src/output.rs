//! Delivering text to the focused app: paste, type, or clipboard only.

use std::sync::Mutex;
#[cfg(target_os = "macos")]
use std::sync::atomic::AtomicI32;
#[cfg(target_os = "windows")]
use std::sync::atomic::AtomicIsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use enigo::{Direction, Enigo, Key, Keyboard, Settings};

use crate::config::{OutputConfig, OutputMethod, PasteShortcut};

/// Time for the clipboard owner to be registered before the paste shortcut is sent.
const SETTLE: Duration = Duration::from_millis(60);
/// Time the target app gets to read the clipboard before the old content returns.
const RESTORE_AFTER: Duration = Duration::from_millis(900);

#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Pasted,
    Typed,
    Copied,
}

/// One clipboard handle for the whole process: on X11 the app that last set the
/// clipboard must stay alive to answer other apps' requests for it.
static CLIPBOARD: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// What each selection held before the first of a run of pastes, restored once
/// the last of them settles. Kept here, not per paste, so a second paste within
/// the restore delay never takes the first dictation for the user's clipboard.
static BEFORE_PASTE: Mutex<Vec<(Selection, String)>> = Mutex::new(Vec::new());

fn before_paste() -> std::sync::MutexGuard<'static, Vec<(Selection, String)>> {
    BEFORE_PASTE.lock().unwrap_or_else(|p| p.into_inner())
}

fn with_clipboard<T>(
    action: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
) -> Result<T, String> {
    let mut guard = CLIPBOARD.lock().unwrap_or_else(|p| p.into_inner());
    if guard.is_none() {
        *guard = Some(
            arboard::Clipboard::new().map_err(|e| format!("Could not open the clipboard: {e}"))?,
        );
    }
    let clipboard = guard.as_mut().ok_or("Clipboard unavailable")?;
    action(clipboard).map_err(|e| format!("Clipboard error: {e}"))
}

/// The last text written into an app, in memory only: a paste that lands
/// nowhere looks like any other, so the text must stay within reach.
static LAST_TEXT: Mutex<Option<String>> = Mutex::new(None);

fn remember_text(text: &str) {
    *LAST_TEXT.lock().unwrap_or_else(|p| p.into_inner()) = Some(text.to_string());
}

/// Copies the last text written into an app; `false` when there is none yet.
pub fn copy_last() -> Result<bool, String> {
    let last = LAST_TEXT.lock().unwrap_or_else(|p| p.into_inner()).clone();
    match last {
        Some(text) => copy_text(&text).map(|()| true),
        None => Ok(false),
    }
}

pub fn copy_text(text: &str) -> Result<(), String> {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    // The user asked for this text on the clipboard: nothing is put back.
    before_paste().clear();
    with_clipboard(|c| c.set_text(text.to_string()))
}

// Reuse(clipboard, image): copy an RGBA8 image onto the system clipboard
pub fn copy_image(width: usize, height: usize, rgba: &[u8]) -> Result<(), String> {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    before_paste().clear();
    let image = arboard::ImageData {
        width,
        height,
        bytes: std::borrow::Cow::Borrowed(rgba),
    };
    with_clipboard(|c| c.set_image(image))
}

/// Delivers text to the focused app. Keys the user still holds, such as the
/// hotkey of a recording that stopped at its time limit, would turn the paste
/// shortcut into another one and lose the text, so it waits for their release;
/// `cancel` ends that wait.
pub fn deliver(text: &str, config: &OutputConfig, cancel: &AtomicBool) -> Result<Delivery, String> {
    remember_text(text);
    if config.method != OutputMethod::Clipboard && !keys_lifted(cancel, wait_for_modifiers_release)
    {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        copy_text(text)?;
        return Err("Keys were still held, so the text was copied instead of pasted".into());
    }
    match config.method {
        OutputMethod::Clipboard => {
            copy_text(text)?;
            Ok(Delivery::Copied)
        }
        OutputMethod::Type => {
            let mut enigo = new_enigo()?;
            type_text(&mut enigo, text)?;
            Ok(Delivery::Typed)
        }
        OutputMethod::Paste => paste(text, config),
    }
}

/// How many waits of about half a second a held key gets before the text is
/// only copied.
const HELD_KEY_WAITS: u32 = 60;

/// Whether `released` came true before the waits ran out or `cancel` was set.
fn keys_lifted(cancel: &AtomicBool, released: impl Fn() -> bool) -> bool {
    (0..HELD_KEY_WAITS)
        .take_while(|_| !cancel.load(Ordering::Relaxed))
        .any(|_| released())
        && !cancel.load(Ordering::Relaxed)
}

/// How long the window manager gets to move focus back to the user's app.
const FOCUS_RETURN: Duration = Duration::from_millis(1500);

/// PID of the last non-MyAIBuddy app that was frontmost when a hotkey or
/// selection capture started, so Replace / Insert can return activation to it
/// on macOS (where `LSUIElement` apps cannot `hide()` and closing one window
/// hands focus to Settings if Settings is open).
#[cfg(target_os = "macos")]
static LAST_EXTERNAL_APP_PID: AtomicI32 = AtomicI32::new(0);

/// Handle (`HWND`) of the last non-MyAIBuddy foreground window on Windows, so
/// Replace / Insert can return focus to it after closing one of our windows.
#[cfg(target_os = "windows")]
static LAST_EXTERNAL_HWND: AtomicIsize = AtomicIsize::new(0);

/// Remembers the currently frontmost external app (macOS / Windows) before a
/// MyAIBuddy window opens and takes focus.
pub fn remember_frontmost_app() {
    #[cfg(target_os = "macos")]
    {
        let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
        let ours = objc2_app_kit::NSRunningApplication::currentApplication();
        if let Some(front) = ws.frontmostApplication()
            && front != ours
        {
            let pid = front.processIdentifier();
            if pid > 0 {
                LAST_EXTERNAL_APP_PID.store(pid, Ordering::Relaxed);
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };
        // SAFETY: reads the foreground window handle and writes its owning PID to `pid`.
        let hwnd = unsafe { GetForegroundWindow() };
        if !hwnd.is_null() {
            let mut pid: u32 = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
            if pid != 0 && pid != std::process::id() {
                LAST_EXTERNAL_HWND.store(hwnd as isize, Ordering::Relaxed);
            }
        }
    }
}

/// Whether our own app currently owns keyboard focus.
fn focus_is_ours_now() -> bool {
    #[cfg(target_os = "macos")]
    {
        let ours = objc2_app_kit::NSRunningApplication::currentApplication();
        objc2_app_kit::NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map_or_else(|| ours.isActive(), |front| front == ours)
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };
        // SAFETY: reads the foreground window handle and writes its owning PID to `pid`.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return false;
        }
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        pid == std::process::id()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        focused_window_class().is_some_and(|names| focus_is_ours(&names))
    }
}

/// On macOS, `LSUIElement` accessory apps cannot be hidden via `hide()`, and
/// closing a dialog window leaves Settings focused when Settings is open.
/// Activating the previously frontmost external app hands focus right back to
/// it (with its text selection still intact).
#[cfg(target_os = "macos")]
fn yield_focus_if_ours() {
    if !focus_is_ours_now() {
        return;
    }
    let pid = LAST_EXTERNAL_APP_PID.load(Ordering::Relaxed);
    if pid > 0
        && let Some(target) =
            objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        && !target.isTerminated()
    {
        let _ = target.activateWithOptions(objc2_app_kit::NSApplicationActivationOptions::empty());
        return;
    }
    let app = objc2_app_kit::NSRunningApplication::currentApplication();
    if app.isActive() {
        let _ = app.hide();
    }
}

#[cfg(target_os = "windows")]
fn yield_focus_if_ours() {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, SetForegroundWindow};

    if !focus_is_ours_now() {
        return;
    }
    let raw = LAST_EXTERNAL_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = raw as HWND;
    // SAFETY: `IsWindow` checks the saved handle is still valid before focusing it.
    unsafe {
        if IsWindow(hwnd) != 0 {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// Whether the window with focus is one of this app's (its WM_CLASS).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn focus_is_ours(names: &[String]) -> bool {
    names.iter().any(|name| name == crate::config::APP_NAME)
}

/// Delivers text once one of this app's windows has closed and focus is back
/// in the user's app, so the paste never lands in our own window. If focus
/// does not come back in time the text is only copied.
pub fn deliver_after_focus_leaves(text: &str, config: &OutputConfig) -> Result<Delivery, String> {
    remember_text(text);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        // Let the closing Polish / Image / Ask viewport tear down on the next
        // UI frame before handing activation back to the previous app, so a
        // window-close focus change cannot pull focus back to Settings.
        thread::sleep(Duration::from_millis(60));
        yield_focus_if_ours();
    }
    let deadline = std::time::Instant::now() + FOCUS_RETURN;
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let mut last_yield = std::time::Instant::now();
    while focus_is_ours_now() {
        if std::time::Instant::now() >= deadline {
            copy_text(text)?;
            return Err("Focus did not return to an app, so the text was copied instead".into());
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if last_yield.elapsed() >= Duration::from_millis(180) {
            yield_focus_if_ours();
            last_yield = std::time::Instant::now();
        }
        thread::sleep(Duration::from_millis(30));
    }
    // Wait for any held shortcut keys (e.g. Cmd+Return / Ctrl+Enter) to lift,
    // and give the newly focused app a moment before it takes keys.
    let _ = wait_for_modifiers_release();
    thread::sleep(Duration::from_millis(120));
    deliver(text, config, &AtomicBool::new(false))
}

/// The lines to type, with a soft line break between them. A plain Return could
/// run a line in a terminal or send a chat message, so breaks are typed as
/// Shift+Return instead.
fn type_lines(text: &str) -> Vec<&str> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn type_text(enigo: &mut Enigo, text: &str) -> Result<(), String> {
    let failed = |e: enigo::InputError| format!("Could not type the text: {e}");
    for (index, line) in type_lines(text).into_iter().enumerate() {
        if index > 0 {
            enigo.key(Key::Shift, Direction::Press).map_err(failed)?;
            let click = enigo.key(Key::Return, Direction::Click);
            let release = enigo.key(Key::Shift, Direction::Release);
            click.and(release).map_err(failed)?;
        }
        if !line.is_empty() {
            enigo.text(line).map_err(failed)?;
        }
    }
    Ok(())
}

/// The X11 selections a paste fills: the clipboard, and for Shift+Insert also
/// PRIMARY, which xterm-style terminals paste from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Selection {
    Clipboard,
    Primary,
}

fn read_selection(selection: Selection) -> Option<String> {
    with_clipboard(|c| match selection {
        Selection::Clipboard => Ok(c.get_text().ok()),
        Selection::Primary => Ok(primary_text(c)),
    })
    .ok()
    .flatten()
}

/// The clipboard's text, if it holds any.
pub fn clipboard_text() -> Option<String> {
    first_text([read_selection(Selection::Clipboard), None])
}

// Reuse(clipboard, files): read a copied file path from the system clipboard
/// A file path copied onto the system clipboard (such as Cmd+C in Finder or
/// Ctrl+C in a Linux file manager), falling back to a `file://` URI or absolute
/// path stored as plain text.
pub fn clipboard_file() -> Option<std::path::PathBuf> {
    if let Ok(files) = with_clipboard(|c| c.get().file_list())
        && let Some(first) = files.into_iter().next()
    {
        return Some(first);
    }
    clipboard_text()
        .as_deref()
        .and_then(crate::pick::path_from_text)
}

// Reuse(clipboard, selection): read the selected text, else the clipboard
/// The text to read aloud: the current selection (X11 PRIMARY), else the
/// clipboard. macOS has no PRIMARY, so there it is the clipboard. `None` when
/// both hold no text. Talks to the X server, so it runs on a worker thread.
pub fn selected_text() -> Option<String> {
    first_text([Selection::Primary, Selection::Clipboard].map(read_selection))
}

/// Captures ONLY the text actively selected right now in the focused app.
///
/// Unlike [`grab_selection`], this never falls back to stale clipboard text when
/// nothing is highlighted, so voice-directed edits can fail fast before opening
/// the microphone.
pub fn grab_active_selection() -> Option<String> {
    remember_frontmost_app();
    let is_terminal =
        focused_window_class().is_some_and(|n| keys_for_window(&n) != PasteKeys::CtrlV);
    if is_terminal {
        return read_selection(Selection::Primary).filter(|t| !t.trim().is_empty());
    }
    let released = wait_for_modifiers_release();
    if !released {
        // Modifiers stayed held (e.g. Hold hotkey mode): fall back to X11 PRIMARY
        // rather than sending Ctrl+C while Alt/Super are still down.
        return read_selection(Selection::Primary).filter(|t| !t.trim().is_empty());
    }
    let before = read_selection(Selection::Clipboard);
    let (modifiers, key) = copy_keys();
    if send_chord(&modifiers, key, "copy").is_ok() {
        for _ in 0..8 {
            thread::sleep(Duration::from_millis(20));
            let after = read_selection(Selection::Clipboard);
            if after != before
                && let Some(text) = after
                && !text.trim().is_empty()
            {
                if let Some(old) = before {
                    let _ = write_selection(Selection::Clipboard, &old);
                }
                return Some(text);
            }
        }
    }
    // If the user highlighted the exact same text that was already on the clipboard,
    // X11 PRIMARY still holds it while an empty selection leaves PRIMARY empty or different.
    let primary = read_selection(Selection::Primary).filter(|t| !t.trim().is_empty());
    match (primary, before) {
        (Some(p), Some(b)) if p == b => Some(p),
        _ => None,
    }
}

/// Captures the currently highlighted text from the focused app.
///
/// In regular apps (browsers, WhatsApp, Telegram, editors), keyboard selections
/// like `Ctrl+A` often do not populate X11 `PRIMARY`, and macOS has no `PRIMARY`
/// at all. Here we save the clipboard, wait for hotkey modifiers to lift, send
/// `Ctrl+C` / `Cmd+C`, read the newly copied text, and restore the previous
/// clipboard. In terminals we never send `Ctrl+C` (SIGINT) and read `PRIMARY`
/// / `Clipboard` directly instead.
pub fn grab_selection() -> Option<String> {
    remember_frontmost_app();
    let is_terminal =
        focused_window_class().is_some_and(|n| keys_for_window(&n) != PasteKeys::CtrlV);
    if is_terminal {
        return selected_text();
    }
    let _ = wait_for_modifiers_release();
    let before = read_selection(Selection::Clipboard);
    let (modifiers, key) = copy_keys();
    if send_chord(&modifiers, key, "copy").is_ok() {
        for _ in 0..8 {
            thread::sleep(Duration::from_millis(20));
            let after = read_selection(Selection::Clipboard);
            if after != before
                && let Some(text) = after
                && !text.trim().is_empty()
            {
                if let Some(old) = before {
                    let _ = write_selection(Selection::Clipboard, &old);
                }
                return Some(text);
            }
        }
    }
    selected_text()
}

fn first_text(candidates: [Option<String>; 2]) -> Option<String> {
    candidates
        .into_iter()
        .flatten()
        .find(|text| !text.trim().is_empty())
}

fn write_selection(selection: Selection, text: &str) -> Result<(), String> {
    with_clipboard(|c| match selection {
        Selection::Clipboard => c.set_text(text.to_string()),
        Selection::Primary => set_primary(c, text),
    })
}

#[cfg(target_os = "linux")]
fn primary_text(clipboard: &mut arboard::Clipboard) -> Option<String> {
    use arboard::{GetExtLinux, LinuxClipboardKind};
    clipboard
        .get()
        .clipboard(LinuxClipboardKind::Primary)
        .text()
        .ok()
}

#[cfg(target_os = "linux")]
fn set_primary(clipboard: &mut arboard::Clipboard, text: &str) -> Result<(), arboard::Error> {
    use arboard::{LinuxClipboardKind, SetExtLinux};
    clipboard
        .set()
        .clipboard(LinuxClipboardKind::Primary)
        .text(text.to_string())
}

// macOS and Windows have no PRIMARY selection and never paste with Shift+Insert.
#[cfg(not(target_os = "linux"))]
fn primary_text(_: &mut arboard::Clipboard) -> Option<String> {
    None
}

#[cfg(not(target_os = "linux"))]
fn set_primary(_: &mut arboard::Clipboard, _: &str) -> Result<(), arboard::Error> {
    Ok(())
}

fn paste(text: &str, config: &OutputConfig) -> Result<Delivery, String> {
    // Chosen before touching the clipboard, for the window that has focus now.
    let keys = resolve_keys(config.paste_shortcut);
    let selections: &[Selection] = if keys == PasteKeys::ShiftInsert {
        &[Selection::Clipboard, Selection::Primary]
    } else {
        &[Selection::Clipboard]
    };
    if config.restore_clipboard {
        let mut saved = before_paste();
        for selection in selections {
            if !saved.iter().any(|(s, _)| s == selection)
                && let Some(text) = read_selection(*selection)
            {
                saved.push((*selection, text));
            }
        }
    }
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    for selection in selections {
        write_selection(*selection, text)?;
    }
    thread::sleep(SETTLE);
    send_paste_keys(keys).map_err(|e| format!("{e}. The text is on the clipboard."))?;
    if config.restore_clipboard {
        let inserted = text.to_string();
        thread::spawn(move || {
            thread::sleep(RESTORE_AFTER);
            if GENERATION.load(Ordering::SeqCst) != generation {
                return; // a newer paste or copy restores, or keeps, it
            }
            let previous = std::mem::take(&mut *before_paste());
            // Only restore what still holds the text we put there.
            for (selection, old) in previous {
                if read_selection(selection).as_deref() == Some(inserted.as_str()) {
                    let _ = write_selection(selection, &old);
                }
            }
        });
    }
    Ok(Delivery::Pasted)
}

fn new_enigo() -> Result<Enigo, String> {
    Enigo::new(&Settings::default()).map_err(|e| {
        if cfg!(target_os = "macos") {
            format!(
                "Cannot send keystrokes ({e}). Allow Accessibility access for {} in System Settings → Privacy & Security → Accessibility",
                display_name!()
            )
        } else if cfg!(target_os = "windows") {
            format!("Cannot send keystrokes ({e})")
        } else {
            format!("Cannot send keystrokes ({e}). An X11 session is required")
        }
    })
}

/// Window classes of terminals that do not say "term" in their name; any class
/// containing "term" (gnome-terminal, terminator, xterm, wezterm, ...) counts too.
const TERMINAL_CLASSES: &[&str] = &[
    "alacritty",
    "blackbox",
    "com.mitchellh.ghostty",
    "com.raggesilver.blackbox",
    "contour",
    "dev.warp.warp",
    "foot",
    "ghostty",
    "guake",
    "hyper",
    "kgx",
    "kitty",
    "konsole",
    "org.gnome.console",
    "org.gnome.ptyxis",
    "ptyxis",
    "rio",
    "sakura",
    "st",
    "st-256color",
    "tabby",
    "tilda",
    "tilix",
    "urxvt",
    "yakuake",
];

/// Terminals whose default bindings paste only with Shift+Insert, from the
/// PRIMARY selection (no Ctrl+Shift+V).
const SHIFT_INSERT_CLASSES: &[&str] = &["xterm", "uxterm", "rxvt", "urxvt", "urxvt-unicode"];

/// The keys a paste sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasteKeys {
    CtrlV,
    CtrlShiftV,
    ShiftInsert,
}

/// The keys for a window with these WM_CLASS names (instance and class).
fn keys_for_window(names: &[String]) -> PasteKeys {
    let names: Vec<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
    if names
        .iter()
        .any(|n| SHIFT_INSERT_CLASSES.contains(&n.as_str()))
    {
        PasteKeys::ShiftInsert
    } else if names
        .iter()
        .any(|n| n.contains("term") || TERMINAL_CLASSES.contains(&n.as_str()))
    {
        PasteKeys::CtrlShiftV
    } else {
        PasteKeys::CtrlV
    }
}

/// The keys to send now. Automatic follows the focused window: terminals take
/// Ctrl+V as a key for the program inside them, so they get their own paste.
fn resolve_keys(shortcut: PasteShortcut) -> PasteKeys {
    match shortcut {
        PasteShortcut::CtrlV => PasteKeys::CtrlV,
        PasteShortcut::CtrlShiftV => PasteKeys::CtrlShiftV,
        PasteShortcut::Auto => match focused_window_class() {
            Some(names) => keys_for_window(&names),
            None => {
                log::warn!("could not read the focused window's class; pasting with Ctrl+V");
                PasteKeys::CtrlV
            }
        },
    }
}

/// WM_CLASS (instance and class) of the window that has focus, from
/// `_NET_ACTIVE_WINDOW`; `None` when the window manager does not say.
#[cfg(target_os = "linux")]
fn focused_window_class() -> Option<Vec<String>> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let active = conn
        .intern_atom(true, b"_NET_ACTIVE_WINDOW")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let reply = conn
        .get_property(false, root, active, AtomEnum::WINDOW, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    let window = reply.value32()?.next().filter(|w| *w != 0)?;
    let class = conn
        .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
        .ok()?
        .reply()
        .ok()?;
    Some(
        class
            .value
            .split(|b| *b == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect(),
    )
}

#[cfg(target_os = "macos")]
fn focused_window_class() -> Option<Vec<String>> {
    // macOS pastes with Cmd+V everywhere, terminals included.
    Some(Vec::new())
}

#[cfg(target_os = "windows")]
fn focused_window_class() -> Option<Vec<String>> {
    // Windows Terminal and cmd.exe accept Ctrl+V by default, and there is no X11 WM_CLASS.
    Some(Vec::new())
}

/// Cmd+V on macOS, where modifier and key come from fixed key codes so the
/// keyboard layout never has to be consulted off the main thread.
fn paste_keys(keys: PasteKeys) -> (Vec<Key>, Key) {
    #[cfg(target_os = "macos")]
    {
        let _ = keys;
        (vec![Key::Meta], Key::Other(0x09))
    }
    #[cfg(not(target_os = "macos"))]
    {
        match keys {
            PasteKeys::CtrlV => (vec![Key::Control], Key::Unicode('v')),
            PasteKeys::CtrlShiftV => (vec![Key::Control, Key::Shift], Key::Unicode('v')),
            PasteKeys::ShiftInsert => (vec![Key::Shift], Key::Insert),
        }
    }
}

/// Cmd+C on macOS (fixed key code `0x08`), Ctrl+C on Linux.
fn copy_keys() -> (Vec<Key>, Key) {
    #[cfg(target_os = "macos")]
    {
        (vec![Key::Meta], Key::Other(0x08))
    }
    #[cfg(not(target_os = "macos"))]
    {
        (vec![Key::Control], Key::Unicode('c'))
    }
}

/// Waits briefly for physical hotkey modifiers (Ctrl/Alt/Shift/Super) to lift
/// before synthesizing `Ctrl+C`, so held modifiers never corrupt the chord.
#[cfg(target_os = "linux")]
fn wait_for_modifiers_release() -> bool {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::ConnectionExt as _;

    // Shift (0x01) | Control (0x04) | Mod1/Alt (0x08) | Mod4/Super (0x40).
    const MODS: u16 = 0x01 | 0x04 | 0x08 | 0x40;
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        thread::sleep(Duration::from_millis(80));
        return true;
    };
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return true;
    };
    let deadline = std::time::Instant::now() + Duration::from_millis(450);
    while std::time::Instant::now() < deadline {
        let held = conn
            .query_pointer(screen.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| (u16::from(r.mask) & MODS) != 0);
        if !held {
            return true;
        }
        thread::sleep(Duration::from_millis(15));
    }
    false
}

#[cfg(target_os = "macos")]
fn wait_for_modifiers_release() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceFlagsState(state_id: i32) -> u64;
    }

    // kCGEventSourceStateCombinedSessionState = 0.
    // Shift (1<<17) | Control (1<<18) | Alternate/Option (1<<19) | Command (1<<20).
    const COMBINED_SESSION_STATE: i32 = 0;
    const MODS: u64 = (1 << 17) | (1 << 18) | (1 << 19) | (1 << 20);
    let deadline = std::time::Instant::now() + Duration::from_millis(450);
    while std::time::Instant::now() < deadline {
        if (unsafe { CGEventSourceFlagsState(COMBINED_SESSION_STATE) } & MODS) == 0 {
            return true;
        }
        thread::sleep(Duration::from_millis(15));
    }
    false
}

#[cfg(target_os = "windows")]
fn wait_for_modifiers_release() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };

    let keys = [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN];
    let deadline = std::time::Instant::now() + Duration::from_millis(450);
    while std::time::Instant::now() < deadline {
        // A negative return value means the high-order bit (0x8000) is set (key down).
        // SAFETY: `GetAsyncKeyState` only queries global virtual-key state.
        let held = keys
            .iter()
            .any(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0);
        if !held {
            return true;
        }
        thread::sleep(Duration::from_millis(15));
    }
    false
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn wait_for_modifiers_release() -> bool {
    thread::sleep(Duration::from_millis(120));
    true
}

fn send_paste_keys(keys: PasteKeys) -> Result<(), String> {
    let (modifiers, key) = paste_keys(keys);
    send_chord(&modifiers, key, "paste")
}

fn send_chord(modifiers: &[Key], key: Key, name: &str) -> Result<(), String> {
    let mut enigo = new_enigo()?;
    let mut pressed = Vec::new();
    let mut result = Ok(());
    for modifier in modifiers {
        match enigo.key(*modifier, Direction::Press) {
            Ok(()) => pressed.push(*modifier),
            Err(e) => {
                result = Err(format!("Could not send the {name} shortcut: {e}"));
                break;
            }
        }
    }
    if result.is_ok() {
        result = enigo
            .key(key, Direction::Click)
            .map_err(|e| format!("Could not send the {name} shortcut: {e}"));
    }
    for modifier in pressed.iter().rev() {
        let _ = enigo.key(*modifier, Direction::Release);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_waits_for_held_keys_but_not_forever_or_after_cancel() {
        use std::cell::Cell;
        let cancel = AtomicBool::new(false);
        let polls = Cell::new(0);
        let after = |n: u32| {
            polls.set(polls.get() + 1);
            polls.get() >= n
        };
        assert!(
            keys_lifted(&cancel, || after(5)),
            "released on the fifth look"
        );
        assert_eq!(polls.get(), 5);
        assert!(!keys_lifted(&cancel, || false), "never released");
        assert!(
            !keys_lifted(&cancel, || {
                cancel.store(true, Ordering::Relaxed);
                true
            }),
            "cancelled while waiting: nothing is pasted"
        );
    }

    #[test]
    fn a_text_that_never_arrived_is_remembered() {
        let config = OutputConfig {
            method: OutputMethod::Paste,
            ..OutputConfig::default()
        };
        // Cancelled, so the test touches neither the clipboard nor the keyboard.
        assert!(deliver("lost words", &config, &AtomicBool::new(true)).is_err());
        assert_eq!(LAST_TEXT.lock().unwrap().as_deref(), Some("lost words"));
    }

    #[test]
    fn the_selection_wins_and_blank_text_falls_through() {
        let some = |t: &str| Some(t.to_string());
        assert_eq!(first_text([some("picked"), some("copied")]), some("picked"));
        assert_eq!(first_text([some("  \n"), some("copied")]), some("copied"));
        assert_eq!(first_text([None, some("copied")]), some("copied"));
        assert_eq!(first_text([None, some(" ")]), None);
    }

    #[test]
    fn typed_text_is_split_at_line_breaks() {
        assert_eq!(type_lines("one"), vec!["one"]);
        assert_eq!(type_lines("a\nb\r\n\nc"), vec!["a", "b", "", "c"]);
        assert_eq!(type_lines(""), vec![""]);
    }

    #[test]
    fn each_window_gets_the_paste_its_defaults_understand() {
        let class = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        for terminal in [
            &["terminator", "Terminator"][..],
            &["gnome-terminal-server", "Gnome-terminal"],
            &["mate-terminal", "Mate-terminal"],
            &["xfce4-terminal", "Xfce4-terminal"],
            &["kitty", "kitty"],
            &["Alacritty", "Alacritty"],
            &["org.wezfurlong.wezterm", "org.wezfurlong.wezterm"],
            &["konsole", "konsole"],
            &["st-256color", "st-256color"],
        ] {
            assert_eq!(
                keys_for_window(&class(terminal)),
                PasteKeys::CtrlShiftV,
                "{terminal:?}"
            );
        }
        for xterm in [
            &["xterm", "XTerm"][..],
            &["uxterm", "UXTerm"],
            &["urxvt", "URxvt"],
        ] {
            assert_eq!(
                keys_for_window(&class(xterm)),
                PasteKeys::ShiftInsert,
                "{xterm:?}"
            );
        }
        for app in [
            &["Navigator", "firefox"][..],
            &["code", "Code"],
            &["libreoffice", "libreoffice-writer"],
            &["warpinator", "Warpinator"],
            &["nemo", "Nemo"],
            &[],
        ] {
            assert_eq!(keys_for_window(&class(app)), PasteKeys::CtrlV, "{app:?}");
        }
    }

    #[test]
    fn a_chosen_shortcut_is_sent_as_is() {
        assert_eq!(resolve_keys(PasteShortcut::CtrlV), PasteKeys::CtrlV);
        assert_eq!(
            resolve_keys(PasteShortcut::CtrlShiftV),
            PasteKeys::CtrlShiftV
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn paste_shortcuts() {
        assert_eq!(
            paste_keys(PasteKeys::CtrlV),
            (vec![Key::Control], Key::Unicode('v'))
        );
        assert_eq!(
            paste_keys(PasteKeys::CtrlShiftV),
            (vec![Key::Control, Key::Shift], Key::Unicode('v'))
        );
        assert_eq!(
            paste_keys(PasteKeys::ShiftInsert),
            (vec![Key::Shift], Key::Insert)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_paste_and_copy_use_fixed_cmd_keycodes() {
        for keys in [
            PasteKeys::CtrlV,
            PasteKeys::CtrlShiftV,
            PasteKeys::ShiftInsert,
        ] {
            assert_eq!(paste_keys(keys), (vec![Key::Meta], Key::Other(0x09)));
        }
        assert_eq!(copy_keys(), (vec![Key::Meta], Key::Other(0x08)));
    }
}

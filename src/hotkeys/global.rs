//! Global hotkeys on macOS and Windows through the `global-hotkey` crate.
//!
//! Not compiled on Linux: keep this file small and conservative.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use super::{CAPTURE_TIMEOUT, CaptureOutcome, HotkeySpec, KeySpec, Mods};
use crate::config::HotkeyConfig;
use crate::engine::{Command, Role};
use crate::i18n;

const LETTERS: [Code; 26] = [
    Code::KeyA,
    Code::KeyB,
    Code::KeyC,
    Code::KeyD,
    Code::KeyE,
    Code::KeyF,
    Code::KeyG,
    Code::KeyH,
    Code::KeyI,
    Code::KeyJ,
    Code::KeyK,
    Code::KeyL,
    Code::KeyM,
    Code::KeyN,
    Code::KeyO,
    Code::KeyP,
    Code::KeyQ,
    Code::KeyR,
    Code::KeyS,
    Code::KeyT,
    Code::KeyU,
    Code::KeyV,
    Code::KeyW,
    Code::KeyX,
    Code::KeyY,
    Code::KeyZ,
];
const DIGITS: [Code; 10] = [
    Code::Digit0,
    Code::Digit1,
    Code::Digit2,
    Code::Digit3,
    Code::Digit4,
    Code::Digit5,
    Code::Digit6,
    Code::Digit7,
    Code::Digit8,
    Code::Digit9,
];
const FUNCTION_KEYS: [Code; 20] = [
    Code::F1,
    Code::F2,
    Code::F3,
    Code::F4,
    Code::F5,
    Code::F6,
    Code::F7,
    Code::F8,
    Code::F9,
    Code::F10,
    Code::F11,
    Code::F12,
    Code::F13,
    Code::F14,
    Code::F15,
    Code::F16,
    Code::F17,
    Code::F18,
    Code::F19,
    Code::F20,
];

fn code_for(raw: u32) -> Option<Code> {
    Some(match raw {
        0x61..=0x7a => LETTERS[(raw - 0x61) as usize],
        0x30..=0x39 => DIGITS[(raw - 0x30) as usize],
        0xffbe..=0xffd1 => FUNCTION_KEYS[(raw - 0xffbe) as usize],
        0x2f => Code::Slash,
        0x2e => Code::Period,
        0x2c => Code::Comma,
        0x3b => Code::Semicolon,
        0x27 => Code::Quote,
        0x5b => Code::BracketLeft,
        0x5d => Code::BracketRight,
        0x5c => Code::Backslash,
        0x2d => Code::Minus,
        0x3d => Code::Equal,
        0x60 => Code::Backquote,
        0x20 => Code::Space,
        0xff0d => Code::Enter,
        0xff09 => Code::Tab,
        0xff1b => Code::Escape,
        0xff08 => Code::Backspace,
        0xffff => Code::Delete,
        0xff63 => Code::Insert,
        0xff50 => Code::Home,
        0xff57 => Code::End,
        0xff55 => Code::PageUp,
        0xff56 => Code::PageDown,
        0xff51 => Code::ArrowLeft,
        0xff52 => Code::ArrowUp,
        0xff53 => Code::ArrowRight,
        0xff54 => Code::ArrowDown,
        _ => return None,
    })
}

pub fn to_global_hotkey(spec: &HotkeySpec) -> Result<HotKey, String> {
    let KeySpec::Sym(raw) = spec.key else {
        return Err(format!(
            "{spec}: keycode:NNN keys are only available on Linux"
        ));
    };
    let code = code_for(raw)
        .ok_or_else(|| format!("{spec}: this key cannot be used as a hotkey on this platform"))?;
    let mut mods = Modifiers::empty();
    for (flag, modifier) in [
        (Mods::CTRL, Modifiers::CONTROL),
        (Mods::SHIFT, Modifiers::SHIFT),
        (Mods::ALT, Modifiers::ALT),
        (Mods::SUPER, Modifiers::META),
    ] {
        if spec.mods.contains(flag) {
            mods |= modifier;
        }
    }
    Ok(HotKey::new((!mods.is_empty()).then_some(mods), code))
}

/// Windows virtual-key code (`VK_OEM_*`) that `global-hotkey` registers for each
/// OEM punctuation keysym. On non-US keyboard layouts these virtual keys produce
/// different printed characters (for example, `VK_OEM_2` is `/` on US keyboards
/// and `#` on German keyboards).
#[cfg(any(target_os = "windows", test))]
pub(super) fn windows_oem_vk(raw: u32) -> Option<u16> {
    Some(match raw {
        0x3b => 0xBA, // Semicolon -> VK_OEM_1
        0x3d => 0xBB, // Equal -> VK_OEM_PLUS
        0x2c => 0xBC, // Comma -> VK_OEM_COMMA
        0x2d => 0xBD, // Minus -> VK_OEM_MINUS
        0x2e => 0xBE, // Period -> VK_OEM_PERIOD
        0x2f => 0xBF, // Slash -> VK_OEM_2
        0x60 => 0xC0, // Backquote -> VK_OEM_3
        0x5b => 0xDB, // BracketLeft -> VK_OEM_4
        0x5c => 0xDC, // Backslash -> VK_OEM_5
        0x5d => 0xDD, // BracketRight -> VK_OEM_6
        0x27 => 0xDE, // Quote -> VK_OEM_7
        _ => return None,
    })
}

/// The Windows virtual-key code of a hotkey's key, for every key `code_for` knows.
#[cfg(any(target_os = "windows", test))]
fn windows_vk(raw: u32) -> Option<u16> {
    Some(match raw {
        0x61..=0x7a => (raw - 0x20) as u16,              // VK_A..=VK_Z
        0x30..=0x39 => raw as u16,                       // VK_0..=VK_9
        0xffbe..=0xffd1 => (raw - 0xffbe) as u16 + 0x70, // VK_F1..=VK_F20
        0x20 => 0x20,                                    // VK_SPACE
        0xff0d => 0x0D,                                  // VK_RETURN
        0xff09 => 0x09,                                  // VK_TAB
        0xff1b => 0x1B,                                  // VK_ESCAPE
        0xff08 => 0x08,                                  // VK_BACK
        0xffff => 0x2E,                                  // VK_DELETE
        0xff63 => 0x2D,                                  // VK_INSERT
        0xff50 => 0x24,                                  // VK_HOME
        0xff57 => 0x23,                                  // VK_END
        0xff55 => 0x21,                                  // VK_PRIOR
        0xff56 => 0x22,                                  // VK_NEXT
        0xff51 => 0x25,                                  // VK_LEFT
        0xff52 => 0x26,                                  // VK_UP
        0xff53 => 0x27,                                  // VK_RIGHT
        0xff54 => 0x28,                                  // VK_DOWN
        _ => return windows_oem_vk(raw),
    })
}

/// Converts a `MapVirtualKeyW(..., MAPVK_VK_TO_CHAR)` result into a printable
/// keycap label for the active keyboard layout.
#[cfg(any(target_os = "windows", test))]
pub(super) fn format_layout_char(mapped: u32) -> Option<String> {
    // Bit 31 flags dead keys (such as `^` and `´` on German layouts); the base
    // character code unit still sits in the low 16 bits.
    let code = mapped & 0xFFFF;
    if code == 0 {
        return None;
    }
    let ch = char::from_u32(code)?;
    if ch.is_whitespace() || ch.is_control() {
        return None;
    }
    // Uppercase single-codepoint letters (e.g. `ü` -> `Ü`) to match printed
    // keycaps, while keeping characters whose uppercase expands (like `ß` -> `SS`).
    let mut upper = ch.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(u), None) => Some(u.to_string()),
        _ => Some(ch.to_string()),
    }
}

/// Returns the actual keycap label on the active Windows keyboard layout for an
/// OEM punctuation keysym, so UI chips match the physical key `RegisterHotKey`
/// triggers on (e.g. `Ctrl+#` instead of `Ctrl+/` on German keyboards).
#[cfg(target_os = "windows")]
pub(super) fn layout_key_label(raw: u32) -> Option<String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_CHAR, MapVirtualKeyW};

    let vk = windows_oem_vk(raw)?;
    // SAFETY: `MapVirtualKeyW` is a stateless lookup against the thread's active layout.
    let mapped = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_CHAR) };
    format_layout_char(mapped)
}

/// Registered hotkeys; must be created and used on the main thread.
pub struct Hotkeys {
    manager: GlobalHotKeyManager,
    registered: Vec<HotKey>,
    wanted: Vec<(Role, HotKey)>,
    roles: Arc<Mutex<HashMap<u32, Role>>>,
    /// The virtual key of each hotkey id, to hold back its repeats.
    #[cfg(target_os = "windows")]
    keys: Arc<Mutex<HashMap<u32, u16>>>,
}

impl Hotkeys {
    pub fn new(engine: Sender<Command>) -> Result<Self, String> {
        let manager = GlobalHotKeyManager::new()
            .map_err(|e| format!("Global hotkeys are unavailable: {e}"))?;
        let roles: Arc<Mutex<HashMap<u32, Role>>> = Arc::default();
        let thread_roles = Arc::clone(&roles);
        #[cfg(target_os = "windows")]
        let keys: Arc<Mutex<HashMap<u32, u16>>> = Arc::default();
        #[cfg(target_os = "windows")]
        let thread_keys = Arc::clone(&keys);
        std::thread::Builder::new()
            .name("hotkeys".into())
            .spawn(move || {
                while let Ok(event) = GlobalHotKeyEvent::receiver().recv() {
                    let role = thread_roles
                        .lock()
                        .ok()
                        .and_then(|map| map.get(&event.id).copied());
                    let Some(role) = role else { continue };
                    #[cfg(target_os = "windows")]
                    if event.state == HotKeyState::Pressed
                        && let Some(vk) = thread_keys
                            .lock()
                            .ok()
                            .and_then(|map| map.get(&event.id).copied())
                    {
                        super::held_key::swallow_until_released(vk);
                    }
                    let command = match event.state {
                        HotKeyState::Pressed => Command::Press(role),
                        HotKeyState::Released => Command::Release(role),
                    };
                    if engine.send(command).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("Could not start the hotkey thread: {e}"))?;
        Ok(Self {
            manager,
            registered: Vec::new(),
            wanted: Vec::new(),
            roles,
            #[cfg(target_os = "windows")]
            keys,
        })
    }

    fn register_wanted(&mut self) -> Vec<(Role, String)> {
        let mut map = HashMap::new();
        let mut errors = Vec::new();
        for (role, hotkey) in self.wanted.clone() {
            match self.manager.register(hotkey) {
                Ok(()) => {
                    self.registered.push(hotkey);
                    map.insert(hotkey.id(), role);
                }
                Err(global_hotkey::Error::AlreadyRegistered(_)) => {
                    errors.push((role, i18n::t("settings.hotkeys.in_use").to_string()));
                }
                Err(e) => errors.push((role, format!("could not register hotkey: {e}"))),
            }
        }
        if let Ok(mut roles) = self.roles.lock() {
            *roles = map;
        }
        errors
    }

    fn unregister_all(&mut self) {
        for hotkey in self.registered.drain(..) {
            let _ = self.manager.unregister(hotkey);
        }
    }

    pub fn apply(&mut self, config: &HotkeyConfig) -> Vec<(Role, String)> {
        self.unregister_all();
        self.wanted.clear();
        let mut errors = Vec::new();
        for role in Role::ALL {
            let text = config.active(role);
            if text.is_empty() {
                continue;
            }
            let spec = super::parse(text);
            match spec.and_then(|spec| Ok((to_global_hotkey(&spec)?, spec))) {
                Ok((hotkey, _spec)) => {
                    #[cfg(target_os = "windows")]
                    if let KeySpec::Sym(raw) = _spec.key
                        && let Some(vk) = windows_vk(raw)
                        && let Ok(mut keys) = self.keys.lock()
                    {
                        keys.insert(hotkey.id(), vk);
                    }
                    self.wanted.push((role, hotkey));
                }
                Err(e) => errors.push((role, e)),
            }
        }
        errors.extend(self.register_wanted());
        errors
    }

    pub fn suspend(&mut self) {
        self.unregister_all();
    }

    pub fn resume(&mut self) -> Vec<(Role, String)> {
        self.unregister_all();
        self.register_wanted()
    }
}

/// Capture on macOS is fed from the window's own key events (see the Settings window).
/// It ends with a key, Escape, `cancel`, or the same 10 second timeout as on Linux;
/// whichever way it ends, `poll` returns the outcome once and the caller resumes hotkeys.
pub struct Capture {
    rx: Receiver<CaptureOutcome>,
    tx: Sender<CaptureOutcome>,
    started: Instant,
    ended: AtomicBool,
}

impl Capture {
    pub fn start(wake: impl Fn() + Send + 'static) -> Capture {
        let (tx, rx) = mpsc::channel();
        // Wake the UI when time is up so `poll` runs even if nothing else repaints.
        let _ = std::thread::Builder::new()
            .name("hotkey-capture".into())
            .spawn(move || {
                std::thread::sleep(CAPTURE_TIMEOUT);
                wake();
            });
        Capture {
            rx,
            tx,
            started: Instant::now(),
            ended: AtomicBool::new(false),
        }
    }

    pub fn sender(&self) -> Sender<CaptureOutcome> {
        self.tx.clone()
    }

    /// Ends the capture early (the Settings window closed); `poll` reports `Cancelled`.
    pub fn cancel(&self) {
        let _ = self.tx.send(CaptureOutcome::Cancelled);
    }

    pub fn poll(&self) -> Option<CaptureOutcome> {
        if self.ended.load(Ordering::Relaxed) {
            return None;
        }
        let outcome = match self.rx.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(_) if self.started.elapsed() >= CAPTURE_TIMEOUT => Some(CaptureOutcome::Failed(
                i18n::t("settings.hotkeys.capture_timeout").into(),
            )),
            Err(_) => None,
        };
        if outcome.is_some() {
            self.ended.store(true, Ordering::Relaxed);
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_supported_keys_and_rejects_linux_only_specs() {
        for text in [
            "Ctrl+/",
            "Ctrl+Shift+/",
            "Ctrl+.",
            "Ctrl+Alt+P",
            "Cmd+Shift+4",
            "F1",
            "F12",
            "F13",
            "F20",
            "Ctrl+Page_Up",
            "Ctrl+Return",
            "Ctrl+Space",
            "Alt+Left",
            "Alt+Right",
            "Alt+Up",
            "Alt+Down",
        ] {
            let spec = super::super::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            assert!(to_global_hotkey(&spec).is_ok(), "{text}");
        }
        assert!(super::super::parse("keycode:201").is_err());
        assert!(super::super::parse("Shift+Super+XF86TouchpadOff").is_err());
        assert!(super::super::parse("Super+F23").is_err());
    }

    #[test]
    fn every_hotkey_key_has_a_windows_virtual_key() {
        let keys: Vec<(u32, u16)> = (0..=0xffff)
            .filter(|raw| code_for(*raw).is_some())
            .map(|raw| (raw, windows_vk(raw).unwrap_or_else(|| panic!("{raw:#x}"))))
            .collect();
        let distinct: std::collections::HashSet<u16> = keys.iter().map(|(_, vk)| *vk).collect();
        assert_eq!(distinct.len(), keys.len(), "no two keys share a code");
        assert_eq!(windows_vk(' ' as u32), Some(0x20));
        assert_eq!(windows_vk('a' as u32), Some(0x41));
        assert_eq!(windows_vk(0xffd1), Some(0x83)); // F20
    }

    #[test]
    fn capture_reports_cancel_and_sent_hotkey_once() {
        let cap = Capture::start(|| {});
        cap.cancel();
        assert_eq!(cap.poll(), Some(CaptureOutcome::Cancelled));
        assert_eq!(cap.poll(), None);

        let cap = Capture::start(|| {});
        let _ = cap.sender().send(CaptureOutcome::Hotkey("Ctrl+/".into()));
        assert_eq!(cap.poll(), Some(CaptureOutcome::Hotkey("Ctrl+/".into())));
        assert_eq!(cap.poll(), None);
    }

    #[test]
    fn windows_oem_vk_and_layout_char_handle_german_keycaps() {
        assert_eq!(windows_oem_vk('/' as u32), Some(0xBF)); // VK_OEM_2
        assert_eq!(windows_oem_vk('-' as u32), Some(0xBD)); // VK_OEM_MINUS
        assert_eq!(windows_oem_vk(';' as u32), Some(0xBA)); // VK_OEM_1
        assert_eq!(windows_oem_vk('a' as u32), None);

        assert_eq!(format_layout_char('#' as u32), Some("#".into()));
        assert_eq!(format_layout_char('ü' as u32), Some("Ü".into()));
        assert_eq!(format_layout_char('ö' as u32), Some("Ö".into()));
        assert_eq!(format_layout_char('ä' as u32), Some("Ä".into()));
        assert_eq!(format_layout_char('ß' as u32), Some("ß".into()));
        // Dead keys have bit 31 set by MapVirtualKeyW(MAPVK_VK_TO_CHAR).
        assert_eq!(
            format_layout_char(0x8000_0000 | ('^' as u32)),
            Some("^".into())
        );
        assert_eq!(
            format_layout_char(0x8000_0000 | ('´' as u32)),
            Some("´".into())
        );
        assert_eq!(format_layout_char(0), None);
        assert_eq!(format_layout_char(' ' as u32), None);
        assert_eq!(format_layout_char(0x1B), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_oem_vk_constants_match_win32() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
            VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS,
        };

        assert_eq!(windows_oem_vk(';' as u32), Some(VK_OEM_1));
        assert_eq!(windows_oem_vk('=' as u32), Some(VK_OEM_PLUS));
        assert_eq!(windows_oem_vk(',' as u32), Some(VK_OEM_COMMA));
        assert_eq!(windows_oem_vk('-' as u32), Some(VK_OEM_MINUS));
        assert_eq!(windows_oem_vk('.' as u32), Some(VK_OEM_PERIOD));
        assert_eq!(windows_oem_vk('/' as u32), Some(VK_OEM_2));
        assert_eq!(windows_oem_vk('`' as u32), Some(VK_OEM_3));
        assert_eq!(windows_oem_vk('[' as u32), Some(VK_OEM_4));
        assert_eq!(windows_oem_vk('\\' as u32), Some(VK_OEM_5));
        assert_eq!(windows_oem_vk(']' as u32), Some(VK_OEM_6));
        assert_eq!(windows_oem_vk('\'' as u32), Some(VK_OEM_7));
    }
}

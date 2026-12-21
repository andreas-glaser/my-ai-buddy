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

/// Registered hotkeys; must be created and used on the main thread.
pub struct Hotkeys {
    manager: GlobalHotKeyManager,
    registered: Vec<HotKey>,
    wanted: Vec<(Role, HotKey)>,
    roles: Arc<Mutex<HashMap<u32, Role>>>,
}

impl Hotkeys {
    pub fn new(engine: Sender<Command>) -> Result<Self, String> {
        let manager = GlobalHotKeyManager::new()
            .map_err(|e| format!("Global hotkeys are unavailable: {e}"))?;
        let roles: Arc<Mutex<HashMap<u32, Role>>> = Arc::default();
        let thread_roles = Arc::clone(&roles);
        std::thread::Builder::new()
            .name("hotkeys".into())
            .spawn(move || {
                while let Ok(event) = GlobalHotKeyEvent::receiver().recv() {
                    let role = thread_roles
                        .lock()
                        .ok()
                        .and_then(|map| map.get(&event.id).copied());
                    let Some(role) = role else { continue };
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
            match super::parse(text).and_then(|spec| to_global_hotkey(&spec)) {
                Ok(hotkey) => self.wanted.push((role, hotkey)),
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
                "No key was pressed within 10 seconds".into(),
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
}

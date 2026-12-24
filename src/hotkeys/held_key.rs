//! Keeps a held hotkey from typing on Windows.
//!
//! `RegisterHotKey` hides the key only while its modifiers are down. Let go of
//! `AltGr` first and a still held Space types spaces into the document. While a
//! hotkey is held, a low-level keyboard hook drops the repeats of that one key.
//! It looks at nothing else, keeps nothing, and is gone once the key is up.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, KillTimer,
    LLKHF_INJECTED, MSG, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// The virtual key whose repeats are dropped; 0 for none.
static HELD: AtomicU32 = AtomicU32::new(0);
/// How often the hook's thread looks whether the key is up, should the hook
/// miss that (a locked screen, for example).
const LOOK_EVERY: Duration = Duration::from_millis(50);

fn is_down(vk: u16) -> bool {
    // SAFETY: only queries the key's state; the high bit is set while it is down.
    unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
}

/// Drops the repeats of `vk` until it is released. Returns at once.
pub fn swallow_until_released(vk: u16) {
    // One hook at a time: a second hotkey pressed meanwhile keeps the first.
    if !is_down(vk)
        || HELD
            .compare_exchange(0, u32::from(vk), Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("held-key".into())
        .spawn(move || {
            run_hook(vk);
            HELD.store(0, Ordering::Relaxed);
        });
    if spawned.is_err() {
        HELD.store(0, Ordering::Relaxed);
        log::warn!("could not start the held key thread");
    }
}

fn run_hook(vk: u16) {
    // SAFETY: the hook procedure is a static function; the hook and the timer
    // belong to this thread, which pumps messages for them and removes both.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module, 0);
        if hook.is_null() {
            log::warn!("could not hold back the hotkey's repeats");
            return;
        }
        let nobody = std::ptr::null_mut();
        let timer = SetTimer(nobody, 0, LOOK_EVERY.as_millis() as u32, None);
        let mut message: MSG = std::mem::zeroed();
        // Windows calls `on_key` inside `GetMessageW`; the timer ends the wait.
        while timer != 0
            && is_down(vk)
            && HELD.load(Ordering::Relaxed) != 0
            && GetMessageW(&mut message, nobody, 0, 0) > 0
        {
            DispatchMessageW(&message);
        }
        if timer != 0 {
            KillTimer(nobody, timer);
        }
        UnhookWindowsHookEx(hook);
    }
}

unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION Windows passes a valid KBDLLHOOKSTRUCT.
        let key = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let physical = key.flags & LLKHF_INJECTED == 0;
        if physical && key.vkCode == HELD.load(Ordering::Relaxed) {
            match wparam as u32 {
                WM_KEYDOWN | WM_SYSKEYDOWN => return 1,
                // Passed on; the next press is the user's own again.
                WM_KEYUP | WM_SYSKEYUP => HELD.store(0, Ordering::Relaxed),
                _ => {}
            }
        }
    }
    // SAFETY: passes the event on unchanged; the first argument is ignored.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

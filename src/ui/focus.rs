//! Brings a managed MyAIBuddy window forward as a real user-activated window.
//!
//! On Linux X11, `winit`'s `focus_window()` has two issues for hotkey- and
//! tray-opened viewports under window managers with focus-stealing prevention
//! (such as Cinnamon/Muffin and GNOME/Mutter):
//! 1. On the first frame after `show_viewport_immediate`, `winit` still considers
//!    the window `Visibility::YesWait` and silently drops `focus_window()`.
//! 2. Even on a mapped window, `winit` sends `_NET_ACTIVE_WINDOW` with
//!    `source = 1` (application) and `timestamp = 0` (`CurrentTime`) and never
//!    sets `_NET_WM_USER_TIME`, so the WM refuses to activate it and Alt-Tab
//!    does not treat it as the active MRU window.
//!
//! Here we wait briefly for the WM to register our `(pid, title)` window in
//! `_NET_CLIENT_LIST`, obtain a real X11 server timestamp (ICCCM §2.1), set
//! `_NET_WM_USER_TIME`, and send `_NET_ACTIVE_WINDOW` with `source = 2`.

use eframe::egui;

// Reuse(ui, focus, x11): activate a managed window with proper X11 user time and MRU ordering
/// Focuses the managed window titled `title`. On Linux X11 this runs off the UI
/// thread with a real X11 server timestamp; elsewhere it uses egui's Focus command.
pub fn activate(ctx: &egui::Context, title: &'static str) {
    #[cfg(target_os = "linux")]
    {
        let _ = ctx;
        if let Err(e) = std::thread::Builder::new()
            .name("window-activate".into())
            .spawn(move || x11_activate_own_window(title))
        {
            log::warn!("could not start window activation thread: {e}");
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = title;
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }
}

/// EWMH `_NET_ACTIVE_WINDOW` 32-bit payload: source indication `2` (user/pager
/// activation), real X11 server timestamp, and the currently active window.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn activation_message_data(server_time: u32, active_window: u32) -> [u32; 5] {
    [2, server_time, active_window, 0, 0]
}

/// Whether a follow-up activation attempt is safe: only if our window is still
/// not active AND the active window has not changed to some third window since
/// our first attempt (so we never steal focus if the user already switched away).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn should_retry_activation(target: u32, initial_active: u32, now_active: u32) -> bool {
    now_active != target && now_active == initial_active
}

#[cfg(target_os = "linux")]
fn x11_activate_own_window(title: &str) {
    use std::thread;
    use std::time::{Duration, Instant};

    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, Window,
    };
    use x11rb::wrapper::ConnectionExt as _;

    const WAIT_TIMEOUT: Duration = Duration::from_millis(600);
    const POLL_INTERVAL: Duration = Duration::from_millis(10);
    const RETRY_DELAY: Duration = Duration::from_millis(40);
    const MAX_RETRIES: usize = 3;

    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return;
    };
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return;
    };
    let root = screen.root;
    let intern = |name: &[u8]| -> Option<Atom> {
        conn.intern_atom(false, name)
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
    };
    let Some(client_list) = intern(b"_NET_CLIENT_LIST") else {
        return;
    };
    let Some(active_atom) = intern(b"_NET_ACTIVE_WINDOW") else {
        return;
    };
    let Some(pid_atom) = intern(b"_NET_WM_PID") else {
        return;
    };
    let Some(net_wm_name) = intern(b"_NET_WM_NAME") else {
        return;
    };
    let Some(user_time_atom) = intern(b"_NET_WM_USER_TIME") else {
        return;
    };
    let Some(utf8_string) = intern(b"UTF8_STRING") else {
        return;
    };

    let my_pid = std::process::id();
    let deadline = Instant::now() + WAIT_TIMEOUT;
    let win = loop {
        if let Some(found) = find_own_window(
            &conn,
            root,
            client_list,
            pid_atom,
            net_wm_name,
            utf8_string,
            my_pid,
            title,
        ) {
            break found;
        }
        if Instant::now() >= deadline {
            log::debug!("window {title:?} did not appear in _NET_CLIENT_LIST in time");
            return;
        }
        thread::sleep(POLL_INTERVAL);
    };

    let read_active = || -> u32 {
        conn.get_property(false, root, active_atom, AtomEnum::WINDOW, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32()?.next())
            .unwrap_or(0)
    };

    let send_activate = |win: Window, active: u32| {
        let server_time = x11_server_time(&conn, root, user_time_atom).unwrap_or(0);
        if server_time != 0 {
            let _ = conn.change_property32(
                x11rb::protocol::xproto::PropMode::REPLACE,
                win,
                user_time_atom,
                AtomEnum::CARDINAL,
                &[server_time],
            );
        }
        let event = ClientMessageEvent::new(
            32,
            win,
            active_atom,
            activation_message_data(server_time, active),
        );
        let _ = conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        );
        let _ = conn.flush();
    };

    let initial_active = read_active();
    send_activate(win, initial_active);

    // If the WM was still finishing initial map placement or processing hotkey
    // release when the first message arrived, retry briefly — stopping the
    // moment our window is active or if the user switched to a third window.
    for _ in 0..MAX_RETRIES {
        thread::sleep(RETRY_DELAY);
        let now_active = read_active();
        if !should_retry_activation(win, initial_active, now_active) {
            break;
        }
        send_activate(win, now_active);
    }
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn find_own_window(
    conn: &x11rb::rust_connection::RustConnection,
    root: u32,
    client_list: u32,
    pid_atom: u32,
    net_wm_name: u32,
    utf8_string: u32,
    my_pid: u32,
    wanted_title: &str,
) -> Option<u32> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

    let reply = conn
        .get_property(false, root, client_list, AtomEnum::WINDOW, 0, 4096)
        .ok()?
        .reply()
        .ok()?;
    let windows: Vec<u32> = reply.value32()?.collect();
    // Search newest first in case an older instance is still tearing down.
    for win in windows.into_iter().rev() {
        let pid = conn
            .get_property(false, win, pid_atom, AtomEnum::CARDINAL, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32()?.next());
        if pid != Some(my_pid) {
            continue;
        }
        let title = conn
            .get_property(false, win, net_wm_name, utf8_string, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|r| !r.value.is_empty())
            .and_then(|r| String::from_utf8(r.value).ok())
            .or_else(|| {
                conn.get_property(false, win, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .filter(|r| !r.value.is_empty())
                    .map(|r| String::from_utf8_lossy(&r.value).into_owned())
            });
        if title.as_deref() == Some(wanted_title) {
            return Some(win);
        }
    }
    None
}

/// Fetches the current X11 server timestamp via a zero-length `PropertyNotify`
/// on a temporary unmapped `InputOnly` window (ICCCM §2.1 / `gdk_x11_get_server_time`).
#[cfg(target_os = "linux")]
fn x11_server_time(
    conn: &x11rb::rust_connection::RustConnection,
    root: u32,
    scratch_atom: u32,
) -> Option<u32> {
    use std::thread;
    use std::time::{Duration, Instant};

    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass,
    };

    let dummy = conn.generate_id().ok()?;
    let aux = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    conn.create_window(
        0,
        dummy,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &aux,
    )
    .ok()?;
    let _ = conn.change_property(
        PropMode::APPEND,
        dummy,
        scratch_atom,
        AtomEnum::CARDINAL,
        32,
        0,
        &[],
    );
    conn.flush().ok()?;

    let deadline = Instant::now() + Duration::from_millis(100);
    let mut time = None;
    while Instant::now() < deadline {
        match conn.poll_for_event() {
            Ok(Some(Event::PropertyNotify(ev))) if ev.window == dummy => {
                time = Some(ev.time);
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) => thread::sleep(Duration::from_millis(2)),
            Err(_) => break,
        }
    }
    let _ = conn.destroy_window(dummy);
    let _ = conn.flush();
    time
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_payload_uses_pager_source_and_server_timestamp() {
        assert_eq!(
            activation_message_data(12345, 0x420001),
            [2, 12345, 0x420001, 0, 0]
        );
        assert_eq!(activation_message_data(0, 0), [2, 0, 0, 0, 0]);
    }

    #[test]
    fn retry_runs_only_when_initial_window_kept_focus() {
        assert!(
            should_retry_activation(100, 50, 50),
            "retry when WM left focus on the previous window"
        );
        assert!(
            !should_retry_activation(100, 50, 100),
            "stop once target window is active"
        );
        assert!(
            !should_retry_activation(100, 50, 75),
            "never steal focus if the user switched to a third window"
        );
    }
}

//! Global hotkeys on X11, talking to the server directly with x11rb.
//!
//! Why not a hotkey crate: those resolve keys from a fixed table, so hardware keys
//! such as a laptop's Copilot key (keycode 201, keysym XF86TouchpadOff) are
//! unknown to them. Here a hotkey is a keycode plus a modifier mask, resolved from
//! the live keyboard mapping and grabbed on the root window.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::Event;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _, GrabMode, GrabStatus, ModMask};
use x11rb::rust_connection::RustConnection;

use super::{CAPTURE_TIMEOUT, CaptureEvent, CaptureOutcome, HotkeySpec, KeySpec, Mods};
use crate::config::HotkeyConfig;
use crate::engine::{Command, Role};

const SHIFT: u16 = 0x01;
const LOCK: u16 = 0x02;
const CONTROL: u16 = 0x04;
const MOD1: u16 = 0x08; // Alt
const MOD2: u16 = 0x10; // NumLock
const MOD4: u16 = 0x40; // Super
/// If hotkeys are still suspended this long after Record began, the capture
/// ended without the Settings window resuming them; the backend resumes itself.
const SUSPEND_MAX: Duration = Duration::from_secs(CAPTURE_TIMEOUT.as_secs() + 5);
/// How often hotkeys another program holds are tried again; X sends no notice when
/// a grab is released.
const RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// The X modifier mask for the modifiers of a hotkey.
pub fn mod_mask(mods: Mods) -> u16 {
    let mut mask = 0;
    for (flag, bit) in [
        (Mods::SHIFT, SHIFT),
        (Mods::CTRL, CONTROL),
        (Mods::ALT, MOD1),
        (Mods::SUPER, MOD4),
    ] {
        if mods.contains(flag) {
            mask |= bit;
        }
    }
    mask
}

/// X matches grabs on the exact modifier state, so CapsLock and NumLock each need their own grab.
pub fn grab_masks(mods: Mods) -> [u16; 4] {
    lock_variants(mod_mask(mods))
}

fn lock_variants(base: u16) -> [u16; 4] {
    [base, base | LOCK, base | MOD2, base | LOCK | MOD2]
}

/// Drops the lock bits and everything but the four modifiers we grab on.
pub fn clean_state(state: u16) -> u16 {
    state & (SHIFT | CONTROL | MOD1 | MOD4)
}

struct Mapping {
    min_keycode: u8,
    per_keycode: usize,
    keysyms: Vec<u32>,
}

impl Mapping {
    fn fetch(conn: &RustConnection) -> Result<Self, String> {
        let setup = conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let reply = conn
            .get_keyboard_mapping(min, max - min + 1)
            .map(|c| c.reply())
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        Ok(Self {
            min_keycode: min,
            per_keycode: usize::from(reply.keysyms_per_keycode).max(1),
            keysyms: reply.keysyms,
        })
    }

    fn keysym(&self, keycode: u8, column: usize) -> Option<u32> {
        let row = usize::from(keycode.checked_sub(self.min_keycode)?);
        self.keysyms
            .get(row * self.per_keycode + column)
            .copied()
            .filter(|s| *s != 0)
    }

    /// Keycodes that produce the keysym unshifted or shifted (first group only).
    fn keycodes_for(&self, keysym: u32) -> Vec<u8> {
        let rows = self.keysyms.len() / self.per_keycode;
        (0..rows)
            .filter_map(|row| u8::try_from(row + usize::from(self.min_keycode)).ok())
            .filter(|code| (0..2).any(|col| self.keysym(*code, col) == Some(keysym)))
            .collect()
    }
}

struct Grab {
    role: Role,
    keycodes: Vec<u8>,
    mask: u16,
}

/// Which role a key press triggers, if any.
fn match_press(grabs: &[Grab], keycode: u8, state: u16) -> Option<Role> {
    let state = clean_state(state);
    grabs
        .iter()
        .find(|g| g.mask == state && g.keycodes.contains(&keycode))
        .map(|g| g.role)
}

struct Inner {
    wanted: Vec<(Role, HotkeySpec)>,
    grabs: Vec<Grab>,
    /// Keys currently down that triggered a role, so releases can be matched back.
    held: HashMap<u8, Role>,
    suspended: bool,
    suspended_at: Option<Instant>,
}

/// Empties `held` and returns the roles that were down, once each. Their keys are
/// about to be ungrabbed, so the real release may never reach us.
fn drain_held(held: &mut HashMap<u8, Role>) -> Vec<Role> {
    let mut roles = Vec::new();
    for (_, role) in held.drain() {
        if !roles.contains(&role) {
            roles.push(role);
        }
    }
    roles
}

fn suspension_expired(suspended_at: Option<Instant>, now: Instant) -> bool {
    suspended_at.is_some_and(|at| now.saturating_duration_since(at) >= SUSPEND_MAX)
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(|p| p.into_inner())
}

fn connect() -> Result<(RustConnection, u32), String> {
    let (conn, screen) = x11rb::connect(None).map_err(|e| {
        format!("Cannot connect to the X server ({e}). Global hotkeys need an X11 session.")
    })?;
    let root = conn.setup().roots[screen].root;
    Ok((conn, root))
}

/// With this flag a held key gives one press and one release instead of repeated pairs.
fn enable_detectable_repeat(conn: &RustConnection) {
    let enabled = conn
        .xkb_use_extension(1, 0)
        .ok()
        .and_then(|c| c.reply().ok())
        .is_some_and(|r| r.supported);
    if enabled {
        let flag = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
        let none = xkb::BoolCtrl::from(0u32);
        let sent =
            conn.xkb_per_client_flags(xkb::ID::USE_CORE_KBD.into(), flag, flag, none, none, none);
        if sent.ok().and_then(|c| c.reply().ok()).is_none() {
            log::warn!("could not enable detectable auto-repeat");
        }
    } else {
        log::warn!("XKB is unavailable; held hotkeys may repeat");
    }
}

fn ungrab_keys(conn: &RustConnection, root: u32, keycodes: &[u8], mask: u16) {
    for keycode in keycodes {
        for mods in lock_variants(mask) {
            let _ = conn.ungrab_key(*keycode, root, ModMask::from(mods));
        }
    }
    let _ = conn.flush();
}

fn ungrab_all(conn: &RustConnection, root: u32, grabs: &mut Vec<Grab>) {
    for grab in grabs.drain(..) {
        ungrab_keys(conn, root, &grab.keycodes, grab.mask);
    }
}

fn grab_one(
    conn: &RustConnection,
    root: u32,
    mapping: &Mapping,
    spec: &HotkeySpec,
) -> Result<(Vec<u8>, u16), String> {
    let keycodes = match spec.key {
        KeySpec::Code(code) => vec![code],
        KeySpec::Sym(sym) => mapping.keycodes_for(sym),
    };
    if keycodes.is_empty() {
        return Err(format!(
            "{spec}: no key on this keyboard layout produces it. Use Record, or keycode:NNN"
        ));
    }
    let mut cookies = Vec::new();
    for keycode in &keycodes {
        for mods in grab_masks(spec.mods) {
            let cookie = conn
                .grab_key(
                    false,
                    root,
                    ModMask::from(mods),
                    *keycode,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )
                .map_err(|e| format!("{spec}: {e}"))?;
            cookies.push(cookie);
        }
    }
    let mut failure = None;
    for cookie in cookies {
        if let Err(error) = cookie.check() {
            failure.get_or_insert(error);
        }
    }
    let base = mod_mask(spec.mods);
    if let Some(error) = failure {
        ungrab_keys(conn, root, &keycodes, base);
        return Err(match error {
            ReplyError::X11Error(e) if e.error_kind == x11rb::protocol::ErrorKind::Access => {
                format!("{spec} is already used by another program")
            }
            other => format!("{spec}: {other}"),
        });
    }
    Ok((keycodes, base))
}

/// Replaces all grabs with ones for `inner.wanted`; returns the ones that failed.
fn regrab(
    conn: &RustConnection,
    root: u32,
    inner: &mut Inner,
    engine: &Sender<Command>,
) -> Vec<(Role, String)> {
    ungrab_all(conn, root, &mut inner.grabs);
    for role in drain_held(&mut inner.held) {
        let _ = engine.send(Command::Release(role));
    }
    if inner.suspended {
        return Vec::new();
    }
    let mapping = match Mapping::fetch(conn) {
        Ok(m) => m,
        Err(e) => {
            return inner
                .wanted
                .iter()
                .map(|(role, _)| (*role, format!("cannot read the keyboard layout: {e}")))
                .collect();
        }
    };
    let mut errors = Vec::new();
    let wanted = inner.wanted.clone();
    for (role, spec) in wanted {
        match grab_one(conn, root, &mapping, &spec) {
            Ok((keycodes, mask)) => inner.grabs.push(Grab {
                role,
                keycodes,
                mask,
            }),
            Err(e) => {
                log::warn!("hotkey not registered: {e}");
                errors.push((role, e));
            }
        }
    }
    let _ = conn.flush();
    errors
}

/// Grabs the wanted hotkeys that are not grabbed yet. Returns the remaining
/// failures when at least one hotkey was newly grabbed, so callers report only changes.
fn grab_missing(
    conn: &RustConnection,
    root: u32,
    inner: &mut Inner,
) -> Option<Vec<(Role, String)>> {
    if inner.suspended {
        return None;
    }
    let missing = ungrabbed(&inner.wanted, &inner.grabs);
    if missing.is_empty() {
        return None;
    }
    let mapping = Mapping::fetch(conn).ok()?;
    let mut errors = Vec::new();
    let mut grabbed = false;
    for (role, spec) in missing {
        match grab_one(conn, root, &mapping, &spec) {
            Ok((keycodes, mask)) => {
                inner.grabs.push(Grab {
                    role,
                    keycodes,
                    mask,
                });
                grabbed = true;
            }
            Err(e) => errors.push((role, e)),
        }
    }
    let _ = conn.flush();
    grabbed.then_some(errors)
}

/// The wanted hotkeys that hold no grab yet.
fn ungrabbed(wanted: &[(Role, HotkeySpec)], grabs: &[Grab]) -> Vec<(Role, HotkeySpec)> {
    wanted
        .iter()
        .filter(|(role, _)| !grabs.iter().any(|g| g.role == *role))
        .cloned()
        .collect()
}

fn retry_loop(conn: &RustConnection, root: u32, inner: &Mutex<Inner>, engine: &Sender<Command>) {
    loop {
        thread::sleep(RETRY_INTERVAL);
        let expired = {
            let mut guard = lock(inner);
            let expired = suspension_expired(guard.suspended_at, Instant::now());
            if expired {
                log::warn!("hotkeys were suspended too long; resuming");
                guard.suspended = false;
                guard.suspended_at = None;
                Some(regrab(conn, root, &mut guard, engine))
            } else {
                None
            }
        };
        let recovered = expired.or_else(|| grab_missing(conn, root, &mut lock(inner)));
        if let Some(errors) = recovered {
            log::info!("a hotkey that was in use became available");
            if engine.send(Command::HotkeyErrors(errors)).is_err() {
                return;
            }
        }
    }
}

/// Registered hotkeys. Created and driven from the main thread.
pub struct Hotkeys {
    conn: Arc<RustConnection>,
    root: u32,
    inner: Arc<Mutex<Inner>>,
    engine: Sender<Command>,
}

impl Hotkeys {
    pub fn new(engine: Sender<Command>) -> Result<Self, String> {
        let (conn, root) = connect()?;
        enable_detectable_repeat(&conn);
        let conn = Arc::new(conn);
        let inner = Arc::new(Mutex::new(Inner {
            wanted: Vec::new(),
            grabs: Vec::new(),
            held: HashMap::new(),
            suspended: false,
            suspended_at: None,
        }));
        let thread_conn = Arc::clone(&conn);
        let thread_inner = Arc::clone(&inner);
        thread::Builder::new()
            .name("hotkeys".into())
            .spawn({
                let engine = engine.clone();
                move || event_loop(&thread_conn, root, &thread_inner, &engine)
            })
            .map_err(|e| format!("Could not start the hotkey thread: {e}"))?;
        let retry_conn = Arc::clone(&conn);
        let retry_inner = Arc::clone(&inner);
        thread::Builder::new()
            .name("hotkey-retry".into())
            .spawn({
                let engine = engine.clone();
                move || retry_loop(&retry_conn, root, &retry_inner, &engine)
            })
            .map_err(|e| format!("Could not start the hotkey thread: {e}"))?;
        Ok(Self {
            conn,
            root,
            inner,
            engine,
        })
    }

    /// Replaces all hotkeys. Returns one message per hotkey that could not be registered;
    /// the others stay active.
    pub fn apply(&mut self, config: &HotkeyConfig) -> Vec<(Role, String)> {
        let mut errors = Vec::new();
        let mut wanted = Vec::new();
        for role in Role::ALL {
            let text = config.active(role);
            if text.is_empty() {
                continue;
            }
            match super::parse(text) {
                Ok(spec) => wanted.push((role, spec)),
                Err(e) => errors.push((role, e)),
            }
        }
        let mut inner = lock(&self.inner);
        inner.wanted = wanted;
        errors.extend(regrab(&self.conn, self.root, &mut inner, &self.engine));
        errors
    }

    /// Releases all grabs (used while recording a new hotkey); `resume` restores them.
    pub fn suspend(&mut self) {
        let mut inner = lock(&self.inner);
        inner.suspended = true;
        inner.suspended_at = Some(Instant::now());
        regrab(&self.conn, self.root, &mut inner, &self.engine);
    }

    pub fn resume(&mut self) -> Vec<(Role, String)> {
        let mut inner = lock(&self.inner);
        inner.suspended = false;
        inner.suspended_at = None;
        regrab(&self.conn, self.root, &mut inner, &self.engine)
    }
}

fn event_loop(conn: &RustConnection, root: u32, inner: &Mutex<Inner>, engine: &Sender<Command>) {
    loop {
        let event = match conn.wait_for_event() {
            Ok(event) => event,
            Err(e) => {
                log::error!("hotkey connection lost: {e}");
                let _ = engine.send(Command::Notice(
                    "Lost the connection to the X server; hotkeys no longer work".into(),
                ));
                return;
            }
        };
        let command = match event {
            Event::KeyPress(e) => {
                let mut inner = lock(inner);
                match match_press(&inner.grabs, e.detail, u16::from(e.state)) {
                    Some(role) if !inner.held.contains_key(&e.detail) => {
                        inner.held.insert(e.detail, role);
                        Some(Command::Press(role))
                    }
                    _ => None,
                }
            }
            Event::KeyRelease(e) => lock(inner).held.remove(&e.detail).map(Command::Release),
            Event::MappingNotify(e) if e.request != xproto::Mapping::POINTER => {
                let errors = {
                    let mut inner = lock(inner);
                    regrab(conn, root, &mut inner, engine)
                };
                Some(Command::HotkeyErrors(errors))
            }
            _ => None,
        };
        if let Some(command) = command
            && engine.send(command).is_err()
        {
            return;
        }
    }
}

// ---------------------------------------------------------------- capture

/// A running "press the new hotkey" capture.
pub struct Capture {
    rx: Receiver<CaptureOutcome>,
    cancel: Arc<AtomicBool>,
}

impl Capture {
    /// Grabs the keyboard on a background thread; `wake` is called when it finishes.
    pub fn start(wake: impl Fn() + Send + 'static) -> Capture {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let spawned = thread::Builder::new().name("hotkey-capture".into()).spawn({
            let tx = tx.clone();
            let cancel = Arc::clone(&cancel);
            move || {
                let outcome = run_capture(&cancel).unwrap_or_else(CaptureOutcome::Failed);
                let _ = tx.send(outcome);
                wake();
            }
        });
        if let Err(e) = spawned {
            let _ = tx.send(CaptureOutcome::Failed(format!(
                "Could not start capture: {e}"
            )));
        }
        Capture { rx, cancel }
    }

    /// Ends the capture early (the Settings window closed). The keyboard grab is
    /// released and `poll` then reports `Cancelled`.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn poll(&self) -> Option<CaptureOutcome> {
        match self.rx.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(CaptureOutcome::Failed(
                "Capture stopped unexpectedly".into(),
            )),
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn run_capture(cancel: &AtomicBool) -> Result<CaptureOutcome, String> {
    let (conn, root) = connect()?;
    enable_detectable_repeat(&conn);
    let mapping = Mapping::fetch(&conn)?;
    let grab = conn
        .grab_keyboard(
            false,
            root,
            x11rb::CURRENT_TIME,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        )
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;
    if grab.status != GrabStatus::SUCCESS {
        return Ok(CaptureOutcome::Failed(
            "Could not take over the keyboard; another program is holding it".into(),
        ));
    }
    let deadline = Instant::now() + CAPTURE_TIMEOUT;
    let mut events = Vec::new();
    let mut down = HashSet::new();
    let outcome = loop {
        loop {
            match conn.poll_for_event() {
                Ok(Some(Event::KeyPress(e))) => {
                    down.insert(e.detail);
                    events.push(CaptureEvent {
                        pressed: true,
                        keycode: e.detail,
                        keysym: mapping.keysym(e.detail, 0),
                    });
                }
                Ok(Some(Event::KeyRelease(e))) => {
                    down.remove(&e.detail);
                    events.push(CaptureEvent {
                        pressed: false,
                        keycode: e.detail,
                        keysym: mapping.keysym(e.detail, 0),
                    });
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) => {
                    return Err(format!("Lost the connection to the X server: {e}"));
                }
            }
        }
        if cancel.load(Ordering::Relaxed) {
            break CaptureOutcome::Cancelled;
        }
        if super::capture_finished(&events, down.is_empty()) {
            break super::capture_result(&events);
        }
        if Instant::now() >= deadline {
            break CaptureOutcome::Failed(
                crate::i18n::t("settings.hotkeys.capture_timeout").into(),
            );
        }
        thread::sleep(Duration::from_millis(8));
    };
    let _ = conn.ungrab_keyboard(x11rb::CURRENT_TIME);
    let _ = conn.flush();
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ungrabbed_hotkeys_are_retried() {
        let wanted = vec![
            (Role::Dictation, super::super::parse("Ctrl+/").unwrap()),
            (Role::Ask, super::super::parse("Ctrl+.").unwrap()),
        ];
        let grabs = vec![Grab {
            role: Role::Ask,
            keycodes: vec![60],
            mask: CONTROL,
        }];
        let missing = ungrabbed(&wanted, &grabs);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].0, Role::Dictation);
        assert!(ungrabbed(&wanted[1..], &grabs).is_empty());
    }

    #[test]
    fn modifier_masks() {
        assert_eq!(mod_mask(Mods::CTRL), CONTROL);
        assert_eq!(mod_mask(Mods::SHIFT | Mods::SUPER), SHIFT | MOD4);
        assert_eq!(
            mod_mask(Mods::CTRL | Mods::ALT | Mods::SHIFT | Mods::SUPER),
            SHIFT | CONTROL | MOD1 | MOD4
        );
        assert_eq!(mod_mask(Mods::default()), 0);
    }

    #[test]
    fn grabs_cover_capslock_and_numlock() {
        let masks = grab_masks(Mods::SHIFT | Mods::SUPER);
        let base = SHIFT | MOD4;
        assert_eq!(masks, [base, base | LOCK, base | MOD2, base | LOCK | MOD2]);
        assert_eq!(masks.iter().collect::<HashSet<_>>().len(), 4);
    }

    #[test]
    fn lock_bits_do_not_change_matching() {
        let grabs = vec![
            Grab {
                role: Role::Dictation,
                keycodes: vec![201],
                mask: SHIFT | MOD4,
            },
            Grab {
                role: Role::Ask,
                keycodes: vec![61],
                mask: CONTROL,
            },
        ];
        let base = SHIFT | MOD4;
        for state in [base, base | LOCK, base | MOD2, base | LOCK | MOD2] {
            assert_eq!(match_press(&grabs, 201, state), Some(Role::Dictation));
        }
        assert_eq!(match_press(&grabs, 201, SHIFT), None);
        assert_eq!(match_press(&grabs, 61, CONTROL | MOD2), Some(Role::Ask));
        assert_eq!(match_press(&grabs, 61, CONTROL | SHIFT), None);
        assert_eq!(match_press(&grabs, 99, CONTROL), None);
    }

    #[test]
    fn mapping_lookup() {
        // keycodes 8..=10, two columns each.
        let mapping = Mapping {
            min_keycode: 8,
            per_keycode: 2,
            keysyms: vec![0x61, 0x41, 0x2f, 0x3f, 0x1008_ffb1, 0],
        };
        assert_eq!(mapping.keycodes_for(0x61), vec![8]);
        assert_eq!(mapping.keycodes_for(0x3f), vec![9]);
        assert_eq!(mapping.keycodes_for(0x1008_ffb1), vec![10]);
        assert!(mapping.keycodes_for(0xffd0).is_empty());
        assert_eq!(mapping.keysym(10, 0), Some(0x1008_ffb1));
        assert_eq!(mapping.keysym(10, 1), None);
        assert_eq!(mapping.keysym(3, 0), None);
    }

    #[test]
    fn held_keys_are_released_before_a_regrab_forgets_them() {
        let mut held = HashMap::from([(61u8, Role::Dictation), (62u8, Role::Dictation)]);
        held.insert(70, Role::Ask);
        let mut roles = drain_held(&mut held);
        roles.sort_by_key(|r| r.label());
        assert_eq!(roles, vec![Role::Ask, Role::Dictation]);
        assert!(held.is_empty());
        assert!(drain_held(&mut held).is_empty());
    }

    #[test]
    fn suspension_expires_after_the_capture_window() {
        let now = Instant::now();
        assert!(!suspension_expired(None, now));
        assert!(!suspension_expired(Some(now), now + CAPTURE_TIMEOUT));
        assert!(suspension_expired(Some(now), now + SUSPEND_MAX));
    }
}

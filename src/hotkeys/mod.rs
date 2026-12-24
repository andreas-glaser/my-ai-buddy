//! Global hotkeys: the string format, how presses become actions, and capture.
//!
//! Format: `Mod+Mod+Key` with mods `Ctrl`, `Shift`, `Alt`, `Super`. `Key` is one
//! printable character, an X keysym name (`F23`, `XF86TouchpadOff`, `space`), or
//! `keycode:NNN` for a physical key that has no keysym. The platform backends
//! (`x11` on Linux, `global` on macOS and Windows) only deal in already parsed specs.

use std::collections::HashMap;
use std::fmt;
use std::sync::OnceLock;
use std::time::Duration;

use xkeysym::Keysym;

use crate::config::HotkeyMode;
use crate::i18n;

#[cfg(target_os = "linux")]
pub mod x11;
#[cfg(target_os = "linux")]
pub use x11::{Capture, Hotkeys};

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod global;
#[cfg(target_os = "windows")]
mod held_key;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub use global::{Capture, Hotkeys};

// ------------------------------------------------------------------ spec

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Mods(u8);

impl Mods {
    pub const SHIFT: Mods = Mods(1);
    pub const CTRL: Mods = Mods(2);
    pub const ALT: Mods = Mods(4);
    pub const SUPER: Mods = Mods(8);

    pub fn contains(self, other: Mods) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for Mods {
    type Output = Mods;
    fn bitor(self, rhs: Mods) -> Mods {
        Mods(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for Mods {
    fn bitor_assign(&mut self, rhs: Mods) {
        self.0 |= rhs.0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeySpec {
    /// An X keysym value.
    Sym(u32),
    /// A raw keycode, for keys without a keysym.
    Code(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HotkeySpec {
    pub mods: Mods,
    pub key: KeySpec,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const KEYSYM_ESCAPE: u32 = 0xff1b;
const KEYSYM_F1: u32 = 0xffbe;
const KEYSYM_F35: u32 = 0xffe0;
const KEYSYM_XF86_FIRST: u32 = 0x1008_ff00;
const KEYSYM_XF86_LAST: u32 = 0x1008_ffff;

/// Ranges in which the keysym tables have named entries.
const NAMED_RANGES: [(u32, u32); 6] = [
    (0x0020, 0xffff),
    (0x1000_fe00, 0x1000_ffff),
    (0x1005_ff00, 0x1005_ffff),
    (0x1007_ff00, 0x1007_ffff),
    (KEYSYM_XF86_FIRST - 0x100, KEYSYM_XF86_LAST),
    (0xfe00_0000, 0xfe00_00ff),
];

/// "XK_slash" -> "slash", "XF86XK_TouchpadOff" -> "XF86TouchpadOff".
fn clean_name(name: &str) -> String {
    name.replacen("XK_", "", 1)
}

struct NameTable {
    exact: HashMap<String, u32>,
    folded: HashMap<String, Vec<u32>>,
}

fn name_table() -> &'static NameTable {
    static TABLE: OnceLock<NameTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut exact = HashMap::new();
        let mut folded: HashMap<String, Vec<u32>> = HashMap::new();
        for (first, last) in NAMED_RANGES {
            for raw in first..=last {
                if let Some(name) = Keysym::new(raw).name() {
                    let name = clean_name(name);
                    folded.entry(name.to_lowercase()).or_default().push(raw);
                    exact.entry(name).or_insert(raw);
                }
            }
        }
        NameTable { exact, folded }
    })
}

/// Names preferred over the first alias the keysym table happens to list.
const PREFERRED_NAMES: [(u32, &str); 2] = [(0xff55, "Page_Up"), (0xff56, "Page_Down")];

pub fn keysym_name(raw: u32) -> Option<String> {
    if let Some((_, name)) = PREFERRED_NAMES.iter().find(|(r, _)| *r == raw) {
        return Some((*name).to_string());
    }
    Keysym::new(raw).name().map(clean_name)
}

fn keysym_from_name(token: &str) -> Option<u32> {
    let lower = token.to_ascii_lowercase();
    if let Some((raw, _)) = PREFERRED_NAMES
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(token))
    {
        return Some(*raw);
    }
    let alias = match lower.as_str() {
        "enter" => Some("Return"),
        "esc" => Some("Escape"),
        "del" => Some("Delete"),
        "pgup" | "pageup" => return Some(0xff55),
        "pgdn" | "pagedown" => return Some(0xff56),
        _ => None,
    };
    let table = name_table();
    let token = alias.unwrap_or(token);
    if let Some(raw) = table.exact.get(token) {
        return Some(*raw);
    }
    match table.folded.get(&token.to_lowercase()).map(Vec::as_slice) {
        Some([only]) => Some(*only),
        _ => None,
    }
}

fn modifier_of_keysym(raw: u32) -> Option<Mods> {
    match raw {
        0xffe1 | 0xffe2 => Some(Mods::SHIFT),
        0xffe3 | 0xffe4 => Some(Mods::CTRL),
        0xffe7..=0xffea => Some(Mods::ALT), // Meta and Alt
        0xffeb | 0xffec => Some(Mods::SUPER),
        _ => None,
    }
}

fn is_function_like(raw: u32) -> bool {
    (KEYSYM_F1..=KEYSYM_F35).contains(&raw) || (KEYSYM_XF86_FIRST..=KEYSYM_XF86_LAST).contains(&raw)
}

fn parse_key(token: &str) -> Result<KeySpec, String> {
    if let Some(code) = token.strip_prefix("keycode:") {
        return match code.trim().parse::<u8>() {
            Ok(n) if n >= 8 => Ok(KeySpec::Code(n)),
            _ => Err(format!("\"{token}\" is not a valid keycode (8 to 255)")),
        };
    }
    let mut chars = token.chars();
    let raw = match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_whitespace() => {
            Some(Keysym::from_char(c.to_ascii_lowercase()).raw())
        }
        _ => keysym_from_name(token),
    };
    match raw {
        Some(0) | None => Err(format!("unknown key \"{token}\"")),
        Some(raw) if modifier_of_keysym(raw).is_some() => {
            Err(format!("\"{token}\" is a modifier; add a main key"))
        }
        Some(raw) => Ok(KeySpec::Sym(raw)),
    }
}

/// Splits "Ctrl+Shift+/" into modifier tokens and the key token; the key may be "+".
fn split(text: &str) -> (Vec<&str>, &str) {
    let text = text.trim();
    if text == "+" {
        return (Vec::new(), "+");
    }
    if let Some(rest) = text.strip_suffix("++") {
        return (rest.split('+').map(str::trim).collect(), "+");
    }
    match text.rsplit_once('+') {
        Some((mods, key)) => (mods.split('+').map(str::trim).collect(), key.trim()),
        None => (Vec::new(), text),
    }
}

/// Parses the platform-neutral hotkey syntax without checking whether the
/// current platform can register the key.
fn parse_syntax(text: &str) -> Result<HotkeySpec, String> {
    if text.trim().is_empty() {
        return Err("is empty".into());
    }
    let (mod_tokens, key_token) = split(text);
    let mut mods = Mods::default();
    for token in mod_tokens {
        mods |= match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Mods::CTRL,
            "shift" => Mods::SHIFT,
            "alt" | "option" | "opt" => Mods::ALT,
            "super" | "win" | "meta" | "cmd" | "command" => Mods::SUPER,
            "" => return Err(format!("\"{}\" has an empty part", text.trim())),
            other => return Err(format!("unknown modifier \"{other}\"")),
        };
    }
    if key_token.is_empty() {
        return Err(format!("\"{}\" has no key after the last +", text.trim()));
    }
    let key = parse_key(key_token)?;
    let standalone_ok = match key {
        KeySpec::Code(_) => true,
        KeySpec::Sym(raw) => is_function_like(raw),
    };
    if mods.is_empty() && !standalone_ok {
        let mod_names = if cfg!(target_os = "macos") {
            i18n::t("settings.hotkeys.modifiers_macos")
        } else {
            i18n::t("settings.hotkeys.modifiers_default")
        };
        return Err(i18n::tf(
            "settings.hotkeys.needs_modifier",
            &[("key", text.trim()), ("modifiers", mod_names)],
        ));
    }
    Ok(HotkeySpec { mods, key })
}

pub fn parse(text: &str) -> Result<HotkeySpec, String> {
    let spec = parse_syntax(text)?;
    supported_here(&spec)?;
    Ok(spec)
}

impl fmt::Display for HotkeySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (flag, name) in [
            (Mods::CTRL, "Ctrl"),
            (Mods::ALT, "Alt"),
            (Mods::SHIFT, "Shift"),
            (Mods::SUPER, "Super"),
        ] {
            if self.mods.contains(flag) {
                write!(f, "{name}+")?;
            }
        }
        match self.key {
            KeySpec::Code(n) => write!(f, "keycode:{n}"),
            KeySpec::Sym(raw) => match printable(raw) {
                Some(c) => write!(f, "{}", c.to_ascii_uppercase()),
                None => match keysym_name(raw) {
                    Some(name) => write!(f, "{name}"),
                    None => write!(f, "keycode:0"),
                },
            },
        }
    }
}

/// The character a keysym stands for, when it is a single visible non-space character.
fn printable(raw: u32) -> Option<char> {
    let c = Keysym::new(raw).key_char()?;
    (!c.is_whitespace() && !c.is_control()).then_some(c)
}

/// Splits a parsed hotkey into individual display keycap labels for the target
/// platform: macOS uses native symbols (`⌃`, `⌥`, `⇧`, `⌘`, `↩`, arrows, etc.),
/// while Linux and Windows use readable key names (`Ctrl`, `Alt`, `Shift`,
/// `Super`, `Space`, `Enter`, etc.).
fn spec_parts_with(
    spec: &HotkeySpec,
    macos: bool,
    layout_label: impl Fn(u32) -> Option<String>,
) -> Vec<String> {
    let copilot_mods = Mods::SHIFT | Mods::SUPER;
    if spec.mods == copilot_mods
        && let KeySpec::Sym(raw) = spec.key
        && matches!(keysym_name(raw).as_deref(), Some("XF86TouchpadOff" | "F23"))
    {
        return vec!["Copilot key".into()];
    }

    let mut out: Vec<String> = Vec::new();
    // Coherent display order: Shift -> (Fn, if ever added) -> Control -> Option -> Command.
    let mod_labels = if macos {
        [
            (Mods::SHIFT, "⇧"),
            (Mods::CTRL, "⌃"),
            (Mods::ALT, "⌥"),
            (Mods::SUPER, "⌘"),
        ]
    } else {
        [
            (Mods::SHIFT, "Shift"),
            (Mods::CTRL, "Ctrl"),
            (Mods::ALT, "Alt"),
            (Mods::SUPER, "Super"),
        ]
    };
    for (flag, name) in mod_labels {
        if spec.mods.contains(flag) {
            out.push(name.to_string());
        }
    }

    let key = match spec.key {
        KeySpec::Code(n) => format!("keycode:{n}"),
        KeySpec::Sym(raw) => {
            if let Some(local) = layout_label(raw) {
                local
            } else {
                match printable(raw) {
                    Some(c) => c.to_ascii_uppercase().to_string(),
                    None => {
                        let sym = keysym_name(raw);
                        if macos {
                            match sym.as_deref() {
                                Some("Return") => "↩".into(),
                                Some("BackSpace") => "⌫".into(),
                                Some("Delete") => "⌦".into(),
                                Some("Tab") => "⇥".into(),
                                Some("Escape") => "⎋".into(),
                                Some("Up") => "↑".into(),
                                Some("Down") => "↓".into(),
                                Some("Left") => "←".into(),
                                Some("Right") => "→".into(),
                                Some("space") => "Space".into(),
                                Some("Page_Up") => "⇞".into(),
                                Some("Page_Down") => "⇟".into(),
                                Some("Home") => "↖".into(),
                                Some("End") => "↘".into(),
                                Some(name) => name.to_string(),
                                None => "keycode:0".into(),
                            }
                        } else {
                            match sym.as_deref() {
                                Some("space") => "Space".into(),
                                Some("Return") => "Enter".into(),
                                Some("BackSpace") => "Backspace".into(),
                                Some("Page_Up") => "PgUp".into(),
                                Some("Page_Down") => "PgDn".into(),
                                Some(name) => name.to_string(),
                                None => "keycode:0".into(),
                            }
                        }
                    }
                }
            }
        }
    };
    out.push(key);
    out
}

#[cfg(test)]
fn spec_parts(spec: &HotkeySpec, macos: bool) -> Vec<String> {
    spec_parts_with(spec, macos, |_| None)
}

#[cfg(target_os = "windows")]
fn platform_key_label(raw: u32) -> Option<String> {
    global::layout_key_label(raw)
}

#[cfg(not(target_os = "windows"))]
fn platform_key_label(_raw: u32) -> Option<String> {
    None
}

fn format_parts_for(parts: &[&str], macos: bool) -> String {
    if parts.is_empty() {
        return String::new();
    }
    if !macos {
        return parts.join("+");
    }
    // Native macOS shortcut strings join symbols directly (`⌃⌥4`, `⌘V`, `⌃.`)
    // without `+`, adding a single space only next to multi-character key names
    // such as `Space` or `F9` (`⌃ Space`, `⌃⇧ Space`).
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            let prev_word = parts[i - 1].chars().count() > 1;
            let curr_word = part.chars().count() > 1;
            if prev_word || curr_word {
                out.push(' ');
            }
        }
        out.push_str(part);
    }
    out
}

// Reuse(hotkeys, ui): split a configured hotkey string into individual platform keycap labels
/// Splits a configured hotkey string (e.g. `"Ctrl+Alt+4"`) into individual
/// display keycap parts for the current platform (`["⌃", "⌥", "4"]` on macOS,
/// `["Ctrl", "Alt", "4"]` on Linux). Empty input yields an empty list.
pub fn parts(text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let Ok(spec) = parse_syntax(text) else {
        return vec![text.to_string()];
    };
    spec_parts_with(&spec, cfg!(target_os = "macos"), platform_key_label)
}

// Reuse(hotkeys, ui): format explicit key labels into a plain-text shortcut string for tooltips
/// Formats explicit platform key labels into a concise plain-text shortcut
/// string for tooltips and OS labels (`⌃⌥4`, `⌘V`, `⌃ Space` on macOS;
/// `Ctrl+Alt+4`, `Ctrl+V`, `Ctrl+Space` on Linux).
pub fn format_parts(parts: &[&str]) -> String {
    format_parts_for(parts, cfg!(target_os = "macos"))
}

/// A friendly plain-text shortcut label for tooltips and OS status strings.
/// On macOS, modifiers and named keys render with native Apple symbols without
/// `+` (`⌃⌥4`, `⌃⇧ Space`), while config files keep the portable ASCII spelling.
pub fn label(text: &str) -> String {
    let key_parts = parts(text);
    if key_parts.is_empty() {
        return String::new();
    }
    let refs: Vec<&str> = key_parts.iter().map(String::as_str).collect();
    format_parts(&refs)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn supported_here(spec: &HotkeySpec) -> Result<(), String> {
    global::to_global_hotkey(spec).map(|_| ())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn supported_here(_spec: &HotkeySpec) -> Result<(), String> {
    Ok(())
}

// --------------------------------------------------------- press handling

/// A tap shorter than this latches recording on in `auto` mode.
pub const TAP_MAX: Duration = Duration::from_millis(500);

#[derive(Debug, PartialEq, Eq)]
pub enum PressAction {
    Start,
    Stop,
    Ignore,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReleaseAction {
    Stop,
    Ignore,
}

pub fn on_press(mode: HotkeyMode, recording: bool) -> PressAction {
    match (mode, recording) {
        (_, false) => PressAction::Start,
        (HotkeyMode::Hold, true) => PressAction::Ignore,
        (HotkeyMode::Toggle | HotkeyMode::Auto, true) => PressAction::Stop,
    }
}

pub fn on_release(mode: HotkeyMode, held_for: Duration) -> ReleaseAction {
    match mode {
        HotkeyMode::Toggle => ReleaseAction::Ignore,
        HotkeyMode::Hold => ReleaseAction::Stop,
        HotkeyMode::Auto if held_for < TAP_MAX => ReleaseAction::Ignore,
        HotkeyMode::Auto => ReleaseAction::Stop,
    }
}

// ---------------------------------------------------------------- capture

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureEvent {
    pub pressed: bool,
    pub keycode: u8,
    /// The key's unshifted keysym; `None` when the layout assigns none.
    pub keysym: Option<u32>,
}

/// How long Record waits for a key before giving up.
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

/// A capture is complete once at least one key went down and everything is up
/// again. A release with no press (the Space or Enter that clicked Record, let go
/// after the capture began) must not end it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn capture_finished(events: &[CaptureEvent], nothing_down: bool) -> bool {
    nothing_down && events.iter().any(|e| e.pressed)
}

#[derive(Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    Hotkey(String),
    Cancelled,
    Failed(String),
}

/// Turns the keys seen between the first press and the last release into a hotkey string.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn capture_result(events: &[CaptureEvent]) -> CaptureOutcome {
    let mut mods = Mods::default();
    let mut keys: Vec<(u8, Option<u32>)> = Vec::new();
    for event in events.iter().filter(|e| e.pressed) {
        if let Some(m) = event.keysym.and_then(modifier_of_keysym) {
            mods |= m;
        } else if matches!(event.keysym, Some(0xffed | 0xffee)) {
            return CaptureOutcome::Failed(
                "Hyper is not supported; use Ctrl, Alt, Shift, or Super".into(),
            );
        } else if !keys.iter().any(|(code, _)| *code == event.keycode) {
            keys.push((event.keycode, event.keysym));
        }
    }
    let &[(keycode, keysym)] = keys.as_slice() else {
        return match keys.len() {
            0 if mods.is_empty() => CaptureOutcome::Failed("No key was pressed".into()),
            0 => CaptureOutcome::Failed(
                "Only modifier keys were pressed; hold them and press one more key".into(),
            ),
            _ => CaptureOutcome::Failed("Press only one key besides the modifiers".into()),
        };
    };
    if mods.is_empty() && keysym == Some(KEYSYM_ESCAPE) {
        return CaptureOutcome::Cancelled;
    }
    if mods.is_empty() && keysym.is_some_and(|raw| !is_function_like(raw)) {
        return CaptureOutcome::Failed(
            "Hold Ctrl, Alt, Shift, or Super while pressing the key, so normal typing keeps working".into(),
        );
    }
    let by_symbol = keysym.map(|raw| HotkeySpec {
        mods,
        key: KeySpec::Sym(raw),
    });
    let text = by_symbol
        .map(|spec| spec.to_string())
        .filter(|text| parse(text).ok() == by_symbol);
    let text = text.unwrap_or_else(|| {
        HotkeySpec {
            mods,
            key: KeySpec::Code(keycode),
        }
        .to_string()
    });
    match parse(&text) {
        Ok(_) => CaptureOutcome::Hotkey(text),
        Err(e) => CaptureOutcome::Failed(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(text: &str) -> HotkeySpec {
        parse(text).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    fn sym(name: &str) -> u32 {
        keysym_from_name(name).unwrap_or_else(|| panic!("no keysym {name}"))
    }

    #[test]
    fn existing_defaults_still_parse() {
        let slash = Keysym::from_char('/').raw();
        assert_eq!(
            p("Ctrl+/"),
            HotkeySpec {
                mods: Mods::CTRL,
                key: KeySpec::Sym(slash)
            }
        );
        assert_eq!(
            p("Ctrl+Shift+/"),
            HotkeySpec {
                mods: Mods::CTRL | Mods::SHIFT,
                key: KeySpec::Sym(slash)
            }
        );
        assert_eq!(
            p("Ctrl+."),
            HotkeySpec {
                mods: Mods::CTRL,
                key: KeySpec::Sym(Keysym::from_char('.').raw())
            }
        );
    }

    fn ps(text: &str) -> HotkeySpec {
        parse_syntax(text).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    #[test]
    fn parses_keysym_names_codes_and_letters() {
        let copilot = ps("Shift+Super+XF86TouchpadOff");
        assert_eq!(copilot.mods, Mods::SHIFT | Mods::SUPER);
        assert_eq!(copilot.key, KeySpec::Sym(0x1008_ffb1));
        assert_eq!(ps("keycode:201").key, KeySpec::Code(201));
        assert_eq!(p("Ctrl+Alt+A"), p("alt + ctrl + a"));
        assert_eq!(p("Ctrl+space").key, KeySpec::Sym(0x20));
        assert_eq!(p("Ctrl+Space"), p("ctrl+SPACE"));
        assert_eq!(ps("Super+F23").key, KeySpec::Sym(sym("F23")));
        assert_eq!(ps("Ctrl++").key, KeySpec::Sym(Keysym::from_char('+').raw()));
        assert_eq!(p("Ctrl+Enter"), p("Ctrl+Return"));
    }

    #[test]
    fn function_and_unmapped_keys_may_stand_alone() {
        assert!(parse("F9").is_ok());
        assert!(parse_syntax("XF86TouchpadOff").is_ok());
        assert!(parse_syntax("keycode:201").is_ok());
    }

    #[test]
    fn rejects_invalid_hotkeys() {
        for bad in [
            "",
            "  ",
            "Ctrl+",
            "+/",
            "A",
            "/",
            "space",
            "Ctrl+Shift",
            "Ctrl+Nonsense",
            "Hyper+A",
            "Ctrl+A+B",
            "keycode:3",
            "keycode:300",
            "keycode:x",
            "Ctrl+Shift_L",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn canonical_formatting_round_trips() {
        for text in [
            "Ctrl+/",
            "Ctrl+Shift+/",
            "Ctrl+.",
            "Ctrl+Alt+Shift+K",
            "Ctrl+0",
            "Alt+Page_Up",
            "Ctrl+Return",
        ] {
            let spec = p(text);
            assert_eq!(spec.to_string(), text, "canonical form");
            assert_eq!(p(&spec.to_string()), spec);
        }
        for text in ["Shift+Super+XF86TouchpadOff", "Super+F23", "keycode:201"] {
            let spec = ps(text);
            assert_eq!(spec.to_string(), text, "canonical form");
            assert_eq!(ps(&spec.to_string()), spec);
        }
        assert_eq!(p("shift+ctrl+a").to_string(), "Ctrl+Shift+A");
    }

    #[test]
    fn copilot_key_gets_a_friendly_label() {
        assert_eq!(label("Shift+Super+XF86TouchpadOff"), "Copilot key");
        assert_eq!(label("Shift+Super+F23"), "Copilot key");
        assert_eq!(label("super+shift+f23"), "Copilot key");
        assert_eq!(parts("Shift+Super+F23"), ["Copilot key"]);
        if cfg!(target_os = "macos") {
            assert_eq!(label("ctrl+shift+a"), "⇧⌃A");
            assert_eq!(label("Super+K"), "⌘K");
            assert_eq!(label("Cmd+Shift+/"), "⇧⌘/");
            assert_eq!(label("Ctrl+Alt+P"), "⌃⌥P");
            assert_eq!(label("Alt+Shift+4"), "⇧⌥4");
            assert_eq!(label("Ctrl+Return"), "⌃↩");
            assert_eq!(label("Alt+Left"), "⌥←");
            assert_eq!(label("Ctrl+Space"), "⌃ Space");
            assert_eq!(label("Ctrl+Shift+Space"), "⇧⌃ Space");
            assert_eq!(label("Ctrl+Alt+Shift+Super+K"), "⇧⌃⌥⌘K");
            assert_eq!(parts("Ctrl+Alt+4"), ["⌃", "⌥", "4"]);
            assert_eq!(parts("Ctrl+."), ["⌃", "."]);
        } else {
            assert_eq!(label("ctrl+shift+a"), "Shift+Ctrl+A");
            assert_eq!(label("Ctrl+Space"), "Ctrl+Space");
            assert_eq!(label("Ctrl+Return"), "Ctrl+Enter");
            assert_eq!(label("Ctrl+Alt+Shift+Super+K"), "Shift+Ctrl+Alt+Super+K");
            assert_eq!(parts("Ctrl+Alt+4"), ["Ctrl", "Alt", "4"]);
        }
        assert_eq!(label("garbage+"), "garbage+");
        assert_eq!(label(""), "", "an unset hotkey reads as nothing");
        assert!(parts("").is_empty());
    }

    #[test]
    fn platform_parts_and_plain_labels_format_cleanly_for_both_platforms() {
        let chord = ps("Ctrl+Alt+4");
        assert_eq!(spec_parts(&chord, true), ["⌃", "⌥", "4"]);
        assert_eq!(spec_parts(&chord, false), ["Ctrl", "Alt", "4"]);
        assert_eq!(format_parts_for(&["⌃", "⌥", "4"], true), "⌃⌥4");
        assert_eq!(format_parts_for(&["Ctrl", "Alt", "4"], false), "Ctrl+Alt+4");

        let space = ps("Ctrl+Shift+space");
        assert_eq!(spec_parts(&space, true), ["⇧", "⌃", "Space"]);
        assert_eq!(spec_parts(&space, false), ["Shift", "Ctrl", "Space"]);
        assert_eq!(format_parts_for(&["⇧", "⌃", "Space"], true), "⇧⌃ Space");
        assert_eq!(
            format_parts_for(&["Shift", "Ctrl", "Space"], false),
            "Shift+Ctrl+Space"
        );

        let all_mods = ps("Super+Alt+Ctrl+Shift+K");
        assert_eq!(spec_parts(&all_mods, true), ["⇧", "⌃", "⌥", "⌘", "K"]);
        assert_eq!(
            spec_parts(&all_mods, false),
            ["Shift", "Ctrl", "Alt", "Super", "K"]
        );

        let ret = ps("Super+Return");
        assert_eq!(spec_parts(&ret, true), ["⌘", "↩"]);
        assert_eq!(spec_parts(&ret, false), ["Super", "Enter"]);
        assert_eq!(format_parts_for(&["⌘", "↩"], true), "⌘↩");
        assert_eq!(format_parts_for(&["Ctrl", "Enter"], false), "Ctrl+Enter");

        // Layout-aware display turns Windows OEM keys into the printed keycap.
        let german_win = |raw: u32| -> Option<String> {
            match raw {
                0x2f => Some("#".into()),
                0x3b => Some("Ü".into()),
                0x5b => Some("ß".into()),
                0x5c => Some("^".into()),
                _ => None,
            }
        };
        assert_eq!(
            spec_parts_with(&ps("Ctrl+/"), false, german_win),
            ["Ctrl", "#"]
        );
        assert_eq!(
            spec_parts_with(&ps("Ctrl+Shift+/"), false, german_win),
            ["Shift", "Ctrl", "#"]
        );
        assert_eq!(
            spec_parts_with(&ps("Ctrl+Alt+/"), false, german_win),
            ["Ctrl", "Alt", "#"]
        );
        assert_eq!(
            spec_parts_with(&ps("Ctrl+;"), false, german_win),
            ["Ctrl", "Ü"]
        );
        assert_eq!(
            spec_parts_with(&ps("Ctrl+["), false, german_win),
            ["Ctrl", "ß"]
        );
        assert_eq!(
            spec_parts_with(&ps("Ctrl+\\"), false, german_win),
            ["Ctrl", "^"]
        );
    }

    #[test]
    fn tap_and_hold_decisions() {
        let short = Duration::from_millis(200);
        let long = Duration::from_millis(900);
        assert_eq!(on_press(HotkeyMode::Auto, false), PressAction::Start);
        assert_eq!(on_press(HotkeyMode::Auto, true), PressAction::Stop);
        assert_eq!(on_release(HotkeyMode::Auto, short), ReleaseAction::Ignore);
        assert_eq!(on_release(HotkeyMode::Auto, TAP_MAX), ReleaseAction::Stop);
        assert_eq!(on_release(HotkeyMode::Auto, long), ReleaseAction::Stop);
        assert_eq!(on_press(HotkeyMode::Toggle, true), PressAction::Stop);
        assert_eq!(on_release(HotkeyMode::Toggle, long), ReleaseAction::Ignore);
        assert_eq!(on_press(HotkeyMode::Hold, true), PressAction::Ignore);
        assert_eq!(on_release(HotkeyMode::Hold, short), ReleaseAction::Stop);
    }

    fn ev(pressed: bool, keycode: u8, keysym: Option<u32>) -> CaptureEvent {
        CaptureEvent {
            pressed,
            keycode,
            keysym,
        }
    }

    #[test]
    fn a_stray_release_does_not_finish_a_capture() {
        let release_only = [ev(false, 65, Some(0x20))];
        assert!(!capture_finished(&release_only, true));
        assert!(!capture_finished(&[], true));
        let pressed = [ev(true, 60, Some(0x2f))];
        assert!(!capture_finished(&pressed, false));
        let both = [
            release_only[0],
            ev(true, 60, Some(0x2f)),
            ev(false, 60, Some(0x2f)),
        ];
        assert!(capture_finished(&both, true));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn captures_the_copilot_sequence() {
        let events = [
            ev(true, 50, Some(0xffe1)),
            ev(true, 133, Some(0xffeb)),
            ev(true, 201, Some(0x1008_ffb1)),
            ev(false, 201, Some(0x1008_ffb1)),
            ev(false, 133, Some(0xffeb)),
            ev(false, 50, Some(0xffe1)),
        ];
        assert_eq!(
            capture_result(&events),
            CaptureOutcome::Hotkey("Shift+Super+XF86TouchpadOff".into())
        );
    }

    #[test]
    fn captures_plain_combinations_and_unmapped_keys() {
        let slash = Keysym::from_char('/').raw();
        let events = [
            ev(true, 37, Some(0xffe3)),
            ev(true, 61, Some(slash)),
            ev(false, 61, Some(slash)),
            ev(false, 37, Some(0xffe3)),
        ];
        assert_eq!(
            capture_result(&events),
            CaptureOutcome::Hotkey("Ctrl+/".into())
        );
        #[cfg(target_os = "linux")]
        {
            let unmapped = [ev(true, 201, None), ev(false, 201, None)];
            assert_eq!(
                capture_result(&unmapped),
                CaptureOutcome::Hotkey("keycode:201".into())
            );
        }
    }

    #[test]
    fn capture_errors_and_escape() {
        let only_mods = [ev(true, 37, Some(0xffe3)), ev(false, 37, Some(0xffe3))];
        assert!(
            matches!(capture_result(&only_mods), CaptureOutcome::Failed(m) if m.contains("modifier"))
        );
        let two_keys = [
            ev(true, 37, Some(0xffe3)),
            ev(true, 38, Some(0x61)),
            ev(true, 56, Some(0x62)),
        ];
        assert!(
            matches!(capture_result(&two_keys), CaptureOutcome::Failed(m) if m.contains("only one key"))
        );
        let escape = [
            ev(true, 9, Some(KEYSYM_ESCAPE)),
            ev(false, 9, Some(KEYSYM_ESCAPE)),
        ];
        assert_eq!(capture_result(&escape), CaptureOutcome::Cancelled);
        let bare_letter = [ev(true, 38, Some(0x61)), ev(false, 38, Some(0x61))];
        assert!(
            matches!(capture_result(&bare_letter), CaptureOutcome::Failed(m) if m.contains("Hold Ctrl"))
        );
        assert!(matches!(capture_result(&[]), CaptureOutcome::Failed(_)));
    }
}

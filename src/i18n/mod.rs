//! Application internationalization (i18n) and localization (l10n).
//!
//! Architecture:
//! - Domain-split JSON catalogs embedded at compile time from `locales/<lang>/<domain>.json`
//!   (no runtime file I/O, single-binary friendly, directly importable by Weblate/Crowdin/etc.).
//! - Standard BCP 47 locale tags (`en`, `de`, `fr`, …) with region stripping (`de-AT` → `de`).
//! - OS locale auto-detection (`LC_ALL`, `LC_MESSAGES`, `LANGUAGE`, `LANG`, plus macOS
//!   `NSLocale`/AppleLanguages and Windows `LocaleName`) when the user selects `system`.
//! - CLDR-aligned plural categories (`zero`, `one`, `two`, `few`, `many`, `other`).
//! - Fallback chain: requested locale → `en` → key literal.
//! - Lock-free active-locale reads via `AtomicU8`; instant live switching across UI and tray.
//!
//! Adding a new language (for example Spanish, `es`):
//! 1. Copy `locales/en/*.json` to `locales/es/*.json` and translate the values.
//! 2. Add `Es` to [`Locale`] and to [`Locale::ALL`]; the compiler then names every
//!    `match` that needs an arm (names, plurals, catalogs, number formats).
//! 3. Run `cargo test i18n` — parity, placeholder, plural, and source-key checks run
//!    automatically for every locale in [`Locale::ALL`].

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use serde_json::Value;

use crate::config::AppLanguage;

/// Supported application UI languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Locale {
    En = 0,
    De = 1,
    Fr = 2,
}

impl Locale {
    pub const ALL: &'static [Locale] = &[Locale::En, Locale::De, Locale::Fr];
    pub const DEFAULT: Locale = Locale::En;

    /// BCP 47 primary language tag.
    pub const fn code(self) -> &'static str {
        match self {
            Locale::En => "en",
            Locale::De => "de",
            Locale::Fr => "fr",
        }
    }

    /// Endonym shown in language selectors so users always recognize their language.
    pub const fn native_name(self) -> &'static str {
        match self {
            Locale::En => "English",
            Locale::De => "Deutsch",
            Locale::Fr => "Français",
        }
    }

    /// Whether the script reads right-to-left (extension point for future locales).
    #[allow(dead_code)]
    pub const fn is_rtl(self) -> bool {
        match self {
            Locale::En | Locale::De | Locale::Fr => false,
        }
    }

    /// CLDR plural category for a non-negative integer count.
    pub const fn plural_category(self, n: u64) -> PluralCategory {
        match self {
            // English & German share cardinal one/other rules.
            Locale::En | Locale::De => {
                if n == 1 {
                    PluralCategory::One
                } else {
                    PluralCategory::Other
                }
            }
            // French counts zero as singular ("0 note").
            Locale::Fr => {
                if n <= 1 {
                    PluralCategory::One
                } else {
                    PluralCategory::Other
                }
            }
        }
    }

    /// Embedded `(domain, json_source)` catalog files for this locale.
    pub const fn catalog_sources(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Locale::En => &[
                ("common", include_str!("../../locales/en/common.json")),
                ("settings", include_str!("../../locales/en/settings.json")),
                ("voice", include_str!("../../locales/en/voice.json")),
                ("launcher", include_str!("../../locales/en/launcher.json")),
                ("overlays", include_str!("../../locales/en/overlays.json")),
                ("inbox", include_str!("../../locales/en/inbox.json")),
                ("history", include_str!("../../locales/en/history.json")),
                ("engine", include_str!("../../locales/en/engine.json")),
            ],
            Locale::De => &[
                ("common", include_str!("../../locales/de/common.json")),
                ("settings", include_str!("../../locales/de/settings.json")),
                ("voice", include_str!("../../locales/de/voice.json")),
                ("launcher", include_str!("../../locales/de/launcher.json")),
                ("overlays", include_str!("../../locales/de/overlays.json")),
                ("inbox", include_str!("../../locales/de/inbox.json")),
                ("history", include_str!("../../locales/de/history.json")),
                ("engine", include_str!("../../locales/de/engine.json")),
            ],
            Locale::Fr => &[
                ("common", include_str!("../../locales/fr/common.json")),
                ("settings", include_str!("../../locales/fr/settings.json")),
                ("voice", include_str!("../../locales/fr/voice.json")),
                ("launcher", include_str!("../../locales/fr/launcher.json")),
                ("overlays", include_str!("../../locales/fr/overlays.json")),
                ("inbox", include_str!("../../locales/fr/inbox.json")),
                ("history", include_str!("../../locales/fr/history.json")),
                ("engine", include_str!("../../locales/fr/engine.json")),
            ],
        }
    }

    fn from_u8(v: u8) -> Self {
        Self::ALL
            .iter()
            .copied()
            .find(|&l| l as u8 == v)
            .unwrap_or(Self::DEFAULT)
    }

    /// Parses a BCP 47 or POSIX locale tag (e.g. `de`, `de-AT`, `de_DE.UTF-8`, `en_GB@euro`).
    /// Returns `None` for empty, `C`, `POSIX`, or unsupported tags.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let cleaned = normalize_tag(tag)?;
        // Try exact normalized tag first (for future regional variants like `pt-br`, `zh-hant`).
        if let Some(found) = Self::ALL.iter().copied().find(|l| l.code() == cleaned) {
            return Some(found);
        }
        // Strip subtags from right to left (`zh-hans-cn` → `zh-hans` → `zh`).
        let mut prefix = cleaned.as_str();
        while let Some((head, _)) = prefix.rsplit_once('-') {
            if let Some(found) = Self::ALL.iter().copied().find(|l| l.code() == head) {
                return Some(found);
            }
            prefix = head;
        }
        None
    }

    /// Required CLDR plural keys that catalogs for this locale must provide on plural entries.
    #[cfg(test)]
    const fn required_plural_forms(self) -> &'static [&'static str] {
        match self {
            Locale::En | Locale::De | Locale::Fr => &["one", "other"],
        }
    }
}

/// CLDR cardinal plural categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PluralCategory {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl PluralCategory {
    fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "zero" => Self::Zero,
            "one" => Self::One,
            "two" => Self::Two,
            "few" => Self::Few,
            "many" => Self::Many,
            "other" => Self::Other,
            _ => return None,
        })
    }
}

enum Entry {
    Text(String),
    Plural(HashMap<PluralCategory, String>),
}

struct Catalog {
    entries: HashMap<String, Entry>,
}

impl Catalog {
    fn load(locale: Locale) -> Self {
        let mut entries = HashMap::new();
        for &(domain, source) in locale.catalog_sources() {
            let value: Value = match serde_json::from_str(source) {
                Ok(v) => v,
                Err(e) => panic!(
                    "invalid JSON in locales/{}/{domain}.json: {e}",
                    locale.code()
                ),
            };
            flatten_value(domain, &value, &mut entries);
        }
        Self { entries }
    }

    fn get_text(&self, key: &str) -> Option<&str> {
        match self.entries.get(key)? {
            Entry::Text(s) => Some(s.as_str()),
            Entry::Plural(map) => map.get(&PluralCategory::Other).map(String::as_str),
        }
    }

    fn get_plural(&self, key: &str, category: PluralCategory) -> Option<&str> {
        match self.entries.get(key)? {
            Entry::Plural(map) => map
                .get(&category)
                .or_else(|| map.get(&PluralCategory::Other))
                .map(String::as_str),
            Entry::Text(s) => Some(s.as_str()),
        }
    }
}

fn is_plural_object(map: &serde_json::Map<String, Value>) -> bool {
    !map.is_empty()
        && map.contains_key("other")
        && map
            .iter()
            .all(|(k, v)| PluralCategory::from_key(k).is_some() && v.is_string())
}

fn flatten_value(prefix: &str, value: &Value, out: &mut HashMap<String, Entry>) {
    match value {
        Value::Object(map) => {
            if is_plural_object(map) {
                let mut forms = HashMap::new();
                for (k, v) in map {
                    if let (Some(cat), Some(s)) = (PluralCategory::from_key(k), v.as_str()) {
                        forms.insert(cat, s.to_string());
                    }
                }
                out.insert(prefix.to_string(), Entry::Plural(forms));
                return;
            }
            for (k, v) in map {
                let next = format!("{prefix}.{k}");
                flatten_value(&next, v, out);
            }
        }
        Value::String(s) => {
            out.insert(prefix.to_string(), Entry::Text(s.clone()));
        }
        other => {
            panic!("invalid value at i18n key `{prefix}` (expected string or object): {other}");
        }
    }
}

fn catalog(locale: Locale) -> &'static Catalog {
    match locale {
        Locale::En => {
            static EN: OnceLock<Catalog> = OnceLock::new();
            EN.get_or_init(|| Catalog::load(Locale::En))
        }
        Locale::De => {
            static DE: OnceLock<Catalog> = OnceLock::new();
            DE.get_or_init(|| Catalog::load(Locale::De))
        }
        Locale::Fr => {
            static FR: OnceLock<Catalog> = OnceLock::new();
            FR.get_or_init(|| Catalog::load(Locale::Fr))
        }
    }
}

static ACTIVE_LOCALE: AtomicU8 = AtomicU8::new(Locale::DEFAULT as u8);
static SYSTEM_LOCALE: OnceLock<Locale> = OnceLock::new();

/// Initializes the active UI locale from the saved preference (and OS detection).
pub fn init(preference: &AppLanguage) {
    let _ = system_locale();
    set_preference(preference);
}

/// Switches the active UI locale immediately without restarting.
pub fn set_preference(preference: &AppLanguage) {
    let resolved = resolve(preference);
    ACTIVE_LOCALE.store(resolved as u8, Ordering::Release);
}

/// Returns the currently active UI locale (lock-free).
pub fn current() -> Locale {
    Locale::from_u8(ACTIVE_LOCALE.load(Ordering::Acquire))
}

/// Returns the detected OS locale (cached once per process).
pub fn system_locale() -> Locale {
    *SYSTEM_LOCALE.get_or_init(detect_system_locale)
}

/// Resolves a user preference to a concrete supported [`Locale`].
pub fn resolve(preference: &AppLanguage) -> Locale {
    match preference {
        AppLanguage::System => system_locale(),
        AppLanguage::Code(code) => Locale::from_tag(code).unwrap_or_else(system_locale),
    }
}

/// Looks up a static translation key in the active locale (falling back to English, then `key`).
pub fn t(key: &'static str) -> &'static str {
    t_lang(current(), key)
}

/// Looks up a static translation key in an explicit locale (falling back to English, then `key`).
pub fn t_lang(locale: Locale, key: &'static str) -> &'static str {
    catalog(locale)
        .get_text(key)
        .or_else(|| {
            (locale != Locale::DEFAULT)
                .then(|| catalog(Locale::DEFAULT).get_text(key))
                .flatten()
        })
        .unwrap_or(key)
}

/// Looks up a dynamically constructed translation key, falling back to English, then `key`.
pub fn t_dynamic(key: &str) -> String {
    let locale = current();
    catalog(locale)
        .get_text(key)
        .or_else(|| {
            (locale != Locale::DEFAULT)
                .then(|| catalog(Locale::DEFAULT).get_text(key))
                .flatten()
        })
        .unwrap_or(key)
        .to_string()
}

/// Looks up a translation key and interpolates `{name}` placeholders.
pub fn tf(key: &'static str, args: &[(&str, &str)]) -> String {
    tf_lang(current(), key, args)
}

/// Explicit-locale version of [`tf`].
pub fn tf_lang(locale: Locale, key: &'static str, args: &[(&str, &str)]) -> String {
    interpolate(t_lang(locale, key), args)
}

/// Looks up a pluralized translation key for `count`, automatically binding `{count}`
/// (unless overridden in `args`) plus any additional `{name}` placeholders.
pub fn tp(key: &'static str, count: u64, args: &[(&str, &str)]) -> String {
    tp_lang(current(), key, count, args)
}

/// Explicit-locale version of [`tp`].
pub fn tp_lang(locale: Locale, key: &'static str, count: u64, args: &[(&str, &str)]) -> String {
    let cat = locale.plural_category(count);
    let template = catalog(locale)
        .get_plural(key, cat)
        .or_else(|| {
            (locale != Locale::DEFAULT)
                .then(|| catalog(Locale::DEFAULT).get_plural(key, cat))
                .flatten()
        })
        .unwrap_or(key);
    let count_str = format_number_lang(locale, count);
    if args.iter().any(|(k, _)| *k == "count") {
        return interpolate(template, args);
    }
    let mut all = Vec::with_capacity(args.len() + 1);
    all.push(("count", count_str.as_str()));
    all.extend_from_slice(args);
    interpolate(template, &all)
}

/// Formats an integer with locale-appropriate thousands separators (`1,234` / `1.234` / `1 234`).
pub fn format_number(n: u64) -> String {
    format_number_lang(current(), n)
}

pub fn format_number_lang(locale: Locale, n: u64) -> String {
    let sep = match locale {
        Locale::En => ',',
        Locale::De => '.',
        // The no-break space; many fonts lack the narrow one (U+202F).
        Locale::Fr => '\u{a0}',
    };
    let digits = n.to_string();
    let len = digits.len();
    if len <= 3 {
        return digits;
    }
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(ch);
    }
    out
}

/// Formats a decimal number with locale-appropriate decimal point (`0.3` / `0,3`).
pub fn format_decimal(value: f64, decimals: usize) -> String {
    format_decimal_lang(current(), value, decimals)
}

pub fn format_decimal_lang(locale: Locale, value: f64, decimals: usize) -> String {
    let formatted = format!("{value:.decimals$}");
    match locale {
        Locale::En => formatted,
        Locale::De | Locale::Fr => formatted.replace('.', ","),
    }
}

// Reuse(i18n, text): lowercase text without accents, for sorting and type-to-select
/// Lowercases `text` and drops the accents our locales use, so "Hébreu" sorts and
/// matches as "hebreu".
pub fn fold(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'â' | 'ä' => 'a',
            'ç' => 'c',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            c => c,
        })
        .collect()
}

fn interpolate(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + args.len() * 8);
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '{' {
            if chars.peek() == Some(&'{') {
                chars.next();
                out.push('{');
                continue;
            }
            let mut name = String::new();
            let mut closed = false;
            for inner in chars.by_ref() {
                if inner == '}' {
                    closed = true;
                    break;
                }
                name.push(inner);
            }
            if closed {
                if let Some((_, val)) = args.iter().find(|(k, _)| *k == name) {
                    out.push_str(val);
                } else {
                    out.push('{');
                    out.push_str(&name);
                    out.push('}');
                }
            } else {
                out.push('{');
                out.push_str(&name);
            }
        } else if ch == '}' && chars.peek() == Some(&'}') {
            chars.next();
            out.push('}');
        } else {
            out.push(ch);
        }
    }
    out
}

fn normalize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip POSIX encoding/modifier suffixes: `de_DE.UTF-8@euro` → `de_DE`.
    let base = trimmed
        .split(['.', '@'])
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase()
        .replace('_', "-");
    if base.is_empty() || base == "c" || base == "posix" {
        return None;
    }
    Some(base)
}

fn detect_system_locale() -> Locale {
    // 1. Standard POSIX / gettext environment variables (also allow overriding on any OS).
    if let Some(locale) = locale_from_env(|name| std::env::var(name).ok()) {
        return locale;
    }
    // 2. macOS GUI preference list (Finder/LaunchAgent launches often lack LANG).
    #[cfg(target_os = "macos")]
    if let Some(locale) = detect_macos_locale() {
        return locale;
    }
    // 3. Windows user locale from Registry.
    #[cfg(target_os = "windows")]
    if let Some(locale) = detect_windows_locale() {
        return locale;
    }
    Locale::DEFAULT
}

fn locale_from_env(get: impl Fn(&str) -> Option<String>) -> Option<Locale> {
    for var in ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"] {
        let Some(value) = get(var) else {
            continue;
        };
        // `LANGUAGE` can be a colon-separated priority list (`de_AT:de:en`).
        for part in value.split(':') {
            if let Some(locale) = Locale::from_tag(part) {
                return Some(locale);
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn detect_macos_locale() -> Option<Locale> {
    let out = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleLanguages"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_apple_languages(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(any(target_os = "macos", test))]
fn parse_apple_languages(output: &str) -> Option<Locale> {
    for line in output.lines() {
        let cleaned = line
            .trim()
            .trim_matches(|c: char| matches!(c, '(' | ')' | ',' | '"' | '\''));
        if let Some(locale) = Locale::from_tag(cleaned) {
            return Some(locale);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn detect_windows_locale() -> Option<Locale> {
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Control Panel\International",
            "/v",
            "LocaleName",
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_windows_reg_locale(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(any(target_os = "windows", test))]
fn parse_windows_reg_locale(output: &str) -> Option<Locale> {
    for line in output.lines() {
        if line.contains("LocaleName")
            && let Some(tag) = line.split_whitespace().last()
            && let Some(locale) = Locale::from_tag(tag)
        {
            return Some(locale);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    fn placeholders_in(s: &str) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        let mut chars = s.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '{' {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    continue;
                }
                let mut name = String::new();
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '}' {
                        closed = true;
                        break;
                    }
                    name.push(inner);
                }
                assert!(closed, "unclosed placeholder brace in translation: {s:?}");
                assert!(
                    !name.is_empty(),
                    "empty placeholder `{{}}` in translation: {s:?}"
                );
                set.insert(name);
            } else if ch == '}' {
                assert_eq!(
                    chars.peek(),
                    Some(&'}'),
                    "unmatched closing brace in translation: {s:?}"
                );
                chars.next();
            }
        }
        set
    }

    #[test]
    fn parses_bcp47_and_posix_locale_tags() {
        assert_eq!(Locale::from_tag("en"), Some(Locale::En));
        assert_eq!(Locale::from_tag("en_US.UTF-8"), Some(Locale::En));
        assert_eq!(Locale::from_tag("de"), Some(Locale::De));
        assert_eq!(Locale::from_tag("DE-AT"), Some(Locale::De));
        assert_eq!(Locale::from_tag("de_CH.UTF-8@euro"), Some(Locale::De));
        assert_eq!(Locale::from_tag("C"), None);
        assert_eq!(Locale::from_tag("POSIX"), None);
        assert_eq!(Locale::from_tag("fr"), Some(Locale::Fr));
        assert_eq!(Locale::from_tag("fr_CA.UTF-8"), Some(Locale::Fr));
        assert_eq!(Locale::from_tag("es-ES"), None);
        assert_eq!(Locale::from_tag(""), None);
    }

    #[test]
    fn env_and_platform_locale_parsers_handle_priority_lists() {
        let chosen = locale_from_env(|k| match k {
            "LC_ALL" => Some("C".into()),
            "LANGUAGE" => Some("es:de_AT:en".into()),
            _ => None,
        });
        assert_eq!(chosen, Some(Locale::De));

        let mac = "(\n    \"es-ES\",\n    \"de-DE\",\n    \"en-US\"\n)\n";
        assert_eq!(parse_apple_languages(mac), Some(Locale::De));

        let win = "HKEY_CURRENT_USER\\Control Panel\\International\r\n    LocaleName    REG_SZ    de-DE\r\n";
        assert_eq!(parse_windows_reg_locale(win), Some(Locale::De));
    }

    #[test]
    fn plural_and_number_formatting_follow_locale() {
        assert_eq!(format_number_lang(Locale::En, 1234567), "1,234,567");
        assert_eq!(format_number_lang(Locale::De, 1234567), "1.234.567");
        assert_eq!(format_number_lang(Locale::De, 42), "42");
        assert_eq!(
            format_number_lang(Locale::Fr, 1234567),
            "1\u{a0}234\u{a0}567"
        );
        assert_eq!(format_decimal_lang(Locale::Fr, 0.3, 1), "0,3");
        assert_eq!(Locale::Fr.plural_category(0), PluralCategory::One);
        assert_eq!(Locale::Fr.plural_category(1), PluralCategory::One);
        assert_eq!(Locale::Fr.plural_category(2), PluralCategory::Other);
        assert_eq!(format_decimal_lang(Locale::En, 0.3, 1), "0.3");
        assert_eq!(format_decimal_lang(Locale::De, 0.3, 1), "0,3");
        assert_eq!(
            interpolate("Hello {name} {{ok}}", &[("name", "Welt")]),
            "Hello Welt {ok}"
        );
        assert_eq!(Locale::En.plural_category(0), PluralCategory::Other);
        assert_eq!(Locale::En.plural_category(1), PluralCategory::One);
        assert_eq!(Locale::De.plural_category(1), PluralCategory::One);
        assert_eq!(Locale::De.plural_category(2), PluralCategory::Other);
    }

    #[test]
    fn all_locale_catalogs_have_exact_key_plural_and_placeholder_parity() {
        let base = catalog(Locale::DEFAULT);
        let base_keys: BTreeSet<&String> = base.entries.keys().collect();
        assert!(
            !base_keys.is_empty(),
            "base English catalog must not be empty"
        );

        for &locale in Locale::ALL {
            let cat = catalog(locale);
            let loc_keys: BTreeSet<&String> = cat.entries.keys().collect();

            let missing: Vec<_> = base_keys.difference(&loc_keys).collect();
            let extra: Vec<_> = loc_keys.difference(&base_keys).collect();
            assert!(
                missing.is_empty(),
                "locale `{}` missing keys: {missing:?}",
                locale.code()
            );
            assert!(
                extra.is_empty(),
                "locale `{}` has extra keys not in `{}`: {extra:?}",
                locale.code(),
                Locale::DEFAULT.code()
            );

            for key in &base_keys {
                let base_entry = &base.entries[*key];
                let loc_entry = &cat.entries[*key];
                match (base_entry, loc_entry) {
                    (Entry::Text(bt), Entry::Text(lt)) => {
                        assert!(
                            !lt.is_empty(),
                            "empty translation for `{key}` in `{}`",
                            locale.code()
                        );
                        assert_eq!(
                            placeholders_in(bt),
                            placeholders_in(lt),
                            "placeholder mismatch for `{key}` in `{}`",
                            locale.code()
                        );
                    }
                    (Entry::Plural(bm), Entry::Plural(lm)) => {
                        for &req in locale.required_plural_forms() {
                            let form = PluralCategory::from_key(req).expect("valid plural form");
                            let text = lm.get(&form).unwrap_or_else(|| {
                                panic!("plural `{key}` missing `{req}` in `{}`", locale.code())
                            });
                            assert!(
                                !text.is_empty(),
                                "empty plural `{key}.{req}` in `{}`",
                                locale.code()
                            );
                            if let Some(base_other) = bm.get(&PluralCategory::Other) {
                                // Singular `one` may omit `{count}` if phrased naturally (e.g. "one note"),
                                // so check exact parity on `other` and subset on other forms.
                                let expected = placeholders_in(base_other);
                                let actual = placeholders_in(text);
                                if form == PluralCategory::Other {
                                    assert_eq!(
                                        expected,
                                        actual,
                                        "plural placeholder mismatch for `{key}.other` in `{}`",
                                        locale.code()
                                    );
                                } else {
                                    let unknown: Vec<_> = actual.difference(&expected).collect();
                                    assert!(
                                        unknown.is_empty(),
                                        "unknown plural placeholder for `{key}.{req}` in `{}`: {unknown:?}",
                                        locale.code()
                                    );
                                }
                            }
                        }
                    }
                    _ => panic!(
                        "entry kind mismatch (text vs plural) for `{key}` in `{}`",
                        locale.code()
                    ),
                }
            }
        }
    }

    #[test]
    fn every_character_a_translation_adds_has_a_glyph() {
        use eframe::egui;
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |_| {})
            .textures_delta
            .clear();
        let font = egui::FontId::proportional(14.0);
        let characters = |locale| {
            let mut chars = BTreeSet::new();
            for entry in catalog(locale).entries.values() {
                match entry {
                    Entry::Text(text) => chars.extend(text.chars()),
                    Entry::Plural(forms) => chars.extend(forms.values().flat_map(|t| t.chars())),
                }
            }
            chars
        };
        // English has symbols such as keycaps, which come from the system's fonts.
        let english = characters(Locale::En);
        for &locale in Locale::ALL {
            let missing: String = characters(locale)
                .difference(&english)
                .filter(|&&c| !ctx.fonts_mut(|fonts| fonts.has_glyph(&font, c)))
                .collect();
            assert!(missing.is_empty(), "`{}`: {missing:?}", locale.code());
        }
    }

    #[test]
    fn folding_drops_case_and_accents() {
        assert_eq!(fold("Hébreu"), "hebreu");
        assert_eq!(fold("Dänisch"), "danisch");
    }

    fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    fn extract_i18n_keys(src: &str) -> Vec<String> {
        let mut keys = Vec::new();
        for needle in [
            "i18n::t(\"",
            "i18n::tf(\"",
            "i18n::tp(\"",
            "i18n::t_lang(",
            "i18n::tf_lang(",
            "i18n::tp_lang(",
        ] {
            let mut rest = src;
            while let Some(idx) = rest.find(needle) {
                rest = &rest[idx + needle.len()..];
                let slice = if needle.ends_with('(') {
                    // Skip first locale argument up to `,"` or `, "`
                    let Some(q) = rest.find('"') else { break };
                    &rest[q + 1..]
                } else {
                    rest
                };
                if let Some(end) = slice.find('"') {
                    let key = &slice[..end];
                    // Ignore format/test snippets that don't look like dotted keys.
                    if !key.is_empty()
                        && key.contains('.')
                        && key
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                    {
                        keys.push(key.to_string());
                    }
                }
            }
        }
        keys
    }

    #[test]
    fn all_literal_i18n_keys_in_src_exist_in_english_catalog() {
        let base = catalog(Locale::DEFAULT);
        let mut files = Vec::new();
        collect_rs_files(Path::new("src"), &mut files);
        let mut missing = Vec::new();
        for path in files {
            if path.ends_with("src/i18n/mod.rs") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for key in extract_i18n_keys(&text) {
                if !base.entries.contains_key(&key) {
                    missing.push(format!("{}: {key}", path.display()));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "missing i18n keys referenced in src/:\n{}",
            missing.join("\n")
        );
    }
}

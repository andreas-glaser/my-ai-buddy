//! The languages offered in dropdowns. Speech-to-text stores the ISO 639-1 code,
//! the translate target stores the English name.

/// (ISO 639-1 code, English name), sorted by name.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("ar", "Arabic"),
    ("zh", "Chinese"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("nl", "Dutch"),
    ("en", "English"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("de", "German"),
    ("el", "Greek"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hu", "Hungarian"),
    ("id", "Indonesian"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("no", "Norwegian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("es", "Spanish"),
    ("sv", "Swedish"),
    ("tl", "Tagalog"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("vi", "Vietnamese"),
];

pub fn name_for_code(code: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|(c, _)| c.eq_ignore_ascii_case(code))
        .map(|(_, n)| *n)
}

pub fn canonical_code(code: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|(c, _)| c.eq_ignore_ascii_case(code))
        .map(|(c, _)| *c)
}

pub fn code_for_name(name: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|(_, n)| n.eq_ignore_ascii_case(name))
        .map(|(c, _)| *c)
}

/// Localized display name for a language code (falls back to the English name or code).
pub fn display_name(code: &str) -> String {
    let key = format!("common.langs.{}", code.to_ascii_lowercase());
    let translated = crate::i18n::t_dynamic(&key);
    if translated != key {
        translated
    } else {
        name_for_code(code).unwrap_or(code).to_string()
    }
}

/// Localized display name for a canonical English language name (e.g. `"German"` → `"Deutsch"`).
pub fn display_name_for_english_name(name: &str) -> String {
    if let Some(code) = code_for_name(name) {
        display_name(code)
    } else {
        name.to_string()
    }
}

/// The canonical spelling of a language name from the list, if it is one.
pub fn canonical_name(name: &str) -> Option<&'static str> {
    code_for_name(name).and_then(name_for_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups_work_both_ways_and_ignore_case() {
        assert_eq!(name_for_code("de"), Some("German"));
        assert_eq!(name_for_code("DE"), Some("German"));
        assert_eq!(code_for_name("german"), Some("de"));
        assert_eq!(canonical_name("FRENCH"), Some("French"));
        assert_eq!(name_for_code("xx"), None);
        assert_eq!(code_for_name("Klingon"), None);
        assert_eq!(name_for_code(""), None);
    }

    #[test]
    fn list_is_sorted_unique_and_two_letter() {
        let names: Vec<_> = LANGUAGES.iter().map(|(_, n)| *n).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        sorted.dedup();
        assert_eq!(sorted.len(), LANGUAGES.len());
        assert!(LANGUAGES.iter().all(|(c, _)| c.len() == 2));
        assert_eq!(LANGUAGES.len(), 29);
    }
}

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

// Reuse(ui, languages, dropdown): the language list in the order of the shown names
/// Every language as (code, English name, displayed name), sorted by the displayed name.
pub fn listed() -> Vec<(&'static str, &'static str, String)> {
    sort_by_label(
        LANGUAGES
            .iter()
            .map(|&(code, name)| (code, name, display_name(code)))
            .collect(),
    )
}

fn sort_by_label(
    mut languages: Vec<(&'static str, &'static str, String)>,
) -> Vec<(&'static str, &'static str, String)> {
    languages.sort_by_cached_key(|(_, _, label)| crate::i18n::fold(label));
    languages
}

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

/// The name of a spoken-language setting, where an empty code means auto-detect.
pub fn spoken_name(code: &str) -> String {
    if code.is_empty() {
        crate::i18n::t("settings.writing.lang_auto").to_string()
    } else {
        display_name(code)
    }
}

/// The few letters that stand for a spoken language on the pill: "DE", or "Auto".
pub fn spoken_tag(code: &str) -> String {
    if code.is_empty() {
        crate::i18n::t("overlays.pill.auto_tag").to_string()
    } else {
        code.to_ascii_uppercase()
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
    fn spoken_languages_have_a_name_and_a_short_tag() {
        assert_eq!(spoken_name("de"), "German");
        assert_eq!(spoken_name(""), "Auto-detect");
        assert_eq!(spoken_tag("de"), "DE");
        assert_eq!(spoken_tag(""), "Auto");
    }

    #[test]
    fn accented_names_sort_by_their_base_letter() {
        let list = [
            ("tr", "Turc"),
            ("cs", "Tchèque"),
            ("he", "Hébreu"),
            ("hi", "Hindi"),
        ]
        .map(|(code, label)| (code, "", label.to_string()));
        let sorted: Vec<_> = sort_by_label(list.to_vec())
            .into_iter()
            .map(|l| l.0)
            .collect();
        assert_eq!(sorted, ["he", "hi", "cs", "tr"]);
        assert_eq!(listed().len(), LANGUAGES.len());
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

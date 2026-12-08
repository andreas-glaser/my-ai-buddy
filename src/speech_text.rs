//! Splits text into pieces for the voice server: a short first piece so
//! speech starts fast, bigger pieces after it.

/// Longest piece in characters (the server accepts 4096).
pub const MAX_PIECE: usize = 600;
/// Longest first piece in characters.
pub const FIRST_PIECE: usize = 250;

const ABBREVIATIONS: [&str; 10] = [
    "mr", "mrs", "ms", "dr", "vs", "no", "prof", "st", "etc", "approx",
];

pub fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

/// One piece of text sent to the voice model, plus whether it opens a new paragraph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    /// True when this piece starts a new paragraph after an earlier piece.
    pub paragraph_break: bool,
}

// Reuse(text, speech): split text into short-first paragraph-aware pieces for text-to-speech
/// Splits text into speech pieces, marking paragraph breaks so playback can
/// insert natural pauses. When `clean` is false, Markdown markers and URLs are
/// kept verbatim.
pub fn split_pieces(text: &str, clean: bool) -> Vec<Piece> {
    let mut pieces: Vec<Piece> = Vec::new();
    let mut first_done = false;
    for paragraph in paragraphs(text, clean) {
        let mut current = String::new();
        let mut starts_paragraph = !pieces.is_empty();
        let mut push_piece = |text: String| {
            pieces.push(Piece {
                text,
                paragraph_break: std::mem::take(&mut starts_paragraph),
            });
        };
        for sentence in split_sentences(&paragraph) {
            let mut rest = sentence;
            if !first_done {
                first_done = true;
                let (head, tail) = take_chunk(&rest, FIRST_PIECE);
                push_piece(head);
                rest = tail;
            }
            while !rest.is_empty() {
                let (chunk, tail) = take_chunk(&rest, MAX_PIECE);
                rest = tail;
                if current.is_empty() {
                    current = chunk;
                } else if current.chars().count() + 1 + chunk.chars().count() <= MAX_PIECE {
                    current.push(' ');
                    current.push_str(&chunk);
                } else {
                    push_piece(std::mem::replace(&mut current, chunk));
                }
            }
        }
        if !current.is_empty() {
            push_piece(current);
        }
    }
    pieces
}

/// Paragraphs split on blank lines, with no empty ones.
fn paragraphs(text: &str, clean: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut flush = |lines: &mut Vec<String>| {
        let joined = lines.join(" ");
        let joined = if clean { clean_inline(&joined) } else { joined };
        let joined = joined.split_whitespace().collect::<Vec<_>>().join(" ");
        if !joined.is_empty() {
            out.push(joined);
        }
        lines.clear();
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            flush(&mut lines);
        } else if !clean {
            lines.push(line.to_string());
        } else if !is_rule(line) {
            let stripped = strip_line_marker(line);
            let mut text = stripped.to_string();
            // Headings and bullets get a pause when read aloud.
            if stripped.len() != line.len() && !text.ends_with(['.', '!', '?', '…', ':', ';', ','])
            {
                text.push('.');
            }
            lines.push(text);
        }
    }
    flush(&mut lines);
    out
}

/// Horizontal rules and code fences read as noise.
fn is_rule(line: &str) -> bool {
    line.chars()
        .all(|c| matches!(c, '-' | '=' | '_' | '*' | '`' | '~'))
}

fn strip_line_marker(line: &str) -> &str {
    let heading = line.trim_start_matches('#');
    if heading.len() != line.len() && heading.starts_with(' ') {
        return heading.trim_start();
    }
    for bullet in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(bullet) {
            return rest.trim_start();
        }
    }
    line
}

fn clean_inline(text: &str) -> String {
    let text = strip_links(text);
    let words: Vec<String> = text
        .split_whitespace()
        .map(|word| {
            if word.starts_with("http://")
                || word.starts_with("https://")
                || word.starts_with("www.")
            {
                let trail: String = word
                    .chars()
                    .rev()
                    .take_while(|c| {
                        matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')' | '"' | '\'')
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                format!("link{trail}")
            } else {
                word.to_string()
            }
        })
        .collect();
    strip_emphasis(&words.join(" "))
}

/// Drops `*` and backticks, and `_` marking emphasis (not `snake_case`).
fn strip_emphasis(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '*' | '`' => {}
            '_' => {
                let inside_word = i > 0
                    && chars[i - 1].is_alphanumeric()
                    && chars.get(i + 1).is_some_and(|n| n.is_alphanumeric());
                if inside_word {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// `[text](url)` becomes `text`; `![alt](url)` becomes `alt`.
fn strip_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let link = after.find("](").and_then(|close| {
            let url = &after[close + 2..];
            url.find(')')
                .map(|end| (&after[..close], close + 2 + end + 1))
        });
        match link {
            Some((label, consumed)) if !label.contains('[') => {
                out.push_str(&rest[..open]);
                if out.ends_with('!') {
                    out.pop();
                }
                out.push_str(label);
                rest = &after[consumed..];
            }
            _ => {
                out.push_str(&rest[..=open]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn split_sentences(paragraph: &str) -> Vec<String> {
    let chars: Vec<(usize, char)> = paragraph.char_indices().collect();
    let mut sentences = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < chars.len() {
        if !matches!(chars[i].1, '.' | '!' | '?' | '…') {
            i += 1;
            continue;
        }
        let mut end = i;
        while end + 1 < chars.len() && matches!(chars[end + 1].1, '.' | '!' | '?' | '…') {
            end += 1;
        }
        while end + 1 < chars.len()
            && matches!(chars[end + 1].1, '"' | '\'' | ')' | ']' | '”' | '’' | '»')
        {
            end += 1;
        }
        let at_end = end + 1 == chars.len();
        let boundary = at_end || chars[end + 1].1.is_whitespace();
        let sentence_end = chars.get(end + 1).map_or(paragraph.len(), |c| c.0);
        let single_period = chars[i].1 == '.' && end == i;
        if boundary && !(single_period && is_abbreviation(&paragraph[start..chars[i].0])) {
            let sentence = paragraph[start..sentence_end].trim();
            if !sentence.is_empty() {
                sentences.push(sentence.to_string());
            }
            start = sentence_end;
        }
        i = end + 1;
    }
    let tail = paragraph[start..].trim();
    if !tail.is_empty() {
        sentences.push(tail.to_string());
    }
    sentences
}

/// `before` is the sentence text up to the period.
fn is_abbreviation(before: &str) -> bool {
    let word = before
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or("")
        .trim_start_matches(['(', '"', '\'']);
    let lower = word.to_lowercase();
    if ABBREVIATIONS.contains(&lower.as_str()) {
        return true;
    }
    // A list number opening the sentence ("1.")
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_digit()) {
        return word == before.trim();
    }
    // Initials ("J."), "e.g.", "i.e.", "U.S."
    !word.is_empty()
        && word
            .split('.')
            .all(|part| part.chars().count() == 1 && part.chars().all(char::is_alphabetic))
}

/// Splits off the first chunk of at most `limit` characters: after the last
/// comma, semicolon, or colon, else at the last space, else hard.
fn take_chunk(text: &str, limit: usize) -> (String, String) {
    let text = text.trim();
    let Some((limit_byte, _)) = text.char_indices().nth(limit) else {
        return (text.to_string(), String::new());
    };
    let window = &text[..limit_byte];
    let (head, rest) = if let Some(at) = window.rfind([',', ';', ':']) {
        text.split_at(at + 1)
    } else if let Some(at) = window.rfind(char::is_whitespace) {
        text.split_at(at)
    } else {
        text.split_at(limit_byte)
    };
    (head.trim().to_string(), rest.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split_for_speech(text: &str) -> Vec<String> {
        split_pieces(text, true)
            .into_iter()
            .map(|p| p.text)
            .collect()
    }

    fn long_sentence(words: usize) -> String {
        format!("{}.", vec!["word"; words].join(" "))
    }

    #[test]
    fn blank_input_gives_no_pieces() {
        assert!(split_for_speech("").is_empty());
        assert!(split_for_speech("  \n\n \t ").is_empty());
        assert!(split_for_speech("---\n\n```\n").is_empty());
    }

    #[test]
    fn first_piece_is_the_first_sentence_and_the_rest_are_grouped() {
        let pieces = split_for_speech("Hello there. How are you? Fine! Thanks a lot.");
        assert_eq!(
            pieces,
            vec!["Hello there.", "How are you? Fine! Thanks a lot."]
        );
    }

    #[test]
    fn abbreviations_initials_and_decimals_do_not_split() {
        let pieces = split_for_speech(
            "Dr. Smith met Mr. Jones, e.g. J. Smith, i.e. no one else, etc. Pi is 3.14 and No. 5 won. Done.",
        );
        assert_eq!(
            pieces[0],
            "Dr. Smith met Mr. Jones, e.g. J. Smith, i.e. no one else, etc. Pi is 3.14 and No. 5 won."
        );
        assert_eq!(pieces[1], "Done.");
        assert_eq!(pieces.len(), 2);
    }

    #[test]
    fn ellipsis_and_quotes_end_a_sentence() {
        let pieces = split_for_speech("He said \"stop!\" Then he left… Gone?!");
        assert_eq!(pieces, vec!["He said \"stop!\"", "Then he left… Gone?!"]);
    }

    #[test]
    fn grouping_respects_the_limit() {
        let sentence = long_sentence(39); // 195 chars
        let pieces = split_for_speech(&vec![sentence.clone(); 8].join(" "));
        assert_eq!(pieces[0], sentence);
        assert_eq!(
            pieces[1..]
                .iter()
                .map(|p| p.matches('.').count())
                .collect::<Vec<_>>(),
            vec![3, 3, 1]
        );
        assert!(pieces.iter().all(|p| p.chars().count() <= MAX_PIECE));
    }

    #[test]
    fn long_first_sentence_is_cut_at_the_last_comma() {
        let text = format!(
            "{}, {}.",
            vec!["alpha"; 30].join(" "),
            vec!["beta"; 30].join(" ")
        );
        let pieces = split_for_speech(&text);
        assert!(pieces[0].ends_with("alpha,"), "{}", pieces[0]);
        assert!(pieces[0].chars().count() <= FIRST_PIECE);
        assert!(pieces[1].starts_with("beta"));
    }

    #[test]
    fn long_sentence_without_commas_is_cut_at_a_space() {
        let pieces = split_for_speech(&long_sentence(400));
        for piece in &pieces {
            assert!(piece.chars().count() <= MAX_PIECE);
            assert!(!piece.starts_with(' ') && !piece.ends_with(' '));
        }
        assert_eq!(word_count(&pieces.join(" ")), 400);
    }

    #[test]
    fn a_single_huge_word_is_hard_cut() {
        let pieces = split_for_speech(&"x".repeat(1500));
        assert_eq!(
            pieces.iter().map(|p| p.chars().count()).collect::<Vec<_>>(),
            vec![250, 600, 600, 50]
        );
    }

    #[test]
    fn multibyte_text_near_the_cut_never_panics() {
        for unit in ["ä", "äöüß ", "😀", "😀😀 ", "日本語、", "Größe, ñandú; "] {
            for len in [240usize, 250, 251, 599, 600, 601, 1300] {
                let text: String = unit.chars().cycle().take(len).collect();
                for piece in split_for_speech(&text) {
                    assert!(!piece.is_empty());
                    assert!(piece.chars().count() <= MAX_PIECE);
                }
            }
        }
    }

    #[test]
    fn markdown_is_cleaned() {
        let text = "# Title here\n\n- first *item* with `code`\n* second **bold** _word_ and snake_case\n1. numbered\n\nSee [the docs](https://example.com/a) and https://example.com/x. Also ![logo](a.png).";
        let pieces = split_for_speech(text);
        assert_eq!(pieces[0], "Title here.");
        assert_eq!(
            pieces[1],
            "first item with code. second bold word and snake_case. 1. numbered"
        );
        assert_eq!(pieces[2], "See the docs and link. Also logo.");
    }

    #[test]
    fn bare_urls_become_link_and_hashtags_stay() {
        let pieces =
            split_for_speech("Go to https://a.example/b?c=1, or www.example.org! Use #rust.");
        assert_eq!(pieces, vec!["Go to link, or link!", "Use #rust."]);
    }

    #[test]
    fn every_paragraph_boundary_ends_a_piece() {
        let pieces = split_for_speech("One. Two.\n\nThree. Four.\n\n\n\nFive");
        assert_eq!(pieces, vec!["One.", "Two.", "Three. Four.", "Five"]);
    }

    #[test]
    fn lines_in_a_paragraph_are_joined() {
        assert_eq!(
            split_for_speech("one two\n   three\tfour."),
            vec!["one two three four."]
        );
    }

    #[test]
    fn counts_words() {
        assert_eq!(word_count(""), 0);
        assert_eq!(word_count("  a  b\nc\t d "), 4);
    }

    #[test]
    fn split_pieces_marks_paragraph_breaks_and_respects_clean_flag() {
        let text = "One. Two.\n\n# Heading with **bold** and https://example.com";
        let cleaned = split_pieces(text, true);
        assert_eq!(cleaned.len(), 3);
        assert!(!cleaned[0].paragraph_break);
        assert!(!cleaned[1].paragraph_break, "same paragraph as first piece");
        assert!(cleaned[2].paragraph_break, "opens second paragraph");
        assert_eq!(cleaned[2].text, "Heading with bold and link.");

        let raw = split_pieces(text, false);
        assert_eq!(raw.len(), 3);
        assert!(raw[2].paragraph_break);
        assert_eq!(
            raw[2].text,
            "# Heading with **bold** and https://example.com"
        );
    }
}

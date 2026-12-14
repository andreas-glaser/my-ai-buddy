//! Local-first Voice Inbox: one plain Markdown file per note in a user-owned folder.
//!
//! Each note uses standard YAML frontmatter (compatible with Obsidian and plain
//! text editors), a `# Title`, clean Markdown body (including interactive
//! `- [ ]` checkboxes), and an optional hidden HTML comment holding the raw
//! voice transcript so the note reads cleanly in external editors while
//! MyAIBuddy can still show what Whisper heard.
//!
//! Notes are personal data: nothing here logs titles, bodies, or transcripts.

use std::collections::BTreeSet;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::private_file;

/// Serializes writes to the inbox directory across capture jobs and the UI.
static FILE_LOCK: Mutex<()> = Mutex::new(());
static ID_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_REVISIONS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionKind {
    VoiceEdit,
    Prompt,
    Manual,
    Restore,
}

impl RevisionKind {
    pub fn label(self) -> &'static str {
        match self {
            RevisionKind::VoiceEdit => "Voice edit",
            RevisionKind::Prompt => "AI prompt",
            RevisionKind::Manual => "Manual edit",
            RevisionKind::Restore => "Restored",
        }
    }
}

/// Snapshot of a note right before an edit, stored inside a hidden HTML comment
/// in the `.md` file so external Markdown renderers stay clean.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    /// Seconds since the Unix epoch when the edit happened.
    pub at: u64,
    pub kind: RevisionKind,
    /// Spoken or typed prompt that triggered this edit, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    pub previous_title: String,
    pub previous_body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previous_tags: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteStatus {
    Inbox,
    Archived,
}

impl NoteStatus {
    fn as_str(self) -> &'static str {
        match self {
            NoteStatus::Inbox => "inbox",
            NoteStatus::Archived => "archived",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "archived" | "done" => NoteStatus::Archived,
            _ => NoteStatus::Inbox,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteSource {
    Voice,
    Typed,
}

impl NoteSource {
    fn as_str(self) -> &'static str {
        match self {
            NoteSource::Voice => "voice",
            NoteSource::Typed => "typed",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "voice" => NoteSource::Voice,
            _ => NoteSource::Typed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub id: String,
    pub file: PathBuf,
    /// Seconds since the Unix epoch.
    pub created: u64,
    pub title: String,
    pub body: String,
    /// Raw speech-to-text transcript when AI organization transformed it.
    pub transcript: Option<String>,
    pub tags: Vec<String>,
    pub status: NoteStatus,
    pub pinned: bool,
    pub source: NoteSource,
    /// Unknown YAML frontmatter lines preserved across saves (e.g. Obsidian `aliases`, `cssclass`).
    pub extra_frontmatter: Vec<String>,
    /// Chronological edit trail (newest last, capped at `MAX_REVISIONS`).
    pub revisions: Vec<Revision>,
}

impl Note {
    /// Records the current note state as a revision before applying an edit.
    pub fn push_revision(&mut self, kind: RevisionKind, instruction: Option<String>, at: u64) {
        self.revisions.push(Revision {
            at,
            kind,
            instruction: instruction
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            previous_title: self.title.clone(),
            previous_body: self.body.clone(),
            previous_tags: self.tags.clone(),
        });
        if self.revisions.len() > MAX_REVISIONS {
            let excess = self.revisions.len() - MAX_REVISIONS;
            self.revisions.drain(..excess);
        }
    }

    /// Restores the note to the snapshot captured in `revisions[index]`,
    /// recording the current state first so nothing is ever lost.
    pub fn restore_revision(&mut self, index: usize, at: u64) -> bool {
        let Some(target) = self.revisions.get(index).cloned() else {
            return false;
        };
        let label = format!(
            "Restored version before {}",
            target.kind.label().to_lowercase()
        );
        self.push_revision(RevisionKind::Restore, Some(label), at);
        self.title = target.previous_title;
        self.body = target.previous_body;
        self.tags = target.previous_tags;
        true
    }
    /// Text suitable for copying to the clipboard or handing off to Polish / Read aloud.
    pub fn plain_markdown(&self) -> String {
        let title = self.title.trim();
        let body = self.body.trim();
        if title.is_empty() {
            body.to_string()
        } else if body.is_empty() {
            title.to_string()
        } else if body.starts_with(title) {
            body.to_string()
        } else {
            format!("{title}\n\n{body}")
        }
    }

    /// Counts open and completed Markdown checkboxes (`- [ ]` / `- [x]`) in `body`.
    pub fn task_counts(&self) -> (usize, usize) {
        let mut open = 0;
        let mut done = 0;
        for line in self.body.lines() {
            match checkbox_state(line) {
                Some(false) => open += 1,
                Some(true) => done += 1,
                None => {}
            }
        }
        (open, done)
    }
}

/// What a caller provides when adding a brand new note to the inbox.
#[derive(Debug, Clone)]
pub struct NewNote {
    pub title: String,
    pub body: String,
    pub transcript: Option<String>,
    pub tags: Vec<String>,
    pub source: NoteSource,
    pub created: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub open: usize,
    pub tasks: usize,
    pub pinned: usize,
    pub archived: usize,
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn open(config: &Config) -> Result<Self, String> {
        let dir = config
            .inbox_dir()
            .ok_or_else(|| "Could not find a folder for Voice Inbox notes".to_string())?;
        Ok(Self { dir })
    }

    #[cfg(test)]
    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Reads all `.md` notes in the inbox folder, pinned first then newest first.
    pub fn list(&self) -> Result<Vec<Note>, String> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("Could not read Voice Inbox folder: {e}")),
        };
        let mut notes = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_note_file(&path) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let fallback_ts = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            notes.push(parse_markdown(&text, &path, fallback_ts));
        }
        notes.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.created.cmp(&a.created))
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(notes)
    }

    #[cfg(test)]
    pub fn counts(&self) -> Counts {
        let Ok(notes) = self.list() else {
            return Counts::default();
        };
        count_notes(&notes)
    }

    /// Lightweight metadata fingerprint of `.md` files in the folder so the UI
    /// automatically picks up externally created, edited, or deleted Markdown files.
    pub fn fingerprint(&self) -> u64 {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return 0;
        };
        let mut items: Vec<(String, u64, u128)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_note_file(&path) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let meta = entry.metadata().ok();
            let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let mtime = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            items.push((name.to_string(), len, mtime));
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));
        let mut hasher = DefaultHasher::new();
        items.hash(&mut hasher);
        hasher.finish()
    }

    /// Creates a new `.md` file atomically inside the inbox folder.
    pub fn create(&self, new: NewNote) -> Result<Note, String> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let title = derive_title(&new.title, &new.body);
        let body = new.body.trim().to_string();
        let mut tags = normalize_tags(&new.tags);
        for inline in extract_inline_tags(&body) {
            if !tags.contains(&inline) {
                tags.push(inline);
            }
        }
        let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
        let id = format!("{}-{seq:04x}", new.created);
        let file = unique_note_path(&self.dir, new.created, &title)?;
        let note = Note {
            id,
            file,
            created: new.created,
            title,
            body,
            transcript: new
                .transcript
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty()),
            tags,
            status: NoteStatus::Inbox,
            pinned: false,
            source: new.source,
            extra_frontmatter: Vec::new(),
            revisions: Vec::new(),
        };
        let rendered = to_markdown(&note);
        write_note_atomically(&note.file, rendered.as_bytes())?;
        Ok(note)
    }

    /// Saves edits or status/pin/checkbox changes to an existing note atomically.
    pub fn save(&self, note: &Note) -> Result<(), String> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        self.ensure_inside(&note.file)?;
        let rendered = to_markdown(note);
        write_note_atomically(&note.file, rendered.as_bytes())
    }

    /// Deletes a note file inside the inbox folder.
    pub fn delete(&self, note: &Note) -> Result<(), String> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        self.ensure_inside(&note.file)?;
        match fs::remove_file(&note.file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Could not delete the Voice Inbox note: {e}")),
        }
    }

    /// Rejects any path outside `self.dir` or with a non-`.md` extension.
    fn ensure_inside(&self, path: &Path) -> Result<(), String> {
        if !is_note_file(path) {
            return Err("Refused to modify a non-Markdown file".into());
        }
        let Some(parent) = path.parent() else {
            return Err("Note path has no parent directory".into());
        };
        if parent != self.dir {
            return Err("Note path is outside the Voice Inbox folder".into());
        }
        Ok(())
    }
}

pub fn count_notes(notes: &[Note]) -> Counts {
    let mut counts = Counts::default();
    for note in notes {
        match note.status {
            NoteStatus::Inbox => {
                counts.open += 1;
                if note.pinned {
                    counts.pinned += 1;
                }
                if note.task_counts().0 > 0 {
                    counts.tasks += 1;
                }
            }
            NoteStatus::Archived => counts.archived += 1,
        }
    }
    counts
}

/// Writes a Markdown note atomically with mode 0600, creating its parent folder
/// if missing without modifying permissions of an existing user Documents folder.
fn write_note_atomically(path: &Path, contents: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)
            .map_err(|e| format!("Could not create Voice Inbox folder {}: {e}", dir.display()))?;
    }
    let mut temp_name = path.file_name().unwrap_or_default().to_os_string();
    temp_name.push(".tmp");
    let temp = path.with_file_name(temp_name);
    let fail = |e: std::io::Error| format!("Could not write the Voice Inbox note: {e}");
    let mut file = private_file::options()
        .write(true)
        .truncate(true)
        .open(&temp)
        .map_err(fail)?;
    file.write_all(contents).map_err(fail)?;
    file.sync_all().map_err(fail)?;
    fs::rename(&temp, path).map_err(fail)
}

fn is_note_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    !name.starts_with('.') && path.extension().is_some_and(|e| e == "md")
}

/// Returns `Some(false)` for `- [ ] ...` and `Some(true)` for `- [x] ...` / `- [X] ...`.
pub fn checkbox_state(line: &str) -> Option<bool> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("- [ ] ") || trimmed == "- [ ]" {
        Some(false)
    } else if trimmed.starts_with("- [x] ")
        || trimmed.starts_with("- [X] ")
        || trimmed == "- [x]"
        || trimmed == "- [X]"
    {
        Some(true)
    } else {
        None
    }
}

/// Strips the `- [ ] ` or `- [x] ` prefix from a checkbox line, returning its text.
pub fn checkbox_text(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    trimmed
        .strip_prefix("- [ ] ")
        .or_else(|| trimmed.strip_prefix("- [x] "))
        .or_else(|| trimmed.strip_prefix("- [X] "))
        .or_else(|| (trimmed == "- [ ]" || trimmed == "- [x]" || trimmed == "- [X]").then_some(""))
}

/// Toggles the Markdown checkbox on 0-based line `line_idx` of `body`.
pub fn toggle_checkbox(body: &str, line_idx: usize) -> String {
    let lines: Vec<String> = body
        .lines()
        .enumerate()
        .map(|(idx, line)| {
            if idx != line_idx {
                return line.to_string();
            }
            let indent_len = line.len() - line.trim_start().len();
            let indent = &line[..indent_len];
            let rest = &line[indent_len..];
            if let Some(after) = rest.strip_prefix("- [ ]") {
                format!("{indent}- [x]{after}")
            } else if let Some(after) = rest
                .strip_prefix("- [x]")
                .or_else(|| rest.strip_prefix("- [X]"))
            {
                format!("{indent}- [ ]{after}")
            } else {
                line.to_string()
            }
        })
        .collect();
    lines.join("\n")
}

/// Extracts `#tag` tokens from body text (e.g. `#work`, `#my-ai-buddy`).
pub fn extract_inline_tags(text: &str) -> Vec<String> {
    let mut tags = Vec::new();
    for token in text.split_whitespace() {
        let stripped = token.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '(' | ')'));
        if let Some(rest) = stripped.strip_prefix('#')
            && !rest.is_empty()
            && !rest.starts_with('#')
            && let Some(clean) = sanitize_tag(rest)
            && !tags.contains(&clean)
        {
            tags.push(clean);
        }
    }
    tags
}

pub fn normalize_tags(raw: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for tag in raw {
        if let Some(clean) = sanitize_tag(tag)
            && seen.insert(clean.clone())
        {
            out.push(clean);
        }
    }
    out
}

pub fn parse_tags_csv(input: &str) -> Vec<String> {
    let parts: Vec<String> = input
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(String::from)
        .collect();
    normalize_tags(&parts)
}

fn sanitize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#').to_ascii_lowercase();
    let clean: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/'))
        .take(32)
        .collect();
    let clean = clean.trim_matches(|c| matches!(c, '-' | '_' | '/'));
    (!clean.is_empty() && clean.chars().any(|c| c.is_ascii_alphabetic())).then(|| clean.to_string())
}

/// Derives a clean short title from an explicit title or the first non-empty body line.
pub fn derive_title(title: &str, body: &str) -> String {
    let clean = title
        .trim()
        .trim_start_matches('#')
        .trim()
        .replace('\n', " ");
    if !clean.is_empty() {
        return truncate_chars(&clean, 80);
    }
    for line in body.lines() {
        let line = line
            .trim()
            .trim_start_matches("# ")
            .trim_start_matches("- [ ] ")
            .trim_start_matches("- [x] ")
            .trim_start_matches("- ")
            .trim();
        if !line.is_empty() {
            return truncate_chars(line, 64);
        }
    }
    "Quick note".into()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", head.trim_end())
    } else {
        head
    }
}

/// Renders a note as clean, Obsidian-compatible Markdown with YAML frontmatter.
pub fn to_markdown(note: &Note) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("id: {}\n", yaml_quote(&note.id)));
    out.push_str(&format!("created: {}\n", note.created));
    out.push_str(&format!("status: {}\n", note.status.as_str()));
    out.push_str(&format!("pinned: {}\n", note.pinned));
    out.push_str(&format!("source: {}\n", note.source.as_str()));
    let tags = normalize_tags(&note.tags);
    if tags.is_empty() {
        out.push_str("tags: []\n");
    } else {
        out.push_str(&format!("tags: [{}]\n", tags.join(", ")));
    }
    for extra in &note.extra_frontmatter {
        out.push_str(extra);
        out.push('\n');
    }
    out.push_str("---\n\n");
    let title = derive_title(&note.title, &note.body);
    out.push_str(&format!("# {title}\n"));
    let body = note.body.trim();
    if !body.is_empty() {
        out.push('\n');
        out.push_str(body);
        out.push('\n');
    }
    if let Some(transcript) = note
        .transcript
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        // Escape `-->` so raw speech text can never terminate the HTML comment early.
        let safe = transcript.replace("-->", "--\\>");
        out.push_str("\n<!-- transcript\n");
        out.push_str(&safe);
        out.push_str("\n-->\n");
    }
    if !note.revisions.is_empty()
        && let Ok(json) = serde_json::to_string(&note.revisions)
    {
        let safe = json.replace("-->", "--\\>");
        out.push_str("\n<!-- revisions\n");
        out.push_str(&safe);
        out.push_str("\n-->\n");
    }
    out
}

/// Parses a Markdown note file (with or without YAML frontmatter).
/// Supports Obsidian block-list tags, inline `#tags`, and preserves unknown frontmatter fields.
pub fn parse_markdown(text: &str, path: &Path, fallback_created: u64) -> Note {
    let (frontmatter, rest) = split_frontmatter(text);
    let mut id = String::new();
    let mut created = fallback_created;
    let mut status = NoteStatus::Inbox;
    let mut pinned = false;
    let mut source = NoteSource::Typed;
    let mut tags = Vec::new();
    let mut extra_frontmatter = Vec::new();

    if let Some(fm) = frontmatter {
        let mut in_tags_list = false;
        for line in fm.lines() {
            let trimmed = line.trim();
            if in_tags_list {
                if let Some(item) = trimmed.strip_prefix("- ") {
                    tags.extend(parse_tags_csv(&yaml_unquote(item)));
                    continue;
                }
                if trimmed.is_empty() {
                    continue;
                }
                in_tags_list = false;
            }
            let Some((key, value)) = line.split_once(':') else {
                if !trimmed.is_empty() {
                    extra_frontmatter.push(line.to_string());
                }
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "id" => id = yaml_unquote(value),
                "created" => {
                    if let Ok(ts) = value.parse::<u64>() {
                        created = ts;
                    }
                }
                "status" => status = NoteStatus::parse(&yaml_unquote(value)),
                "pinned" => pinned = value.eq_ignore_ascii_case("true"),
                "source" => source = NoteSource::parse(&yaml_unquote(value)),
                "tags" => {
                    if value.is_empty() {
                        in_tags_list = true;
                    } else {
                        let inner = value.trim_start_matches('[').trim_end_matches(']');
                        tags.extend(parse_tags_csv(inner));
                    }
                }
                _ => extra_frontmatter.push(line.to_string()),
            }
        }
    }

    if id.is_empty() {
        id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("note")
            .to_string();
    }

    let (content, revisions) = split_revisions_comment(rest);
    let (content, transcript) = split_transcript_comment(content);
    let (title, body) = split_heading_and_body(content, path);
    for inline in extract_inline_tags(&body) {
        if !tags.contains(&inline) {
            tags.push(inline);
        }
    }
    let tags = normalize_tags(&tags);

    Note {
        id,
        file: path.to_path_buf(),
        created,
        title,
        body,
        transcript,
        tags,
        status,
        pinned,
        source,
        extra_frontmatter,
        revisions,
    }
}

fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let Some(after_open) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (None, text);
    };
    if let Some(idx) = after_open.find("\n---\n") {
        (Some(&after_open[..idx]), &after_open[idx + 5..])
    } else if let Some(idx) = after_open.find("\r\n---\r\n") {
        (Some(&after_open[..idx]), &after_open[idx + 7..])
    } else if let Some(fm) = after_open.strip_suffix("\n---") {
        (Some(fm), "")
    } else {
        (None, text)
    }
}

fn split_revisions_comment(text: &str) -> (&str, Vec<Revision>) {
    const START: &str = "<!-- revisions\n";
    let Some(start_idx) = text.rfind(START) else {
        return (text, Vec::new());
    };
    let after = &text[start_idx + START.len()..];
    let Some(end_rel) = after.rfind("\n-->") else {
        return (text, Vec::new());
    };
    let raw = after[..end_rel].trim().replace("--\\>", "-->");
    let revisions = serde_json::from_str::<Vec<Revision>>(&raw).unwrap_or_default();
    let body = text[..start_idx].trim_end();
    (body, revisions)
}

fn split_transcript_comment(text: &str) -> (&str, Option<String>) {
    const START: &str = "<!-- transcript\n";
    let Some(start_idx) = text.rfind(START) else {
        return (text, None);
    };
    let after = &text[start_idx + START.len()..];
    let Some(end_rel) = after.rfind("\n-->") else {
        return (text, None);
    };
    let raw = after[..end_rel].trim().replace("--\\>", "-->");
    let body = text[..start_idx].trim_end();
    (body, (!raw.is_empty()).then_some(raw))
}

fn split_heading_and_body(content: &str, path: &Path) -> (String, String) {
    let trimmed = content.trim();
    if let Some(rest) = trimmed.strip_prefix("# ") {
        match rest.split_once('\n') {
            Some((heading, body)) => (heading.trim().to_string(), body.trim().to_string()),
            None => (rest.trim().to_string(), String::new()),
        }
    } else {
        let fallback = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Quick note");
        let title = if trimmed.is_empty() {
            fallback.to_string()
        } else {
            derive_title("", trimmed)
        };
        (title, trimmed.to_string())
    }
}

fn yaml_quote(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn yaml_unquote(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else {
        trimmed.to_string()
    }
}

fn unique_note_path(dir: &Path, unix_secs: u64, title: &str) -> Result<PathBuf, String> {
    let date = format_filename_date(unix_secs);
    let slug = slugify(title);
    let base = if slug.is_empty() {
        format!("{date}-note")
    } else {
        format!("{date}-{slug}")
    };
    for suffix in 0u32..1000 {
        let name = if suffix == 0 {
            format!("{base}.md")
        } else {
            format!("{base}-{}.md", suffix + 1)
        };
        let path = dir.join(name);
        if !path.exists() {
            return Ok(path);
        }
    }
    Err("Could not choose a filename for the Voice Inbox note".into())
}

fn slugify(text: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    slug.trim_matches('-').to_string()
}

/// Formats Unix UTC seconds as `YYYY-MM-DD`.
fn format_filename_date(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    // Howard Hinnant's civil-from-days algorithm (UTC).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "my-ai-buddy-inbox-{label}-{}-{}",
            std::process::id(),
            ID_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn markdown_roundtrip_preserves_metadata_body_and_escaped_transcript() {
        let path = PathBuf::from("/tmp/note.md");
        let original = Note {
            id: "1797212400-0001".into(),
            file: path.clone(),
            created: 1_797_212_400,
            title: "Invoice & backup check".into(),
            body: "- [ ] Ask Alex about invoice\n- [x] Check backup script".into(),
            transcript: Some("um check A --> B and ask Alex".into()),
            tags: vec!["work".into(), "follow-up".into()],
            status: NoteStatus::Inbox,
            pinned: true,
            source: NoteSource::Voice,
            extra_frontmatter: vec!["aliases: [Invoice Check]".into()],
            revisions: vec![Revision {
                at: 1_797_212_500,
                kind: RevisionKind::VoiceEdit,
                instruction: Some("add milk --> bread".into()),
                previous_title: "Old title".into(),
                previous_body: "- [ ] Buy lettuce".into(),
                previous_tags: vec!["groceries".into()],
            }],
        };
        let md = to_markdown(&original);
        assert!(md.contains("status: inbox"));
        assert!(md.contains("pinned: true"));
        assert!(md.contains("tags: [work, follow-up]"));
        assert!(md.contains("aliases: [Invoice Check]"));
        assert!(md.contains("# Invoice & backup check"));

        let parsed = parse_markdown(&md, &path, 0);
        assert_eq!(parsed, original);

        // Restoring revision 0 rolls back title/body/tags and records a Restore revision.
        let mut restored = parsed;
        assert!(restored.restore_revision(0, 1_797_212_600));
        assert_eq!(restored.title, "Old title");
        assert_eq!(restored.body, "- [ ] Buy lettuce");
        assert_eq!(restored.tags, vec!["groceries"]);
        assert_eq!(restored.revisions.len(), 2);
        assert_eq!(restored.revisions[1].kind, RevisionKind::Restore);
    }

    #[test]
    fn parses_external_plain_markdown_and_obsidian_block_tags() {
        let path = PathBuf::from("/tmp/meeting-notes.md");
        let parsed = parse_markdown(
            "# Quick Idea\n\n- [ ] Build voice inbox #my-ai-buddy",
            &path,
            1_700_000_000,
        );
        assert_eq!(parsed.title, "Quick Idea");
        assert_eq!(parsed.body, "- [ ] Build voice inbox #my-ai-buddy");
        assert_eq!(parsed.tags, vec!["my-ai-buddy"]);
        assert_eq!(parsed.created, 1_700_000_000);
        assert_eq!(parsed.status, NoteStatus::Inbox);
        assert_eq!(parsed.source, NoteSource::Typed);
        assert!(parsed.transcript.is_none());

        let obsidian =
            "---\ntags:\n  - work\n  - planning\nauthor: Alex\n---\n\n# Q4 Plan\n\nShip v1.";
        let parsed_obs = parse_markdown(obsidian, &path, 1_700_000_100);
        assert_eq!(parsed_obs.tags, vec!["work", "planning"]);
        assert_eq!(parsed_obs.extra_frontmatter, vec!["author: Alex"]);
        assert_eq!(parsed_obs.title, "Q4 Plan");
    }

    #[test]
    fn toggle_checkbox_flips_only_target_line() {
        let body = "Intro\n- [ ] First task\n  - [x] Second task";
        let toggled = toggle_checkbox(body, 1);
        assert_eq!(toggled, "Intro\n- [x] First task\n  - [x] Second task");
        let untoggled = toggle_checkbox(&toggled, 2);
        assert_eq!(untoggled, "Intro\n- [x] First task\n  - [ ] Second task");
    }

    #[test]
    fn store_create_list_save_archive_delete_and_boundary_rejection() {
        let dir = temp_dir("lifecycle");
        let store = Store::at(dir.clone());
        let first = store
            .create(NewNote {
                title: "First thought".into(),
                body: "- [ ] Buy coffee #errands".into(),
                transcript: Some("buy coffee".into()),
                tags: vec!["personal".into()],
                source: NoteSource::Voice,
                created: 1_700_000_100,
            })
            .unwrap();
        assert_eq!(first.tags, vec!["personal", "errands"]);

        let mut second = store
            .create(NewNote {
                title: "Second thought".into(),
                body: "Later note".into(),
                transcript: None,
                tags: vec![],
                source: NoteSource::Typed,
                created: 1_700_000_200,
            })
            .unwrap();
        assert_eq!(store.list().unwrap().len(), 2);
        // Newest first when neither is pinned.
        assert_eq!(store.list().unwrap()[0].id, second.id);

        // Pinning first moves it to the top.
        let mut pinned_first = first.clone();
        pinned_first.pinned = true;
        store.save(&pinned_first).unwrap();
        assert_eq!(store.list().unwrap()[0].id, first.id);

        // Archiving updates counts.
        second.status = NoteStatus::Archived;
        store.save(&second).unwrap();
        assert_eq!(
            store.counts(),
            Counts {
                open: 1,
                tasks: 1,
                pinned: 1,
                archived: 1
            }
        );

        // External .md files dropped manually into the folder appear and update fingerprint.
        let fp_before = store.fingerprint();
        fs::write(
            dir.join("manual-idea.md"),
            "# Manual Note\n\nWritten in VS Code #ideas",
        )
        .unwrap();
        let fp_after = store.fingerprint();
        assert_ne!(fp_before, fp_after);
        let listed = store.list().unwrap();
        assert!(
            listed
                .iter()
                .any(|n| n.title == "Manual Note" && n.tags == vec!["ideas"])
        );

        // Security boundary: refuse to save/delete paths outside the inbox folder.
        let mut outside = second.clone();
        outside.file = PathBuf::from("/tmp/outside.md");
        assert!(store.save(&outside).is_err());
        assert!(store.delete(&outside).is_err());

        store.delete(&second).unwrap();
        assert_eq!(store.list().unwrap().len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}

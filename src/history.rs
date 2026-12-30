//! Optional local history of finished jobs, as JSON Lines in the data directory.
//!
//! This is the only place the app keeps dictated text, so it is off unless the user
//! turns it on, the file is readable by the user only, and Clear deletes it.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::UploadFormat;

use crate::engine::Role;
use crate::private_file;

const FILE_NAME: &str = "history.jsonl";
const IMAGES_DIR: &str = "history-images";

/// Serializes file access between the job threads that append and the UI that reads.
static FILE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Dictation,
    Ask,
    Translate,
    Polish,
    Inbox,
    Image,
    Screenshot,
    Transcribe,
    Launcher,
    VoiceCommand,
}

impl Kind {
    /// The kind a role's finished job is stored as; reading aloud stores nothing.
    pub fn of(role: Role) -> Option<Kind> {
        match role {
            Role::Dictation => Some(Kind::Dictation),
            Role::Ask => Some(Kind::Ask),
            Role::Translate => Some(Kind::Translate),
            Role::Polish | Role::VoiceEdit => Some(Kind::Polish),
            Role::InboxCapture => Some(Kind::Inbox),
            Role::Image | Role::ImageFull => Some(Kind::Image),
            Role::ScreenshotArea | Role::ScreenshotFull => Some(Kind::Screenshot),
            Role::Launcher => Some(Kind::Launcher),
            Role::VoiceCommand => Some(Kind::VoiceCommand),
            Role::Inbox
            | Role::ReadAloud
            | Role::Transcribe
            | Role::Settings
            | Role::Shortcuts
            | Role::SwitchLanguage => None,
        }
    }

    #[cfg(test)]
    pub fn label(self) -> &'static str {
        match self {
            Kind::Dictation => "Dictation",
            Kind::Ask => "Ask",
            Kind::Translate => "Translate",
            Kind::Polish => "Polish",
            Kind::Inbox => "Voice Inbox",
            Kind::Image => "Image",
            Kind::Screenshot => "Screenshot",
            Kind::Transcribe => "Transcribe",
            Kind::Launcher => "Launcher",
            Kind::VoiceCommand => "Voice command",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Seconds since the Unix epoch.
    pub at: u64,
    pub kind: Kind,
    /// What was said (for Ask, the question); for Image, what was asked of the
    /// picture ("Read the image", or the question). The picture itself is not stored;
    /// with history on, only a small preview is (see `history-images/`).
    pub transcript: String,
    /// What the app produced: the polished text, the translation, or the answer.
    /// Equal to `transcript` when polishing was off.
    pub output: String,
    /// For Translate: the language translated into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_language: Option<String>,
    /// How long the job took; absent in entries written before timings were kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timings: Option<Timings>,
    /// The recording as it was sent; absent without one and in older entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<Upload>,
    /// The speech-to-text model that transcribed it; absent in older entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stt_model: Option<String>,
    /// The language model that polished, translated, or answered; absent when
    /// none ran and in older entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_model: Option<String>,
    /// Filename of the saved picture under `history-images/`, when one was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Saved file path on disk (for Screenshot entries when Save to file was on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// The audio file a recording was sent to the speech model as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upload {
    pub format: UploadFormat,
    pub bytes: u64,
}

/// Durations in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timings {
    /// Length of the recording.
    pub audio_ms: u64,
    /// Speech-to-text request.
    pub transcribe_ms: u64,
    /// Language model request; absent when polish was off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_ms: Option<u64>,
    /// From the end of recording to the text being delivered.
    pub total_ms: u64,
}

/// A model or language name, trimmed; blank means unknown.
pub fn known_name(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Seconds since the Unix epoch (0 if the clock is before it).
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Entry {
    pub fn now(kind: Kind, transcript: String, output: String) -> Self {
        Self {
            at: unix_now(),
            kind,
            transcript,
            output,
            target_language: None,
            timings: None,
            upload: None,
            stt_model: None,
            llm_model: None,
            image: None,
            file: None,
        }
    }

    pub fn with_timings(mut self, timings: Timings) -> Self {
        self.timings = Some(timings);
        self
    }

    pub fn with_upload(mut self, upload: Option<Upload>) -> Self {
        self.upload = upload;
        self
    }

    /// Records the models used; an empty name counts as unknown.
    pub fn with_models(mut self, stt: &str, llm: Option<&str>) -> Self {
        self.stt_model = known_name(stt);
        self.llm_model = llm.and_then(known_name);
        self
    }

    pub fn with_target_language(mut self, language: String) -> Self {
        self.target_language = Some(language);
        self
    }

    pub fn with_image(mut self, name: String) -> Self {
        if is_safe_image_name(&name) {
            self.image = Some(name);
        }
        self
    }

    pub fn with_file(mut self, path: &Path) -> Self {
        if let Some(text) = path.to_str()
            && !text.is_empty()
        {
            self.file = Some(text.to_string());
        }
        self
    }

    /// Whether the result differs from what was said (polish or translation changed it).
    pub fn has_distinct_output(&self) -> bool {
        self.output.trim() != self.transcript.trim()
    }
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    /// The history file in the app's data directory.
    pub fn open() -> Result<Self, String> {
        let dir = crate::config::data_dir().ok_or("Could not find the home directory")?;
        Ok(Self::at(dir.join(FILE_NAME)))
    }

    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    /// Plain filename check so a hand-edited history line can never escape `history-images/`.
    pub fn image_path(&self, name: &str) -> Option<PathBuf> {
        is_safe_image_name(name).then(|| self.images_dir().join(name))
    }

    fn images_dir(&self) -> PathBuf {
        self.path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(IMAGES_DIR)
    }

    /// Writes an encoded history image under `history-images/` (mode 0600, atomic)
    /// and returns its plain filename.
    pub fn save_image(&self, bytes: &[u8]) -> Result<String, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "{}-{}-{}.jpg",
            unix_now(),
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = self.images_dir().join(&name);
        private_file::write_atomically(&path, bytes, "the history image")?;
        Ok(name)
    }

    /// Adds an entry and drops the oldest ones beyond `max_entries`, removing
    /// any saved images that no kept entry still references.
    pub fn append(&self, entry: &Entry, max_entries: usize) -> Result<(), String> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let line = serde_json::to_string(entry).map_err(|e| e.to_string())?;
        private_file::ensure_dir(&self.path)?;
        let mut file = private_file::options()
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("Could not write the history: {e}"))?;
        writeln!(file, "{line}").map_err(|e| format!("Could not write the history: {e}"))?;
        drop(file);
        let lines = read_lines(&self.path)?;
        if lines.len() > max_entries {
            let kept_lines = &lines[lines.len() - max_entries..];
            let kept = kept_lines.join("\n") + "\n";
            private_file::write_atomically(&self.path, kept.as_bytes(), "the history")?;
            let referenced: HashSet<String> = kept_lines
                .iter()
                .filter_map(|l| serde_json::from_str::<Entry>(l).ok())
                .filter_map(|e| e.image)
                .collect();
            prune_images(&self.images_dir(), &referenced);
        }
        Ok(())
    }

    /// All readable entries, newest first. Lines that do not parse are skipped.
    pub fn load(&self) -> Result<Vec<Entry>, String> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut entries: Vec<Entry> = read_lines(&self.path)?
            .iter()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        entries.reverse();
        Ok(entries)
    }

    /// Deletes the history file and any saved history images.
    pub fn clear(&self) -> Result<(), String> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Could not clear the history: {e}")),
        }
        match fs::remove_dir_all(self.images_dir()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Could not clear the history images: {e}")),
        }
    }
}

/// Validates that a stored image name is a plain filename with no path traversal.
pub fn is_safe_image_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn prune_images(dir: &Path, keep: &HashSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !keep.contains(&name) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn read_lines(path: &Path) -> Result<Vec<String>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("Could not read the history: {e}")),
    };
    BufReader::new(file)
        .lines()
        .filter(|line| line.as_ref().map_or(true, |l| !l.trim().is_empty()))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("Could not read the history: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;

    fn temp_store(name: &str) -> (Store, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("mab-history-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        (Store::at(dir.join(FILE_NAME)), dir)
    }

    fn entry(n: u64) -> Entry {
        Entry {
            at: n,
            kind: Kind::Dictation,
            transcript: format!("synthetic transcript {n}"),
            output: format!("synthetic output {n}"),
            target_language: None,
            timings: None,
            upload: None,
            stt_model: None,
            llm_model: None,
            image: None,
            file: None,
        }
    }

    #[test]
    fn the_upload_is_stored_and_older_entries_load_without_one() {
        let upload = Upload {
            format: UploadFormat::Flac,
            bytes: 41_000,
        };
        let json = serde_json::to_string(&entry(1).with_upload(Some(upload))).unwrap();
        assert!(
            json.contains(r#""upload":{"format":"flac","bytes":41000}"#),
            "{json}"
        );
        let back: Entry = serde_json::from_str(&json).unwrap();
        assert_eq!(back.upload, Some(upload));
        let older = serde_json::to_string(&entry(1)).unwrap();
        assert!(!older.contains("upload"));
        assert_eq!(serde_json::from_str::<Entry>(&older).unwrap().upload, None);
    }

    #[test]
    fn appends_and_loads_newest_first() {
        let (store, dir) = temp_store("order");
        for n in 1..=3 {
            store.append(&entry(n), 10).unwrap();
        }
        let loaded = store.load().unwrap();
        assert_eq!(loaded.iter().map(|e| e.at).collect::<Vec<_>>(), [3, 2, 1]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_only_the_newest_max_entries() {
        let (store, dir) = temp_store("cap");
        for n in 1..=5 {
            store.append(&entry(n), 2).unwrap();
        }
        let loaded = store.load().unwrap();
        assert_eq!(loaded.iter().map(|e| e.at).collect::<Vec<_>>(), [5, 4]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn skips_corrupt_lines_and_clear_removes_the_file() {
        let (store, dir) = temp_store("corrupt");
        store.append(&entry(1), 10).unwrap();
        let mut file = OpenOptions::new().append(true).open(&store.path).unwrap();
        writeln!(file, "{{not json").unwrap();
        drop(file);
        store.append(&entry(2), 10).unwrap();
        assert_eq!(store.load().unwrap().len(), 2);
        store.clear().unwrap();
        assert!(store.load().unwrap().is_empty());
        store.clear().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn target_language_round_trips_and_is_optional_on_disk() {
        let translated = entry(1).with_target_language("German".into());
        let line = serde_json::to_string(&translated).unwrap();
        assert_eq!(serde_json::from_str::<Entry>(&line).unwrap(), translated);
        let plain = serde_json::to_string(&entry(2)).unwrap();
        assert!(!plain.contains("target_language"));
        let same = Entry::now(Kind::Dictation, "same text".into(), " same text ".into());
        assert!(!same.has_distinct_output());
        assert!(entry(3).has_distinct_output());
    }

    #[test]
    fn timings_round_trip_and_old_entries_still_load() {
        let timed = entry(1).with_timings(Timings {
            audio_ms: 7_000,
            transcribe_ms: 300,
            llm_ms: Some(600),
            total_ms: 950,
        });
        let line = serde_json::to_string(&timed).unwrap();
        assert_eq!(serde_json::from_str::<Entry>(&line).unwrap(), timed);
        let old = r#"{"at":1,"kind":"ask","transcript":"q","output":"a"}"#;
        let old = serde_json::from_str::<Entry>(old).unwrap();
        assert_eq!(
            (old.timings, old.stt_model, old.llm_model),
            (None, None, None)
        );
    }

    #[test]
    fn models_round_trip_and_blank_names_are_not_stored() {
        let named = entry(1).with_models("whisper", Some("qwen"));
        let line = serde_json::to_string(&named).unwrap();
        assert_eq!(serde_json::from_str::<Entry>(&line).unwrap(), named);
        let blank = entry(1).with_models("  ", None);
        assert_eq!((blank.stt_model, blank.llm_model), (None, None));
        let line = serde_json::to_string(&entry(1).with_models("", Some(""))).unwrap();
        assert!(
            !line.contains("model"),
            "unknown models stay off disk: {line}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let (store, dir) = temp_store("perms");
        store.append(&entry(1), 10).unwrap();
        let mode = fs::metadata(&store.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn images_are_private_pruned_on_trim_and_removed_on_clear() {
        let (store, dir) = temp_store("images");
        let first = store.save_image(b"jpeg-1").unwrap();
        let second = store.save_image(b"jpeg-2").unwrap();
        let first_path = store.image_path(&first).unwrap();
        let second_path = store.image_path(&second).unwrap();
        assert!(first_path.exists() && second_path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&first_path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        store
            .append(&entry(1).with_image(first.clone()), 2)
            .unwrap();
        store
            .append(&entry(2).with_image(second.clone()), 2)
            .unwrap();
        // Trimming to max_entries = 2 drops entry 1 and prunes its unreferenced image.
        store.append(&entry(3), 2).unwrap();
        assert!(!first_path.exists(), "evicted entry's image is pruned");
        assert!(second_path.exists(), "referenced image is kept");

        store.clear().unwrap();
        assert!(!second_path.exists(), "clear removes all saved images");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unsafe_image_names_are_rejected() {
        let (store, dir) = temp_store("unsafe");
        for bad in [
            "",
            "../secret.jpg",
            "a/b.jpg",
            ".hidden.jpg",
            "a..b.jpg",
            "a b.jpg",
        ] {
            assert!(!is_safe_image_name(bad), "expected rejection for {bad:?}");
            assert!(store.image_path(bad).is_none());
            assert_eq!(entry(1).with_image(bad.into()).image, None);
        }
        assert!(is_safe_image_name("1733100000-42-0.jpg"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn screenshot_entries_round_trip_with_image_and_file() {
        let (store, dir) = temp_store("screenshot-entry");
        let saved = Entry::now(
            Kind::Screenshot,
            "Area · 800 × 600".into(),
            "Area · 800 × 600 · Screenshot-2026-12-02-140000.png".into(),
        )
        .with_image("1733100000-1-0.jpg".into())
        .with_file(Path::new("/tmp/Screenshot-2026-12-02-140000.png"));
        store.append(&saved, 10).unwrap();

        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].kind, Kind::Screenshot);
        assert_eq!(loaded[0].image.as_deref(), Some("1733100000-1-0.jpg"));
        assert_eq!(
            loaded[0].file.as_deref(),
            Some("/tmp/Screenshot-2026-12-02-140000.png")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn transcribe_entries_serialize_with_a_lowercase_kind() {
        let entry = Entry::now(Kind::Transcribe, "MP3 file, 4.2 MB".into(), "hello".into());
        let json = serde_json::to_string(&entry).unwrap();
        assert!(json.contains("\"kind\":\"transcribe\""), "{json}");
        let back: Entry = serde_json::from_str(&json).unwrap();
        assert_eq!(back, entry);
        assert_eq!(back.kind.label(), "Transcribe");
    }
}

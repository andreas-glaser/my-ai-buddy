//! Audio files the user hands to the app: which extensions are audio, the
//! content type each is sent as, and reading one from disk within a size limit.
//! The server reads the format; the app decodes a file only to split one the
//! server refuses as too long (`audio_decode`). Voice cloning and
//! transcription share this single table.

use std::io::Read;
use std::path::Path;

use crate::i18n;

/// The most a file may hold to be transcribed.
pub const TRANSCRIBE_MAX_BYTES: u64 = 100 * 1024 * 1024;

/// What a refused file is told.
pub const UNSUPPORTED: &str = concat!(
    display_name!(),
    " can transcribe MP3, M4A, WAV, OGG, Opus, FLAC, and WebM files"
);

/// Every accepted extension (lower case) and the content type it is sent as.
const FORMATS: [(&str, &str); 12] = [
    ("wav", "audio/wav"),
    ("mp3", "audio/mpeg"),
    ("mpga", "audio/mpeg"),
    ("mpeg", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("mp4", "audio/mp4"),
    ("aac", "audio/aac"),
    ("ogg", "audio/ogg"),
    ("oga", "audio/ogg"),
    ("opus", "audio/ogg"),
    ("flac", "audio/flac"),
    ("webm", "audio/webm"),
];

/// The lower-case extension of a file name, empty when it has none.
pub fn extension(filename: &str) -> String {
    filename
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

/// The content type for an extension (any case), when it is an audio type.
pub fn content_type_for_extension(ext: &str) -> Option<&'static str> {
    let ext = ext.to_ascii_lowercase();
    FORMATS
        .iter()
        .find(|(known, _)| *known == ext)
        .map(|(_, content_type)| *content_type)
}

/// The content type for a file name, when its extension is an audio type.
pub fn content_type_for(filename: &str) -> Option<&'static str> {
    content_type_for_extension(&extension(filename))
}

/// Whether the path's extension is an accepted audio type.
pub fn is_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| content_type_for_extension(e).is_some())
}

/// "1.3 GB", "4.2 MB", "310 KB", "12 B", with the language's decimal mark.
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{} GB", i18n::format_decimal(value / GB, 1))
    } else if value >= 100.0 * MB {
        format!("{:.0} MB", value / MB)
    } else if value >= MB {
        format!("{} MB", i18n::format_decimal(value / MB, 1))
    } else if value >= KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

// Reuse(files, audio): read a file within a byte limit without trusting its size
/// Reads a regular file; `Ok(None)` when it holds more than `limit` bytes.
pub fn read_capped(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, String> {
    // Checked before opening too: opening a FIFO or a device can block.
    if std::fs::metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err("Choose an audio file".into());
    }
    let file = std::fs::File::open(path).map_err(|e| format!("Could not open the file: {e}"))?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err("Choose an audio file".into());
    }
    let mut bytes = Vec::new();
    // One byte past the limit tells "too big" without trusting the size.
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read the file: {e}"))?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// An audio file read into memory, ready to send.
pub struct AudioFile {
    pub bytes: Vec<u8>,
    /// Lower case, without the dot.
    pub extension: String,
    pub content_type: &'static str,
}

impl AudioFile {
    /// The neutral name the server gets instead of the user's: `audio.<ext>`.
    pub fn upload_name(&self) -> String {
        format!("audio.{}", self.extension)
    }

    /// "MP3 file, 4.2 MB": what is shown and kept, never the file's name.
    pub fn describe(&self) -> String {
        format!(
            "{} file, {}",
            self.extension.to_ascii_uppercase(),
            format_size(self.bytes.len() as u64)
        )
    }
}

/// Reads an audio file of at most `limit` bytes. Refuses other extensions,
/// empty files, and anything that is not a regular file.
pub fn load(path: &Path, limit: u64) -> Result<AudioFile, String> {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let Some(content_type) = content_type_for_extension(&extension) else {
        return Err(UNSUPPORTED.into());
    };
    let Some(bytes) = read_capped(path, limit)? else {
        return Err(format!("The file is over {}", format_size(limit)));
    };
    if bytes.is_empty() {
        return Err("The file is empty".into());
    }
    Ok(AudioFile {
        bytes,
        extension,
        content_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mab-audio-file-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn every_extension_maps_to_its_content_type() {
        let expected = [
            ("wav", "audio/wav"),
            ("mp3", "audio/mpeg"),
            ("mpga", "audio/mpeg"),
            ("mpeg", "audio/mpeg"),
            ("m4a", "audio/mp4"),
            ("mp4", "audio/mp4"),
            ("aac", "audio/aac"),
            ("ogg", "audio/ogg"),
            ("oga", "audio/ogg"),
            ("opus", "audio/ogg"),
            ("flac", "audio/flac"),
            ("webm", "audio/webm"),
        ];
        for (ext, content_type) in expected {
            assert_eq!(content_type_for_extension(ext), Some(content_type), "{ext}");
            assert_eq!(content_type_for(&format!("a.{ext}")), Some(content_type));
        }
        assert_eq!(content_type_for("me.MP3"), Some("audio/mpeg"));
        assert_eq!(content_type_for("noext"), None);
        assert_eq!(content_type_for("notes.txt"), None);
    }

    #[test]
    fn audio_paths_are_told_by_extension_in_any_case() {
        assert!(is_audio_path(Path::new("/tmp/Talk.M4A")));
        assert!(is_audio_path(Path::new("/tmp/a.opus")));
        assert!(!is_audio_path(Path::new("/tmp/a.png")));
        assert!(!is_audio_path(Path::new("/tmp/audio")));
    }

    #[test]
    fn the_server_gets_a_neutral_name() {
        let dir = temp_dir("name");
        let path = dir.join("Grandma's birthday.FLAC");
        std::fs::write(&path, b"data").unwrap();
        let file = load(&path, 1000).unwrap();
        assert_eq!(file.upload_name(), "audio.flac");
        assert_eq!(file.content_type, "audio/flac");
        assert_eq!(file.describe(), "FLAC file, 4 B");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn other_files_empty_files_and_big_files_are_refused() {
        let dir = temp_dir("refused");
        let text = dir.join("notes.txt");
        std::fs::write(&text, b"hello").unwrap();
        assert_eq!(load(&text, 1000).err().as_deref(), Some(UNSUPPORTED));
        let none = dir.join("noext");
        std::fs::write(&none, b"hello").unwrap();
        assert_eq!(load(&none, 1000).err().as_deref(), Some(UNSUPPORTED));
        let empty = dir.join("empty.mp3");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(
            load(&empty, 1000).err().as_deref(),
            Some("The file is empty")
        );
        let big = dir.join("big.wav");
        std::fs::write(&big, vec![0u8; 11]).unwrap();
        assert!(
            load(&big, 10)
                .err()
                .unwrap()
                .starts_with("The file is over")
        );
        assert_eq!(load(&big, 11).unwrap().bytes.len(), 11, "exactly the limit");
        let folder = dir.join("folder.mp3");
        std::fs::create_dir(&folder).unwrap();
        assert!(load(&folder, 1000).is_err());
        assert!(load(&dir.join("missing.mp3"), 1000).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(format_size(12), "12 B");
        assert_eq!(format_size(310 * 1024), "310 KB");
        assert_eq!(format_size(4_400_000), "4.2 MB");
        assert_eq!(format_size(TRANSCRIBE_MAX_BYTES), "100 MB");
        assert_eq!(format_size(1_400_000_000), "1.3 GB");
    }
}

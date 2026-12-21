//! Choosing files through the desktop's own file dialog: zenity or kdialog on
//! Linux, the standard panel through `osascript` on macOS, or Windows Forms
//! dialogs through PowerShell on Windows. No GUI toolkit dialog runs in this
//! process, so nothing competes with the tray's GTK thread or the egui windows.

use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialog {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Zenity,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Kdialog,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Osascript,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    PowerShell,
}

/// What the dialog is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    OpenImage,
    OpenAudio,
    SaveAudio,
    ChooseFolder,
}

impl Purpose {
    fn title(self) -> &'static str {
        match self {
            Purpose::OpenImage => "Open an image",
            Purpose::OpenAudio => "Open an audio file",
            Purpose::SaveAudio => "Save the audio",
            Purpose::ChooseFolder => "Choose screenshot folder",
        }
    }

    /// The patterns offered: for images, the formats `picture` reads; for
    /// audio files, the formats `audio_file` accepts.
    fn patterns(self) -> (&'static str, &'static str) {
        match self {
            Purpose::OpenImage => ("Images", "*.png *.jpg *.jpeg *.webp *.gif *.bmp"),
            Purpose::OpenAudio => (
                "Audio",
                "*.wav *.mp3 *.mpga *.mpeg *.m4a *.mp4 *.aac *.ogg *.oga *.opus *.flac *.webm",
            ),
            Purpose::SaveAudio => ("WAV audio", "*.wav"),
            Purpose::ChooseFolder => ("", ""),
        }
    }

    fn no_dialog(self) -> &'static str {
        if cfg!(target_os = "windows") {
            return "Could not open the Windows file dialog (PowerShell was not found)";
        }
        match self {
            Purpose::OpenImage => {
                "No file dialog found (install zenity); drop the image on the window or paste it instead"
            }
            Purpose::OpenAudio | Purpose::SaveAudio | Purpose::ChooseFolder => {
                "No file dialog found (install zenity)"
            }
        }
    }

    /// The macOS uniform types and extensions for the open panel.
    fn mac_types(self) -> &'static [&'static str] {
        match self {
            Purpose::OpenImage => &["public.image"],
            // Include explicit extensions alongside public.audio so container
            // formats such as .mp4, .webm, .opus, .ogg, and .flac are selectable.
            Purpose::OpenAudio | Purpose::SaveAudio => &[
                "public.audio",
                "public.mpeg-4",
                "wav",
                "mp3",
                "mpga",
                "mpeg",
                "m4a",
                "mp4",
                "aac",
                "ogg",
                "oga",
                "opus",
                "flac",
                "webm",
            ],
            Purpose::ChooseFolder => &[],
        }
    }
}

fn command(dialog: Dialog, purpose: Purpose) -> Command {
    let title = purpose.title();
    let (kind, patterns) = purpose.patterns();
    let save = purpose == Purpose::SaveAudio;
    let folder = purpose == Purpose::ChooseFolder;
    let mut command = match dialog {
        Dialog::Zenity => {
            let mut c = Command::new("zenity");
            c.args(["--file-selection".to_string(), format!("--title={title}")]);
            if folder {
                c.arg("--directory");
            } else {
                c.arg(format!("--file-filter={kind} | {patterns}"));
                if save {
                    c.args(["--save", "--confirm-overwrite", "--filename=speech.wav"]);
                }
            }
            c
        }
        Dialog::Kdialog => {
            let mut c = Command::new("kdialog");
            if folder {
                c.args(["--getexistingdirectory", "."]);
            } else {
                let verb = if save {
                    "--getsavefilename"
                } else {
                    "--getopenfilename"
                };
                let start = if save { "speech.wav" } else { "." };
                c.args([verb, start, &format!("{kind} ({patterns})")]);
            }
            c
        }
        Dialog::Osascript => {
            let mut c = Command::new("/usr/bin/osascript");
            let script = if folder {
                format!("activate\nPOSIX path of (choose folder with prompt \"{title}\")")
            } else if save {
                format!(
                    "activate\nPOSIX path of (choose file name with prompt \"{title}\" default name \"speech.wav\")"
                )
            } else {
                let types = purpose
                    .mac_types()
                    .iter()
                    .map(|t| format!("\"{t}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "activate\nPOSIX path of (choose file with prompt \"{title}\" of type {{{types}}})"
                )
            };
            c.args(["-e", &script]);
            c
        }
        Dialog::PowerShell => {
            let mut c = Command::new("powershell.exe");
            let script = powershell_script(purpose);
            c.args([
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &script,
            ]);
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                c.creation_flags(CREATE_NO_WINDOW);
            }
            c
        }
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

fn windows_filter(kind: &str, patterns: &str) -> String {
    let semi = patterns.split_whitespace().collect::<Vec<_>>().join(";");
    format!("{kind} ({semi})|{semi}|All files (*.*)|*.*")
}

/// Builds a PowerShell script using only hardcoded strings from `Purpose`.
fn powershell_script(purpose: Purpose) -> String {
    let title = purpose.title();
    let (kind, patterns) = purpose.patterns();
    let prelude = "[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false; Add-Type -AssemblyName System.Windows.Forms;";
    match purpose {
        Purpose::ChooseFolder => format!(
            "{prelude} $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description = '{title}'; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ [Console]::WriteLine($d.SelectedPath) }}"
        ),
        Purpose::SaveAudio => {
            let filter = windows_filter(kind, patterns);
            format!(
                "{prelude} $d = New-Object System.Windows.Forms.SaveFileDialog; $d.Title = '{title}'; $d.Filter = '{filter}'; $d.FileName = 'speech.wav'; $d.OverwritePrompt = $true; $d.DefaultExt = 'wav'; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ [Console]::WriteLine($d.FileName) }}"
            )
        }
        Purpose::OpenImage | Purpose::OpenAudio => {
            let filter = windows_filter(kind, patterns);
            format!(
                "{prelude} $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Title = '{title}'; $d.Filter = '{filter}'; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ [Console]::WriteLine($d.FileName) }}"
            )
        }
    }
}

/// The chosen path from the dialog's output; `None` when the user cancelled.
fn chosen(success: bool, stdout: &[u8]) -> Option<PathBuf> {
    if !success {
        return None;
    }
    let text = String::from_utf8_lossy(stdout);
    let path = text.trim_end_matches(['\n', '\r']);
    (!path.is_empty()).then(|| PathBuf::from(path))
}

#[cfg(target_os = "macos")]
fn dialogs() -> &'static [Dialog] {
    &[Dialog::Osascript]
}

#[cfg(target_os = "windows")]
fn dialogs() -> &'static [Dialog] {
    &[Dialog::PowerShell]
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn dialogs() -> &'static [Dialog] {
    &[Dialog::Zenity, Dialog::Kdialog]
}

/// Shows the dialog and waits for the user; `Ok(None)` when they cancelled.
/// Blocks, so it runs on a worker thread.
fn ask(purpose: Purpose) -> Result<Option<PathBuf>, String> {
    for dialog in dialogs() {
        match command(*dialog, purpose).output() {
            Ok(output) => return Ok(chosen(output.status.success(), &output.stdout)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Could not open the file dialog: {e}")),
        }
    }
    Err(purpose.no_dialog().into())
}

pub fn image_file() -> Result<Option<PathBuf>, String> {
    ask(Purpose::OpenImage)
}

pub fn audio_file() -> Result<Option<PathBuf>, String> {
    ask(Purpose::OpenAudio)
}

// Reuse(files, dialog): pick a directory using the desktop dialog
pub fn folder() -> Result<Option<PathBuf>, String> {
    ask(Purpose::ChooseFolder)
}

// Reuse(files, dialog): ask where to save a WAV file with the desktop dialog
/// Where to save audio; a name without an extension gets `.wav`.
pub fn save_audio_file() -> Result<Option<PathBuf>, String> {
    Ok(ask(Purpose::SaveAudio)?.map(|path| {
        if path.extension().is_some() {
            path
        } else {
            path.with_extension("wav")
        }
    }))
}

fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// A path from pasted text: a `file://` URI or an absolute path, as file
/// managers put on the clipboard when a file is copied.
pub fn path_from_text(text: &str) -> Option<PathBuf> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let path = match line.strip_prefix("file://") {
        Some(rest) => {
            let decoded = percent_decode(rest.strip_prefix("localhost").unwrap_or(rest))?;
            // Windows file URIs look like `file:///C:/path`; strip the leading slash.
            match decoded.strip_prefix('/') {
                Some(without_slash) if is_windows_drive_path(without_slash) => {
                    without_slash.to_string()
                }
                _ => decoded,
            }
        }
        None => line.to_string(),
    };
    (path.starts_with('/') || is_windows_drive_path(&path)).then(|| PathBuf::from(path))
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancelled_or_empty_dialog_chooses_nothing() {
        assert_eq!(chosen(false, b"/tmp/a.png\n"), None);
        assert_eq!(chosen(true, b"\n"), None);
        assert_eq!(
            chosen(true, b"/home/u/My Pictures/a b.png\n"),
            Some(PathBuf::from("/home/u/My Pictures/a b.png"))
        );
    }

    #[test]
    fn dialogs_filter_for_the_readable_formats() {
        let zenity = command(Dialog::Zenity, Purpose::OpenImage);
        let args: Vec<_> = zenity.get_args().collect();
        assert!(args.iter().any(|a| a.to_string_lossy().contains("*.webp")));
        assert_eq!(zenity.get_program(), "zenity");
        let audio = command(Dialog::Zenity, Purpose::OpenAudio);
        let args: Vec<String> = audio
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a.contains("*.m4a")));
        assert!(args.iter().any(|a| a == "--title=Open an audio file"));
        let filter = args
            .iter()
            .find(|a| a.starts_with("--file-filter="))
            .unwrap();
        for ext in "wav mp3 mpga mpeg m4a mp4 aac ogg oga opus flac webm".split(' ') {
            assert!(filter.contains(&format!("*.{ext}")), "{ext}");
        }
        assert!(!args.iter().any(|a| a == "--save"));
    }

    #[test]
    fn the_save_dialog_asks_before_overwriting() {
        let args = |dialog| -> Vec<String> {
            command(dialog, Purpose::SaveAudio)
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let zenity = args(Dialog::Zenity);
        assert!(zenity.iter().any(|a| a == "--save"));
        assert!(zenity.iter().any(|a| a == "--confirm-overwrite"));
        assert_eq!(args(Dialog::Kdialog)[0], "--getsavefilename");
        let osascript_save = args(Dialog::Osascript);
        assert!(osascript_save[1].starts_with("activate\n"));
        assert!(osascript_save[1].contains("choose file name"));

        let osascript_audio: Vec<String> = command(Dialog::Osascript, Purpose::OpenAudio)
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(osascript_audio[1].starts_with("activate\n"));
        for ext in ["public.audio", "mp4", "opus", "webm", "flac", "ogg", "m4a"] {
            assert!(osascript_audio[1].contains(ext), "{ext}");
        }
    }

    #[test]
    fn pasted_file_references_become_paths() {
        assert_eq!(
            path_from_text("file:///home/u/Pictures/shot%201.png\n"),
            Some(PathBuf::from("/home/u/Pictures/shot 1.png"))
        );
        assert_eq!(
            path_from_text("file://localhost/tmp/a.png"),
            Some(PathBuf::from("/tmp/a.png"))
        );
        assert_eq!(
            path_from_text("  /tmp/b.jpg  "),
            Some(PathBuf::from("/tmp/b.jpg"))
        );
        assert_eq!(
            path_from_text(r"C:\Users\u\Pictures\shot.png"),
            Some(PathBuf::from(r"C:\Users\u\Pictures\shot.png"))
        );
        assert_eq!(
            path_from_text("C:/Users/u/Pictures/shot.png"),
            Some(PathBuf::from("C:/Users/u/Pictures/shot.png"))
        );
        assert_eq!(
            path_from_text("file:///C:/Users/u/Pictures/shot%201.png"),
            Some(PathBuf::from("C:/Users/u/Pictures/shot 1.png"))
        );
        assert_eq!(
            path_from_text("file://localhost/D:/audio/clip.wav"),
            Some(PathBuf::from("D:/audio/clip.wav"))
        );
        assert_eq!(path_from_text("c:relative.txt"), None);
        assert_eq!(path_from_text("just some words"), None);
        assert_eq!(path_from_text("file:///bad%zz"), None);
        assert_eq!(path_from_text(""), None);
    }

    #[test]
    fn powershell_dialogs_use_expected_forms_and_filters() {
        let open_img = command(Dialog::PowerShell, Purpose::OpenImage);
        assert_eq!(open_img.get_program(), "powershell.exe");
        let args: Vec<String> = open_img
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"-STA".to_string()));
        let script = args.last().unwrap();
        assert!(script.contains("OpenFileDialog"));
        assert!(script.contains("Images (*.png;*.jpg;*.jpeg;*.webp;*.gif;*.bmp)|*.png;*.jpg;*.jpeg;*.webp;*.gif;*.bmp|All files (*.*)|*.*"));

        let save = powershell_script(Purpose::SaveAudio);
        assert!(save.contains("SaveFileDialog"));
        assert!(save.contains("OverwritePrompt = $true"));
        assert!(save.contains("WAV audio (*.wav)|*.wav|All files (*.*)|*.*"));

        let folder = powershell_script(Purpose::ChooseFolder);
        assert!(folder.contains("FolderBrowserDialog"));
        assert!(folder.contains("SelectedPath"));
    }
}

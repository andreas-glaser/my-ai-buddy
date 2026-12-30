//! Opens a folder or file in the system file manager or default viewer, reveals
//! a saved file selected in its folder, and detects/focuses already-open folder
//! windows.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(target_os = "linux")]
const OPENER: &str = "xdg-open";
#[cfg(target_os = "macos")]
const OPENER: &str = "open";

/// Starts the file manager on `dir` without waiting for it. The path is an
/// argument, never shell text.
pub fn open(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("{} does not exist yet", dir.display()));
    }
    open_path(dir)
}

/// Opens `file`'s parent folder with `file` selected/highlighted in the file
/// manager. Falls back to opening the parent folder if revealing is unavailable.
pub fn reveal(file: &Path) -> Result<(), String> {
    if !file.exists() {
        return Err(format!("{} does not exist yet", file.display()));
    }
    reveal_platform(file)
}

/// Opens `file`'s parent folder (with `file` selected), optionally skipping a
/// duplicate window when that folder is already open and optionally bringing
/// the existing window to the front.
pub fn open_for_file(
    file: &Path,
    only_if_closed: bool,
    bring_to_front: bool,
) -> Result<(), String> {
    if !file.exists() {
        return Err(format!("{} does not exist yet", file.display()));
    }
    let Some(dir) = file.parent() else {
        return open_path(file);
    };
    if only_if_closed && is_open(dir) {
        if bring_to_front {
            focus_open_platform(file, dir)?;
        } else {
            log::debug!("folder is already open; skipping duplicate window");
        }
        return Ok(());
    }
    reveal(file)
}

/// Reports whether `dir` is already open in a file manager window or tab.
/// Returns `false` if the desktop cannot be queried.
pub fn is_open(dir: &Path) -> bool {
    is_open_platform(dir)
}

// Reuse(files, open): open a file or directory with the desktop default handler
/// Opens an existing file or folder with the desktop's default handler without
/// waiting for it. The path is passed as a single argument, never shell text.
pub fn open_path(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("{} does not exist yet", path.display()));
    }
    #[cfg(target_os = "windows")]
    {
        open_path_windows(path)
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        spawn_detached(Command::new(OPENER).arg(path), path)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn spawn_detached(cmd: &mut Command, target: &Path) -> Result<(), String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not open {} ({OPENER}): {e}", target.display()))?;
    // Reaped in the background so no zombie process is left behind.
    let reaped = std::thread::Builder::new()
        .name("open-path".into())
        .spawn(move || {
            let _ = child.wait();
        });
    if let Err(e) = reaped {
        log::warn!("could not start the path opener's reaper: {e}");
    }
    Ok(())
}

/// Compares two directory paths, resolving symlinks when both exist on disk.
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn paths_match(target: &Path, candidate: &Path) -> bool {
    if target == candidate {
        return true;
    }
    match (fs::canonicalize(target), fs::canonicalize(candidate)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Encodes an absolute filesystem path as a `file://` URI suitable for
/// `org.freedesktop.FileManager1`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn path_to_file_uri(path: &Path) -> Option<String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        fs::canonicalize(path).ok()?
    };
    #[cfg(unix)]
    let raw = {
        use std::os::unix::ffi::OsStrExt;
        abs.as_os_str().as_bytes()
    };
    #[cfg(not(unix))]
    let raw = abs.to_str()?.as_bytes();

    if !raw.starts_with(b"/") {
        return None;
    }
    let mut uri = String::with_capacity(7 + raw.len());
    uri.push_str("file://");
    for &b in raw {
        if is_uri_path_unreserved(b) {
            uri.push(char::from(b));
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            uri.push('%');
            uri.push(char::from(HEX[(b >> 4) as usize]));
            uri.push(char::from(HEX[(b & 0x0f) as usize]));
        }
    }
    Some(uri)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_uri_path_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~')
}

/// Decodes a local `file://` URI (as returned by `org.freedesktop.FileManager1`)
/// into a local filesystem path. Rejects remote hosts and non-`file` schemes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path_part = if rest.starts_with('/') {
        rest
    } else {
        let after_host = rest.strip_prefix("localhost/")?;
        // Keep the leading slash of the path.
        &rest[rest.len() - after_host.len() - 1..]
    };
    let clean = path_part.split(['?', '#']).next().unwrap_or(path_part);
    let bytes = percent_decode(clean);
    if bytes.is_empty() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes).ok().map(PathBuf::from)
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn percent_decode(input: &str) -> Vec<u8> {
    let raw = input.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(raw[i + 1]), hex_nibble(raw[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(raw[i]);
        i += 1;
    }
    out
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Known Linux file-manager X11 `WM_CLASS` identifiers (lowercased).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_file_manager_class(class: &str) -> bool {
    matches!(
        class.to_ascii_lowercase().as_str(),
        "nemo"
            | "nautilus"
            | "org.gnome.nautilus"
            | "caja"
            | "dolphin"
            | "thunar"
            | "pcmanfm"
            | "pcmanfm-qt"
            | "spacefm"
            | "krusader"
            | "doublecmd"
    )
}

/// Matches a file manager window title against `dir` (used on X11 to identify
/// which window is showing `dir`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn title_matches_dir(title: &str, dir: &Path) -> bool {
    let title = title.trim();
    if title.is_empty() {
        return false;
    }
    if let Some(full) = dir.to_str()
        && title_starts_with_label(title, full)
    {
        return true;
    }
    if let Some(name) = dir.file_name().and_then(|n| n.to_str())
        && !name.is_empty()
        && title_starts_with_label(title, name)
    {
        return true;
    }
    false
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn title_starts_with_label(title: &str, label: &str) -> bool {
    let Some(rest) = title.strip_prefix(label) else {
        return false;
    };
    rest.is_empty()
        || rest.starts_with(" - ")
        || rest.starts_with(" — ")
        || rest.starts_with(" – ")
        || rest.starts_with(" : ")
}

#[cfg(target_os = "linux")]
const FM_DEST: &str = "org.freedesktop.FileManager1";
#[cfg(target_os = "linux")]
const FM_PATH: &str = "/org/freedesktop/FileManager1";

#[cfg(target_os = "linux")]
fn reveal_platform(file: &Path) -> Result<(), String> {
    if dbus_show_items(file) {
        return Ok(());
    }
    match file.parent() {
        Some(dir) if dir.is_dir() => open(dir),
        _ => open_path(file),
    }
}

#[cfg(target_os = "linux")]
fn dbus_show_items(file: &Path) -> bool {
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_secs(1);

    let Some(uri) = path_to_file_uri(file) else {
        return false;
    };
    let uris = [uri.as_str()];
    zbus::block_on(async {
        zbus::connection::Builder::session()
            .method_timeout(TIMEOUT)
            .build()
            .await?
            .call_method(
                Some(FM_DEST),
                FM_PATH,
                Some(FM_DEST),
                "ShowItems",
                &(&uris[..], ""),
            )
            .await
    })
    .is_ok()
}

#[cfg(target_os = "linux")]
fn focus_open_platform(_file: &Path, dir: &Path) -> Result<(), String> {
    // Raise the existing file-manager window without spawning a duplicate.
    if !x11_focus_dir_window(dir) {
        log::debug!("could not raise existing file manager window over X11");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn is_open_platform(dir: &Path) -> bool {
    if let Some(open) = dbus_is_open(dir) {
        return open;
    }
    x11_find_dir_window(dir, false).is_some()
}

#[cfg(target_os = "linux")]
fn extract_locations(value: zbus::OwnedVariant) -> Option<Vec<String>> {
    Vec::<String>::try_from(value).ok()
}

/// Queries `org.freedesktop.FileManager1.OpenLocations` (Nemo, Nautilus, Caja)
/// without D-Bus-activating the file manager if it is not running.
/// Returns `None` when the service is absent or does not expose `OpenLocations`.
#[cfg(target_os = "linux")]
fn dbus_is_open(dir: &Path) -> Option<bool> {
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_millis(500);

    let value: zbus::OwnedVariant = zbus::block_on(async {
        let conn = zbus::connection::Builder::session()
            .method_timeout(TIMEOUT)
            .build()
            .await
            .ok()?;
        let owner_reply = conn
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &(FM_DEST,),
            )
            .await
            .ok()?;
        let has_owner: bool = owner_reply.body().deserialize().ok()?;
        if !has_owner {
            return None;
        }
        let reply = conn
            .call_method(
                Some(FM_DEST),
                FM_PATH,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(FM_DEST, "OpenLocations"),
            )
            .await
            .ok()?;
        reply.body().deserialize().ok()
    })?;
    let locations = extract_locations(value)?;
    Some(
        locations
            .iter()
            .filter_map(|uri| file_uri_to_path(uri))
            .any(|path| paths_match(dir, &path)),
    )
}

/// Finds an open X11 file-manager window whose title matches `dir`.
/// When `fallback_any_fm` is true (used after D-Bus already confirmed `dir` is
/// open, e.g. in a background tab), falls back to the first open non-desktop
/// file-manager window if no window title directly matches `dir`.
#[cfg(target_os = "linux")]
fn x11_find_dir_window(dir: &Path, fallback_any_fm: bool) -> Option<u32> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, Window};

    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let screen = conn.setup().roots.get(screen_num)?;
    let intern = |name: &[u8]| -> Option<Atom> {
        conn.intern_atom(false, name)
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
    };
    let client_list = intern(b"_NET_CLIENT_LIST")?;
    let net_wm_name = intern(b"_NET_WM_NAME")?;
    let utf8_string = intern(b"UTF8_STRING")?;
    let wm_type = intern(b"_NET_WM_WINDOW_TYPE")?;
    let wm_type_desktop = intern(b"_NET_WM_WINDOW_TYPE_DESKTOP")?;

    let reply = conn
        .get_property(false, screen.root, client_list, AtomEnum::WINDOW, 0, 4096)
        .ok()?
        .reply()
        .ok()?;
    let windows = reply.value32()?;

    let is_desktop = |win: Window| -> bool {
        conn.get_property(false, win, wm_type, AtomEnum::ATOM, 0, 16)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|mut it| it.any(|a| a == wm_type_desktop)))
            .unwrap_or(false)
    };
    let is_fm_window = |win: Window| -> bool {
        conn.get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| {
                r.value
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| std::str::from_utf8(s).ok())
                    .any(is_file_manager_class)
            })
    };
    let window_title = |win: Window| -> Option<String> {
        let utf8 = conn
            .get_property(false, win, net_wm_name, utf8_string, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|r| !r.value.is_empty())
            .and_then(|r| String::from_utf8(r.value).ok());
        if utf8.is_some() {
            return utf8;
        }
        conn.get_property(false, win, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|r| !r.value.is_empty())
            .map(|r| String::from_utf8_lossy(&r.value).into_owned())
    };

    let mut fallback = None;
    for win in windows {
        if is_desktop(win) || !is_fm_window(win) {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(win);
        }
        if let Some(title) = window_title(win)
            && title_matches_dir(&title, dir)
        {
            return Some(win);
        }
    }
    if fallback_any_fm { fallback } else { None }
}

/// Sends an EWMH `_NET_ACTIVE_WINDOW` request (source indication 2 = pager/user
/// action) to raise and focus the file-manager window showing `dir`.
#[cfg(target_os = "linux")]
fn x11_focus_dir_window(dir: &Path) -> bool {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt as _, EventMask};

    let Some(win) = x11_find_dir_window(dir, true) else {
        return false;
    };
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return false;
    };
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return false;
    };
    let Some(atom) = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.atom)
    else {
        return false;
    };
    let event = ClientMessageEvent::new(32, win, atom, [2u32, 0, 0, 0, 0]);
    let sent = conn
        .send_event(
            false,
            screen.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )
        .is_ok();
    sent && conn.flush().is_ok()
}

#[cfg(target_os = "macos")]
fn reveal_platform(file: &Path) -> Result<(), String> {
    spawn_detached(Command::new(OPENER).arg("-R").arg(file), file)
}

#[cfg(target_os = "macos")]
fn focus_open_platform(file: &Path, _dir: &Path) -> Result<(), String> {
    // Finder's `open -R` reuses an existing Finder window for that folder,
    // selects the new file, and brings the window to the front.
    reveal_platform(file)
}

#[cfg(target_os = "macos")]
fn is_open_platform(dir: &Path) -> bool {
    const SCRIPT: &str = r#"tell application "Finder"
    set out to ""
    repeat with w in every Finder window
        try
            set out to out & (POSIX path of (target of w as alias)) & linefeed
        end try
    end repeat
    return out
end tell"#;
    let Ok(output) = Command::new("/usr/bin/osascript")
        .args(["-e", SCRIPT])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .any(|line| paths_match(dir, Path::new(line)))
}

#[cfg(target_os = "windows")]
fn wide_null(value: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
fn open_path_windows(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb = wide_null(std::ffi::OsStr::new("open"));
    let target = wide_null(path.as_os_str());
    // SAFETY: `verb` and `target` are valid null-terminated UTF-16 strings
    // that remain alive for the duration of `ShellExecuteW`.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // `ShellExecuteW` returns an integer > 32 on success.
    if (result as isize) > 32 {
        Ok(())
    } else {
        Err(format!(
            "Could not open {} (Windows error code {})",
            path.display(),
            result as isize
        ))
    }
}

#[cfg(target_os = "windows")]
fn reveal_platform(file: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let display = file.display().to_string();
    if display.contains('"') {
        return match file.parent() {
            Some(dir) if dir.is_dir() => open(dir),
            _ => open_path(file),
        };
    }
    // Explorer often returns exit code 1 even on success, so spawn it detached.
    Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{display}\""))
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not reveal {} in Explorer: {e}", file.display()))
}

#[cfg(target_os = "windows")]
fn focus_open_platform(file: &Path, _dir: &Path) -> Result<(), String> {
    reveal_platform(file)
}

#[cfg(target_os = "windows")]
fn is_open_platform(_dir: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_folder_is_reported_without_starting_anything() {
        let missing = std::env::temp_dir().join(format!("mab-no-such-dir-{}", std::process::id()));
        let error = open(&missing).unwrap_err();
        assert!(error.contains("does not exist yet"), "{error}");
        let error = reveal(&missing).unwrap_err();
        assert!(error.contains("does not exist yet"), "{error}");
        let error = open_for_file(&missing, true, true).unwrap_err();
        assert!(error.contains("does not exist yet"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn encodes_and_decodes_local_file_uris_cleanly() {
        let path = Path::new("/home/user/My Shots/Screenshot #1 (50%).png");
        let uri = path_to_file_uri(path).unwrap();
        assert_eq!(
            uri,
            "file:///home/user/My%20Shots/Screenshot%20%231%20%2850%25%29.png"
        );
        assert_eq!(file_uri_to_path(&uri), Some(path.to_path_buf()));

        assert_eq!(
            file_uri_to_path("file:///home/user/Pictures/Screenshots"),
            Some(PathBuf::from("/home/user/Pictures/Screenshots"))
        );
        assert_eq!(
            file_uri_to_path("file://localhost/tmp/shots?x=1#frag"),
            Some(PathBuf::from("/tmp/shots"))
        );
        assert_eq!(file_uri_to_path("file://remotehost/share/shots"), None);
        assert_eq!(file_uri_to_path("sftp://server/shots"), None);
        assert_eq!(file_uri_to_path("trash:///"), None);
    }

    #[test]
    fn matches_canonical_and_trailing_slash_paths() {
        let dir = std::env::temp_dir().join(format!("mab-folder-match-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let with_slash = PathBuf::from(format!("{}/", dir.display()));
        assert!(paths_match(&dir, &with_slash));
        assert!(paths_match(&dir, &dir.join(".")));
        assert!(!paths_match(&dir, &std::env::temp_dir()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn matches_file_manager_classes_and_window_titles() {
        assert!(is_file_manager_class("Nemo"));
        assert!(is_file_manager_class("org.gnome.Nautilus"));
        assert!(is_file_manager_class("dolphin"));
        assert!(!is_file_manager_class("firefox"));

        let dir = Path::new("/home/user/Pictures/Screenshots");
        assert!(title_matches_dir("Screenshots", dir));
        assert!(title_matches_dir("Screenshots — Dolphin", dir));
        assert!(title_matches_dir("Screenshots - Thunar", dir));
        assert!(title_matches_dir(
            "/home/user/Pictures/Screenshots - PCManFM",
            dir
        ));
        assert!(!title_matches_dir("Screenshots Backup - Thunar", dir));
        assert!(!title_matches_dir("Pictures - Dolphin", dir));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn extracts_open_locations_from_dbus_variant() {
        use zbus::{OwnedVariant, Variant};
        let raw = Variant::from(vec![
            "file:///home/user/Pictures/Screenshots",
            "file:///tmp",
        ]);
        let owned = OwnedVariant::try_from(raw).unwrap();
        assert_eq!(
            extract_locations(owned),
            Some(vec![
                "file:///home/user/Pictures/Screenshots".to_string(),
                "file:///tmp".to_string(),
            ])
        );
    }
}

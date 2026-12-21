//! Start at login: an XDG autostart entry on Linux, a LaunchAgent on macOS,
//! and a `Run` registry value on Windows. Each launches the app with
//! `--hidden`, so only the tray icon appears.

use std::path::{Path, PathBuf};

#[cfg(not(target_os = "windows"))]
use directories::BaseDirs;

#[cfg_attr(target_os = "windows", allow(dead_code))]
const LABEL: &str = "my-ai-buddy";
#[cfg_attr(target_os = "windows", allow(dead_code))]
const MACOS_BUNDLE_ID: &str = "io.github.andreas-glaser.MyAIBuddy";

/// Quotes one argument of a Desktop Entry `Exec` line.
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn exec_quote(arg: &str) -> String {
    let needs_quotes = arg
        .chars()
        .any(|c| c.is_whitespace() || "\"'\\><~|&;$*?#()`".contains(c));
    if !needs_quotes {
        return arg.replace('%', "%%");
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        if "\"`$\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out.replace('%', "%%")
}

#[cfg_attr(target_os = "windows", allow(dead_code))]
pub fn desktop_entry(exe: &Path) -> String {
    format!(
        concat!(
            "[Desktop Entry]\nType=Application\nName=",
            display_name!(),
            "\nComment=Voice typing assistant\nExec={} --hidden\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
        ),
        exec_quote(&exe.to_string_lossy())
    )
}

#[cfg_attr(target_os = "windows", allow(dead_code))]
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg_attr(target_os = "windows", allow(dead_code))]
pub fn launch_agent_plist(exe: &Path) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>{LABEL}</string>\n\t<key>AssociatedBundleIdentifiers</key>\n\t<string>{MACOS_BUNDLE_ID}</string>\n\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>{}</string>\n\t\t<string>--hidden</string>\n\t</array>\n\t<key>RunAtLoad</key>\n\t<true/>\n</dict>\n</plist>\n",
        xml_escape(&exe.to_string_lossy())
    )
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn windows_run_command(exe: &Path) -> String {
    format!("\"{}\" --hidden", exe.to_string_lossy())
}

#[cfg(not(target_os = "windows"))]
fn entry_path() -> Option<PathBuf> {
    let dirs = BaseDirs::new()?;
    if cfg!(target_os = "macos") {
        Some(
            dirs.home_dir()
                .join(format!("Library/LaunchAgents/{LABEL}.plist")),
        )
    } else {
        Some(dirs.config_dir().join(format!("autostart/{LABEL}.desktop")))
    }
}

/// The binary to launch: the AppImage file itself when running from one.
fn launch_path() -> Result<PathBuf, String> {
    if let Some(appimage) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(appimage));
    }
    std::env::current_exe().map_err(|e| format!("Cannot find the app's own path: {e}"))
}

/// True for a binary built by cargo (`.../target/debug/...`), which must never
/// become the login item.
fn is_cargo_build_path(path: &Path) -> bool {
    let parts: Vec<_> = path.components().map(|c| c.as_os_str()).collect();
    parts.iter().enumerate().any(|(i, part)| {
        *part == "target"
            && parts[i + 1..]
                .iter()
                .any(|p| *p == "debug" || *p == "release")
    })
}

/// Startup check: makes sure an enabled setting has a working entry. It never
/// removes anything (only a settings change does) and never points the entry at
/// a development build.
pub fn ensure_on_launch(enabled: bool) -> Result<(), String> {
    if !enabled {
        return Ok(());
    }
    if launch_path().is_ok_and(|exe| is_cargo_build_path(&exe)) {
        log::warn!("autostart not updated: this binary runs from a cargo target directory");
        return Ok(());
    }
    set_enabled(true)
}

#[cfg(target_os = "windows")]
const WINDOWS_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(target_os = "windows")]
const WINDOWS_VALUE_NAME: &str = "MyAIBuddy";

#[cfg(target_os = "windows")]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
fn windows_set_enabled(enabled: bool) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegSetValueExW,
    };

    struct RegKey(HKEY);
    impl Drop for RegKey {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an open handle returned by `RegOpenKeyExW`.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    if !enabled {
        let subkey = to_wide_null(WINDOWS_RUN_KEY);
        let name = to_wide_null(WINDOWS_VALUE_NAME);
        let mut raw_key: HKEY = std::ptr::null_mut();
        // SAFETY: `subkey` is null-terminated UTF-16 and `raw_key` is a valid out-pointer.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut raw_key,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if status != ERROR_SUCCESS {
            return Err(format!(
                "Could not open Windows startup registry key (error {status})"
            ));
        }
        let key = RegKey(raw_key);
        // SAFETY: `key.0` is open with `KEY_SET_VALUE` and `name` is null-terminated UTF-16.
        let del = unsafe { RegDeleteValueW(key.0, name.as_ptr()) };
        return match del {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
            other => Err(format!(
                "Could not remove Windows startup registry entry (error {other})"
            )),
        };
    }

    let exe = launch_path()?;
    if is_cargo_build_path(&exe) {
        return Err(
            "Autostart was not set: this build runs from a cargo target directory".to_string(),
        );
    }
    let subkey = to_wide_null(WINDOWS_RUN_KEY);
    let name = to_wide_null(WINDOWS_VALUE_NAME);
    let data = to_wide_null(&windows_run_command(&exe));
    let byte_len = u32::try_from(std::mem::size_of_val(data.as_slice()))
        .map_err(|_| "Could not store Windows startup command: path is too long".to_string())?;
    let mut raw_key: HKEY = std::ptr::null_mut();
    // SAFETY: `subkey` is null-terminated UTF-16 and `raw_key` is a valid out-pointer.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut raw_key,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(format!(
            "Could not open Windows startup registry key (error {status})"
        ));
    }
    let key = RegKey(raw_key);
    // SAFETY: `key.0` is open with `KEY_SET_VALUE`, `name` and `data` are null-terminated
    // UTF-16 slices, and `byte_len` is the exact byte length of `data` including the null.
    let set = unsafe {
        RegSetValueExW(
            key.0,
            name.as_ptr(),
            0,
            REG_SZ,
            data.as_ptr().cast::<u8>(),
            byte_len,
        )
    };
    if set != ERROR_SUCCESS {
        return Err(format!(
            "Could not write Windows startup registry entry (error {set})"
        ));
    }
    Ok(())
}

/// Creates or removes the autostart entry; called when the setting changes.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        windows_set_enabled(enabled)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let path = entry_path().ok_or("Could not find the home directory for autostart")?;
        if !enabled {
            return match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("Could not remove {}: {e}", path.display())),
            };
        }
        let exe = launch_path()?;
        if is_cargo_build_path(&exe) {
            return Err(
                "Autostart was not set: this build runs from a cargo target directory".to_string(),
            );
        }
        let content = if cfg!(target_os = "macos") {
            launch_agent_plist(&exe)
        } else {
            desktop_entry(&exe)
        };
        if std::fs::read_to_string(&path).is_ok_and(|existing| existing == content) {
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        }
        std::fs::write(&path, content)
            .map_err(|e| format!("Could not write {}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_content() {
        let text = desktop_entry(Path::new("/opt/my-ai-buddy/my-ai-buddy"));
        assert!(text.starts_with("[Desktop Entry]\nType=Application\n"));
        assert!(text.contains("Exec=/opt/my-ai-buddy/my-ai-buddy --hidden\n"));
        assert!(text.contains("Terminal=false"));
    }

    #[test]
    fn desktop_entry_quotes_awkward_paths() {
        let text = desktop_entry(Path::new("/home/a b/My App/my-ai-buddy"));
        assert!(text.contains("Exec=\"/home/a b/My App/my-ai-buddy\" --hidden\n"));
        let percent = desktop_entry(Path::new("/tmp/100%/x"));
        assert!(percent.contains("Exec=/tmp/100%%/x --hidden\n"));
        let quoted = desktop_entry(Path::new("/tmp/100% a/x"));
        assert!(quoted.contains("Exec=\"/tmp/100%% a/x\" --hidden\n"));
    }

    #[test]
    fn cargo_build_paths_are_never_login_items() {
        assert!(is_cargo_build_path(Path::new(
            "/w/app/target/debug/my-ai-buddy"
        )));
        assert!(is_cargo_build_path(Path::new(
            "/w/app/target/x86_64-unknown-linux-gnu/release/a"
        )));
        assert!(!is_cargo_build_path(Path::new(
            "/opt/my-ai-buddy/my-ai-buddy"
        )));
        assert!(!is_cargo_build_path(Path::new(
            "/home/u/target/Apps/my-ai-buddy.AppImage"
        )));
    }

    #[test]
    fn plist_content() {
        let text = launch_agent_plist(Path::new("/Applications/My & App/my-ai-buddy"));
        assert!(text.contains("<key>Label</key>\n\t<string>my-ai-buddy</string>"));
        assert!(text.contains(
            "<key>AssociatedBundleIdentifiers</key>\n\t<string>io.github.andreas-glaser.MyAIBuddy</string>"
        ));
        assert!(text.contains("<string>/Applications/My &amp; App/my-ai-buddy</string>"));
        assert!(text.contains("<string>--hidden</string>"));
        assert!(text.contains("<key>RunAtLoad</key>\n\t<true/>"));
    }

    #[test]
    fn windows_run_command_quotes_exe_with_hidden_flag() {
        assert_eq!(
            windows_run_command(Path::new(r"C:\Program Files\MyAIBuddy\my-ai-buddy.exe")),
            r#""C:\Program Files\MyAIBuddy\my-ai-buddy.exe" --hidden"#
        );
    }
}

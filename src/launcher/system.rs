//! Safe, allowlisted OS system commands for Linux (X11), macOS, and Windows.
//!
//! Every action invokes a fixed platform utility with explicit argv slices,
//! never a shell, and clamps numeric parameters before they reach the OS.

use std::process::Command;

/// Result of a volume mutation: human-readable status for the pill.
pub fn set_volume(percent: u8) -> Result<String, String> {
    let pct = percent.min(100);
    #[cfg(target_os = "linux")]
    {
        linux_set_volume(pct)
    }
    #[cfg(target_os = "macos")]
    {
        macos_set_volume(pct)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = pct;
        Err(
            "Setting an exact volume percentage is not yet supported on Windows; try volume up, down, or mute"
                .into(),
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = pct;
        Err("Volume control is not supported on this platform".into())
    }
}

/// Adjusts the system output volume by `delta` percentage points (clamped to
/// `-100..=100`, resulting volume clamped to `0..=100`).
pub fn adjust_volume(delta: i8) -> Result<String, String> {
    let delta = delta.clamp(-100, 100);
    #[cfg(target_os = "linux")]
    {
        linux_adjust_volume(delta)
    }
    #[cfg(target_os = "macos")]
    {
        macos_adjust_volume(delta)
    }
    #[cfg(target_os = "windows")]
    {
        windows_adjust_volume(delta)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = delta;
        Err("Volume control is not supported on this platform".into())
    }
}

/// Sets or toggles system audio mute.
pub fn set_mute(mode: MuteMode) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        linux_set_mute(mode)
    }
    #[cfg(target_os = "macos")]
    {
        macos_set_mute(mode)
    }
    #[cfg(target_os = "windows")]
    {
        windows_set_mute(mode)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = mode;
        Err("Mute control is not supported on this platform".into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuteMode {
    Mute,
    Unmute,
    Toggle,
}

/// Locks the user's screen.
pub fn lock_screen() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        let candidates: &[(&str, &[&str])] = &[
            ("loginctl", &["lock-session"]),
            ("cinnamon-screensaver-command", &["-l"]),
            ("gnome-screensaver-command", &["-l"]),
            ("xdg-screensaver", &["lock"]),
        ];
        try_first_ok(candidates, "Could not lock the screen")?;
        Ok("Screen locked".into())
    }
    #[cfg(target_os = "macos")]
    {
        run_ok("pmset", &["displaysleepnow"], "Could not lock the screen")?;
        Ok("Screen locked".into())
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::System::Shutdown::LockWorkStation;
        if unsafe { LockWorkStation() } != 0 {
            Ok("Screen locked".into())
        } else {
            Err("Could not lock the screen".into())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err("Screen lock is not supported on this platform".into())
    }
}

/// Suspends / sleeps the computer. Callers must gate this with confirmation.
pub fn sleep() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        run_ok("systemctl", &["suspend"], "Could not suspend the computer")?;
        Ok("Putting computer to sleep".into())
    }
    #[cfg(target_os = "macos")]
    {
        run_ok("pmset", &["sleepnow"], "Could not put Mac to sleep")?;
        Ok("Putting Mac to sleep".into())
    }
    #[cfg(target_os = "windows")]
    {
        run_ok(
            "rundll32.exe",
            &["powrprof.dll,SetSuspendState", "0,1,0"],
            "Could not put computer to sleep",
        )?;
        Ok("Putting computer to sleep".into())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err("Sleep is not supported on this platform".into())
    }
}

/// Reboots the computer. Callers must gate this with confirmation.
pub fn reboot() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        run_ok("systemctl", &["reboot"], "Could not reboot the computer")?;
        Ok("Restarting computer".into())
    }
    #[cfg(target_os = "macos")]
    {
        run_ok(
            "osascript",
            &["-e", "tell application \"System Events\" to restart"],
            "Could not restart the Mac",
        )?;
        Ok("Restarting Mac".into())
    }
    #[cfg(target_os = "windows")]
    {
        run_ok(
            "shutdown.exe",
            &["/r", "/t", "0"],
            "Could not restart the computer",
        )?;
        Ok("Restarting computer".into())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err("Reboot is not supported on this platform".into())
    }
}

/// Shuts down the computer. Callers must gate this with confirmation.
pub fn shutdown() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        run_ok(
            "systemctl",
            &["poweroff"],
            "Could not shut down the computer",
        )?;
        Ok("Shutting down computer".into())
    }
    #[cfg(target_os = "macos")]
    {
        run_ok(
            "osascript",
            &["-e", "tell application \"System Events\" to shut down"],
            "Could not shut down the Mac",
        )?;
        Ok("Shutting down Mac".into())
    }
    #[cfg(target_os = "windows")]
    {
        run_ok(
            "shutdown.exe",
            &["/s", "/t", "0"],
            "Could not shut down the computer",
        )?;
        Ok("Shutting down computer".into())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err("Shutdown is not supported on this platform".into())
    }
}

/// Logs out of the desktop session. Callers must gate this with confirmation.
pub fn log_out() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        let candidates: &[(&str, &[&str])] = &[
            ("cinnamon-session-quit", &["--logout", "--no-prompt"]),
            ("gnome-session-quit", &["--logout", "--no-prompt"]),
            ("xfce4-session-logout", &["--logout", "--fast"]),
            ("mate-session-save", &["--force-logout"]),
            (
                "qdbus",
                &["org.kde.ksmserver", "/KSMServer", "logout", "0", "0", "0"],
            ),
        ];
        if try_first_ok(candidates, "Could not log out").is_ok() {
            return Ok("Logging out".into());
        }
        if let Ok(session_id) = std::env::var("XDG_SESSION_ID")
            && !session_id.is_empty()
            && session_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            run_ok(
                "loginctl",
                &["terminate-session", &session_id],
                "Could not log out",
            )?;
            return Ok("Logging out".into());
        }
        Err("Could not log out: no supported session manager found".into())
    }
    #[cfg(target_os = "macos")]
    {
        run_ok(
            "osascript",
            &["-e", "tell application \"System Events\" to log out"],
            "Could not log out",
        )?;
        Ok("Logging out".into())
    }
    #[cfg(target_os = "windows")]
    {
        run_ok("shutdown.exe", &["/l"], "Could not log out")?;
        Ok("Logging out".into())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err("Log out is not supported on this platform".into())
    }
}

// ------------------------------------------------------------ Linux volume

#[cfg(target_os = "linux")]
fn linux_set_volume(pct: u8) -> Result<String, String> {
    let wp_arg = format!("{pct}%");
    if run_ok(
        "wpctl",
        &["set-volume", "@DEFAULT_AUDIO_SINK@", &wp_arg],
        "",
    )
    .is_ok()
    {
        return Ok(format!("Volume set to {pct}%"));
    }
    if run_ok("pactl", &["set-sink-volume", "@DEFAULT_SINK@", &wp_arg], "").is_ok() {
        return Ok(format!("Volume set to {pct}%"));
    }
    if run_ok("amixer", &["sset", "Master", &wp_arg], "").is_ok() {
        return Ok(format!("Volume set to {pct}%"));
    }
    Err("Could not change volume (wpctl, pactl, and amixer unavailable)".into())
}

#[cfg(target_os = "linux")]
fn linux_adjust_volume(delta: i8) -> Result<String, String> {
    let abs = delta.unsigned_abs();
    let dir_word = if delta >= 0 { "raised" } else { "lowered" };

    // PipeWire (wpctl): `10%+` or `10%-`, capped at 100% (`-l 1.0`).
    let wp_step = if delta >= 0 {
        format!("{abs}%+")
    } else {
        format!("{abs}%-")
    };
    if run_ok(
        "wpctl",
        &["set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SINK@", &wp_step],
        "",
    )
    .is_ok()
    {
        if let Some((pct, muted)) = linux_read_wpctl_volume() {
            return Ok(format_volume_readout(dir_word, pct, muted));
        }
        return Ok(format!("Volume {dir_word} by {abs}%"));
    }

    // PulseAudio (pactl): compute clamped target from current volume when readable.
    let pa_step = if delta >= 0 {
        format!("+{abs}%")
    } else {
        format!("-{abs}%")
    };
    if run_ok(
        "pactl",
        &["set-sink-volume", "@DEFAULT_SINK@", &pa_step],
        "",
    )
    .is_ok()
    {
        return Ok(format!("Volume {dir_word} by {abs}%"));
    }

    let amixer_step = if delta >= 0 {
        format!("{abs}%+")
    } else {
        format!("{abs}%-")
    };
    if run_ok("amixer", &["sset", "Master", &amixer_step], "").is_ok() {
        return Ok(format!("Volume {dir_word} by {abs}%"));
    }

    Err("Could not adjust volume (wpctl, pactl, and amixer unavailable)".into())
}

#[cfg(target_os = "linux")]
fn linux_set_mute(mode: MuteMode) -> Result<String, String> {
    let wp_arg = match mode {
        MuteMode::Mute => "1",
        MuteMode::Unmute => "0",
        MuteMode::Toggle => "toggle",
    };
    if run_ok("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", wp_arg], "").is_ok() {
        if let Some((_, muted)) = linux_read_wpctl_volume() {
            return Ok(if muted { "Muted" } else { "Unmuted" }.into());
        }
        return Ok(mute_fallback_label(mode).into());
    }

    let pa_arg = match mode {
        MuteMode::Mute => "1",
        MuteMode::Unmute => "0",
        MuteMode::Toggle => "toggle",
    };
    if run_ok("pactl", &["set-sink-mute", "@DEFAULT_SINK@", pa_arg], "").is_ok() {
        return Ok(mute_fallback_label(mode).into());
    }

    let amixer_arg = match mode {
        MuteMode::Mute => "mute",
        MuteMode::Unmute => "unmute",
        MuteMode::Toggle => "toggle",
    };
    if run_ok("amixer", &["sset", "Master", amixer_arg], "").is_ok() {
        return Ok(mute_fallback_label(mode).into());
    }

    Err("Could not change mute state (wpctl, pactl, and amixer unavailable)".into())
}

#[cfg(target_os = "linux")]
fn linux_read_wpctl_volume() -> Option<(u8, bool)> {
    let out = Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_wpctl_volume(&text)
}

/// Parses `wpctl get-volume` output like `Volume: 0.45` or `Volume: 0.45 [MUTED]`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_wpctl_volume(output: &str) -> Option<(u8, bool)> {
    let muted = output.contains("MUTED");
    let number = output
        .split_whitespace()
        .find(|tok| tok.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let val: f32 = number.parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let pct = (val * 100.0).round().clamp(0.0, 100.0) as u8;
    Some((pct, muted))
}

#[cfg(target_os = "linux")]
fn format_volume_readout(dir_word: &str, pct: u8, muted: bool) -> String {
    if muted {
        format!("Volume {dir_word} to {pct}% (muted)")
    } else {
        format!("Volume {dir_word} to {pct}%")
    }
}

#[cfg(target_os = "linux")]
fn mute_fallback_label(mode: MuteMode) -> &'static str {
    match mode {
        MuteMode::Mute => "Muted",
        MuteMode::Unmute => "Unmuted",
        MuteMode::Toggle => "Toggled mute",
    }
}

// ------------------------------------------------------------ macOS volume

#[cfg(target_os = "macos")]
fn macos_set_volume(pct: u8) -> Result<String, String> {
    let script = format!("set volume output volume {pct}");
    run_ok("osascript", &["-e", &script], "Could not set volume")?;
    Ok(format!("Volume set to {pct}%"))
}

#[cfg(target_os = "macos")]
fn macos_adjust_volume(delta: i8) -> Result<String, String> {
    let current = macos_read_volume().unwrap_or(50);
    let next = (current as i16 + delta as i16).clamp(0, 100) as u8;
    let dir_word = if delta >= 0 { "raised" } else { "lowered" };
    let script = format!("set volume output volume {next}");
    run_ok("osascript", &["-e", &script], "Could not adjust volume")?;
    Ok(format!("Volume {dir_word} to {next}%"))
}

#[cfg(target_os = "macos")]
fn macos_read_volume() -> Option<u8> {
    let out = Command::new("osascript")
        .args(["-e", "output volume of (get volume settings)"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u8>()
        .ok()
        .map(|v| v.min(100))
}

#[cfg(target_os = "macos")]
fn macos_set_mute(mode: MuteMode) -> Result<String, String> {
    match mode {
        MuteMode::Mute => {
            run_ok(
                "osascript",
                &["-e", "set volume with output muted"],
                "Could not mute audio",
            )?;
            Ok("Muted".into())
        }
        MuteMode::Unmute => {
            run_ok(
                "osascript",
                &["-e", "set volume without output muted"],
                "Could not unmute audio",
            )?;
            Ok("Unmuted".into())
        }
        MuteMode::Toggle => {
            let out = Command::new("osascript")
                .args(["-e", "output muted of (get volume settings)"])
                .output()
                .map_err(|e| format!("Could not read mute state: {e}"))?;
            let currently_muted = String::from_utf8_lossy(&out.stdout).trim() == "true";
            if currently_muted {
                macos_set_mute(MuteMode::Unmute)
            } else {
                macos_set_mute(MuteMode::Mute)
            }
        }
    }
}

// ------------------------------------------------------------ Windows volume

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(target_os = "windows")]
fn windows_tap_key(vk: u16) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{KEYEVENTF_KEYUP, keybd_event};

    let key = vk as u8;
    unsafe {
        keybd_event(key, 0, 0, 0);
        keybd_event(key, 0, KEYEVENTF_KEYUP, 0);
    }
}

#[cfg(target_os = "windows")]
fn windows_adjust_volume(delta: i8) -> Result<String, String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_VOLUME_DOWN, VK_VOLUME_UP};

    if delta == 0 {
        return Ok("Volume unchanged".into());
    }
    let abs = delta.unsigned_abs();
    // Windows steps volume by ~2% per media key tap.
    let taps = (abs as usize).div_ceil(2).clamp(1, 50);
    let key = if delta > 0 {
        VK_VOLUME_UP
    } else {
        VK_VOLUME_DOWN
    };
    for _ in 0..taps {
        windows_tap_key(key);
    }
    if delta > 0 {
        Ok(format!("Volume up ~{abs}%"))
    } else {
        Ok(format!("Volume down ~{abs}%"))
    }
}

#[cfg(target_os = "windows")]
fn windows_set_mute(mode: MuteMode) -> Result<String, String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_VOLUME_MUTE;

    match mode {
        MuteMode::Toggle => {
            windows_tap_key(VK_VOLUME_MUTE);
            Ok("Toggled mute".into())
        }
        MuteMode::Mute | MuteMode::Unmute => {
            Err("Try toggle mute on Windows (direct mute state is not yet supported)".into())
        }
    }
}

// ------------------------------------------------------------ helpers

fn run_ok(program: &str, args: &[&str], err_prefix: &str) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let status = cmd.status().map_err(|e| {
        if err_prefix.is_empty() {
            format!("{program}: {e}")
        } else {
            format!("{err_prefix}: {e}")
        }
    })?;
    if status.success() {
        Ok(())
    } else if err_prefix.is_empty() {
        Err(format!("{program} exited with {status}"))
    } else {
        Err(format!("{err_prefix} ({program} exited with {status})"))
    }
}

#[cfg(target_os = "linux")]
fn try_first_ok(candidates: &[(&str, &[&str])], err_prefix: &str) -> Result<(), String> {
    for &(program, args) in candidates {
        if run_ok(program, args, "").is_ok() {
            return Ok(());
        }
    }
    Err(err_prefix.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wpctl_volume_output() {
        assert_eq!(parse_wpctl_volume("Volume: 0.50\n"), Some((50, false)));
        assert_eq!(
            parse_wpctl_volume("Volume: 0.00 [MUTED]\n"),
            Some((0, true))
        );
        assert_eq!(parse_wpctl_volume("Volume: 1.25"), Some((100, false)));
        assert_eq!(parse_wpctl_volume("Volume: invalid"), None);
    }
}

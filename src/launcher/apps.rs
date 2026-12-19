//! Fast installed-application indexing and running-app control (Linux X11 and macOS).
//!
//! Applications are discovered strictly from OS desktop directories and launched
//! directly via explicit argv arrays (never through a shell).

#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Maximum bytes read when loading an application icon file.
const MAX_ICON_BYTES: u64 = 2 * 1024 * 1024;

/// How an indexed application is launched. Constructed only by the trusted
/// local OS indexer, never from untrusted text or LLM output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchTarget {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    DesktopExec {
        program: String,
        args: Vec<String>,
        terminal: bool,
        workdir: Option<PathBuf>,
    },
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    MacBundle { path: PathBuf },
}

/// One installed desktop application in the in-memory index.
#[derive(Debug, Clone)]
pub struct AppEntry {
    /// Stable identifier (e.g. desktop file id without `.desktop`, or macOS bundle name).
    pub id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub wm_class: Option<String>,
    /// Resolved icon file path (PNG/SVG/etc.), rasterized lazily in the UI.
    pub icon_path: Option<PathBuf>,
    pub target: LaunchTarget,
    /// Pre-lowercased primary name for sub-millisecond fuzzy matching.
    pub name_lower: String,
    /// Pre-lowercased searchable metadata (id, generic name, keywords, wm_class).
    pub meta_lower: String,
}

impl AppEntry {
    pub fn new(
        id: String,
        name: String,
        generic_name: Option<String>,
        keywords: Vec<String>,
        wm_class: Option<String>,
        target: LaunchTarget,
    ) -> Self {
        let name_lower = name.to_lowercase();
        let mut meta_parts = vec![id.to_lowercase()];
        if let Some(g) = &generic_name {
            meta_parts.push(g.to_lowercase());
        }
        if let Some(c) = &wm_class {
            meta_parts.push(c.to_lowercase());
        }
        for kw in &keywords {
            meta_parts.push(kw.to_lowercase());
        }
        let meta_lower = meta_parts.join(" ");
        Self {
            id,
            name,
            generic_name,
            wm_class,
            icon_path: None,
            target,
            name_lower,
            meta_lower,
        }
    }

    /// The `.app` bundle path on macOS, or `None` for non-bundle targets.
    pub fn bundle_path(&self) -> Option<&Path> {
        match &self.target {
            LaunchTarget::MacBundle { path } => Some(path.as_path()),
            LaunchTarget::DesktopExec { .. } => None,
        }
    }
}

/// A currently running application / top-level desktop window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    /// Platform handle (X11 window ID on Linux, PID on macOS).
    pub handle: u64,
    /// Display name (window title or localized macOS app name).
    pub title: String,
    /// Application class / short app name (e.g. `firefox`, `Code`, `Safari`).
    pub app_name: String,
    pub pid: Option<u32>,
    /// macOS `.app` bundle path reported by `NSRunningApplication::bundleURL`.
    pub bundle_path: Option<PathBuf>,
}

/// Scans the platform's standard application directories and returns a sorted
/// list of installed desktop applications.
pub fn scan_installed_apps() -> Vec<AppEntry> {
    #[cfg(target_os = "linux")]
    {
        linux_scan_desktop_entries()
    }
    #[cfg(target_os = "macos")]
    {
        macos_scan_bundles()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Vec::new()
    }
}

/// Launches an indexed application without invoking a shell.
pub fn launch_app(entry: &AppEntry) -> Result<String, String> {
    match &entry.target {
        LaunchTarget::DesktopExec {
            program,
            args,
            terminal,
            workdir,
        } => {
            let mut cmd = if *terminal {
                build_terminal_command(program, args)?
            } else {
                let mut c = Command::new(program);
                c.args(args);
                c
            };
            if let Some(dir) = workdir
                && dir.is_dir()
            {
                cmd.current_dir(dir);
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd.spawn()
                .map_err(|e| format!("Could not start {}: {e}", entry.name))?;
            Ok(format!("Started {}", entry.name))
        }
        LaunchTarget::MacBundle { path } => {
            Command::new("/usr/bin/open")
                .arg("-a")
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("Could not open {}: {e}", entry.name))?;
            Ok(format!("Opened {}", entry.name))
        }
    }
}

/// Lists currently open desktop windows / running GUI applications (excluding MyAIBuddy itself).
pub fn list_running_apps() -> Vec<RunningApp> {
    #[cfg(target_os = "linux")]
    {
        linux_list_running_windows()
    }
    #[cfg(target_os = "macos")]
    {
        macos_list_running_apps()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Vec::new()
    }
}

/// Brings a running application / window to the front.
pub fn focus_running_app(app: &RunningApp) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        linux_focus_window(app.handle as u32)?;
        Ok(format!("Switched to {}", app.app_name))
    }
    #[cfg(target_os = "macos")]
    {
        macos_activate_pid(app.handle as i32)?;
        Ok(format!("Switched to {}", app.app_name))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = app;
        Err("Window switching is not supported on this platform".into())
    }
}

/// Gracefully closes all running windows belonging to the given handles.
pub fn close_running_apps(label: &str, handles: &[u64]) -> Result<String, String> {
    if handles.is_empty() {
        return Err(format!("{label} is not running"));
    }
    #[cfg(target_os = "linux")]
    {
        for &handle in handles {
            linux_close_window(handle as u32)?;
        }
        Ok(format!("Closed {label}"))
    }
    #[cfg(target_os = "macos")]
    {
        for &handle in handles {
            macos_terminate_pid(handle as i32)?;
        }
        Ok(format!("Closed {label}"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (label, handles);
        Err("Closing apps is not supported on this platform".into())
    }
}

fn build_terminal_command(program: &str, args: &[String]) -> Result<Command, String> {
    let candidates: &[(&str, &str)] = &[
        ("x-terminal-emulator", "-e"),
        ("gnome-terminal", "--"),
        ("konsole", "-e"),
        ("xfce4-terminal", "-x"),
        ("kitty", "--"),
        ("alacritty", "-e"),
        ("xterm", "-e"),
    ];
    for &(term, flag) in candidates {
        if command_exists_in_path(term) {
            let mut cmd = Command::new(term);
            cmd.arg(flag).arg(program).args(args);
            return Ok(cmd);
        }
    }
    Err("Could not find a terminal emulator to run this application".into())
}

fn command_exists_in_path(program: &str) -> bool {
    let path = Path::new(program);
    if path.is_absolute() {
        return path.is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

// ------------------------------------------------------------ Linux desktop entries

#[cfg(target_os = "linux")]
fn linux_desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: PathBuf| {
        if seen.insert(p.clone()) && p.is_dir() {
            dirs.push(p);
        }
    };

    if let Some(xdg_data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        push(PathBuf::from(xdg_data_home).join("applications"));
    } else if let Some(home) = std::env::var_os("HOME") {
        push(PathBuf::from(home).join(".local/share/applications"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        push(PathBuf::from(home).join(".local/share/flatpak/exports/share/applications"));
    }
    if let Some(xdg_data_dirs) = std::env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty()) {
        for dir in std::env::split_paths(&xdg_data_dirs) {
            push(dir.join("applications"));
        }
    }
    for standard in [
        "/usr/local/share/applications",
        "/usr/share/applications",
        "/var/lib/flatpak/exports/share/applications",
        "/var/lib/snapd/desktop/applications",
    ] {
        push(PathBuf::from(standard));
    }
    dirs
}

#[cfg(target_os = "linux")]
fn linux_scan_desktop_entries() -> Vec<AppEntry> {
    let mut seen_ids = HashSet::new();
    let mut seen_names = HashSet::new();
    let mut apps = Vec::new();
    let my_id = crate::config::APP_NAME;
    let icons = IconIndex::build();

    for dir in linux_desktop_dirs() {
        collect_desktop_files(
            &dir,
            &dir,
            &icons,
            &mut seen_ids,
            &mut seen_names,
            my_id,
            &mut apps,
        );
    }
    apps.sort_by(|a, b| a.name_lower.cmp(&b.name_lower));
    apps
}

#[cfg(target_os = "linux")]
fn collect_desktop_files(
    root: &Path,
    dir: &Path,
    icons: &IconIndex,
    seen_ids: &mut HashSet<String>,
    seen_names: &mut HashSet<String>,
    skip_id: &str,
    out: &mut Vec<AppEntry>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            // Stay shallow to avoid symlink loops or huge trees.
            if dir == root {
                collect_desktop_files(root, &path, icons, seen_ids, seen_names, skip_id, out);
            }
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(&path);
        let id = rel.with_extension("").to_string_lossy().replace('/', "-");
        if id.is_empty() || id == skip_id || !seen_ids.insert(id.clone()) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some((mut app, icon_key)) = parse_desktop_entry_with_icon(&id, &content)
            && seen_names.insert(app.name_lower.clone())
        {
            app.icon_path = icon_key
                .as_deref()
                .and_then(|k| icons.resolve(k))
                .or_else(|| icons.resolve(&app.id))
                .or_else(|| app.wm_class.as_deref().and_then(|c| icons.resolve(c)));
            out.push(app);
        }
    }
}

/// Parses the `[Desktop Entry]` group of a freedesktop `.desktop` file.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_desktop_entry(id: &str, content: &str) -> Option<AppEntry> {
    parse_desktop_entry_with_icon(id, content).map(|(app, _)| app)
}

fn parse_desktop_entry_with_icon(id: &str, content: &str) -> Option<(AppEntry, Option<String>)> {
    let mut in_main = false;
    let mut entry_type: Option<&str> = None;
    let mut name: Option<String> = None;
    let mut generic_name: Option<String> = None;
    let mut icon_name: Option<String> = None;
    let mut exec: Option<&str> = None;
    let mut try_exec: Option<&str> = None;
    let mut wm_class: Option<String> = None;
    let mut workdir: Option<PathBuf> = None;
    let mut keywords: Vec<String> = Vec::new();
    let mut terminal = false;
    let mut hidden_or_no_display = false;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Type" => entry_type = Some(value),
            "Name" if name.is_none() => name = Some(value.to_string()),
            "GenericName" if generic_name.is_none() => {
                if !value.is_empty() {
                    generic_name = Some(value.to_string());
                }
            }
            "Icon" if icon_name.is_none() => {
                if !value.is_empty() {
                    icon_name = Some(value.to_string());
                }
            }
            "Exec" => exec = Some(value),
            "TryExec" => try_exec = Some(value),
            "StartupWMClass" if !value.is_empty() => wm_class = Some(value.to_string()),
            "Path" if !value.is_empty() => workdir = Some(PathBuf::from(value)),
            "Keywords" => {
                for kw in value.split(';').map(str::trim).filter(|k| !k.is_empty()) {
                    keywords.push(kw.to_string());
                }
            }
            "Terminal" => terminal = value.eq_ignore_ascii_case("true"),
            "NoDisplay" | "Hidden" if value.eq_ignore_ascii_case("true") => {
                hidden_or_no_display = true;
            }
            _ => {}
        }
    }

    if hidden_or_no_display || entry_type != Some("Application") {
        return None;
    }
    let name = name.filter(|n| !n.is_empty())?;
    if let Some(try_prog) = try_exec
        && !try_prog.is_empty()
        && !command_exists_in_path(try_prog)
    {
        return None;
    }
    let (program, args) = parse_desktop_exec(exec?)?;
    Some((
        AppEntry::new(
            id.to_string(),
            name,
            generic_name,
            keywords,
            wm_class,
            LaunchTarget::DesktopExec {
                program,
                args,
                terminal,
                workdir,
            },
        ),
        icon_name,
    ))
}

/// Fast one-shot icon path index built once on the background indexing thread.
#[cfg(target_os = "linux")]
struct IconIndex {
    by_name: HashMap<String, PathBuf>,
}

#[cfg(target_os = "linux")]
impl IconIndex {
    fn build() -> Self {
        let mut by_name: HashMap<String, PathBuf> = HashMap::new();
        let mut themes = Vec::new();
        if let Some(active) = active_linux_icon_theme() {
            themes.push(active.clone());
            // Many Mint/Ubuntu/Papirus themes inherit from their base prefix (e.g. "Mint-Y-Sand" -> "Mint-Y").
            if let Some((base, _)) = active.rsplit_once('-') {
                themes.push(base.to_string());
            }
        }
        for fallback in [
            "hicolor", "Mint-Y", "Yaru", "Adwaita", "Papirus", "ePapirus", "breeze", "gnome",
        ] {
            if !themes.iter().any(|t| t == fallback) {
                themes.push(fallback.to_string());
            }
        }

        let mut icon_roots: Vec<PathBuf> = Vec::new();
        if let Some(home) = std::env::var_os("HOME") {
            let h = PathBuf::from(home);
            icon_roots.push(h.join(".local/share/icons"));
            icon_roots.push(h.join(".icons"));
            icon_roots.push(h.join(".local/share/flatpak/exports/share/icons"));
        }
        icon_roots.push(PathBuf::from("/usr/local/share/icons"));
        icon_roots.push(PathBuf::from("/usr/share/icons"));
        icon_roots.push(PathBuf::from("/var/lib/flatpak/exports/share/icons"));

        let size_dirs = [
            "scalable", "128x128", "96x96", "64x64", "48x48", "256x256", "32x32",
        ];
        let contexts = [
            "apps",
            "categories",
            "preferences",
            "places",
            "devices",
            "actions",
            "status",
        ];

        for theme in &themes {
            for root in &icon_roots {
                let theme_dir = root.join(theme);
                if !theme_dir.is_dir() {
                    continue;
                }
                // Support both `<theme>/<size>/<context>` (hicolor/Adwaita) and
                // `<theme>/<context>/<size>` (Mint-Y).
                for size in size_dirs {
                    for ctx in contexts {
                        index_icon_dir(&theme_dir.join(size).join(ctx), &mut by_name);
                    }
                }
                for ctx in contexts {
                    for size in ["64", "48", "96", "scalable", "32", "128"] {
                        index_icon_dir(&theme_dir.join(ctx).join(size), &mut by_name);
                    }
                }
            }
        }
        index_icon_dir(Path::new("/usr/share/pixmaps"), &mut by_name);
        Self { by_name }
    }

    fn resolve(&self, icon: &str) -> Option<PathBuf> {
        let icon = icon.trim();
        if icon.is_empty() {
            return None;
        }
        let direct = Path::new(icon);
        if direct.is_absolute() && direct.is_file() {
            return Some(direct.to_path_buf());
        }
        let stem = direct.file_stem().and_then(|s| s.to_str()).unwrap_or(icon);
        self.by_name
            .get(stem)
            .or_else(|| self.by_name.get(&stem.to_lowercase()))
            .cloned()
    }
}

#[cfg(target_os = "linux")]
fn index_icon_dir(dir: &Path, map: &mut HashMap<String, PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !matches!(
            ext.to_ascii_lowercase().as_str(),
            "svg" | "png" | "webp" | "jpg" | "jpeg"
        ) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        map.entry(stem.to_string()).or_insert_with(|| path.clone());
        let lower = stem.to_lowercase();
        if lower != stem {
            map.entry(lower).or_insert(path);
        }
    }
}

#[cfg(target_os = "linux")]
fn active_linux_icon_theme() -> Option<String> {
    for schema in [
        "org.cinnamon.desktop.interface",
        "org.gnome.desktop.interface",
        "org.mate.interface",
    ] {
        if let Ok(out) = Command::new("gsettings")
            .args(["get", schema, "icon-theme"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            && out.status.success()
        {
            let name = String::from_utf8_lossy(&out.stdout)
                .trim()
                .trim_matches('\'')
                .trim_matches('"')
                .to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

/// Decodes an application icon (macOS `.app` bundle via `NSWorkspace`, or SVG,
/// PNG, WebP, JPEG, BMP, GIF file) into a `size × size` premultiplied RGBA
/// buffer for egui texture upload.
pub fn load_icon_premultiplied(path: &Path, size: u32) -> Option<Vec<u8>> {
    if size == 0 {
        return None;
    }
    #[cfg(target_os = "macos")]
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        && path.is_dir()
    {
        return load_macos_bundle_icon(path, size);
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_ICON_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let is_svg = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
    if is_svg {
        return rasterize_svg_icon(&bytes, size);
    }
    decode_raster_icon(&bytes, size)
}

#[cfg(target_os = "macos")]
fn load_macos_bundle_icon(path: &Path, size: u32) -> Option<Vec<u8>> {
    use objc2::AnyThread;
    use objc2_app_kit::{
        NSBitmapImageRep, NSCalibratedRGBColorSpace, NSCompositingOperation, NSGraphicsContext,
        NSImageInterpolation, NSWorkspace,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

    let path_str = path.to_str()?;
    let ns_path = NSString::from_str(path_str);
    let icon = NSWorkspace::sharedWorkspace().iconForFile(&ns_path);
    let dim = isize::try_from(size).ok()?;
    let bytes_per_row = dim.checked_mul(4)?;
    let total_bytes = (size as usize).checked_mul(size as usize)?.checked_mul(4)?;

    // SAFETY: passing null planes asks AppKit to allocate and manage a fresh
    // premultiplied RGBA8 bitmap buffer of size `dim × dim`.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            dim,
            dim,
            8,
            4,
            true,
            false,
            NSCalibratedRGBColorSpace,
            bytes_per_row,
            32,
        )
    }?;
    let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&ctx));
    ctx.setImageInterpolation(NSImageInterpolation::High);
    let dst = NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(f64::from(size), f64::from(size)),
    );
    let src = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    icon.drawInRect_fromRect_operation_fraction(dst, src, NSCompositingOperation::Copy, 1.0);
    ctx.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();

    let ptr = rep.bitmapData();
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `rep` owns `total_bytes` of initialized RGBA8 pixel data while alive.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, total_bytes) }.to_vec();
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .any(|px| px[3] > 0)
        .then_some(bytes)
}

fn rasterize_svg_icon(bytes: &[u8], size: u32) -> Option<Vec<u8>> {
    use resvg::{tiny_skia, usvg};

    let tree = usvg::Tree::from_data(bytes, &usvg::Options::default()).ok()?;
    let w = tree.size().width();
    let h = tree.size().height();
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut pixmap = tiny_skia::Pixmap::new(size, size)?;
    let scale = size as f32 / w.max(h);
    let tx = (size as f32 - w * scale) * 0.5;
    let ty = (size as f32 - h * scale) * 0.5;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty),
        &mut pixmap.as_mut(),
    );
    Some(pixmap.take())
}

fn decode_raster_icon(bytes: &[u8], size: u32) -> Option<Vec<u8>> {
    let img = image::load_from_memory(bytes).ok()?;
    let resized = img
        .resize_exact(size, size, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let mut out = resized.into_raw();
    // Convert straight alpha to premultiplied RGBA for `ColorImage::from_rgba_premultiplied`.
    for px in out.as_chunks_mut::<4>().0 {
        let a = u16::from(px[3]);
        if a < 255 {
            px[0] = ((u16::from(px[0]) * a + 127) / 255) as u8;
            px[1] = ((u16::from(px[1]) * a + 127) / 255) as u8;
            px[2] = ((u16::from(px[2]) * a + 127) / 255) as u8;
        }
    }
    Some(out)
}

/// Tokenizes a freedesktop `Exec=` line into `(program, args)` and strips
/// desktop field codes (`%u`, `%U`, `%f`, `%F`, `%i`, `%c`, `%k`, etc.).
///
/// Supports both double quotes (`"..."`) and single quotes (`'...'`), matching
/// GLib's `g_shell_parse_argv` used by Linux desktops (for example Mint WebApp
/// entries and Steam wrappers like `sh -c '...'`).
pub(crate) fn parse_desktop_exec(exec: &str) -> Option<(String, Vec<String>)> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Quote {
        None,
        Single,
        Double,
    }

    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote = Quote::None;
    let mut chars = exec.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Quote::Single => match c {
                '\'' => quote = Quote::None,
                _ => current.push(c),
            },
            Quote::Double => match c {
                '"' => quote = Quote::None,
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                _ => current.push(c),
            },
            Quote::None => match c {
                '\'' => quote = Quote::Single,
                '"' => quote = Quote::Double,
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                _ => current.push(c),
            },
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    // Strip desktop field codes (e.g. %u, %U, %f, %F, %i, %c, %k) without
    // passing anything through a shell.
    let mut cleaned = Vec::with_capacity(tokens.len());
    for tok in tokens {
        if tok.len() == 2 && tok.starts_with('%') {
            if tok == "%%" {
                cleaned.push("%".into());
            }
            continue;
        }
        if tok.contains('%') {
            let stripped = strip_inline_field_codes(&tok);
            let stripped = stripped.trim_end();
            if !stripped.is_empty() {
                cleaned.push(stripped.to_string());
            }
        } else {
            cleaned.push(tok);
        }
    }

    let mut iter = cleaned.into_iter();
    let program = iter.next().filter(|p| !p.is_empty())?;
    let args: Vec<String> = iter.collect();
    Some((program, args))
}

fn strip_inline_field_codes(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some('%') => out.push('%'),
                Some(
                    code @ ('f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'i' | 'c' | 'k' | 'v'
                    | 'm'),
                ) => {
                    // Preserve URL percent-encoding such as `%F0%9F` where the
                    // code letter is immediately followed by another alphanumeric char.
                    if chars
                        .peek()
                        .is_some_and(|next| next.is_ascii_alphanumeric())
                    {
                        out.push('%');
                        out.push(code);
                    }
                }
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

// ------------------------------------------------------------ Linux X11 running windows

#[cfg(target_os = "linux")]
fn linux_list_running_windows() -> Vec<RunningApp> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _};

    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return Vec::new();
    };
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return Vec::new();
    };
    let root = screen.root;
    let intern = |name: &[u8]| -> Option<Atom> {
        conn.intern_atom(false, name)
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
    };
    let Some(client_list) = intern(b"_NET_CLIENT_LIST") else {
        return Vec::new();
    };
    let Some(net_wm_name) = intern(b"_NET_WM_NAME") else {
        return Vec::new();
    };
    let Some(utf8_string) = intern(b"UTF8_STRING") else {
        return Vec::new();
    };
    let pid_atom = intern(b"_NET_WM_PID");
    let win_type_atom = intern(b"_NET_WM_WINDOW_TYPE");
    let dock_atom = intern(b"_NET_WM_WINDOW_TYPE_DOCK");
    let desktop_atom = intern(b"_NET_WM_WINDOW_TYPE_DESKTOP");

    let Some(reply) = conn
        .get_property(false, root, client_list, AtomEnum::WINDOW, 0, 4096)
        .ok()
        .and_then(|c| c.reply().ok())
    else {
        return Vec::new();
    };
    let Some(windows) = reply.value32() else {
        return Vec::new();
    };
    let my_pid = std::process::id();
    let mut result = Vec::new();

    for win in windows {
        // Skip panels/docks and desktop wallpaper windows.
        if let Some(wt_atom) = win_type_atom
            && let Some(wt) = conn
                .get_property(false, win, wt_atom, AtomEnum::ATOM, 0, 8)
                .ok()
                .and_then(|c| c.reply().ok())
                .and_then(|r| r.value32().map(|v| v.collect::<Vec<_>>()))
            && wt
                .iter()
                .any(|&a| Some(a) == dock_atom || Some(a) == desktop_atom)
        {
            continue;
        }

        let pid = pid_atom.and_then(|a| {
            conn.get_property(false, win, a, AtomEnum::CARDINAL, 0, 1)
                .ok()
                .and_then(|c| c.reply().ok())
                .and_then(|r| r.value32()?.next())
        });
        if pid == Some(my_pid) {
            continue;
        }

        let title = conn
            .get_property(false, win, net_wm_name, utf8_string, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|r| !r.value.is_empty())
            .and_then(|r| String::from_utf8(r.value).ok())
            .or_else(|| {
                conn.get_property(false, win, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .filter(|r| !r.value.is_empty())
                    .map(|r| String::from_utf8_lossy(&r.value).into_owned())
            })
            .unwrap_or_default();

        // WM_CLASS contains two NUL-separated strings: instance\0class\0.
        let wm_class = conn
            .get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 128)
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|r| !r.value.is_empty())
            .map(|r| {
                let parts: Vec<String> = r
                    .value
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).into_owned())
                    .collect();
                parts.last().cloned().unwrap_or_default()
            })
            .unwrap_or_default();

        let app_name = if !wm_class.is_empty() {
            wm_class
        } else if !title.is_empty() {
            title.clone()
        } else {
            continue;
        };
        if app_name.eq_ignore_ascii_case(crate::config::APP_NAME) {
            continue;
        }
        let display_title = if title.is_empty() {
            app_name.clone()
        } else {
            title
        };
        result.push(RunningApp {
            handle: u64::from(win),
            title: display_title,
            app_name,
            pid,
            bundle_path: None,
        });
    }
    result
}

#[cfg(target_os = "linux")]
fn linux_focus_window(win: u32) -> Result<(), String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt as _, EventMask};

    let (conn, screen_num) =
        x11rb::connect(None).map_err(|e| format!("Could not connect to X11: {e}"))?;
    let screen = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or_else(|| "No X11 screen found".to_string())?;
    let root = screen.root;
    let active_atom = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")
        .map_err(|e| format!("X11 intern failed: {e}"))?
        .reply()
        .map_err(|e| format!("X11 intern reply failed: {e}"))?
        .atom;
    let event = ClientMessageEvent::new(32, win, active_atom, [2, 0, 0, 0, 0]);
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    )
    .map_err(|e| format!("Could not activate window: {e}"))?;
    let _ = conn.flush();
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_close_window(win: u32) -> Result<(), String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt as _, EventMask};

    let (conn, screen_num) =
        x11rb::connect(None).map_err(|e| format!("Could not connect to X11: {e}"))?;
    let screen = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or_else(|| "No X11 screen found".to_string())?;
    let root = screen.root;
    let close_atom = conn
        .intern_atom(false, b"_NET_CLOSE_WINDOW")
        .map_err(|e| format!("X11 intern failed: {e}"))?
        .reply()
        .map_err(|e| format!("X11 intern reply failed: {e}"))?
        .atom;
    // EWMH _NET_CLOSE_WINDOW: [timestamp, source_indication = 2 (pager/user), 0, 0, 0]
    let event = ClientMessageEvent::new(32, win, close_atom, [0, 2, 0, 0, 0]);
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    )
    .map_err(|e| format!("Could not close window: {e}"))?;
    let _ = conn.flush();
    Ok(())
}

// ------------------------------------------------------------ macOS apps

#[cfg(target_os = "macos")]
fn macos_scan_bundles() -> Vec<AppEntry> {
    let mut dirs = vec![
        (PathBuf::from("/Applications"), None),
        (PathBuf::from("/System/Applications"), None),
        (
            PathBuf::from("/System/Applications/Utilities"),
            Some("Utility"),
        ),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push((PathBuf::from(home).join("Applications"), None));
    }
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for (dir, category) in dirs {
        macos_collect_dir(&dir, 0, category, &mut seen, &mut apps);
    }
    let finder = PathBuf::from("/System/Library/CoreServices/Finder.app");
    if finder.is_dir() && seen.insert("finder".into()) {
        let mut entry = AppEntry::new(
            "finder".into(),
            "Finder".into(),
            Some("File Manager".into()),
            vec!["files".into(), "folders".into()],
            None,
            LaunchTarget::MacBundle {
                path: finder.clone(),
            },
        );
        entry.icon_path = Some(finder);
        apps.push(entry);
    }
    apps.sort_by(|a, b| a.name_lower.cmp(&b.name_lower));
    apps
}

#[cfg(target_os = "macos")]
fn macos_collect_dir(
    dir: &Path,
    depth: u8,
    category: Option<&str>,
    seen: &mut HashSet<String>,
    out: &mut Vec<AppEntry>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("app") {
            let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.eq_ignore_ascii_case("MyAIBuddy") {
                continue;
            }
            let id = name.to_lowercase().replace(' ', "-");
            if !seen.insert(id.clone()) {
                continue;
            }
            let mut app = AppEntry::new(
                id,
                name.to_string(),
                category.map(str::to_string),
                Vec::new(),
                None,
                LaunchTarget::MacBundle { path: path.clone() },
            );
            app.icon_path = Some(path);
            out.push(app);
        } else if depth == 0 && path.is_dir() {
            macos_collect_dir(&path, depth + 1, category, seen, out);
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_list_running_apps() -> Vec<RunningApp> {
    use objc2_app_kit::{NSApplicationActivationPolicy, NSWorkspace};

    let my_pid = std::process::id() as i32;
    let workspace = NSWorkspace::sharedWorkspace();
    let running = workspace.runningApplications();
    let mut result = Vec::new();
    for app in running.iter() {
        if app.activationPolicy() != NSApplicationActivationPolicy::Regular {
            continue;
        }
        let pid = app.processIdentifier();
        if pid <= 0 || pid == my_pid {
            continue;
        }
        let Some(name) = app.localizedName().map(|n| n.to_string()) else {
            continue;
        };
        let bundle_path = app
            .bundleURL()
            .and_then(|url| url.path())
            .map(|p| PathBuf::from(p.to_string()));
        result.push(RunningApp {
            handle: pid as u64,
            title: name.clone(),
            app_name: name,
            pid: Some(pid as u32),
            bundle_path,
        });
    }
    result
}

#[cfg(target_os = "macos")]
fn macos_activate_pid(pid: i32) -> Result<(), String> {
    use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};

    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
        return Err("That application is no longer running".into());
    };
    #[allow(deprecated)]
    let ok = app.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
    if ok {
        Ok(())
    } else {
        Err("Could not bring the application to the front".into())
    }
}

#[cfg(target_os = "macos")]
fn macos_terminate_pid(pid: i32) -> Result<(), String> {
    use objc2_app_kit::NSRunningApplication;

    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
        return Err("That application is no longer running".into());
    };
    if app.terminate() {
        Ok(())
    } else {
        Err("The application declined to quit".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_exec_strips_field_codes_and_respects_quotes() {
        assert_eq!(
            parse_desktop_exec("firefox %u"),
            Some(("firefox".into(), vec![]))
        );
        assert_eq!(
            parse_desktop_exec("\"/opt/My App/bin/app\" --new-window %U"),
            Some(("/opt/My App/bin/app".into(), vec!["--new-window".into()]))
        );
        assert_eq!(
            parse_desktop_exec("env FOO=1 code --reuse-window %F"),
            Some((
                "env".into(),
                vec!["FOO=1".into(), "code".into(), "--reuse-window".into()]
            ))
        );
        assert_eq!(
            parse_desktop_exec("app --percent=100%%"),
            Some(("app".into(), vec!["--percent=100%".into()]))
        );
        // Single-quoted wrapper used by Linux Mint WebApp Manager and Steam.
        assert_eq!(
            parse_desktop_exec(
                "sh -c 'XAPP_FORCE_GTKWINDOW_ICON=\"web-whatsapp\" firefox --class WebApp-WhatsApp --no-remote \"https://web.whatsapp.com/\"'"
            ),
            Some((
                "sh".into(),
                vec![
                    "-c".into(),
                    "XAPP_FORCE_GTKWINDOW_ICON=\"web-whatsapp\" firefox --class WebApp-WhatsApp --no-remote \"https://web.whatsapp.com/\"".into(),
                ]
            ))
        );
        assert_eq!(
            parse_desktop_exec("sh -c 'STEAM_FRAME_FORCE_CLOSE=1 steam %U'"),
            Some((
                "sh".into(),
                vec!["-c".into(), "STEAM_FRAME_FORCE_CLOSE=1 steam".into()]
            ))
        );
        assert_eq!(
            parse_desktop_exec("browser \"https://example.com/?q=%F0%9F%98%80\""),
            Some((
                "browser".into(),
                vec!["https://example.com/?q=%F0%9F%98%80".into()]
            ))
        );
    }

    #[test]
    fn parses_desktop_entry_and_respects_nodisplay_and_hidden() {
        let valid = "\
[Desktop Entry]
Type=Application
Name=Firefox Web Browser
GenericName=Web Browser
Keywords=Internet;WWW;Browser;
Exec=firefox %u
StartupWMClass=firefox

[Desktop Action new-window]
Name=Open a New Window
Exec=firefox --new-window
";
        let entry = parse_desktop_entry("firefox", valid).expect("valid desktop entry");
        assert_eq!(entry.id, "firefox");
        assert_eq!(entry.name, "Firefox Web Browser");
        assert_eq!(entry.generic_name.as_deref(), Some("Web Browser"));
        assert_eq!(entry.wm_class.as_deref(), Some("firefox"));
        assert!(entry.meta_lower.contains("internet"));
        assert!(entry.meta_lower.contains("browser"));
        assert_eq!(
            entry.target,
            LaunchTarget::DesktopExec {
                program: "firefox".into(),
                args: vec![],
                terminal: false,
                workdir: None,
            }
        );

        let hidden =
            "[Desktop Entry]\nType=Application\nName=Helper\nExec=helper\nNoDisplay=true\n";
        assert!(parse_desktop_entry("helper", hidden).is_none());

        let link = "[Desktop Entry]\nType=Link\nName=Docs\nURL=https://example.com\n";
        assert!(parse_desktop_entry("docs", link).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_loads_native_bundle_icon_pixels() {
        let candidates = [
            Path::new("/System/Library/CoreServices/Finder.app"),
            Path::new("/System/Applications/Utilities/Disk Utility.app"),
        ];
        let bundle = candidates
            .into_iter()
            .find(|p| p.is_dir())
            .expect("expected a standard macOS app bundle");
        let rgba = load_icon_premultiplied(bundle, 64).expect("should rasterize macOS app icon");
        assert_eq!(rgba.len(), 64 * 64 * 4);
        assert!(
            rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 200),
            "expected visible opaque pixels in rasterized macOS icon"
        );
    }
}

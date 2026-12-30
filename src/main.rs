//! MyAIBuddy: hotkey voice typing for Linux (X11), macOS, and Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// The app's name as people see it, a literal so `concat!` can use it. The
/// technical id (binary, app id, config folder, keychain service, sockets,
/// autostart label) stays `my-ai-buddy` (`config::APP_NAME`): renaming it
/// would orphan saved settings and keys.
macro_rules! display_name {
    () => {
        "MyAIBuddy"
    };
}

mod audio;
mod audio_decode;
mod audio_file;
mod autostart;
mod capture;
mod config;
mod engine;
mod flac;
mod folder;
mod history;
mod hotkeys;
mod http;
mod i18n;
mod icon;
mod inbox;
mod instance;
mod languages;
mod launcher;
mod llm;
mod output;
mod pick;
mod picture;
mod playback;
mod private_file;
mod reader;
mod secrets;
mod speech_text;
mod stats;
mod stt;
mod tray;
mod tts;
mod ui;

use std::sync::Arc;
use std::time::Instant;

use engine::{Shared, UiRequest};

const USAGE: &str = concat!(
    display_name!(),
    ": fast, private everyday tools: voice typing, Ask, Translate, and more\n\nUSAGE: my-ai-buddy [--hidden]\n\n  --hidden   start with only the tray icon\n  --version  print the version\n  --help     print this help\n"
);

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,my_ai_buddy=info"),
    )
    .init();
    let mut hidden = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--hidden" => hidden = true,
            "--version" | "-V" => {
                println!(concat!(display_name!(), " {}"), env!("CARGO_PKG_VERSION"));
                return;
            }
            "--help" | "-h" => {
                print!("{USAGE}");
                return;
            }
            other => {
                eprintln!("Unknown option: {other}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    let (first_instance, _instance_lock) = match instance::acquire() {
        Ok(instance::Instance::AlreadyRunning) => {
            log::info!("already running; asked the first instance to show Settings");
            return;
        }
        Ok(instance::Instance::First(listener, lock)) => (Some(listener), Some(lock)),
        Err(e) => {
            log::warn!("single-instance check failed: {e}");
            (None, None)
        }
    };

    if let Err(e) = run(hidden, first_instance) {
        eprintln!("my-ai-buddy: {e}");
        std::process::exit(1);
    }
}

fn setup_hotkeys(
    commands: std::sync::mpsc::Sender<engine::Command>,
    hotkey_config: &config::HotkeyConfig,
    shared: &Arc<Shared>,
) -> (Option<hotkeys::Hotkeys>, Vec<String>) {
    let mut problems = Vec::new();
    let mut hotkeys = match hotkeys::Hotkeys::new(commands) {
        Ok(hotkeys) => Some(hotkeys),
        Err(e) => {
            problems.push(e);
            None
        }
    };
    if let Some(hotkeys) = &mut hotkeys {
        let errors = hotkeys.apply(hotkey_config);
        // Each refusal shows under its own row in Settings; one line here is enough.
        if !errors.is_empty() {
            let names: Vec<&str> = errors.iter().map(|(role, _)| role.label()).collect();
            problems.push(format!(
                "These hotkeys could not be set up: {}. Change them under Hotkeys in Settings.",
                names.join(", ")
            ));
        }
        shared.update(|s| s.hotkey_errors = errors);
    }
    (hotkeys, problems)
}

fn record_startup_problems(shared: &Arc<Shared>, problems: &[String]) {
    if let Some(first) = problems.first() {
        let text = first.clone();
        let joined = problems.join("; ");
        shared.update(|s| {
            let message = match &s.last_error {
                Some(existing) if !existing.is_empty() => format!("{existing}; {joined}"),
                _ => joined,
            };
            s.set_last_error(message);
            if s.notice.is_none() {
                s.notice = Some(engine::Notice {
                    text,
                    at: Instant::now(),
                    kind: engine::NoticeKind::Error,
                });
            }
        });
    }
}

fn run(hidden: bool, listener: Option<instance::Listener>) -> Result<(), String> {
    let loaded = config::load();
    let config = loaded.config.clone();
    i18n::init(&config.app.language);
    let shared = Shared::new();
    if let Some(listener) = listener {
        instance::serve(listener, Arc::clone(&shared));
    }
    let commands = engine::spawn(&shared, config.clone())?;
    launcher::warm_index_async();

    let mut startup_problems: Vec<String> = Vec::new();
    #[cfg(target_os = "linux")]
    let tray = match tray::start(&shared) {
        Ok(tray) => Some(tray),
        Err(e) => {
            startup_problems.push(e);
            None
        }
    };

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut hotkeys = {
        let (hotkeys, hotkey_problems) = setup_hotkeys(commands, &config.hotkeys, &shared);
        startup_problems.extend(hotkey_problems);
        hotkeys
    };
    if let Err(e) = autostart::ensure_on_launch(config.app.autostart) {
        startup_problems.push(e);
    }
    record_startup_problems(&shared, &startup_problems);
    // With a settings-file problem the window opens even for --hidden, so it is seen.
    let show_settings = !hidden || loaded.error.is_some();
    if loaded.error.is_some() {
        shared.request_ui(UiRequest::ShowSettings);
    }

    let options = eframe::NativeOptions {
        viewport: ui::root_viewport(),
        ..Default::default()
    };
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let hotkey_config = config.hotkeys.clone();
    let settings = ui::new_settings(config, loaded.error);
    let shared_for_app = Arc::clone(&shared);
    eframe::run_native(
        "my-ai-buddy",
        options,
        Box::new(move |cc| {
            // On macOS and Windows, GlobalHotKeyManager and TrayIcon both need
            // the native event loop initialized on the main thread before creation.
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            let (tray, hotkeys) = {
                let mut problems = Vec::new();
                let tray = match tray::start(&shared_for_app) {
                    Ok(tray) => Some(tray),
                    Err(e) => {
                        log::warn!("{e}");
                        problems.push(e);
                        None
                    }
                };
                let (hotkeys, hotkey_problems) =
                    setup_hotkeys(commands, &hotkey_config, &shared_for_app);
                problems.extend(hotkey_problems);
                record_startup_problems(&shared_for_app, &problems);
                (tray, hotkeys)
            };
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            let hotkeys = hotkeys.take();
            Ok(Box::new(ui::App::new(
                &cc.egui_ctx,
                shared_for_app,
                settings,
                hotkeys,
                tray,
                show_settings,
            )))
        }),
    )
    .map_err(|e| format!("The window system failed: {e}"))
}

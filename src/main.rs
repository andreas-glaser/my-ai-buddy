//! MyAIBuddy: hotkey voice typing for Linux (X11) and macOS.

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
mod folder;
mod history;
mod hotkeys;
mod http;
mod icon;
mod instance;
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

fn run(hidden: bool, listener: Option<std::os::unix::net::UnixListener>) -> Result<(), String> {
    let loaded = config::load();
    let config = loaded.config.clone();
    let shared = Shared::new();
    if let Some(listener) = listener {
        instance::serve(listener, Arc::clone(&shared));
    }
    let commands = engine::spawn(&shared, config.clone())?;

    let mut startup_problems: Vec<String> = Vec::new();
    #[cfg(target_os = "linux")]
    let tray = match tray::start(&shared) {
        Ok(tray) => Some(tray),
        Err(e) => {
            startup_problems.push(e);
            None
        }
    };

    let mut hotkeys = match hotkeys::Hotkeys::new(commands) {
        Ok(hotkeys) => Some(hotkeys),
        Err(e) => {
            startup_problems.push(e);
            None
        }
    };
    if let Some(hotkeys) = &mut hotkeys {
        let errors = hotkeys.apply(&config.hotkeys);
        // Each refusal shows under its own row in Settings; one line here is enough.
        if !errors.is_empty() {
            let names: Vec<&str> = errors.iter().map(|(role, _)| role.label()).collect();
            startup_problems.push(format!(
                "These hotkeys could not be set up: {}. Change them under Hotkeys in Settings.",
                names.join(", ")
            ));
        }
        shared.update(|s| s.hotkey_errors = errors);
    }
    if let Err(e) = autostart::ensure_on_launch(config.app.autostart) {
        startup_problems.push(e);
    }
    if let Some(first) = startup_problems.first() {
        let text = first.clone();
        shared.update(|s| {
            s.last_error = Some(startup_problems.join("; "));
            s.notice = Some(engine::Notice {
                text,
                at: Instant::now(),
                kind: engine::NoticeKind::Error,
            });
        });
    }
    // With a settings-file problem the window opens even for --hidden, so it is seen.
    let show_settings = !hidden || loaded.error.is_some();
    if loaded.error.is_some() {
        shared.request_ui(UiRequest::ShowSettings);
    }

    let options = eframe::NativeOptions {
        viewport: ui::root_viewport(),
        ..Default::default()
    };
    let settings = ui::new_settings(config, loaded.error);
    let shared_for_app = Arc::clone(&shared);
    #[cfg(target_os = "macos")]
    let mut hotkeys = hotkeys;
    eframe::run_native(
        "my-ai-buddy",
        options,
        Box::new(move |cc| {
            #[cfg(target_os = "macos")]
            let tray = match tray::start(&shared_for_app) {
                Ok(tray) => Some(tray),
                Err(e) => {
                    log::warn!("{e}");
                    None
                }
            };
            Ok(Box::new(ui::App::new(
                &cc.egui_ctx,
                shared_for_app,
                settings,
                hotkeys.take(),
                tray,
                show_settings,
            )))
        }),
    )
    .map_err(|e| format!("The window system failed: {e}"))
}

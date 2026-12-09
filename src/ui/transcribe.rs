//! The Transcribe window: an audio file goes to the speech-to-text server and
//! the transcript comes back to read and copy.
//!
//! The file is read into memory on a worker thread and sent as it is (the
//! server reads the format). Only when the server refuses it as too long is it
//! decoded here and sent in pieces (`stt::transcribe_file_splitting`). It is
//! dropped when the window closes. Only counts and, with history on, the
//! transcript are kept.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Margin, RichText, Ui};

use super::task::Task;
use super::theme::{self, ERROR, OK};
use super::widgets;
use crate::audio_file::{self, AudioFile};
use crate::engine::Shared;
use crate::http::Timeouts;
use crate::secrets::{self, Account};
use crate::{history, output, pick, stats, stt};

pub const SIZE: [f32; 2] = [620.0, 520.0];
pub const MIN_SIZE: [f32; 2] = [420.0, 320.0];
const COPIED_SHOWN: Duration = Duration::from_millis(1500);

/// What the window needs from the applied settings.
#[derive(Clone)]
pub struct Hints {
    pub base_url: String,
    pub model: String,
    /// Empty lets the server detect the language.
    pub language: String,
    pub history_enabled: bool,
    pub history_max_entries: usize,
}

/// A file read from disk, with the name only this window shows.
struct Loaded {
    audio: AudioFile,
    name: String,
}

/// A finished request.
struct Done {
    result: Result<String, String>,
    elapsed_ms: u64,
    /// The decoded length when the file was split, else 0.
    audio_ms: u64,
}

/// The request in flight.
struct Run {
    /// What the window says while it works.
    stage: Arc<Mutex<String>>,
    /// Set to stop sending pieces.
    cancel: Arc<AtomicBool>,
    /// "MP3 file, 4.2 MB": what history keeps instead of the file's name.
    description: String,
}

#[derive(Default)]
pub struct TranscribeState {
    pub open: bool,
    /// The window should take focus on its next frame.
    focus: bool,
    /// A file waiting to be loaded on the next frame.
    pending: Option<PathBuf>,
    picking: Task<Result<Option<PathBuf>, String>>,
    loading: Task<Result<Loaded, String>>,
    running: Task<Done>,
    run: Option<Run>,
    /// The loaded file's name and size.
    file: Option<(String, String)>,
    /// The transcript; empty when no speech was found.
    result: Option<String>,
    error: Option<String>,
    copied_at: Option<Instant>,
    copy_error: Option<String>,
}

impl TranscribeState {
    /// Opens the window and brings it forward; a file starts transcribing.
    pub fn open_with(&mut self, path: Option<PathBuf>) {
        self.open = true;
        self.focus = true;
        if path.is_some() {
            self.pending = path;
        }
    }

    /// Forgets the file and the transcript with the closed window; a request
    /// still in flight is abandoned and its result dropped.
    pub fn closed(&mut self) {
        self.abandon();
        *self = Self::default();
    }

    fn busy(&self) -> bool {
        self.picking.running() || self.loading.running() || self.running.running()
    }

    /// Starts reading a file, replacing any earlier file, request, and result.
    fn load_path(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.load(ctx, move || read(&path));
    }

    fn load(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce() -> Result<Loaded, String> + Send + 'static,
    ) {
        self.abandon();
        self.loading.spawn(ctx, work);
    }

    /// Drops the request in flight and everything shown from the last file.
    fn abandon(&mut self) {
        if let Some(run) = &self.run {
            run.cancel.store(true, Ordering::Release);
        }
        self.running = Task::idle();
        self.run = None;
        self.file = None;
        self.result = None;
        self.error = None;
        self.copied_at = None;
        self.copy_error = None;
    }

    fn begin(&mut self, ctx: &egui::Context, hints: &Hints, loaded: Loaded) {
        let Loaded { audio, name } = loaded;
        self.file = Some((name, audio_file::format_size(audio.bytes.len() as u64)));
        let stage = Arc::new(Mutex::new(UPLOADING.to_string()));
        let cancel = Arc::new(AtomicBool::new(false));
        self.run = Some(Run {
            stage: Arc::clone(&stage),
            cancel: Arc::clone(&cancel),
            description: audio.describe(),
        });
        let hints = hints.clone();
        let wake = ctx.clone();
        self.running.spawn(ctx, move || {
            let started = Instant::now();
            let key = secrets::get(Account::Stt).ok().flatten();
            let server = stt::Server {
                base_url: &hints.base_url,
                model: &hints.model,
                language: &hints.language,
                api_key: key.as_deref(),
            };
            let filename = audio.upload_name();
            let file = stt::AudioFile {
                filename: &filename,
                content_type: audio.content_type,
                bytes: &audio.bytes,
            };
            let result = stt::transcribe_file_splitting(
                &server,
                &file,
                &audio.extension,
                Timeouts::stt_for_file(audio.bytes.len()),
                &cancel,
                |progress| {
                    *stage.lock().unwrap_or_else(|p| p.into_inner()) = stage_text(progress);
                    wake.request_repaint();
                },
            );
            let (result, audio_ms) = match result {
                Ok(t) => (Ok(t.text), t.audio_ms),
                Err(e) => (Err(e), 0),
            };
            Done {
                result,
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                audio_ms,
            }
        });
    }

    fn finish(&mut self, done: Done, hints: &Hints, shared: &Shared) {
        let run = self.run.take();
        match &done.result {
            Ok(text) => {
                if !text.is_empty() {
                    self.copy(text);
                    if let Some(run) = &run {
                        record(hints, &run.description, text, &done, shared);
                    }
                }
                self.result = Some(text.clone());
            }
            Err(e) => self.error = Some(e.clone()),
        }
    }

    fn copy(&mut self, text: &str) {
        match output::copy_text(text) {
            Ok(()) => {
                self.copied_at = Some(Instant::now());
                self.copy_error = None;
            }
            Err(e) => self.copy_error = Some(e),
        }
    }

    /// Collects finished work: the dialog, the file read, and the request.
    fn poll(&mut self, ctx: &egui::Context, hints: &Hints, shared: &Shared) {
        if let Some(path) = self.pending.take() {
            self.load_path(ctx, path);
        }
        if let Some(result) = self
            .picking
            .poll_or(|| Err("The file dialog stopped".into()))
        {
            match result {
                Ok(Some(path)) => self.load_path(ctx, path),
                Ok(None) => {}
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(result) = self
            .loading
            .poll_or(|| Err("Could not read the file".into()))
        {
            match result {
                Ok(loaded) => self.begin(ctx, hints, loaded),
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(done) = self.running.poll_or(|| Done {
            result: Err("The transcription stopped unexpectedly".into()),
            elapsed_ms: 0,
            audio_ms: 0,
        }) {
            self.finish(done, hints, shared);
        }
    }

    /// Pasted file references and dropped files.
    fn take_input(&mut self, ctx: &egui::Context) {
        let (text, dropped) = ctx.input(|i| {
            let text = i.events.iter().find_map(|event| match event {
                egui::Event::Paste(t) => Some(t.clone()),
                _ => None,
            });
            let dropped = i.raw.dropped_files.first().map(|f| f.path().to_path_buf());
            (text, dropped)
        });
        if let Some(text) = text {
            match pick::path_from_text(&text) {
                Some(path) => self.load_path(ctx, path),
                None => self.error = Some(NO_FILE_ON_CLIPBOARD.into()),
            }
        }
        if let Some(path) = dropped {
            self.load_path(ctx, path);
        }
    }
}

const UPLOADING: &str = "Uploading\u{2026}";

fn stage_text(progress: stt::Progress) -> String {
    match progress {
        stt::Progress::Transcribing => "Transcribing\u{2026}".into(),
        stt::Progress::Splitting => {
            "The file is too long for the server; splitting it\u{2026}".into()
        }
        stt::Progress::Part { n, of: Some(of) } if n <= of => {
            format!("Transcribing part {n} of {of}\u{2026}")
        }
        stt::Progress::Part { n, .. } => format!("Transcribing part {n}\u{2026}"),
    }
}

const NO_FILE_ON_CLIPBOARD: &str = "The clipboard holds no copied file";

/// Reads the file for transcription, up to the size limit.
fn read(path: &std::path::Path) -> Result<Loaded, String> {
    let audio = audio_file::load(path, audio_file::TRANSCRIBE_MAX_BYTES)?;
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    Ok(Loaded { audio, name })
}

/// Keeps what a finished transcription leaves behind: a history entry when
/// history is on (the file's description, never its name), and counts.
fn record(hints: &Hints, description: &str, text: &str, done: &Done, shared: &Shared) {
    let elapsed_ms = done.elapsed_ms;
    if hints.history_enabled {
        let entry = history::Entry::now(
            history::Kind::Transcribe,
            description.to_string(),
            text.to_string(),
        )
        .with_models(&hints.model, None)
        .with_timings(history::Timings {
            audio_ms: done.audio_ms,
            transcribe_ms: elapsed_ms,
            llm_ms: None,
            total_ms: elapsed_ms,
        });
        if history::Store::open()
            .and_then(|store| store.append(&entry, hints.history_max_entries))
            .is_err()
        {
            log::warn!("history write failed");
        }
    }
    let file = stats::Transcription {
        words: text.split_whitespace().count() as u64,
        model: &hints.model,
    };
    if stats::Store::open()
        .and_then(|store| store.record_transcription(&file, history::unix_now()))
        .is_err()
    {
        log::warn!("stats write failed");
    }
    shared.bump_data_rev();
}

/// Draws the window; returns true when it should close.
pub fn show(ui: &mut Ui, state: &mut TranscribeState, hints: &Hints, shared: &Shared) -> bool {
    let ctx = ui.ctx().clone();
    let mut close =
        ui.input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().close_requested());
    if std::mem::take(&mut state.focus) {
        super::focus::activate(&ctx, super::TRANSCRIBE_TITLE);
    }
    state.take_input(&ctx);
    state.poll(&ctx, hints, shared);

    let fill = ui.visuals().panel_fill;
    let dark = theme::is_dark(ui);
    let loading = state.picking.running() || state.loading.running();
    let running = state.running.running();

    egui::Panel::top("transcribe-source")
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .fill(fill)
                .inner_margin(Margin::symmetric(18, 12)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Transcribe").size(17.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let idle = !loading;
                    if ui.add_enabled(idle, egui::Button::new("Open…")).clicked() {
                        state.error = None;
                        state.picking.spawn(&ctx, pick::audio_file);
                    }
                    if ui
                        .add_enabled(idle, egui::Button::new("Paste"))
                        .on_hover_text("Ctrl+V")
                        .clicked()
                    {
                        state.load(&ctx, || {
                            let text = output::clipboard_text()
                                .ok_or_else(|| NO_FILE_ON_CLIPBOARD.to_string())?;
                            let path = pick::path_from_text(&text)
                                .ok_or_else(|| NO_FILE_ON_CLIPBOARD.to_string())?;
                            read(&path)
                        });
                    }
                    if let Some((name, size)) = &state.file {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("{name} \u{b7} {size}"))
                                    .small()
                                    .color(theme::muted(ui)),
                            )
                            .truncate(),
                        );
                    }
                });
            });
            if let Some(error) = &state.error {
                ui.add(egui::Label::new(RichText::new(error).color(ERROR)).wrap());
            }
        });

    egui::Panel::bottom("transcribe-actions")
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .fill(fill)
                .inner_margin(Margin::symmetric(18, 12)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let transcript = state.result.clone().filter(|text| !text.is_empty());
                if let Some(text) = &transcript {
                    if widgets::primary_button(ui, "Copy").clicked() {
                        state.copy(text);
                    }
                    if let Some(at) = state.copied_at {
                        if at.elapsed() < COPIED_SHOWN {
                            ui.colored_label(OK, "Copied");
                            ui.ctx().request_repaint_after(COPIED_SHOWN);
                        } else {
                            state.copied_at = None;
                        }
                    }
                    if let Some(e) = &state.copy_error {
                        ui.colored_label(ERROR, e);
                    }
                }
                if running && ui.button("Cancel").clicked() {
                    // Stops the pieces still to send; a request in flight may finish in the
                    // background, and its result is dropped.
                    state.abandon();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new("Close")
                                .min_size(egui::vec2(72.0, theme::CONTROL_HEIGHT)),
                        )
                        .clicked()
                    {
                        close = true;
                    }
                });
            });
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(fill)
                .inner_margin(Margin::symmetric(18, 6)),
        )
        .show(ui, |ui| {
            if loading {
                widgets::busy_label(ui, "Reading the file…");
            } else if state.running.running() {
                let stage = state.run.as_ref().map_or_else(
                    || UPLOADING.to_string(),
                    |run| run.stage.lock().unwrap_or_else(|p| p.into_inner()).clone(),
                );
                widgets::busy_label(ui, &stage);
            } else if let Some(text) = &state.result {
                transcript_card(ui, text, dark);
            } else if !state.busy() {
                drop_zone(ui, &ctx, dark);
            }
        });
    close
}

fn transcript_card(ui: &mut Ui, text: &str, dark: bool) {
    let card_size = ui.available_size();
    widgets::card_shell(ui, card_size, dark, |ui| {
        widgets::scroll_pane(ui, Margin::symmetric(14, 10), None, |ui| {
            if text.is_empty() {
                ui.label(RichText::new("No speech found in this file.").color(theme::muted(ui)));
            } else {
                ui.add(
                    egui::Label::new(RichText::new(text).size(15.0))
                        .wrap()
                        .selectable(true),
                );
            }
        });
    });
}

fn drop_zone(ui: &mut Ui, ctx: &egui::Context, dark: bool) {
    let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
    let border = if hovering {
        theme::accent(dark)
    } else {
        theme::card_border(dark)
    };
    egui::Frame::new()
        .fill(theme::card_fill(dark))
        .stroke(egui::Stroke::new(if hovering { 2.0 } else { 1.0 }, border))
        .corner_radius(theme::CARD_RADIUS)
        .inner_margin(Margin::same(24))
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() / 2.0 - 30.0).max(0.0));
                ui.label(
                    RichText::new(
                        "Open, paste, or drop an audio file (MP3, M4A, WAV, OGG, Opus, FLAC, WebM\u{2026})",
                    )
                    .color(theme::muted(ui)),
                );
            });
        });
}

//! The Read aloud section: the hotkey and window, the voice and speed, the
//! voice model's server, and cloned voices (the voice library and the form
//! that makes a voice from a recording). A voice recording is biometric data:
//! it lives in memory only, goes only to the configured voice library, only
//! with consent, and is dropped when the form is cleared or Settings closes.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText, Ui};

use super::{ModelKind, Section, Settings, Target, connection_row, key_row, model_row};
use crate::audio::{self, Recorder};
use crate::config::{Field, LlmApi, problem_for};
use crate::engine::{Command, Role, Shared, UiRequest};
use crate::secrets::Account;
use crate::ui::task::Task;
use crate::ui::theme::{self, ERROR};
use crate::ui::widgets::{self, HintPart, Rows};
use crate::{audio_file, i18n, pick, reader, stt, tts};

/// Localized sample text for "Try it".
pub(super) fn sample_text() -> &'static str {
    i18n::t("voice.sample_text")
}
const MIN_SAMPLE_SECONDS: f32 = 3.0;
/// Voice servers clone from 3 to 30 seconds of speech.
const MAX_SAMPLE_SECONDS: u64 = 30;
const MAX_SAMPLE_BYTES: u64 = tts::MAX_REFERENCE_AUDIO_BYTES as u64;

/// Reading speeds offered; a hand-set value joins the list.
fn speed_options(current: f32) -> Vec<(f32, String)> {
    let mut options: Vec<(f32, String)> = [0.5, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5]
        .iter()
        .map(|s| (*s, speed_label(*s)))
        .collect();
    if !options.iter().any(|(s, _)| (s - current).abs() < 0.001) {
        options.push((current, speed_label(current)));
        options.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    options
}

fn speed_label(speed: f32) -> String {
    if (speed - 1.0).abs() < 0.001 {
        i18n::t("voice.speed.normal").into()
    } else {
        let rounded = f64::from((speed * 100.0).round() / 100.0);
        let formatted = i18n::format_decimal(rounded, 2);
        let trimmed = formatted.trim_end_matches('0').trim_end_matches(['.', ',']);
        format!("{trimmed}×")
    }
}

/// Paragraph pause presets in milliseconds; a hand-set value joins the list.
fn pause_options(current: u32) -> Vec<(u32, String)> {
    let mut options: Vec<(u32, String)> = vec![
        (0, i18n::t("voice.pause.none").into()),
        (
            200,
            i18n::tf(
                "voice.pause.short",
                &[("seconds", &i18n::format_decimal(0.2, 1))],
            ),
        ),
        (
            300,
            i18n::tf(
                "voice.pause.natural",
                &[("seconds", &i18n::format_decimal(0.3, 1))],
            ),
        ),
        (
            500,
            i18n::tf(
                "voice.pause.medium",
                &[("seconds", &i18n::format_decimal(0.5, 1))],
            ),
        ),
        (
            800,
            i18n::tf(
                "voice.pause.long",
                &[("seconds", &i18n::format_decimal(0.8, 1))],
            ),
        ),
        (
            1200,
            i18n::tf(
                "voice.pause.very_long",
                &[("seconds", &i18n::format_decimal(1.2, 1))],
            ),
        ),
    ];
    if !options.iter().any(|(ms, _)| *ms == current) {
        options.push((
            current,
            i18n::tf("voice.pause.custom_ms", &[("ms", &current.to_string())]),
        ));
        options.sort_by_key(|(ms, _)| *ms);
    }
    options
}

/// The presets for `model`; every model's together when it names none.
fn presets_for(by_model: &BTreeMap<String, Vec<String>>, model: &str) -> Vec<String> {
    if let Some(voices) = by_model.get(model) {
        return voices.clone();
    }
    let mut all: Vec<String> = by_model.values().flatten().cloned().collect();
    all.sort();
    all.dedup();
    all
}

/// The library's presets in its order (its first is its default), then any
/// others the model names.
fn join_presets(library: &[String], model: Vec<String>) -> Vec<String> {
    let mut presets = library.to_vec();
    for name in model {
        if !presets.contains(&name) {
            presets.push(name);
        }
    }
    presets
}

/// Whether the voice must be chosen again: none yet, or a preset the chosen
/// model does not have (a cloned voice is kept).
fn needs_voice(voice: &str, presets: &[String], cloned: &[tts::Voice]) -> bool {
    voice.is_empty()
        || (!presets.is_empty()
            && !presets.iter().any(|p| p == voice)
            && !cloned.iter().any(|c| c.id == voice))
}

/// The voices to choose from: the server's presets, then cloned voices by
/// name, then the current value when it is neither.
pub(super) fn voice_options(
    presets: &[String],
    cloned: &[tts::Voice],
    current: &str,
) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> =
        presets.iter().map(|v| (v.clone(), v.clone())).collect();
    for voice in cloned {
        if !options.iter().any(|(id, _)| *id == voice.id) {
            options.push((
                voice.id.clone(),
                i18n::tf("voice.option_cloned", &[("name", &voice.name)]),
            ));
        }
    }
    if !current.is_empty() && !options.iter().any(|(id, _)| id == current) {
        options.push((current.to_string(), current.to_string()));
    }
    options
}

/// "voice" plus the file's extension when it is a known audio type.
fn upload_name(filename: &str) -> String {
    if audio_file::content_type_for(filename).is_none() {
        "voice".into()
    } else {
        format!("voice.{}", audio_file::extension(filename))
    }
}

fn content_type_for(filename: &str) -> &'static str {
    audio_file::content_type_for(filename).unwrap_or("application/octet-stream")
}

/// A voice recording for cloning, in memory only.
struct Sample {
    bytes: Vec<u8>,
    filename: String,
    content_type: String,
    /// What the form says about it ("Recorded, 0:12" or the file name).
    label: String,
}

impl Sample {
    fn is_wav(&self) -> bool {
        self.bytes.starts_with(b"RIFF")
    }

    fn recorded(samples: &[i16]) -> Result<Self, String> {
        let seconds = samples.len() as f32 / audio::TARGET_RATE as f32;
        if seconds < MIN_SAMPLE_SECONDS {
            return Err(i18n::tf(
                "voice.clone.error_too_short",
                &[("seconds", &format!("{MIN_SAMPLE_SECONDS:.0}"))],
            ));
        }
        Ok(Self {
            bytes: audio::encode_wav(samples, audio::TARGET_RATE),
            filename: "voice.wav".into(),
            content_type: "audio/wav".into(),
            label: i18n::tf(
                "voice.clone.recorded_label",
                &[("duration", &clock(seconds))],
            ),
        })
    }

    fn from_file(path: &std::path::Path) -> Result<Self, String> {
        let Some(bytes) = audio_file::read_capped(path, MAX_SAMPLE_BYTES)? else {
            return Err(i18n::t("voice.clone.error_too_large").into());
        };
        let shown = path
            .file_name()
            .map_or_else(|| "voice".into(), |n| n.to_string_lossy().into_owned());
        Ok(Self {
            content_type: content_type_for(&shown).into(),
            // The server gets a neutral name; the user's own file name stays here.
            filename: upload_name(&shown),
            label: shown,
            bytes,
        })
    }
}

fn clock(seconds: f32) -> String {
    let whole = seconds.round() as u64;
    format!("{}:{:02}", whole / 60, whole % 60)
}

/// The microphone, recording a voice sample on a thread of its own that owns
/// the stream (it cannot move between threads on every platform).
struct SampleRecording {
    stop: Sender<()>,
    done: Receiver<Result<Vec<i16>, String>>,
    since: Instant,
}

impl SampleRecording {
    fn start(ctx: &egui::Context) -> Self {
        let (stop, stopped) = mpsc::channel();
        let (finish, done) = mpsc::channel();
        let wake = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("voice-sample".into())
            .spawn(move || {
                let level = Arc::new(AtomicU32::new(0));
                let result =
                    Recorder::start(MAX_SAMPLE_SECONDS as u32, &level).and_then(|mut rec| {
                        // Up to the limit, or until Stop (or the form going away).
                        let until = Instant::now() + Duration::from_secs(MAX_SAMPLE_SECONDS);
                        loop {
                            match stopped.recv_timeout(Duration::from_millis(100)) {
                                Ok(()) => return rec.finish(),
                                Err(RecvTimeoutError::Disconnected) => return Err(String::new()),
                                Err(RecvTimeoutError::Timeout) => {}
                            }
                            let now = Instant::now();
                            if now >= until || rec.keep_alive(now).is_err() {
                                return rec.finish();
                            }
                        }
                    });
                level.store(0, Ordering::Relaxed);
                let _ = finish.send(result);
                wake.request_repaint();
            });
        if let Err(e) = spawned {
            let (finish, failed) = mpsc::channel();
            let _ = finish.send(Err(i18n::tf(
                "voice.clone.error_start_recording",
                &[("error", &e.to_string())],
            )));
            return Self {
                stop,
                done: failed,
                since: Instant::now(),
            };
        }
        Self {
            stop,
            done,
            since: Instant::now(),
        }
    }

    fn poll(&self) -> Option<Result<Vec<i16>, String>> {
        match self.done.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err(i18n::t("voice.clone.error_recording_stopped").into()))
            }
        }
    }
}

/// Cloned voices on the voice library.
pub(super) struct Library {
    list: Task<Result<tts::VoiceList, String>>,
    pub(super) voices: Vec<tts::Voice>,
    /// Preset voice names the library offers.
    presets: Vec<String>,
    error: Option<String>,
    /// The library URL and key the list is for.
    source: Option<String>,
    delete: Task<Result<String, String>>,
    /// A voice whose Delete was clicked once, waiting for the confirmation.
    confirm: Option<String>,
    /// Looks for a library next to the voice model while none is set.
    probe: Task<Option<String>>,
    /// The voice model server (and key) the last look was for.
    probed: Option<String>,
    /// A library that answered, offered with one click.
    found: Option<String>,
}

impl Library {
    pub(super) fn new() -> Self {
        Self {
            list: Task::idle(),
            voices: Vec::new(),
            presets: Vec::new(),
            error: None,
            source: None,
            delete: Task::idle(),
            confirm: None,
            probe: Task::idle(),
            probed: None,
            found: None,
        }
    }
}

/// Where a voice library is likely to be, given the voice model's base URL:
/// beside the speech endpoint, or at the server root's `/v1` (gateways that
/// serve the OpenAI API under a prefix such as `/openai/v1`).
fn library_candidates(base_url: &str) -> Vec<String> {
    let base = base_url.trim().trim_end_matches('/');
    let mut candidates = vec![format!("{base}/audio/voices")];
    if let Some((scheme, rest)) = base.split_once("://") {
        let host = rest.split('/').next().unwrap_or(rest);
        let root = format!("{scheme}://{host}/v1/audio/voices");
        if !candidates.contains(&root) {
            candidates.push(root);
        }
    }
    candidates
}

/// The form that makes a cloned voice.
pub(super) struct CloneForm {
    open: bool,
    name: String,
    transcript: String,
    consent: bool,
    sample: Option<Sample>,
    recording: Option<SampleRecording>,
    preview: Task<Result<(), String>>,
    preview_cancel: Arc<AtomicBool>,
    pick: Task<Result<Option<Sample>, String>>,
    transcribe: Task<Result<String, String>>,
    create: Task<Result<tts::Voice, String>>,
    error: Option<String>,
    done: Option<String>,
}

impl CloneForm {
    pub(super) fn new() -> Self {
        Self {
            open: false,
            name: i18n::t("voice.clone.default_name").into(),
            transcript: String::new(),
            consent: false,
            sample: None,
            recording: None,
            preview: Task::idle(),
            preview_cancel: Arc::new(AtomicBool::new(false)),
            pick: Task::idle(),
            transcribe: Task::idle(),
            create: Task::idle(),
            error: None,
            done: None,
        }
    }

    fn is_open(&self) -> bool {
        self.open
            || self.sample.is_some()
            || self.busy()
            || self.error.is_some()
            || self.done.is_some()
    }

    fn stop_preview(&mut self) {
        self.preview_cancel.store(true, Ordering::Relaxed);
        self.preview = Task::idle();
    }

    /// Drops the recording and everything typed; a running recording or preview stops.
    pub(super) fn clear(&mut self) {
        self.stop_preview();
        if let Some(recording) = self.recording.take() {
            let _ = recording.stop.send(());
        }
        *self = Self::new();
    }

    /// Forgets the sample, its transcript, and a transcription still running
    /// for it, before a new one is taken.
    fn replace_sample(&mut self) {
        self.stop_preview();
        self.sample = None;
        self.transcript.clear();
        self.transcribe = Task::idle();
        self.error = None;
        self.done = None;
    }

    fn busy(&self) -> bool {
        self.recording.is_some() || self.pick.running() || self.create.running()
    }
}

impl Settings {
    /// The voice model's server as edited, following the same-server switch.
    pub(super) fn tts_target(&self) -> Target {
        let cfg = self.draft.clone().trimmed();
        let (key, account) = if cfg.tts.same_server {
            (&self.stt_key, Account::Stt)
        } else {
            (&self.tts_key, Account::Tts)
        };
        Target {
            api: LlmApi::Openai,
            base_url: cfg.tts_base_url().to_string(),
            model: cfg.tts.model,
            language: String::new(),
            typed_key: key.for_test(),
            account,
        }
    }

    fn library_source(&self) -> String {
        let key = if self.config.tts.same_server {
            "speech key"
        } else {
            "own key"
        };
        format!("{key} {}", self.config.tts.voices_url)
    }

    /// Loads the voice lists when they are not current for the applied settings:
    /// the model list with its presets, and the cloned voices.
    pub fn refresh_voices(&mut self, ctx: &egui::Context, force: bool) {
        if force || self.tts_models.wants_auto_fetch(&self.config, &self.draft) {
            let target = self.tts_target();
            let source = self.tts_models.source(&self.draft);
            self.tts_models.fetch(ctx, source, move || {
                let key = target.key();
                let server = tts::Server {
                    base_url: &target.base_url,
                    model: &target.model,
                    api_key: key.as_deref(),
                };
                tts::discover(&server).map(|found| super::Listing {
                    models: found.models,
                    voices: found.voices,
                })
            });
        }
        let url = self.config.tts.voices_url.clone();
        let source = self.library_source();
        let current = self.library.source.as_ref() == Some(&source);
        if url.is_empty() {
            self.library.voices.clear();
            self.library.presets.clear();
            self.library.error = None;
            self.library.source = None;
            let probed = self.tts_models.source(&self.config);
            let base = self.config.tts_base_url().to_string();
            if self.library.probed.as_ref() != Some(&probed)
                && !self.library.probe.running()
                && crate::config::validate_http_url(&base).is_ok()
            {
                self.library.probed = Some(probed);
                self.library.found = None;
                let target = self.tts_target();
                self.library.probe.spawn(ctx, move || {
                    let key = target.key();
                    library_candidates(&base).into_iter().find(|url| {
                        tts::list_voices(&tts::Library {
                            voices_url: url,
                            api_key: key.as_deref(),
                        })
                        .is_ok()
                    })
                });
            }
        } else if (force || !current) && !self.library.list.running() {
            self.library.source = Some(source);
            let target = self.tts_target();
            self.library.list.spawn(ctx, move || {
                let key = target.key();
                tts::list_voices(&tts::Library {
                    voices_url: &url,
                    api_key: key.as_deref(),
                })
            });
        }
    }

    /// The preset voices of the chosen model; every model's when the server
    /// names none for it.
    fn presets(&self) -> Vec<String> {
        join_presets(
            &self.library.presets,
            presets_for(&self.tts_models.voices, &self.draft.tts.model),
        )
    }

    /// The voices to choose from, for this page and the Read aloud window.
    pub fn voice_choices(&self) -> Vec<(String, String)> {
        voice_options(&self.presets(), &self.library.voices, &self.draft.tts.voice)
    }

    pub(super) fn poll_voice(&mut self, ctx: &egui::Context) {
        self.tts_models.poll();
        if let Some(found) = self.library.probe.poll_or(|| None) {
            // A library that answered on the user's own voice server, with their
            // key, is theirs: use it, so its voices show without a click.
            if let Some(url) = &found
                && self.draft.tts.voices_url.is_empty()
            {
                self.draft.tts.voices_url = url.clone();
                self.commit = true;
            }
            self.library.found = found;
        }
        if let Some(result) = self
            .tts_test
            .poll_or(|| Err(i18n::t("voice.errors.test_stopped").into()))
        {
            self.tts_result = Some(result);
        }
        if let Some(result) = self
            .library
            .list
            .poll_or(|| Err(i18n::t("voice.errors.list_stopped").into()))
        {
            match result {
                Ok(list) => {
                    self.library.voices = list.voices;
                    self.library.presets = list.presets;
                    self.library.error = None;
                }
                Err(e) => {
                    self.library.voices.clear();
                    self.library.presets.clear();
                    self.library.error = Some(e);
                }
            }
        }
        if let Some(result) = self
            .library
            .delete
            .poll_or(|| Err(i18n::t("voice.errors.delete_stopped").into()))
        {
            match result {
                Ok(id) => {
                    self.library.voices.retain(|v| v.id != id);
                    if self.draft.tts.voice == id {
                        self.draft.tts.voice.clear();
                        self.commit = true;
                    }
                }
                Err(e) => self.library.error = Some(e),
            }
        }
        self.poll_clone(ctx);
    }

    fn poll_clone(&mut self, ctx: &egui::Context) {
        let form = &mut self.clone_form;
        if let Some(result) = form.recording.as_ref().and_then(SampleRecording::poll) {
            form.recording = None;
            match result.and_then(|samples| Sample::recorded(&samples)) {
                Ok(sample) => {
                    form.sample = Some(sample);
                    form.error = None;
                }
                Err(e) if e.is_empty() => {}
                Err(e) => form.error = Some(e),
            }
            self.transcribe_sample(ctx);
        } else if form.recording.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        let form = &mut self.clone_form;
        if let Some(result) = form
            .preview
            .poll_or(|| Err(i18n::t("voice.clone.error_preview_stopped").into()))
            && let Err(e) = result
        {
            form.error = Some(e);
        }
        if let Some(result) = form
            .pick
            .poll_or(|| Err(i18n::t("voice.clone.error_open_stopped").into()))
        {
            match result {
                Ok(Some(sample)) => {
                    form.sample = Some(sample);
                    form.error = None;
                    self.transcribe_sample(ctx);
                }
                Ok(None) => {}
                Err(e) => form.error = Some(e),
            }
        }
        let form = &mut self.clone_form;
        if let Some(result) = form
            .transcribe
            .poll_or(|| Err(i18n::t("voice.clone.error_transcribe_stopped").into()))
        {
            match result {
                Ok(text) if form.transcript.trim().is_empty() => form.transcript = text,
                Ok(_) => {}
                Err(e) => {
                    form.error = Some(i18n::tf(
                        "voice.clone.error_transcribe_failed",
                        &[("error", &e)],
                    ));
                }
            }
        }
        if let Some(result) = self
            .clone_form
            .create
            .poll_or(|| Err(i18n::t("voice.clone.error_create_stopped").into()))
        {
            match result {
                Ok(voice) => {
                    let name = voice.name.clone();
                    self.draft.tts.voice = voice.id.clone();
                    self.commit = true;
                    if !self.library.voices.iter().any(|v| v.id == voice.id) {
                        self.library.voices.push(voice);
                    }
                    self.clone_form.clear();
                    self.clone_form.done =
                        Some(i18n::tf("voice.clone.created", &[("name", &name)]));
                }
                Err(e) => self.clone_form.error = Some(e),
            }
        }
    }

    /// Fills the transcript from the speech model when it is still empty.
    fn transcribe_sample(&mut self, ctx: &egui::Context) {
        let target = self.stt_target();
        let form = &mut self.clone_form;
        let Some(sample) = &form.sample else { return };
        if !form.consent {
            return;
        }
        if !form.transcript.trim().is_empty() {
            return;
        }
        let bytes = sample.bytes.clone();
        let filename = sample.filename.clone();
        let content_type = sample.content_type.clone();
        form.transcribe.spawn(ctx, move || {
            let key = target.key();
            let server = target.stt_server(key.as_deref());
            let audio = stt::AudioFile {
                filename: &filename,
                content_type: &content_type,
                bytes: &bytes,
            };
            stt::transcribe_file(&server, &audio, stt::timeouts_for_wav(bytes.len()))
        });
    }

    pub(super) fn start_tts_test(&mut self, ctx: &egui::Context) {
        let target = self.tts_target();
        self.tts_result = None;
        self.tts_test.spawn(ctx, move || {
            let key = target.key();
            tts::test(&tts::Server {
                base_url: &target.base_url,
                model: &target.model,
                api_key: key.as_deref(),
            })
        });
    }

    pub(super) fn tts_server(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        self.refresh_voices(ctx, false);
        let mut fetch = false;
        widgets::group(ui, Some(i18n::t("voice.server.group")), |rows| {
            rows.row(
                i18n::t("voice.server.same_server"),
                Some(i18n::t("voice.server.same_server_hint")),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.tts.same_server) {
                        self.commit = true;
                        self.tts_result = None;
                    }
                },
            );
            if self.draft.tts.same_server {
                rows.row(i18n::t("voice.server.url"), None, |ui| {
                    let url = self.draft.stt.base_url.trim();
                    ui.add(egui::Label::new(RichText::new(url).color(theme::muted(ui))).truncate())
                        .on_hover_text(url);
                });
            } else {
                let problem = problem_for(&self.problems, Field::TtsUrl);
                rows.row(i18n::t("voice.server.url"), None, |ui| {
                    self.commit |=
                        widgets::text(ui, &mut self.draft.tts.base_url, problem.is_some());
                });
                if let Some(problem) = problem {
                    rows.note(problem, true);
                }
            }
            self.commit |= model_row(
                rows,
                "tts-model",
                &mut self.draft.tts.model,
                &mut self.tts_models,
                &mut fetch,
            );
            self.tts_models.note(rows, &self.draft.tts.model);
            rows.note(i18n::t("voice.server.endpoint_note"), false);
        });
        if fetch {
            self.refresh_voices(ctx, true);
        }
        self.fill_voice_defaults();
        if !self.draft.tts.same_server {
            self.tts_key.ensure_loaded(ctx);
            let action = widgets::group(ui, Some(i18n::t("voice.server.authentication")), |rows| {
                key_row(rows, &mut self.tts_key)
            });
            self.key_action(ctx, Account::Tts, action);
        }
        let busy = self.tts_test.running();
        let mut test = false;
        widgets::group(ui, Some(i18n::t("voice.server.connection")), |rows| {
            test = connection_row(rows, busy, self.tts_result.as_ref());
        });
        if test {
            self.start_tts_test(ctx);
        }
    }

    pub(super) fn read_aloud(&mut self, ui: &mut Ui, ctx: &egui::Context, shared: &Arc<Shared>) {
        self.refresh_voices(ctx, false);
        self.fill_voice_defaults();
        let reading = shared.status().reading;
        if reading.is_none() {
            self.previewing_voice = None;
        }
        let read_key = self.config.hotkeys.active(Role::ReadAloud).to_string();
        let (model_label, _) = super::model_display_label(ModelKind::Voice, &self.draft.tts.model);
        let mut jump_hotkeys = false;
        let mut jump_model = false;
        widgets::group_with_header(
            ui,
            i18n::t("voice.playback.group"),
            |ui| {
                jump_hotkeys |= widgets::quiet_button(ui, i18n::t("voice.playback.edit_hotkeys"));
            },
            |rows| {
                rows.row_sub(
                    i18n::t("voice.playback.reader_window"),
                    |ui| {
                        if read_key.is_empty() {
                            ui.label(
                                RichText::new(i18n::t("voice.playback.reader_hint_no_hotkey"))
                                    .small()
                                    .color(theme::muted(ui)),
                            );
                        } else {
                            widgets::hint_wrapped(
                                ui,
                                &[
                                    HintPart::Text(i18n::t("voice.playback.reader_hint_prefix")),
                                    HintPart::Hotkey(&read_key),
                                    HintPart::Text(i18n::t("voice.playback.reader_hint_suffix")),
                                ],
                            );
                        }
                    },
                    |ui| {
                        if ui.button(i18n::t("common.actions.open")).clicked() {
                            shared.request_ui(UiRequest::ShowReader);
                        }
                    },
                );
                self.commit |= self.voice_rows(rows, shared);
                rows.row(
                    i18n::t("voice.playback.normalize"),
                    Some(i18n::t("voice.playback.normalize_hint")),
                    |ui| {
                        if widgets::switch(ui, &mut self.draft.tts.normalize) {
                            self.commit = true;
                        }
                    },
                );
                rows.row(
                    i18n::t("voice.playback.try_it"),
                    Some(i18n::t("voice.playback.try_it_hint")),
                    |ui| {
                        if let Some(active) = reading {
                            if widgets::icon_button_labeled(
                                ui,
                                widgets::Icon::Stop,
                                i18n::t("common.actions.stop"),
                            )
                            .clicked()
                            {
                                self.previewing_voice = None;
                                shared.send(Command::StopReading);
                            }
                            let (pause_icon, pause_label) = if active.paused {
                                (widgets::Icon::Play, i18n::t("voice.playback.resume"))
                            } else {
                                (widgets::Icon::Pause, i18n::t("voice.playback.pause"))
                            };
                            if widgets::icon_button_labeled(ui, pause_icon, pause_label).clicked() {
                                shared.send(Command::TogglePauseReading);
                            }
                        } else if widgets::icon_button_labeled(
                            ui,
                            widgets::Icon::Play,
                            i18n::t("voice.playback.play"),
                        )
                        .clicked()
                        {
                            self.try_voice = Some(None);
                            self.commit = true;
                        }
                    },
                );
                rows.row(
                    i18n::t("voice.playback.voice_model"),
                    Some(&model_label),
                    |ui| {
                        if ui.button(i18n::t("voice.playback.configure")).clicked() {
                            jump_model = true;
                        }
                    },
                );
            },
        );
        if jump_hotkeys {
            self.jump = Some(Section::Hotkeys);
        }
        if jump_model {
            self.jump_model = Some(ModelKind::Voice);
        }

        widgets::group(ui, Some(i18n::t("voice.behavior.group")), |rows| {
            let problem = problem_for(&self.problems, Field::TtsPauseMs);
            rows.row(
                i18n::t("voice.behavior.paragraph_pause"),
                Some(i18n::t("voice.behavior.paragraph_pause_hint")),
                |ui| {
                    let options = pause_options(self.draft.tts.pause_ms);
                    self.commit |=
                        widgets::choice(ui, "tts-pause-ms", &mut self.draft.tts.pause_ms, &options);
                },
            );
            if let Some(problem) = problem {
                rows.note(problem, true);
            }
            rows.row(
                i18n::t("voice.behavior.clean_text"),
                Some(i18n::t("voice.behavior.clean_text_hint")),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.tts.clean_text) {
                        self.commit = true;
                    }
                },
            );
            rows.row(
                i18n::t("voice.behavior.read_answers"),
                Some(i18n::t("voice.behavior.read_answers_hint")),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.tts.read_answers) {
                        self.commit = true;
                    }
                },
            );
            rows.row(
                i18n::t("voice.behavior.read_image_results"),
                Some(i18n::t("voice.behavior.read_image_results_hint")),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.tts.read_image_results) {
                        self.commit = true;
                    }
                },
            );
            rows.row(
                i18n::t("voice.behavior.read_polish_results"),
                Some(i18n::t("voice.behavior.read_polish_results_hint")),
                |ui| {
                    if widgets::switch(ui, &mut self.draft.tts.read_polish_results) {
                        self.commit = true;
                    }
                },
            );
        });

        self.library_group(ui, ctx, shared, reading.is_some());
        if !self.draft.tts.voices_url.is_empty() && self.clone_form.is_open() {
            self.clone_group(ui, ctx);
        }
    }

    /// The Voice, Speed, and Volume rows; shared with the Read aloud window.
    /// Live volume drags update playback immediately via `shared`; returns
    /// whether a change should be persisted to `config.json`.
    pub fn voice_rows(&mut self, rows: &mut Rows<'_>, shared: &Shared) -> bool {
        let mut changed = false;
        let options = self.voice_choices();
        // Decided by the voices the server offers, never by what is typed, so
        // the field does not turn into a dropdown at the first keystroke.
        let known = !self.presets().is_empty() || !self.library.voices.is_empty();
        rows.row(i18n::t("voice.controls.voice"), None, |ui| {
            if known {
                changed |= widgets::choice(ui, "tts-voice", &mut self.draft.tts.voice, &options);
            } else {
                changed |= widgets::text(ui, &mut self.draft.tts.voice, false);
            }
        });
        if !known {
            rows.note(i18n::t("voice.controls.voice_hint"), false);
        }
        let problem = problem_for(&self.problems, Field::TtsSpeed);
        rows.row(i18n::t("voice.controls.speed"), None, |ui| {
            let options = speed_options(self.draft.tts.speed);
            changed |= widgets::choice(ui, "tts-speed", &mut self.draft.tts.speed, &options);
        });
        if let Some(problem) = problem {
            rows.note(problem, true);
        }
        let vol_problem = problem_for(&self.problems, Field::TtsVolume);
        let mut vol_res = widgets::VolumeSlider::default();
        rows.row(
            i18n::t("voice.controls.volume"),
            Some(i18n::t("voice.controls.volume_hint")),
            |ui| {
                vol_res = widgets::volume_slider(ui, &mut self.draft.tts.volume);
            },
        );
        if vol_res.changed {
            shared.send(Command::SetReadVolume(self.draft.tts.volume));
        }
        self.volume_dragging = vol_res.dragging;
        changed |= vol_res.committed;
        if let Some(problem) = vol_problem {
            rows.note(problem, true);
        }
        changed
    }

    /// An empty model or voice takes the server's first suitable one, so the
    /// feature works without typing names.
    fn fill_voice_defaults(&mut self) {
        let tts = &mut self.draft.tts;
        if tts.model.is_empty()
            && let Some(first) = self.tts_models.models.first()
            && super::is_voice_model(first)
        {
            tts.model = first.clone();
            self.commit = true;
        }
        let presets = join_presets(
            &self.library.presets,
            presets_for(&self.tts_models.voices, &tts.model),
        );
        if needs_voice(&tts.voice, &presets, &self.library.voices)
            && let Some((first, _)) = voice_options(&presets, &self.library.voices, "")
                .into_iter()
                .next()
        {
            tts.voice = first;
            self.commit = true;
        }
    }

    fn library_group(&mut self, ui: &mut Ui, ctx: &egui::Context, shared: &Shared, reading: bool) {
        let mut refresh = false;
        let mut delete = None;
        let mut use_voice = None;
        let mut preview_voice = None;
        let mut stop_preview = false;
        widgets::group(ui, Some(i18n::t("voice.library.group")), |rows| {
            let problem = problem_for(&self.problems, Field::VoicesUrl);
            rows.row(
                i18n::t("voice.library.url"),
                Some(i18n::t("voice.library.url_hint")),
                |ui| {
                    self.commit |=
                        widgets::text(ui, &mut self.draft.tts.voices_url, problem.is_some());
                },
            );
            if let Some(problem) = problem {
                rows.note(problem, true);
            } else if self.draft.tts.voices_url.is_empty() {
                match &self.library.found {
                    Some(found) => {
                        let mut use_found = false;
                        rows.row(i18n::t("voice.library.found"), Some(found), |ui| {
                            use_found = ui.button(i18n::t("voice.library.use")).clicked();
                        });
                        if use_found {
                            self.draft.tts.voices_url = found.clone();
                            self.commit = true;
                        }
                    }
                    None if self.library.probe.running() => {
                        rows.busy_note(i18n::t("voice.library.searching"));
                    }
                    None => rows.note(
                        &i18n::tf(
                            "voice.library.url_example",
                            &[("url", "https://host/v1/audio/voices")],
                        ),
                        false,
                    ),
                }
            }
            if self.config.tts.voices_url.is_empty() {
                return;
            }
            let library = &mut self.library;
            for voice in &library.voices {
                let chosen = self.draft.tts.voice == voice.id;
                let confirming = library.confirm.as_deref() == Some(voice.id.as_str());
                let playing_this =
                    reading && self.previewing_voice.as_deref() == Some(voice.id.as_str());
                rows.row(&voice.name, Some(&voice.id), |ui| {
                    if confirming {
                        if ui.button(i18n::t("voice.library.keep")).clicked() {
                            library.confirm = None;
                        }
                        let busy = library.delete.running();
                        if ui
                            .add_enabled_ui(!busy, |ui| {
                                widgets::icon_danger_button(
                                    ui,
                                    widgets::Icon::Trash,
                                    i18n::t("common.actions.delete"),
                                )
                            })
                            .inner
                            .clicked()
                        {
                            delete = Some(voice.id.clone());
                        }
                        ui.label(
                            RichText::new(i18n::t("voice.library.confirm_delete")).color(ERROR),
                        );
                    } else {
                        let busy = library.delete.running();
                        if ui
                            .add_enabled_ui(!busy, |ui| {
                                widgets::icon_danger_button(
                                    ui,
                                    widgets::Icon::Trash,
                                    i18n::t("common.actions.delete"),
                                )
                            })
                            .inner
                            .clicked()
                        {
                            library.confirm = Some(voice.id.clone());
                        }
                        if chosen {
                            ui.label(
                                RichText::new(i18n::t("voice.library.in_use"))
                                    .color(theme::muted(ui)),
                            );
                        } else if ui.button(i18n::t("voice.library.use")).clicked() {
                            use_voice = Some(voice.id.clone());
                        }
                        let play_label = if playing_this {
                            i18n::t("common.actions.stop")
                        } else {
                            i18n::t("voice.playback.play")
                        };
                        if ui
                            .button(play_label)
                            .on_hover_text(i18n::t("voice.library.preview_hint"))
                            .clicked()
                        {
                            if playing_this {
                                stop_preview = true;
                            } else {
                                preview_voice = Some(voice.id.clone());
                            }
                        }
                    }
                });
            }
            let note = if library.list.running() {
                Some((i18n::t("voice.library.loading").to_string(), false, true))
            } else if let Some(error) = &library.error {
                Some((error.clone(), true, false))
            } else if library.voices.is_empty() {
                Some((i18n::t("voice.library.empty").to_string(), false, false))
            } else {
                Some((
                    i18n::tp("voice.library.count", library.voices.len() as u64, &[]),
                    false,
                    false,
                ))
            };
            let clone_open = self.clone_form.is_open();
            let clone_busy = self.clone_form.busy();
            let mut toggle_clone = false;
            rows.row_with(
                false,
                |ui| {
                    if let Some((text, error, spinning)) = &note {
                        if *spinning {
                            ui.add(egui::Spinner::new().size(12.0));
                        }
                        let color = if *error { ERROR } else { theme::muted(ui) };
                        ui.add(egui::Label::new(RichText::new(text).small().color(color)).wrap());
                    }
                },
                |ui| {
                    refresh = widgets::refresh_button(ui, !library.list.running());
                    let label = if clone_open {
                        i18n::t("voice.library.hide")
                    } else {
                        i18n::t("voice.library.clone_button")
                    };
                    if ui
                        .add_enabled(!clone_busy, egui::Button::new(label))
                        .clicked()
                    {
                        toggle_clone = true;
                    }
                },
            );
            if toggle_clone {
                if clone_open {
                    self.clone_form.clear();
                } else {
                    self.clone_form.open = true;
                }
            }
        });
        if let Some(id) = use_voice {
            self.draft.tts.voice = id;
            self.commit = true;
        }
        if stop_preview {
            self.previewing_voice = None;
            shared.send(Command::StopReading);
        }
        if let Some(id) = preview_voice {
            self.try_voice = Some(Some(id));
            self.commit = true;
        }
        if refresh {
            self.refresh_voices(ctx, true);
        }
        if let Some(id) = delete {
            self.library.confirm = None;
            let target = self.tts_target();
            let url = self.config.tts.voices_url.clone();
            self.library.delete.spawn(ctx, move || {
                let key = target.key();
                tts::delete_voice(
                    &tts::Library {
                        voices_url: &url,
                        api_key: key.as_deref(),
                    },
                    &id,
                )
                .map(|()| id)
            });
        }
    }

    fn clone_group(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let mut record = false;
        let mut stop = false;
        let mut open = false;
        let mut play_sample = false;
        let mut stop_sample = false;
        let mut create = false;
        let mut clear = false;
        let busy = self.clone_form.busy();
        let volume = self.draft.tts.volume;
        let normalize = self.draft.tts.normalize;
        let target = self.tts_target();
        let form = &mut self.clone_form;
        widgets::group(ui, Some(i18n::t("voice.clone.group")), |rows| {
            rows.row(i18n::t("voice.clone.name"), None, |ui| {
                widgets::text(ui, &mut form.name, false);
            });
            rows.block(|ui| {
                ui.add_enabled_ui(form.sample.is_none() && !busy, |ui| {
                    ui.checkbox(&mut form.consent, i18n::t("voice.clone.consent"));
                });
                ui.label(
                    RichText::new(i18n::t("voice.clone.privacy_note"))
                        .small()
                        .color(theme::muted(ui)),
                );
            });
            let may_record = form.consent && !busy;
            let recording_for = form.recording.as_ref().map(|r| r.since.elapsed());
            let playing_sample = form.preview.running();
            let can_listen = form.sample.as_ref().is_some_and(Sample::is_wav) && !busy;
            let sub = match (&recording_for, &form.sample) {
                (Some(elapsed), _) => i18n::tf(
                    "voice.clone.recording_progress",
                    &[("duration", &clock(elapsed.as_secs_f32())), ("max", "0:30")],
                ),
                (None, Some(sample)) => sample.label.clone(),
                (None, None) => i18n::t("voice.clone.recording_hint").into(),
            };
            rows.row(i18n::t("voice.clone.recording"), Some(&sub), |ui| {
                if recording_for.is_some() {
                    stop = widgets::mic_pill_button(
                        ui,
                        i18n::t("voice.clone.record"),
                        true,
                        true,
                        theme::CONTROL_HEIGHT,
                    )
                    .clicked();
                } else {
                    open = ui
                        .add_enabled_ui(may_record, |ui| {
                            widgets::icon_button_labeled(
                                ui,
                                widgets::Icon::Folder,
                                i18n::t("voice.clone.open_file"),
                            )
                        })
                        .inner
                        .clicked();
                    let label = if form.sample.is_some() {
                        i18n::t("voice.clone.record_again")
                    } else {
                        i18n::t("voice.clone.record")
                    };
                    record = widgets::mic_pill_button(
                        ui,
                        label,
                        may_record,
                        false,
                        theme::CONTROL_HEIGHT,
                    )
                    .clicked();
                    if playing_sample {
                        stop_sample = widgets::icon_button_labeled(
                            ui,
                            widgets::Icon::Stop,
                            i18n::t("common.actions.stop"),
                        )
                        .clicked();
                    } else if can_listen {
                        play_sample = widgets::icon_button_labeled(
                            ui,
                            widgets::Icon::Speaker,
                            i18n::t("voice.clone.listen"),
                        )
                        .on_hover_text(i18n::t("voice.clone.listen_hint"))
                        .clicked();
                    }
                }
            });
            rows.block(|ui| {
                let transcribing = form.transcribe.running();
                let hint = if transcribing {
                    i18n::t("voice.clone.transcript_hint_busy")
                } else {
                    i18n::t("voice.clone.transcript_hint")
                };
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(i18n::t("voice.clone.transcript"))
                            .color(ui.visuals().text_color()),
                    );
                    if transcribing {
                        ui.add(egui::Spinner::new().size(12.0));
                        ui.label(
                            RichText::new(i18n::t("voice.clone.transcribing"))
                                .small()
                                .color(theme::muted(ui)),
                        );
                    }
                });
                ui.add(
                    egui::TextEdit::multiline(&mut form.transcript)
                        .hint_text(hint)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
            });
            let ready = form.sample.is_some()
                && form.consent
                && !form.name.trim().is_empty()
                && !form.transcript.trim().is_empty()
                && !busy;
            rows.row_with(
                false,
                |ui| {
                    if form.create.running() {
                        ui.add(egui::Spinner::new().size(12.0));
                        ui.label(
                            RichText::new(i18n::t("voice.clone.creating")).color(theme::muted(ui)),
                        );
                    } else if let Some(done) = &form.done {
                        ui.label(RichText::new(done).color(theme::OK));
                    }
                },
                |ui| {
                    create = ui
                        .add_enabled(
                            ready,
                            egui::Button::new(i18n::t("voice.clone.create_button")),
                        )
                        .clicked();
                    if (form.sample.is_some() || !form.transcript.is_empty())
                        && ui
                            .add_enabled(!busy, egui::Button::new(i18n::t("common.actions.clear")))
                            .clicked()
                    {
                        clear = true;
                    }
                },
            );
            if let Some(error) = &form.error {
                rows.note(error, true);
            }
        });
        let form = &mut self.clone_form;
        if clear {
            form.clear();
        }
        if stop_sample {
            form.stop_preview();
        }
        if play_sample && let Some(bytes) = form.sample.as_ref().map(|s| s.bytes.clone()) {
            form.stop_preview();
            form.error = None;
            form.preview_cancel = Arc::new(AtomicBool::new(false));
            let cancel = Arc::clone(&form.preview_cancel);
            form.preview.spawn(ctx, move || {
                reader::play_wav_bytes(&bytes, volume, normalize, &cancel)
            });
        }
        if record && form.consent {
            form.replace_sample();
            form.recording = Some(SampleRecording::start(ctx));
        }
        if stop && let Some(recording) = &form.recording {
            let _ = recording.stop.send(());
        }
        if open && form.consent {
            form.replace_sample();
            form.pick.spawn(ctx, || {
                pick::audio_file()?
                    .map(|path| Sample::from_file(&path))
                    .transpose()
            });
        }
        if create && let Some(sample) = &form.sample {
            let url = self.config.tts.voices_url.clone();
            let (name, transcript) = (
                form.name.trim().to_string(),
                form.transcript.trim().to_string(),
            );
            let (bytes, filename, content_type) = (
                sample.bytes.clone(),
                sample.filename.clone(),
                sample.content_type.clone(),
            );
            let consent = form.consent;
            form.error = None;
            form.create.spawn(ctx, move || {
                let key = target.key();
                tts::create_voice(
                    &tts::Library {
                        voices_url: &url,
                        api_key: key.as_deref(),
                    },
                    &tts::NewVoice {
                        name: &name,
                        ref_text: &transcript,
                        consent,
                        filename: &filename,
                        content_type: &content_type,
                        audio: &bytes,
                    },
                )
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cloned(id: &str, name: &str) -> tts::Voice {
        tts::Voice {
            id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn voice_choices_list_presets_then_cloned_voices_by_name() {
        let presets = vec!["alloy".to_string(), "nova".into()];
        let options = voice_options(&presets, &[cloned("voice_1", "Me")], "alloy");
        assert_eq!(
            options,
            [
                ("alloy".to_string(), "alloy".to_string()),
                ("nova".into(), "nova".into()),
                ("voice_1".into(), "Me (cloned)".into()),
            ]
        );
    }

    #[test]
    fn an_unknown_current_voice_stays_choosable() {
        let options = voice_options(&[], &[], "custom");
        assert_eq!(options, [("custom".to_string(), "custom".to_string())]);
        assert!(voice_options(&[], &[], "").is_empty());
    }

    #[test]
    fn speeds_read_as_multiples_and_keep_a_hand_set_value() {
        let options = speed_options(1.0);
        assert!(options.contains(&(1.0, "Normal".to_string())));
        assert!(options.contains(&(0.75, "0.75×".to_string())));
        let custom = speed_options(1.35);
        assert!(
            custom
                .iter()
                .any(|(s, l)| (*s - 1.35).abs() < 0.001 && l == "1.35×")
        );
        assert!(custom.windows(2).all(|w| w[0].0 <= w[1].0), "sorted");
    }

    #[test]
    fn paragraph_pauses_keep_a_hand_set_value() {
        let options = pause_options(300);
        assert!(options.contains(&(0, "None".to_string())));
        assert!(options.contains(&(300, "Natural (0.3 s)".to_string())));
        let custom = pause_options(450);
        assert!(custom.contains(&(450, "450 ms".to_string())));
        assert!(custom.windows(2).all(|w| w[0].0 <= w[1].0), "sorted");
    }

    #[test]
    fn a_short_recording_is_refused_and_a_long_enough_one_is_a_wav() {
        let short = vec![100i16; audio::TARGET_RATE as usize * 2];
        assert!(Sample::recorded(&short).is_err());
        let ok = vec![100i16; audio::TARGET_RATE as usize * 4];
        let sample = Sample::recorded(&ok).unwrap();
        assert_eq!(sample.content_type, "audio/wav");
        assert!(sample.bytes.starts_with(b"RIFF"));
        assert_eq!(sample.label, "Recorded, 0:04");
    }

    #[test]
    fn libraries_are_looked_for_beside_the_model_and_at_the_root() {
        assert_eq!(
            library_candidates("https://gw.example/openai/v1/"),
            [
                "https://gw.example/openai/v1/audio/voices",
                "https://gw.example/v1/audio/voices"
            ]
        );
        assert_eq!(
            library_candidates("http://localhost:8000/v1"),
            ["http://localhost:8000/v1/audio/voices"],
            "the root's /v1 is the same place"
        );
    }

    #[test]
    fn library_presets_come_first_in_their_order() {
        let library = vec!["default".to_string(), "alloy".into()];
        assert_eq!(
            join_presets(&library, vec!["alloy".into(), "kore".into()]),
            ["default", "alloy", "kore"]
        );
        assert_eq!(join_presets(&[], vec!["a".into()]), ["a"]);
    }

    #[test]
    fn the_server_gets_a_neutral_file_name() {
        assert_eq!(upload_name("Grandma's \"birthday\".MP3"), "voice.mp3");
        assert_eq!(upload_name("evil\r\nname.wav"), "voice.wav");
        assert_eq!(upload_name("notes.txt"), "voice");
    }

    #[test]
    fn voices_follow_the_chosen_model() {
        let mut by_model = BTreeMap::new();
        by_model.insert("kokoro".to_string(), vec!["af_bella".to_string()]);
        by_model.insert("piper".to_string(), vec!["amy".to_string()]);
        assert_eq!(presets_for(&by_model, "piper"), ["amy"]);
        assert_eq!(presets_for(&by_model, "unknown"), ["af_bella", "amy"]);
        let cloned = [cloned("voice_9", "Me")];
        assert!(needs_voice("", &["amy".into()], &cloned));
        assert!(
            needs_voice("af_bella", &["amy".into()], &cloned),
            "another model's preset"
        );
        assert!(!needs_voice("amy", &["amy".into()], &cloned));
        assert!(
            !needs_voice("voice_9", &["amy".into()], &cloned),
            "cloned voices stay"
        );
        assert!(
            !needs_voice("custom", &[], &cloned),
            "no list to check against"
        );
    }

    #[test]
    fn nothing_is_transcribed_or_kept_without_consent() {
        let mut form = CloneForm::new();
        assert!(!form.consent, "consent starts unticked");
        form.sample = Some(Sample::recorded(&vec![1i16; 16_000 * 4]).unwrap());
        form.transcript = "old words".into();
        form.replace_sample();
        assert!(form.sample.is_none() && form.transcript.is_empty());
        assert!(
            !form.transcribe.running(),
            "a stale transcription is dropped"
        );
    }

    #[test]
    fn files_are_typed_by_their_extension() {
        assert_eq!(content_type_for("me.MP3"), "audio/mpeg");
        assert_eq!(content_type_for("me.m4a"), "audio/mp4");
        assert_eq!(content_type_for("me.wav"), "audio/wav");
        assert_eq!(content_type_for("noext"), "application/octet-stream");
    }

    #[test]
    fn clearing_the_form_drops_the_recording() {
        let mut form = CloneForm::new();
        form.sample = Some(Sample::recorded(&vec![1i16; 16_000 * 4]).unwrap());
        form.transcript = "words".into();
        form.consent = true;
        form.clear();
        assert!(form.sample.is_none());
        assert!(form.transcript.is_empty());
        assert!(!form.consent, "consent is asked again for the next voice");
    }
}

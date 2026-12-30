//! Usage stats: running totals of what the app did, never any text. They live
//! in `stats.json` in the data directory (user-only), count every finished job
//! whether or not history is on, and Settings can reset them.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::engine::Role;
use crate::history::{Timings, known_name};
use crate::llm::{ReplyKind, Usage};
use crate::private_file;

const FILE_NAME: &str = "stats.json";
/// A comfortable typing speed, for the time-saved estimate.
pub const TYPING_WPM: u64 = 40;

/// Serializes the read-modify-write between job threads and the UI.
static FILE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    /// When counting started (Unix seconds); 0 before the first job.
    pub since: u64,
    pub dictations: u64,
    pub translations: u64,
    pub questions: u64,
    /// Selected-text polish requests completed (including voice-directed edits).
    pub polishes: u64,
    /// Words produced by selected-text polish requests.
    pub polish_words: u64,
    /// Subset of polish requests driven by spoken edit instructions.
    pub voice_edits: u64,
    /// Notes captured into Voice Inbox (voice + typed).
    pub inbox_notes: u64,
    /// Voice Inbox notes captured by speaking.
    pub inbox_voice_notes: u64,
    /// Words saved in Voice Inbox notes.
    pub inbox_words: u64,
    /// Voice Inbox notes marked Done / archived.
    pub inbox_archived: u64,
    /// Requests about pictures: reading, describing, translating, questions.
    pub images: u64,
    /// Distinct pictures worked on (counted on the first finished request per picture).
    pub image_pictures: u64,
    /// Image replies by kind, when the model tagged them.
    pub image_texts: u64,
    pub image_tables: u64,
    pub image_descriptions: u64,
    pub image_answers: u64,
    /// Questions about pictures asked by voice (Ask hotkey).
    pub image_spoken: u64,
    /// Image replies placed on the clipboard automatically.
    pub image_auto_copied: u64,
    /// Time spent in the language model on image requests, over `image_llm_jobs`.
    pub image_ms: u64,
    pub image_llm_jobs: u64,
    pub image_input_tokens: u64,
    pub image_output_tokens: u64,
    /// Total recording length.
    pub audio_ms: u64,
    pub longest_recording_ms: u64,
    /// Size of the recordings sent to the speech-to-text server, as sent.
    pub uploaded_bytes: u64,
    pub transcribe_ms: u64,
    /// Requests that ran speech-to-text (including spoken image questions).
    pub voice_jobs: u64,
    /// Time spent in the language model, over `llm_jobs` requests.
    pub llm_ms: u64,
    pub llm_jobs: u64,
    /// Quickest end of recording to finished text; 0 before the first job.
    pub fastest_ms: u64,
    pub words_spoken: u64,
    /// Words pasted for the user (dictations and translations).
    pub words_written: u64,
    pub dictation_words: u64,
    pub translation_words: u64,
    pub characters_written: u64,
    /// Words polishing removed from dictations: fillers, stutters, false starts.
    pub words_tidied: u64,
    pub answer_words: u64,
    /// Words in what was read from pictures.
    pub image_words: u64,
    /// Texts read aloud, their words, and how long they played.
    pub readings: u64,
    pub read_words: u64,
    pub read_ms: u64,
    /// Audio files rendered and saved from Read aloud, and their total duration.
    pub audio_saved: u64,
    pub audio_saved_ms: u64,
    /// Audio files transcribed from the Transcribe window, and the words in them.
    pub transcriptions: u64,
    pub transcription_words: u64,
    /// General screenshots taken (area and full screen) and saved to disk.
    pub screenshots: u64,
    pub screenshot_areas: u64,
    pub screenshot_full: u64,
    pub screenshots_saved: u64,
    /// Actions executed directly from the Launcher bar (apps, volume, system).
    pub launcher_runs: u64,
    pub launcher_apps_launched: u64,
    pub launcher_apps_switched: u64,
    pub launcher_apps_closed: u64,
    pub launcher_volume_changes: u64,
    pub launcher_system_actions: u64,
    /// Inline `?` AI questions asked right inside the Launcher (counted in `questions`).
    pub launcher_ai_asks: u64,
    /// Voice commands executed via the Voice command hotkey.
    pub voice_commands: u64,
    /// Voice commands matched instantly on-device with zero LLM call.
    pub voice_commands_local: u64,
    /// Voice commands routed by the allowlisted LLM intent router.
    pub voice_commands_llm: u64,
    /// Guarded or clarified voice commands confirmed in the Launcher.
    pub voice_commands_confirmed: u64,
    /// Times the floating shortcuts cheat sheet was opened.
    pub shortcuts_opened: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Most launched/switched apps from Launcher and Voice commands.
    pub launcher_apps: BTreeMap<String, u64>,
    /// Translations per target language (voice and image).
    pub languages: BTreeMap<String, u64>,
    pub stt_models: BTreeMap<String, u64>,
    pub llm_models: BTreeMap<String, u64>,
    pub tts_models: BTreeMap<String, u64>,
}

/// Counts-only category of a completed Launcher or Voice command OS action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LauncherActionKind {
    AppLaunch(String),
    AppSwitch(String),
    AppClose,
    Volume,
    System,
}

/// Counts-only details of one matched Voice command.
pub struct VoiceCommandEvent<'a> {
    pub timings: Timings,
    pub usage: Usage,
    pub stt_model: &'a str,
    pub llm_model: Option<&'a str>,
    pub used_llm: bool,
    pub spoken_words: u64,
    pub uploaded_bytes: u64,
}

/// Counts-only details of one inline `?` AI question answered in the Launcher.
pub struct LauncherAiAsk<'a> {
    pub answer_words: u64,
    pub llm_ms: u64,
    pub usage: Usage,
    pub llm_model: &'a str,
}

/// Counts-only details of one Voice Inbox note capture (voice or typed).
pub struct InboxNoteEvent<'a> {
    pub voice: bool,
    pub note_words: u64,
    pub spoken_words: u64,
    /// Size of the recording that was sent; 0 for a typed note.
    pub uploaded_bytes: u64,
    pub timings: Timings,
    pub usage: Usage,
    pub stt_model: Option<&'a str>,
    pub llm_model: Option<&'a str>,
}

/// Counts-only details about one finished image request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImageInfo {
    /// True on the first finished request for a picture (not a follow-up).
    pub first_turn: bool,
    pub kind: Option<ReplyKind>,
    pub auto_copied: bool,
}

/// One finished reading aloud: counts only.
pub struct Reading<'a> {
    pub words: u64,
    pub played_ms: u64,
    pub model: &'a str,
}

/// One audio file transcribed: counts only.
pub struct Transcription<'a> {
    pub words: u64,
    pub model: &'a str,
}

/// One saved audio file from Read aloud: counts only.
pub struct SavedAudio<'a> {
    pub words: u64,
    pub duration_ms: u64,
    pub model: &'a str,
}

/// One finished job, as the stats see it.
pub struct Job<'a> {
    pub role: Role,
    pub transcript: &'a str,
    pub output: &'a str,
    /// Size of the recording that was sent; 0 without speech.
    pub uploaded_bytes: u64,
    pub timings: Timings,
    pub usage: Usage,
    /// The speech-to-text model, when speech was transcribed.
    pub stt_model: Option<&'a str>,
    /// The language model, when one ran.
    pub llm_model: Option<&'a str>,
    pub target_language: Option<&'a str>,
    pub image: Option<ImageInfo>,
}

fn words(text: &str) -> u64 {
    text.split_whitespace().count() as u64
}

fn bump(map: &mut BTreeMap<String, u64>, key: &str) {
    if let Some(key) = known_name(key) {
        *map.entry(key).or_default() += 1;
    }
}

impl Stats {
    pub fn add(&mut self, job: &Job<'_>, now: u64) {
        if self.since == 0 {
            self.since = now;
        }
        match job.role {
            Role::Dictation => self.dictations += 1,
            Role::Translate => self.translations += 1,
            Role::Ask => self.questions += 1,
            Role::Polish | Role::VoiceEdit => self.polishes += 1,
            Role::Image | Role::ImageFull => self.images += 1,
            // Reading aloud, Voice Inbox, and general screenshots use their own counters.
            Role::InboxCapture
            | Role::Inbox
            | Role::ReadAloud
            | Role::Transcribe
            | Role::ScreenshotArea
            | Role::ScreenshotFull
            | Role::Launcher
            | Role::VoiceCommand
            | Role::Settings
            | Role::Shortcuts
            | Role::SwitchLanguage => {}
        }
        let t = job.timings;
        if let Some(llm_ms) = t.llm_ms {
            self.llm_ms += llm_ms;
            self.llm_jobs += 1;
            if matches!(job.role, Role::Image | Role::ImageFull) {
                self.image_ms += llm_ms;
                self.image_llm_jobs += 1;
            }
        }
        let written = words(job.output);
        // A picture request from a button has no speech: nothing was said or
        // transcribed, and its turnaround is not one from the end of speaking.
        let spoken = if job.stt_model.is_some() {
            self.voice_jobs += 1;
            self.audio_ms += t.audio_ms;
            self.uploaded_bytes += job.uploaded_bytes;
            self.longest_recording_ms = self.longest_recording_ms.max(t.audio_ms);
            self.transcribe_ms += t.transcribe_ms;
            if self.fastest_ms == 0 || t.total_ms < self.fastest_ms {
                self.fastest_ms = t.total_ms.max(1);
            }
            words(job.transcript)
        } else {
            0
        };
        self.words_spoken += spoken;
        match job.role {
            Role::Ask => self.answer_words += written,
            Role::Polish | Role::VoiceEdit => {
                self.polish_words += written;
                if job.role == Role::VoiceEdit {
                    self.voice_edits += 1;
                }
            }
            Role::Image | Role::ImageFull => {
                self.image_words += written;
                self.image_input_tokens += job.usage.input;
                self.image_output_tokens += job.usage.output;
                if job.stt_model.is_some() {
                    self.image_spoken += 1;
                }
                if let Some(info) = job.image {
                    if info.first_turn {
                        self.image_pictures += 1;
                    }
                    if info.auto_copied {
                        self.image_auto_copied += 1;
                    }
                    match info.kind {
                        Some(ReplyKind::Text) => self.image_texts += 1,
                        Some(ReplyKind::Table) => self.image_tables += 1,
                        Some(ReplyKind::Description) => self.image_descriptions += 1,
                        Some(ReplyKind::Answer) => self.image_answers += 1,
                        None => {}
                    }
                }
            }
            Role::InboxCapture
            | Role::Inbox
            | Role::ReadAloud
            | Role::Transcribe
            | Role::ScreenshotArea
            | Role::ScreenshotFull
            | Role::Launcher
            | Role::VoiceCommand
            | Role::Settings
            | Role::Shortcuts
            | Role::SwitchLanguage => {}
            Role::Dictation => {
                self.words_written += written;
                self.dictation_words += written;
                self.characters_written += job.output.chars().count() as u64;
            }
            Role::Translate => {
                self.words_written += written;
                self.translation_words += written;
                self.characters_written += job.output.chars().count() as u64;
            }
        }
        if job.role == Role::Dictation && job.llm_model.is_some() {
            self.words_tidied += spoken.saturating_sub(written);
        }
        self.input_tokens += job.usage.input;
        self.output_tokens += job.usage.output;
        if let Some(language) = job.target_language {
            bump(&mut self.languages, language);
        }
        if let Some(model) = job.stt_model {
            bump(&mut self.stt_models, model);
        }
        if let Some(model) = job.llm_model {
            bump(&mut self.llm_models, model);
        }
    }

    pub fn add_reading(&mut self, reading: &Reading<'_>, now: u64) {
        if self.since == 0 {
            self.since = now;
        }
        self.readings += 1;
        self.read_words += reading.words;
        self.read_ms += reading.played_ms;
        bump(&mut self.tts_models, reading.model);
    }

    pub fn add_saved_audio(&mut self, saved: &SavedAudio<'_>, now: u64) {
        if self.since == 0 {
            self.since = now;
        }
        self.audio_saved += 1;
        self.audio_saved_ms += saved.duration_ms;
        self.read_words += saved.words;
        bump(&mut self.tts_models, saved.model);
    }

    pub fn add_transcription(&mut self, file: &Transcription<'_>, now: u64) {
        if self.since == 0 {
            self.since = now;
        }
        self.transcriptions += 1;
        self.transcription_words += file.words;
        bump(&mut self.stt_models, file.model);
    }

    pub fn add_screenshot(&mut self, full: bool, saved: bool, now: u64) {
        if self.since == 0 {
            self.since = now;
        }
        self.screenshots += 1;
        if full {
            self.screenshot_full += 1;
        } else {
            self.screenshot_areas += 1;
        }
        if saved {
            self.screenshots_saved += 1;
        }
    }

    pub fn add_launcher_action(
        &mut self,
        action: &LauncherActionKind,
        from_voice: bool,
        confirmed: bool,
        now: u64,
    ) {
        if self.since == 0 {
            self.since = now;
        }
        if !from_voice {
            self.launcher_runs += 1;
        } else if confirmed {
            self.voice_commands_confirmed += 1;
        }
        match action {
            LauncherActionKind::AppLaunch(name) => {
                self.launcher_apps_launched += 1;
                bump(&mut self.launcher_apps, name);
            }
            LauncherActionKind::AppSwitch(name) => {
                self.launcher_apps_switched += 1;
                bump(&mut self.launcher_apps, name);
            }
            LauncherActionKind::AppClose => {
                self.launcher_apps_closed += 1;
            }
            LauncherActionKind::Volume => {
                self.launcher_volume_changes += 1;
            }
            LauncherActionKind::System => {
                self.launcher_system_actions += 1;
            }
        }
    }

    pub fn add_voice_command(&mut self, event: &VoiceCommandEvent<'_>, now: u64) {
        if self.since == 0 {
            self.since = now;
        }
        self.voice_commands += 1;
        if event.used_llm {
            self.voice_commands_llm += 1;
        } else {
            self.voice_commands_local += 1;
        }
        let t = event.timings;
        self.voice_jobs += 1;
        self.audio_ms += t.audio_ms;
        self.uploaded_bytes += event.uploaded_bytes;
        self.longest_recording_ms = self.longest_recording_ms.max(t.audio_ms);
        self.transcribe_ms += t.transcribe_ms;
        if self.fastest_ms == 0 || t.total_ms < self.fastest_ms {
            self.fastest_ms = t.total_ms.max(1);
        }
        self.words_spoken += event.spoken_words;
        bump(&mut self.stt_models, event.stt_model);
        if let Some(llm_ms) = t.llm_ms {
            self.llm_ms += llm_ms;
            self.llm_jobs += 1;
        }
        self.input_tokens += event.usage.input;
        self.output_tokens += event.usage.output;
        if let Some(model) = event.llm_model {
            bump(&mut self.llm_models, model);
        }
    }

    pub fn add_launcher_ai_ask(&mut self, ask: &LauncherAiAsk<'_>, now: u64) {
        if self.since == 0 {
            self.since = now;
        }
        self.questions += 1;
        self.launcher_ai_asks += 1;
        self.answer_words += ask.answer_words;
        self.llm_ms += ask.llm_ms;
        self.llm_jobs += 1;
        self.input_tokens += ask.usage.input;
        self.output_tokens += ask.usage.output;
        bump(&mut self.llm_models, ask.llm_model);
    }

    pub fn add_shortcuts_opened(&mut self) {
        self.shortcuts_opened += 1;
    }

    pub fn add_inbox_note(&mut self, event: &InboxNoteEvent<'_>, now: u64) {
        if self.since == 0 {
            self.since = now;
        }
        self.inbox_notes += 1;
        self.inbox_words += event.note_words;
        if event.voice {
            self.inbox_voice_notes += 1;
            self.voice_jobs += 1;
            let t = event.timings;
            self.audio_ms += t.audio_ms;
            self.uploaded_bytes += event.uploaded_bytes;
            self.longest_recording_ms = self.longest_recording_ms.max(t.audio_ms);
            self.transcribe_ms += t.transcribe_ms;
            if t.total_ms > 0 && (self.fastest_ms == 0 || t.total_ms < self.fastest_ms) {
                self.fastest_ms = t.total_ms.max(1);
            }
            self.words_spoken += event.spoken_words;
            if let Some(model) = event.stt_model {
                bump(&mut self.stt_models, model);
            }
        }
        if let Some(llm_ms) = event.timings.llm_ms {
            self.llm_ms += llm_ms;
            self.llm_jobs += 1;
        }
        self.input_tokens += event.usage.input;
        self.output_tokens += event.usage.output;
        if let Some(model) = event.llm_model {
            bump(&mut self.llm_models, model);
        }
    }

    pub fn add_inbox_archived(&mut self) {
        self.inbox_archived += 1;
    }

    pub fn jobs(&self) -> u64 {
        self.dictations
            + self.translations
            + self.questions
            + self.polishes
            + self.inbox_notes
            + self.images
            + self.readings
            + self.audio_saved
            + self.screenshots
            + self.transcriptions
            + self.launcher_runs
            + self.voice_commands
    }

    /// How many distinct features have been used at least once (out of 11).
    pub fn active_features(&self) -> u64 {
        [
            self.dictations > 0,
            self.translations > 0,
            self.questions > 0,
            self.polishes > 0,
            self.inbox_notes > 0,
            self.images > 0,
            self.screenshots > 0,
            self.readings + self.audio_saved > 0,
            self.transcriptions > 0,
            self.launcher_runs + self.launcher_ai_asks > 0,
            self.voice_commands > 0,
        ]
        .into_iter()
        .filter(|&used| used)
        .count() as u64
    }

    /// Share (0..=100) of voice commands handled locally with zero LLM call.
    pub fn local_voice_command_pct(&self) -> Option<u64> {
        let total = self.voice_commands_local + self.voice_commands_llm;
        (total > 0).then(|| (self.voice_commands_local * 100 + total / 2) / total)
    }

    /// Requests that transcribed speech; falls back to legacy voice counts when
    /// reading a stats file written before `voice_jobs` existed.
    pub fn recorded_jobs(&self) -> u64 {
        if self.voice_jobs > 0 {
            self.voice_jobs
        } else {
            self.dictations + self.translations + self.questions
        }
    }

    /// Typing the written words at `TYPING_WPM`, minus the time spent talking.
    pub fn time_saved_ms(&self) -> u64 {
        (self.words_written * 60_000 / TYPING_WPM).saturating_sub(self.audio_ms)
    }

    /// Spoken words per minute of recording.
    pub fn speaking_wpm(&self) -> Option<u64> {
        (self.audio_ms >= 1_000).then(|| self.words_spoken * 60_000 / self.audio_ms)
    }

    /// How many times faster speaking is than `TYPING_WPM`, when faster.
    pub fn typing_speedup(&self) -> Option<f64> {
        self.speaking_wpm()
            .filter(|&wpm| wpm > TYPING_WPM)
            .map(|wpm| wpm as f64 / TYPING_WPM as f64)
    }

    /// Average spoken words per recorded job.
    pub fn avg_words_per_recording(&self) -> Option<u64> {
        let count = self.recorded_jobs();
        (count > 0 && self.words_spoken > 0).then(|| self.words_spoken / count)
    }

    /// How many times faster than real time transcription ran.
    pub fn transcription_speed(&self) -> Option<f64> {
        (self.transcribe_ms > 0).then(|| self.audio_ms as f64 / self.transcribe_ms as f64)
    }

    /// Average language model time for non-image requests, falling back to the
    /// combined average when no image timings were recorded separately.
    pub fn text_llm_avg_ms(&self) -> Option<u64> {
        if self.image_llm_jobs > 0 {
            Self::average_ms(
                self.llm_ms.saturating_sub(self.image_ms),
                self.llm_jobs.saturating_sub(self.image_llm_jobs),
            )
        } else {
            Self::average_ms(self.llm_ms, self.llm_jobs)
        }
    }

    /// Average language model time for image requests.
    pub fn image_llm_avg_ms(&self) -> Option<u64> {
        Self::average_ms(self.image_ms, self.image_llm_jobs)
    }

    /// Listening pace in words per minute of played speech.
    pub fn reading_wpm(&self) -> Option<u64> {
        (self.read_ms >= 1_000 && self.read_words > 0)
            .then(|| self.read_words * 60_000 / self.read_ms)
    }

    pub fn average_ms(total: u64, count: u64) -> Option<u64> {
        (count > 0).then(|| total / count)
    }
}

/// Top `limit` keys by descending count; ties go to the alphabetically first.
pub fn top_entries(map: &BTreeMap<String, u64>, limit: usize) -> Vec<(&str, u64)> {
    let mut entries: Vec<(&str, u64)> = map.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    entries.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    entries.truncate(limit);
    entries
}

/// The most frequent key and its count; ties go to the alphabetically first.
pub fn favorite(map: &BTreeMap<String, u64>) -> Option<(&str, u64)> {
    top_entries(map, 1).into_iter().next()
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    /// The stats file in the app's data directory.
    pub fn open() -> Result<Self, String> {
        let dir = crate::config::data_dir().ok_or("Could not find the home directory")?;
        Ok(Self::at(dir.join(FILE_NAME)))
    }

    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    /// The totals so far; empty when nothing was counted yet.
    pub fn load(&self) -> Result<Stats, String> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        self.read()
    }

    /// Adds a finished job. An unreadable file is left alone (and reported)
    /// rather than overwritten, so a bad read never wipes the totals.
    pub fn record(&self, job: &Job<'_>, now: u64) -> Result<(), String> {
        self.update(|stats| stats.add(job, now))
    }

    pub fn record_reading(&self, reading: &Reading<'_>, now: u64) -> Result<(), String> {
        self.update(|stats| stats.add_reading(reading, now))
    }

    pub fn record_saved_audio(&self, saved: &SavedAudio<'_>, now: u64) -> Result<(), String> {
        self.update(|stats| stats.add_saved_audio(saved, now))
    }

    pub fn record_transcription(&self, file: &Transcription<'_>, now: u64) -> Result<(), String> {
        self.update(|stats| stats.add_transcription(file, now))
    }

    pub fn record_screenshot(&self, full: bool, saved: bool, now: u64) -> Result<(), String> {
        self.update(|stats| stats.add_screenshot(full, saved, now))
    }

    pub fn record_launcher_action(
        &self,
        action: &LauncherActionKind,
        from_voice: bool,
        confirmed: bool,
        now: u64,
    ) -> Result<(), String> {
        self.update(|stats| stats.add_launcher_action(action, from_voice, confirmed, now))
    }

    pub fn record_voice_command(
        &self,
        event: &VoiceCommandEvent<'_>,
        now: u64,
    ) -> Result<(), String> {
        self.update(|stats| stats.add_voice_command(event, now))
    }

    pub fn record_launcher_ai_ask(&self, ask: &LauncherAiAsk<'_>, now: u64) -> Result<(), String> {
        self.update(|stats| stats.add_launcher_ai_ask(ask, now))
    }

    pub fn record_shortcuts_opened(&self) -> Result<(), String> {
        self.update(|stats| stats.add_shortcuts_opened())
    }

    pub fn record_inbox_note(&self, event: &InboxNoteEvent<'_>, now: u64) -> Result<(), String> {
        self.update(|stats| stats.add_inbox_note(event, now))
    }

    pub fn record_inbox_archived(&self) -> Result<(), String> {
        self.update(|stats| stats.add_inbox_archived())
    }

    fn update(&self, change: impl FnOnce(&mut Stats)) -> Result<(), String> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut stats = self.read()?;
        change(&mut stats);
        let json = serde_json::to_vec(&stats).map_err(|e| e.to_string())?;
        private_file::write_atomically(&self.path, &json, "the stats")
    }

    pub fn reset(&self) -> Result<(), String> {
        let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Could not reset the stats: {e}")),
        }
    }

    fn read(&self) -> Result<Stats, String> {
        match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| "The stats file is damaged; Reset starts it over".to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Stats::default()),
            Err(e) => Err(format!("Could not read the stats: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timings(audio_ms: u64, llm_ms: Option<u64>, total_ms: u64) -> Timings {
        Timings {
            audio_ms,
            transcribe_ms: 500,
            llm_ms,
            total_ms,
        }
    }

    fn dictation<'a>(transcript: &'a str, output: &'a str, polished: bool) -> Job<'a> {
        Job {
            role: Role::Dictation,
            transcript,
            output,
            uploaded_bytes: 192_044,
            timings: timings(6_000, polished.then_some(700), 1_200),
            usage: Usage {
                input: 300,
                output: 20,
            },
            stt_model: Some("whisper"),
            llm_model: polished.then_some("qwen"),
            target_language: None,
            image: None,
        }
    }

    #[test]
    fn every_kind_of_recording_adds_to_the_size_sent() {
        let mut stats: Stats = serde_json::from_str(r#"{"dictations": 3}"#).unwrap();
        assert_eq!(stats.uploaded_bytes, 0, "older files have no size");
        stats.add(&dictation("hello", "Hello.", false), 1);
        stats.add_voice_command(
            &VoiceCommandEvent {
                timings: timings(1_200, None, 1_500),
                usage: Usage::default(),
                stt_model: "whisper",
                llm_model: None,
                used_llm: false,
                spoken_words: 2,
                uploaded_bytes: 1_000,
            },
            2,
        );
        stats.add_inbox_note(
            &InboxNoteEvent {
                voice: true,
                note_words: 2,
                spoken_words: 2,
                uploaded_bytes: 500,
                timings: timings(1_000, None, 1_100),
                usage: Usage::default(),
                stt_model: Some("whisper"),
                llm_model: None,
            },
            3,
        );
        assert_eq!(stats.uploaded_bytes, 192_044 + 1_000 + 500);
    }

    #[test]
    fn jobs_add_up() {
        let mut stats = Stats::default();
        stats.add(
            &dictation("um so I I think we ship", "I think we ship.", true),
            100,
        );
        stats.add(
            &Job {
                role: Role::Translate,
                target_language: Some("German"),
                timings: timings(2_000, Some(400), 900),
                ..dictation("good morning", "Guten Morgen.", true)
            },
            200,
        );
        stats.add(
            &Job {
                role: Role::Ask,
                ..dictation("what is rust", "A programming language.", true)
            },
            300,
        );

        assert_eq!(stats.since, 100, "counting starts at the first job");
        assert_eq!(
            (stats.dictations, stats.translations, stats.questions),
            (1, 1, 1)
        );
        assert_eq!(stats.jobs(), 3);
        assert_eq!(stats.voice_jobs, 3);
        assert_eq!(stats.active_features(), 3);
        assert_eq!(stats.audio_ms, 14_000);
        assert_eq!(stats.uploaded_bytes, 3 * 192_044);
        assert_eq!(stats.longest_recording_ms, 6_000);
        assert_eq!(stats.fastest_ms, 900);
        assert_eq!(stats.words_spoken, 7 + 2 + 3);
        assert_eq!(stats.words_written, 4 + 2, "answers are not pasted text");
        assert_eq!((stats.dictation_words, stats.translation_words), (4, 2));
        assert_eq!(stats.answer_words, 3);
        assert_eq!(stats.words_tidied, 3);
        assert_eq!((stats.input_tokens, stats.output_tokens), (900, 60));
        assert_eq!((stats.llm_jobs, stats.llm_ms), (3, 700 + 400 + 700));
        assert_eq!(favorite(&stats.languages), Some(("German", 1)));
        assert_eq!(favorite(&stats.stt_models), Some(("whisper", 3)));
        assert_eq!(favorite(&stats.llm_models), Some(("qwen", 3)));
    }

    #[test]
    fn image_requests_track_pictures_kinds_timings_tokens_and_speech() {
        let mut stats = Stats::default();
        stats.add(&dictation("hello there", "Hello there.", true), 1);
        let read = Job {
            role: Role::Image,
            stt_model: None,
            uploaded_bytes: 0,
            timings: Timings {
                audio_ms: 0,
                transcribe_ms: 0,
                llm_ms: Some(2_000),
                total_ms: 2_100,
            },
            usage: Usage {
                input: 1_800,
                output: 40,
            },
            image: Some(ImageInfo {
                first_turn: true,
                kind: Some(ReplyKind::Table),
                auto_copied: true,
            }),
            ..dictation("Read the image", "Invoice total 1240.50 due Friday", true)
        };
        stats.add(&read, 2);
        assert_eq!(
            (stats.images, stats.image_pictures, stats.jobs()),
            (1, 1, 2)
        );
        assert_eq!(stats.image_tables, 1);
        assert_eq!(stats.image_auto_copied, 1);
        assert_eq!(stats.image_spoken, 0);
        assert_eq!(stats.image_words, 5);
        assert_eq!((stats.image_ms, stats.image_llm_jobs), (2_000, 1));
        assert_eq!(
            (stats.image_input_tokens, stats.image_output_tokens),
            (1_800, 40)
        );
        assert_eq!(stats.text_llm_avg_ms(), Some(700));
        assert_eq!(stats.image_llm_avg_ms(), Some(2_000));
        assert_eq!(stats.words_spoken, 2, "a button press says nothing");
        assert_eq!(stats.words_written, 2, "read text is not pasted text");
        assert_eq!(stats.fastest_ms, 1_200, "no turnaround from speech");
        assert_eq!(stats.audio_ms, 6_000);
        assert_eq!(favorite(&stats.stt_models), Some(("whisper", 1)));

        // Follow-up spoken question on the same picture: does not add another picture.
        let spoken = Job {
            role: Role::Image,
            timings: timings(3_000, Some(1_000), 1_600),
            usage: Usage {
                input: 1_900,
                output: 15,
            },
            image: Some(ImageInfo {
                first_turn: false,
                kind: Some(ReplyKind::Answer),
                auto_copied: false,
            }),
            ..dictation("what is the total", "1240.50", true)
        };
        stats.add(&spoken, 3);
        assert_eq!((stats.images, stats.image_pictures), (2, 1));
        assert_eq!((stats.image_answers, stats.image_spoken), (1, 1));
        assert_eq!(stats.image_llm_avg_ms(), Some(1_500));
        assert_eq!(stats.text_llm_avg_ms(), Some(700));
        assert_eq!(stats.words_spoken, 2 + 4);
        assert_eq!(stats.voice_jobs, 2);
        assert_eq!(favorite(&stats.stt_models), Some(("whisper", 2)));

        // Image translation counts its target language and text kind.
        let translated = Job {
            role: Role::Image,
            stt_model: None,
            uploaded_bytes: 0,
            target_language: Some("Spanish"),
            timings: Timings {
                audio_ms: 0,
                transcribe_ms: 0,
                llm_ms: Some(1_500),
                total_ms: 1_550,
            },
            image: Some(ImageInfo {
                first_turn: false,
                kind: Some(ReplyKind::Text),
                auto_copied: true,
            }),
            ..dictation("Translate into Spanish", "Total de factura", true)
        };
        stats.add(&translated, 4);
        assert_eq!(stats.image_texts, 1);
        assert_eq!(stats.image_auto_copied, 2);
        assert_eq!(favorite(&stats.languages), Some(("Spanish", 1)));
    }

    #[test]
    fn raw_dictation_tidies_nothing_and_names_no_language_model() {
        let mut stats = Stats::default();
        stats.add(&dictation("um um hello", "um um hello", false), 1);
        assert_eq!(stats.words_tidied, 0);
        assert!(stats.llm_models.is_empty());
        assert_eq!(stats.llm_ms, 0);
    }

    #[test]
    fn derived_numbers() {
        let mut stats = Stats::default();
        assert_eq!(stats.time_saved_ms(), 0);
        assert_eq!(stats.speaking_wpm(), None);
        assert_eq!(stats.typing_speedup(), None);
        assert_eq!(stats.reading_wpm(), None);
        assert_eq!(stats.transcription_speed(), None);
        assert_eq!(stats.text_llm_avg_ms(), None);
        assert_eq!(stats.image_llm_avg_ms(), None);
        assert_eq!(stats.avg_words_per_recording(), None);
        assert_eq!(Stats::average_ms(10, 0), None);
        // 80 words typed at 40 wpm take 2 minutes; speaking them took 30 s.
        stats.dictations = 2;
        stats.words_written = 80;
        stats.words_spoken = 80;
        stats.audio_ms = 30_000;
        stats.transcribe_ms = 1_000;
        stats.read_words = 150;
        stats.read_ms = 60_000;
        assert_eq!(stats.time_saved_ms(), 90_000);
        assert_eq!(stats.speaking_wpm(), Some(160));
        assert_eq!(stats.typing_speedup(), Some(4.0));
        assert_eq!(stats.reading_wpm(), Some(150));
        assert_eq!(stats.transcription_speed(), Some(30.0));
        assert_eq!(stats.avg_words_per_recording(), Some(40));
    }

    #[test]
    fn top_entries_rank_descending_and_break_ties_alphabetically() {
        let map = BTreeMap::from([
            ("b".to_string(), 2),
            ("a".to_string(), 2),
            ("c".to_string(), 1),
            ("d".to_string(), 5),
        ]);
        assert_eq!(favorite(&map), Some(("d", 5)));
        assert_eq!(top_entries(&map, 3), vec![("d", 5), ("a", 2), ("b", 2)]);
        assert_eq!(favorite(&BTreeMap::new()), None);
        assert!(top_entries(&BTreeMap::new(), 3).is_empty());
    }

    #[test]
    fn legacy_stats_json_loads_with_zero_defaults() {
        let legacy = r#"{"since":10,"dictations":5,"images":2,"llm_ms":1000,"llm_jobs":5,"words_spoken":100}"#;
        let stats: Stats = serde_json::from_str(legacy).unwrap();
        assert_eq!(
            (stats.dictations, stats.images, stats.image_pictures),
            (5, 2, 0)
        );
        assert_eq!(
            stats.recorded_jobs(),
            5,
            "falls back when voice_jobs is absent"
        );
        assert_eq!(stats.text_llm_avg_ms(), Some(200));
        assert_eq!(stats.image_llm_avg_ms(), None);
    }

    #[test]
    fn store_records_keeps_damaged_files_and_resets() {
        let dir = std::env::temp_dir().join(format!("mab-stats-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = Store::at(dir.join(FILE_NAME));
        assert_eq!(store.load().unwrap(), Stats::default());

        store.record(&dictation("a b", "a b", false), 5).unwrap();
        store.record(&dictation("c", "c", false), 6).unwrap();
        let stats = store.load().unwrap();
        assert_eq!((stats.dictations, stats.since), (2, 5));
        let on_disk = fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        assert!(!on_disk.contains("a b"), "never any text: {on_disk}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join(FILE_NAME))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        fs::write(dir.join(FILE_NAME), "not json").unwrap();
        assert!(store.load().is_err());
        assert!(store.record(&dictation("x", "x", false), 7).is_err());
        assert_eq!(fs::read_to_string(dir.join(FILE_NAME)).unwrap(), "not json");

        store.reset().unwrap();
        assert_eq!(store.load().unwrap(), Stats::default());
        store.reset().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn readings_and_saved_audio_count_words_time_and_model_but_no_text() {
        let mut stats = Stats::default();
        let reading = Reading {
            words: 12,
            played_ms: 4_500,
            model: "voice-model",
        };
        stats.add_reading(&reading, 9);
        stats.add_reading(&reading, 10);
        stats.add_saved_audio(
            &SavedAudio {
                words: 30,
                duration_ms: 12_000,
                model: "voice-model",
            },
            11,
        );
        assert_eq!(stats.since, 9);
        assert_eq!(
            (stats.readings, stats.read_words, stats.read_ms),
            (2, 54, 9_000)
        );
        assert_eq!((stats.audio_saved, stats.audio_saved_ms), (1, 12_000));
        assert_eq!(favorite(&stats.tts_models), Some(("voice-model", 3)));
        assert_eq!(stats.jobs(), 3);
        assert_eq!(stats.active_features(), 1);
        assert_eq!(
            stats.words_written, 0,
            "reading aloud writes nothing for you"
        );
    }

    #[test]
    fn transcribed_files_count_words_and_model_but_no_text() {
        let mut stats = Stats::default();
        let file = Transcription {
            words: 40,
            model: "whisper",
        };
        stats.add_transcription(&file, 5);
        stats.add_transcription(&file, 6);
        assert_eq!(stats.since, 5);
        assert_eq!((stats.transcriptions, stats.transcription_words), (2, 80));
        assert_eq!(favorite(&stats.stt_models), Some(("whisper", 2)));
        assert_eq!(stats.jobs(), 2);
        assert_eq!(stats.active_features(), 1);
        assert_eq!(stats.words_written, 0);
        let old: Stats = serde_json::from_str(r#"{"since":10,"dictations":5}"#).unwrap();
        assert_eq!(old.transcriptions, 0);
        assert_eq!(old.launcher_runs, 0);
        assert_eq!(old.voice_commands, 0);
    }

    #[test]
    fn launcher_voice_commands_and_inline_ai_track_counts_without_double_counting() {
        let mut stats = Stats::default();
        stats.add_launcher_action(
            &LauncherActionKind::AppLaunch("Firefox".into()),
            false,
            false,
            10,
        );
        stats.add_launcher_action(&LauncherActionKind::Volume, false, false, 11);
        stats.add_voice_command(
            &VoiceCommandEvent {
                timings: timings(1_200, None, 1_500),
                usage: Usage::default(),
                stt_model: "whisper",
                llm_model: None,
                used_llm: false,
                spoken_words: 2,
                uploaded_bytes: 38_444,
            },
            12,
        );
        stats.add_launcher_action(
            &LauncherActionKind::AppLaunch("Firefox".into()),
            true,
            false,
            12,
        );
        stats.add_voice_command(
            &VoiceCommandEvent {
                timings: timings(2_000, Some(400), 2_600),
                usage: Usage {
                    input: 200,
                    output: 20,
                },
                stt_model: "whisper",
                llm_model: Some("qwen"),
                used_llm: true,
                spoken_words: 5,
                uploaded_bytes: 64_044,
            },
            13,
        );
        stats.add_launcher_action(&LauncherActionKind::System, true, true, 13);
        stats.add_launcher_ai_ask(
            &LauncherAiAsk {
                answer_words: 25,
                llm_ms: 500,
                usage: Usage {
                    input: 80,
                    output: 40,
                },
                llm_model: "qwen",
            },
            14,
        );
        stats.add_shortcuts_opened();

        assert_eq!(stats.launcher_runs, 2);
        assert_eq!(stats.voice_commands, 2);
        assert_eq!(stats.voice_commands_local, 1);
        assert_eq!(stats.voice_commands_llm, 1);
        assert_eq!(stats.voice_commands_confirmed, 1);
        assert_eq!(stats.local_voice_command_pct(), Some(50));
        assert_eq!(stats.launcher_apps_launched, 2);
        assert_eq!(stats.launcher_volume_changes, 1);
        assert_eq!(stats.launcher_system_actions, 1);
        assert_eq!(stats.questions, 1);
        assert_eq!(stats.launcher_ai_asks, 1);
        assert_eq!(stats.shortcuts_opened, 1);
        assert_eq!(favorite(&stats.launcher_apps), Some(("Firefox", 2)));
        // 2 launcher_runs + 2 voice_commands + 1 question (not double-counted) = 5.
        assert_eq!(stats.jobs(), 5);
        assert_eq!(stats.active_features(), 3);
    }
}

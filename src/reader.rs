//! Reading text aloud: the text is split into pieces, each piece is rendered by
//! the voice model while the one before it plays, so speech starts after the
//! first short piece instead of after the whole text. One request runs at a
//! time, because the server renders one at a time. Rendered pieces are cached
//! in memory so skipping back is instant. Audio stays in memory.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::playback::{self, Clip, Player};
use crate::secrets::{self, Account};
use crate::speech_text::{self, Piece};
use crate::tts;

const POLL: Duration = Duration::from_millis(30);
/// The next piece is queued while less than this much audio waits to play,
/// so a long text never sits in memory as audio, while a server slower than
/// real time is kept busy.
const LEAD: Duration = Duration::from_secs(60);
/// Maximum cached f32 samples kept for instant Previous-part jumps (~32 MB).
const MAX_CACHED_SAMPLES: usize = 8 * 1024 * 1024;
/// The longest audio "Save audio…" renders into one file.
const MAX_SAVED_SECONDS: u64 = 3 * 3600;
/// Queued audio that has not moved for this long means the device stalled.
const STALLED: Duration = Duration::from_secs(5);
const SPEAKERS_FAILED: &str = "The speakers stopped working; reading stopped";

/// Notices output that stopped draining, so a reading never waits forever.
struct Watchdog {
    remaining: f32,
    since: Instant,
}

impl Watchdog {
    fn new() -> Self {
        Self {
            remaining: 0.0,
            since: Instant::now(),
        }
    }

    /// False once `remaining` (queued seconds) has been stuck above zero too long
    /// while not paused.
    fn healthy(&mut self, remaining: f32, paused: bool, now: Instant) -> bool {
        // Paused playback intentionally stops draining; any change counts as progress.
        if paused || remaining <= 0.0 || remaining != self.remaining {
            self.since = now;
        }
        self.remaining = remaining;
        now.duration_since(self.since) < STALLED
    }
}

/// Direction for jumping between speech parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seek {
    Prev,
    Next,
}

/// Live controls shared between the engine and a running reading thread.
pub struct ReadControl {
    pub cancel: AtomicBool,
    pub paused: AtomicBool,
    gain: AtomicU32,
    seek: Mutex<Option<Seek>>,
}

impl ReadControl {
    pub fn new(volume: f32) -> Arc<Self> {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, playback::MAX_GAIN)
        } else {
            1.0
        };
        Arc::new(Self {
            cancel: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            gain: AtomicU32::new(clamped.to_bits()),
            seek: Mutex::new(None),
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn toggle_paused(&self) -> bool {
        let next = !self.paused.load(Ordering::Relaxed);
        self.paused.store(next, Ordering::Relaxed);
        next
    }

    pub fn set_gain(&self, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, playback::MAX_GAIN)
        } else {
            1.0
        };
        self.gain.store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    pub fn request_seek(&self, seek: Seek) {
        let mut guard = self
            .seek
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(seek);
    }

    fn take_seek(&self) -> Option<Seek> {
        self.seek
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

/// The keychain account the voice model's key lives in.
pub fn key_account(config: &Config) -> Account {
    if config.tts.same_server {
        Account::Stt
    } else {
        Account::Tts
    }
}

/// The voice model's stored key. Reads the keychain, so call it off the UI thread.
pub fn stored_key(config: &Config) -> Option<String> {
    secrets::get(key_account(config)).ok().flatten()
}

/// Everything a reading needs, owned so worker threads can take it.
#[derive(Debug, Clone, PartialEq)]
pub struct Voice {
    pub base_url: String,
    pub model: String,
    pub voice: String,
    pub speed: f32,
    pub volume: f32,
    pub normalize: bool,
    pub pause_ms: u32,
    pub clean_text: bool,
    pub api_key: Option<String>,
}

impl Voice {
    /// The voice from the settings; an error says what is missing.
    pub fn from_config(config: &Config, api_key: Option<String>) -> Result<Self, String> {
        Self::from_config_with_voice(config, None, api_key)
    }

    /// Like [`Voice::from_config`], optionally overriding the voice id/preset
    /// (for one-click previews in Cloned voices).
    pub fn from_config_with_voice(
        config: &Config,
        voice_override: Option<String>,
        api_key: Option<String>,
    ) -> Result<Self, String> {
        let tts = &config.tts;
        if tts.model.is_empty() {
            return Err(
                "Read aloud needs a voice model: choose one under Models in Settings".into(),
            );
        }
        let voice = voice_override.unwrap_or_else(|| tts.voice.clone());
        if voice.is_empty() {
            return Err("Read aloud needs a voice: choose one in Settings, Read aloud".into());
        }
        Ok(Self {
            base_url: config.tts_base_url().to_string(),
            model: tts.model.clone(),
            voice,
            speed: tts.speed,
            volume: tts.volume,
            normalize: tts.normalize,
            pause_ms: tts.pause_ms,
            clean_text: tts.clean_text,
            api_key,
        })
    }

    fn render(&self, text: &str, cancel: &AtomicBool) -> Result<Clip, String> {
        let server = tts::Server {
            base_url: &self.base_url,
            model: &self.model,
            api_key: self.api_key.as_deref(),
        };
        let request = tts::SpeakRequest {
            text,
            voice: &self.voice,
            speed: self.speed,
        };
        let mut clip = playback::decode_wav(&tts::speak(&server, &request, cancel)?)?;
        if self.normalize {
            playback::normalize_clip(&mut clip);
        }
        Ok(clip)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// The piece playing or awaited, counting from 1.
    pub part: usize,
    pub parts: usize,
    /// Nothing is playing: the voice model is still rendering this piece.
    pub waiting: bool,
    pub paused: bool,
}

/// What a finished (or stopped) reading did, for the stats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub words: u64,
    pub played_ms: u64,
}

/// The part playing once `played` seconds have played, from the cumulative
/// end times of the queued parts; `None` when everything queued has played.
fn playing_part(ends: &[(usize, f32)], played: f32) -> Option<usize> {
    ends.iter()
        .find(|(_, end)| *end > played + 0.01)
        .map(|(part, _)| *part)
}

/// Target 0-based part index for a Prev/Next jump; `None` when already at the end.
fn seek_target(current: usize, parts: usize, seek: Seek) -> Option<usize> {
    if parts == 0 {
        return None;
    }
    match seek {
        Seek::Prev => Some(current.saturating_sub(1)),
        Seek::Next => (current + 1 < parts).then_some(current + 1),
    }
}

struct RenderHub {
    clips: Vec<Option<Clip>>,
    want: usize,
    error: Option<(usize, String)>,
    exited: bool,
}

impl RenderHub {
    fn new(parts: usize) -> Self {
        Self {
            clips: vec![None; parts],
            want: 0,
            error: None,
            exited: false,
        }
    }

    fn next_to_render(&self) -> Option<usize> {
        let end = (self.want + 2).min(self.clips.len());
        (self.want..end).find(|&i| {
            self.clips[i].is_none() && self.error.as_ref().is_none_or(|(err_i, _)| *err_i != i)
        })
    }

    fn store(&mut self, index: usize, clip: Clip) {
        self.clips[index] = Some(clip);
        self.evict_if_over_budget(index);
    }

    fn evict_if_over_budget(&mut self, keep: usize) {
        let mut total: usize = self
            .clips
            .iter()
            .filter_map(|c| c.as_ref().map(|clip| clip.samples.len()))
            .sum();
        while total > MAX_CACHED_SAMPLES {
            // Drop the cached clip furthest from the current playhead.
            let Some(victim) = self
                .clips
                .iter()
                .enumerate()
                .filter(|(i, c)| c.is_some() && *i != keep && *i != self.want)
                .max_by_key(|(i, _)| i.abs_diff(self.want))
                .map(|(i, _)| i)
            else {
                break;
            };
            if let Some(removed) = self.clips[victim].take() {
                total = total.saturating_sub(removed.samples.len());
            }
        }
    }
}

fn lock_hub(hub: &Mutex<RenderHub>) -> std::sync::MutexGuard<'_, RenderHub> {
    hub.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Reads `text` aloud and returns once it has played, `control.cancel` is set,
/// or a piece fails. Blocks: run it on a worker thread, which also owns the
/// audio output. `progress` hears every change of the part playing, awaited,
/// or paused.
///
/// The renderer works ahead of the player by at most one finished piece
/// waiting to be queued, caches rendered pieces for instant Previous-part
/// jumps, and queues pieces only while less than `LEAD` of audio is waiting.
pub fn read(
    text: &str,
    voice: &Voice,
    control: &Arc<ReadControl>,
    mut progress: impl FnMut(Progress),
) -> Result<Summary, String> {
    let pieces = speech_text::split_pieces(text, voice.clean_text);
    if pieces.is_empty() {
        return Err("There is no text to read".into());
    }
    let parts = pieces.len();
    let player = Player::open()?;
    player.set_gain(control.gain());
    let hub = Arc::new((Mutex::new(RenderHub::new(parts)), Condvar::new()));
    spawn_renderer(
        pieces.clone(),
        voice.clone(),
        Arc::clone(&hub),
        Arc::clone(control),
    )?;

    let mut played_before_seek = 0.0f32;
    let mut queued = 0.0f32;
    let mut ends: Vec<(usize, f32)> = Vec::new();
    let mut next = 0usize;
    let mut watchdog = Watchdog::new();
    let mut counted = vec![false; parts];
    let mut words = 0u64;
    let mut render_error = None;
    let mut device_error = false;
    let mut last = None;

    while !control.is_cancelled() {
        player.set_gain(control.gain());
        let paused = control.is_paused();
        player.set_paused(paused);

        let remaining = player.remaining_seconds();
        if player.failed() || !watchdog.healthy(remaining, paused, Instant::now()) {
            device_error = true;
            break;
        }

        if let Some(seek) = control.take_seek() {
            let current = playing_part(&ends, queued - remaining)
                .map_or(next.min(parts.saturating_sub(1)), |p| p.saturating_sub(1));
            if let Some(target) = seek_target(current, parts, seek) {
                played_before_seek += (queued - remaining).max(0.0);
                player.stop();
                queued = 0.0;
                ends.clear();
                next = target;
                render_error = None;
                let (lock, cvar) = &*hub;
                {
                    let mut state = lock_hub(lock);
                    state.want = target;
                    if state.error.as_ref().is_some_and(|(idx, _)| *idx >= target) {
                        state.error = None;
                    }
                }
                cvar.notify_all();
                continue;
            }
        }

        let shown = match playing_part(&ends, queued - remaining) {
            Some(part) => Progress {
                part,
                parts,
                waiting: false,
                paused,
            },
            None => Progress {
                part: (next + 1).min(parts),
                parts,
                waiting: true,
                paused,
            },
        };
        if last != Some(shown) {
            last = Some(shown);
            progress(shown);
        }
        if next == parts {
            if !paused && player.is_idle() {
                break;
            }
            thread::sleep(POLL);
            continue;
        }
        if remaining > LEAD.as_secs_f32() {
            thread::sleep(POLL);
            continue;
        }

        let fetched = {
            let (lock, cvar) = &*hub;
            let mut state = lock_hub(lock);
            if state.want != next {
                state.want = next;
                cvar.notify_all();
            }
            if let Some(clip) = state.clips[next].clone() {
                Some(Ok(clip))
            } else if let Some((err_idx, msg)) = &state.error
                && *err_idx == next
            {
                Some(Err(msg.clone()))
            } else if state.exited {
                Some(Err("Reading stopped unexpectedly".into()))
            } else {
                None
            }
        };

        match fetched {
            Some(Ok(clip)) => {
                if pieces[next].paragraph_break && !ends.is_empty() && voice.pause_ms > 0 {
                    player.play_silence(voice.pause_ms);
                    queued += voice.pause_ms as f32 / 1000.0;
                }
                queued += clip.seconds();
                ends.push((next + 1, queued));
                if !counted[next] {
                    counted[next] = true;
                    words += speech_text::word_count(&pieces[next].text) as u64;
                }
                player.play(&clip);
                next += 1;
                let (lock, cvar) = &*hub;
                lock_hub(lock).want = next;
                cvar.notify_all();
            }
            Some(Err(e)) => {
                if !control.is_cancelled() {
                    render_error = Some(e);
                }
                break;
            }
            None => thread::sleep(POLL),
        }
    }

    // A piece that failed lets the ones before it finish their sentence.
    while render_error.is_some() && !control.is_cancelled() && !player.is_idle() {
        player.set_gain(control.gain());
        let paused = control.is_paused();
        player.set_paused(paused);
        if player.failed() || !watchdog.healthy(player.remaining_seconds(), paused, Instant::now())
        {
            break;
        }
        thread::sleep(POLL);
    }
    let played = played_before_seek + (queued - player.remaining_seconds()).max(0.0);
    player.stop();
    control.cancel();
    hub.1.notify_all();
    if device_error {
        return Err(SPEAKERS_FAILED.into());
    }
    match render_error {
        Some(e) => Err(e),
        None => Ok(Summary {
            words,
            played_ms: (played * 1000.0) as u64,
        }),
    }
}

/// Renders pieces in order on its own thread, one request at a time and at most
/// one finished piece ahead of `hub.want`.
fn spawn_renderer(
    pieces: Vec<Piece>,
    voice: Voice,
    hub: Arc<(Mutex<RenderHub>, Condvar)>,
    control: Arc<ReadControl>,
) -> Result<(), String> {
    thread::Builder::new()
        .name("read-aloud".into())
        .spawn(move || {
            let (lock, cvar) = &*hub;
            loop {
                if control.is_cancelled() {
                    break;
                }
                let next_idx = {
                    let mut state = lock_hub(lock);
                    loop {
                        if control.is_cancelled() {
                            state.exited = true;
                            return;
                        }
                        if let Some(idx) = state.next_to_render() {
                            break idx;
                        }
                        let (guard, _) = cvar
                            .wait_timeout(state, POLL)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state = guard;
                    }
                };
                let result = voice.render(&pieces[next_idx].text, &control.cancel);
                let mut state = lock_hub(lock);
                match result {
                    Ok(clip) => state.store(next_idx, clip),
                    Err(e) => {
                        if !control.is_cancelled() {
                            state.error = Some((next_idx, e));
                        }
                    }
                }
            }
            lock_hub(lock).exited = true;
        })
        .map(|_| ())
        .map_err(|e| format!("Could not start reading: {e}"))
}

/// Plays a WAV buffer directly on the speakers (used to preview recorded voice
/// cloning samples). Blocks until finished, failed, or cancelled.
pub fn play_wav_bytes(
    bytes: &[u8],
    volume: f32,
    normalize: bool,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut clip = playback::decode_wav(bytes)?;
    if normalize {
        playback::normalize_clip(&mut clip);
    }
    let player = Player::open()?;
    player.set_gain(volume);
    player.play(&clip);
    let mut watchdog = Watchdog::new();
    while !cancel.load(Ordering::Relaxed) && !player.is_idle() {
        if player.failed() || !watchdog.healthy(player.remaining_seconds(), false, Instant::now()) {
            player.stop();
            return Err(SPEAKERS_FAILED.into());
        }
        thread::sleep(POLL);
    }
    player.stop();
    Ok(())
}

// Reuse(audio, speech): render a whole text with the configured voice into one clip
/// Renders the whole text into one clip, for saving. Applies normalization,
/// paragraph pauses, and volume gain to match live playback. Blocks.
pub fn render_all(text: &str, voice: &Voice, cancel: &AtomicBool) -> Result<Clip, String> {
    let pieces = speech_text::split_pieces(text, voice.clean_text);
    if pieces.is_empty() {
        return Err("There is no text to read".into());
    }
    let mut whole: Option<Clip> = None;
    for piece in &pieces {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let clip = voice.render(&piece.text, cancel)?;
        let rate = whole.as_ref().map_or(clip.sample_rate, |w| w.sample_rate);
        let pause_samples = if whole.is_some() && piece.paragraph_break && voice.pause_ms > 0 {
            u64::from(rate) * u64::from(voice.pause_ms) / 1000
        } else {
            0
        };
        let total = whole.as_ref().map_or(0, |w| w.samples.len()) as u64
            + pause_samples
            + (clip.seconds() as f64 * f64::from(rate)) as u64;
        if total > MAX_SAVED_SECONDS * u64::from(rate) {
            return Err("The text is too long to save as one file (over 3 hours of audio)".into());
        }
        match &mut whole {
            None => whole = Some(clip),
            Some(whole) => {
                if pause_samples > 0 {
                    whole
                        .samples
                        .extend(std::iter::repeat_n(0.0f32, pause_samples as usize));
                }
                whole.samples.extend(playback::resample(
                    &clip.samples,
                    clip.sample_rate,
                    whole.sample_rate,
                ));
            }
        }
    }
    let mut clip = whole.ok_or_else(|| "There is no text to read".to_string())?;
    playback::apply_gain(&mut clip, voice.volume);
    Ok(clip)
}

/// A clip as a 16-bit WAV file.
pub fn to_wav(clip: &Clip) -> Vec<u8> {
    let samples: Vec<i16> = clip
        .samples
        .iter()
        .map(|s| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16)
        .collect();
    crate::audio::encode_wav(&samples, clip.sample_rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured() -> Config {
        let mut config = Config::default();
        config.tts.model = "voice-model".into();
        config.tts.voice = "calm".into();
        config.tts.speed = 1.25;
        config.tts.volume = 1.6;
        config.tts.normalize = true;
        config.tts.pause_ms = 400;
        config.tts.clean_text = false;
        config
    }

    #[test]
    fn the_voice_follows_the_settings_and_the_shared_server() {
        let mut config = configured();
        let voice = Voice::from_config(&config, Some("k".into())).unwrap();
        assert_eq!(
            voice.base_url, config.stt.base_url,
            "same server by default"
        );
        assert_eq!(
            (
                voice.model.as_str(),
                voice.voice.as_str(),
                voice.speed,
                voice.volume,
                voice.normalize,
                voice.pause_ms,
                voice.clean_text,
            ),
            ("voice-model", "calm", 1.25, 1.6, true, 400, false)
        );
        config.tts.same_server = false;
        config.tts.base_url = "http://voices:9000/v1".into();
        let voice = Voice::from_config(&config, None).unwrap();
        assert_eq!(voice.base_url, "http://voices:9000/v1");

        let preview =
            Voice::from_config_with_voice(&config, Some("voice_clone".into()), None).unwrap();
        assert_eq!(preview.voice, "voice_clone");
    }

    #[test]
    fn a_missing_model_or_voice_says_where_to_set_it() {
        let mut config = configured();
        config.tts.voice.clear();
        let err = Voice::from_config(&config, None).unwrap_err();
        assert!(err.contains("Settings"), "{err}");
        // An explicit voice override still works even before a default voice is chosen.
        assert!(Voice::from_config_with_voice(&config, Some("voice_1".into()), None).is_ok());
        config.tts.model.clear();
        assert!(Voice::from_config(&config, None).is_err());
    }

    #[test]
    fn progress_names_the_part_that_is_audible() {
        let ends = [(1, 1.5), (2, 4.0)];
        assert_eq!(playing_part(&ends, 0.0), Some(1));
        assert_eq!(
            playing_part(&ends, 1.6),
            Some(2),
            "part 2 plays after 1.5 s"
        );
        assert_eq!(
            playing_part(&ends, 4.0),
            None,
            "all played: waiting for part 3"
        );
        assert_eq!(playing_part(&[], 0.0), None);
    }

    #[test]
    fn seek_moves_within_bounds_and_stops_at_the_last_part() {
        assert_eq!(seek_target(0, 3, Seek::Prev), Some(0));
        assert_eq!(seek_target(2, 3, Seek::Prev), Some(1));
        assert_eq!(seek_target(0, 3, Seek::Next), Some(1));
        assert_eq!(seek_target(2, 3, Seek::Next), None);
        assert_eq!(seek_target(0, 0, Seek::Prev), None);
    }

    #[test]
    fn the_watchdog_catches_stalls_but_tolerates_pause() {
        let start = Instant::now();
        let mut dog = Watchdog::new();
        assert!(dog.healthy(3.0, false, start));
        assert!(
            dog.healthy(2.5, false, start + Duration::from_secs(4)),
            "draining"
        );
        assert!(dog.healthy(2.5, false, start + Duration::from_secs(8)));
        assert!(
            !dog.healthy(2.5, false, start + Duration::from_secs(10)),
            "stuck for over five seconds"
        );

        let mut paused = Watchdog::new();
        assert!(paused.healthy(3.0, false, start));
        assert!(
            paused.healthy(3.0, true, start + Duration::from_secs(60)),
            "paused never counts as stalled"
        );
        assert!(
            paused.healthy(3.0, false, start + Duration::from_secs(62)),
            "fresh grace after resuming"
        );

        let mut slow_server = Watchdog::new();
        assert!(
            slow_server.healthy(4.0, false, start + Duration::from_secs(30)),
            "a piece queued after a long render starts a fresh wait"
        );
        let mut idle = Watchdog::new();
        assert!(
            idle.healthy(0.0, false, start + Duration::from_secs(60)),
            "an empty queue waiting for the server is fine"
        );
    }

    #[test]
    fn saved_audio_is_a_wav_at_the_clip_rate() {
        let clip = Clip {
            samples: vec![0.0, 0.5, -0.5, 2.0],
            sample_rate: 24_000,
        };
        let wav = to_wav(&clip);
        let back = playback::decode_wav(&wav).unwrap();
        assert_eq!(back.sample_rate, 24_000);
        assert_eq!(back.samples.len(), 4);
        assert!(
            (back.samples[3] - 1.0).abs() < 0.001,
            "clipped, not wrapped"
        );
    }

    #[test]
    fn rendering_everything_joins_pieces_inserts_paragraph_pauses_and_scales_volume() {
        use crate::http::testing::{Behavior, serve_sequence};
        let first = crate::audio::encode_wav(&[1000i16; 240], 24_000);
        let second = crate::audio::encode_wav(&[1000i16; 120], 12_000);
        let fake = serve_sequence(vec![
            Behavior::RespondBytes {
                status: 200,
                content_type: "audio/wav".into(),
                body: first,
            },
            Behavior::RespondBytes {
                status: 200,
                content_type: "audio/wav".into(),
                body: second,
            },
        ]);
        let voice = Voice {
            base_url: fake.base_url.clone(),
            model: "m".into(),
            voice: "v".into(),
            speed: 1.0,
            volume: 2.0,
            normalize: false,
            pause_ms: 100,
            clean_text: true,
            api_key: None,
        };
        let text = "First paragraph.\n\nSecond paragraph.";
        assert_eq!(speech_text::split_pieces(text, true).len(), 2);
        let clip = render_all(text, &voice, &AtomicBool::new(false)).unwrap();
        assert_eq!(clip.sample_rate, 24_000);
        // 240 samples (piece 1) + 2400 samples (100 ms pause at 24 kHz) + 240 samples (12 kHz resampled)
        assert_eq!(clip.samples.len(), 240 + 2400 + 240);
        // Pause region is silent; speech region is boosted by 2x.
        assert_eq!(clip.samples[300], 0.0);
        let expected = (1000.0 / 32_768.0) * 2.0;
        assert!((clip.samples[0] - expected).abs() < 0.002);
    }

    #[test]
    fn render_hub_stays_one_ahead_and_follows_seeks() {
        let mut hub = RenderHub::new(4);
        assert_eq!(hub.next_to_render(), Some(0));
        hub.store(
            0,
            Clip {
                samples: vec![0.1],
                sample_rate: 24_000,
            },
        );
        assert_eq!(hub.next_to_render(), Some(1), "renders at most one ahead");
        hub.store(
            1,
            Clip {
                samples: vec![0.1],
                sample_rate: 24_000,
            },
        );
        assert_eq!(hub.next_to_render(), None, "waits for reader to advance");
        hub.want = 3;
        assert_eq!(hub.next_to_render(), Some(3), "jumps to sought part");
    }
}

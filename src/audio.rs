//! Microphone capture and WAV encoding. Audio lives in memory only.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, ErrorKind, SampleFormat, SizedSample, StreamConfig, SupportedBufferSize,
    SupportedStreamConfig,
};

pub const TARGET_RATE: u32 = 16_000;
const MIN_SECONDS: f32 = 0.3;
/// Below this peak (of 32767) the recording is treated as silence.
const SILENCE_PEAK: i16 = 8;
/// A stream that delivers nothing for this long is dead. Bluetooth headsets
/// can take a second or two to switch their microphone on.
const STALLED: Duration = Duration::from_secs(4);
/// How often one recording may open the microphone again.
const MAX_REOPENS: u32 = 5;
/// The wait after a failed attempt, while the system switches devices.
const REOPEN_WAIT: Duration = Duration::from_millis(500);
const NO_AUDIO: &str = "The microphone stopped sending audio. Check the input device.";

// Reuse(audio, stream, error): whether a cpal stream keeps running after an error
/// Whether the stream keeps running by itself after `error`: a dropped buffer,
/// an automatic reroute, or a refused priority boost.
pub fn is_recoverable(error: &cpal::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied
    )
}

/// The buffer to request, in frames; `None` keeps the platform's default.
fn steady_buffer(rate: u32, supported: SupportedBufferSize) -> Option<u32> {
    let frames = if cfg!(target_os = "linux") {
        // cpal keeps only two of these periods, and the default period is
        // often 10 to 20 ms, so a short CPU spike overruns it. About 40 ms
        // each rides that out without a visible delay.
        (rate / 25).next_power_of_two()
    } else if cfg!(target_os = "windows") {
        // Only the ring buffer grows; callbacks keep the device's period.
        rate / 10
    } else {
        // On macOS this would change the device's own buffer.
        return None;
    };
    Some(match supported {
        // cpal checks twice the period against the largest buffer.
        SupportedBufferSize::Range { min, max } => frames.min(max / 2).max(min),
        SupportedBufferSize::Unknown => frames,
    })
}

// Reuse(audio, stream, buffer): open a cpal stream with enough buffer to ride out CPU spikes
/// Opens a stream with a buffer that rides out short CPU spikes, or with the
/// default one when the device refuses that.
pub fn open_steady<S>(
    supported: &SupportedStreamConfig,
    open: impl Fn(StreamConfig) -> Result<S, cpal::Error>,
) -> Result<S, cpal::Error> {
    let default = supported.config();
    if let Some(frames) = steady_buffer(supported.sample_rate(), *supported.buffer_size()) {
        let mut steady = supported.config();
        steady.buffer_size = BufferSize::Fixed(frames);
        match open(steady) {
            Ok(stream) => return Ok(stream),
            Err(e) => log::debug!("a {frames}-frame audio buffer was refused: {e}"),
        }
    }
    open(default)
}

struct Shared {
    mono: Vec<f32>,
    failure: Option<String>,
    filter: SpeechFilter,
    /// Recoverable stream errors so far; logged once the recording ends.
    glitches: u32,
}

impl Shared {
    fn new(sample_rate: u32, max_samples: usize) -> Self {
        Self {
            // Reserved up front: growing a long recording inside the audio
            // callback copies megabytes and can itself cause an overrun.
            mono: Vec::with_capacity(max_samples),
            failure: None,
            filter: SpeechFilter::new(sample_rate),
            glitches: 0,
        }
    }

    fn on_stream_error(&mut self, error: &cpal::Error) {
        if is_recoverable(error) {
            self.glitches += 1;
            return;
        }
        // The first failure is the cause; later ones are its consequences.
        self.failure
            .get_or_insert_with(|| format!("Microphone error: {error}"));
    }
}

/// A 4th-order Butterworth high-pass at 100 Hz, below the voice range. Some
/// built-in mics carry a large offset and hum under it (one measured -0.22
/// offset and 0.3 RMS of rumble in a silent room), which pins the level meter
/// at full, defeats the silence check, and buries speech for recognition.
struct SpeechFilter([Biquad; 2]);

impl SpeechFilter {
    const CUTOFF_HZ: f32 = 100.0;

    fn new(sample_rate: u32) -> Self {
        // The two stages' Q values make up a 4th-order Butterworth response.
        Self([
            Biquad::high_pass(Self::CUTOFF_HZ, 0.541_196, sample_rate),
            Biquad::high_pass(Self::CUTOFF_HZ, 1.306_563, sample_rate),
        ])
    }

    fn process(&mut self, x: f32) -> f32 {
        self.0.iter_mut().fold(x, |v, stage| stage.process(v))
    }
}

/// One filter stage (RBJ cookbook coefficients, normalized by a0).
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    /// Previous two inputs and outputs; `None` until the first sample, which
    /// seeds the stage as if that value had always been there, so an offset
    /// never sounds as a start-up click.
    state: Option<[f32; 4]>,
}

impl Biquad {
    fn high_pass(cutoff: f32, q: f32, sample_rate: u32) -> Self {
        let w = 2.0 * std::f32::consts::PI * cutoff / sample_rate.max(1) as f32;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        let b0 = (1.0 + cos) / 2.0 / a0;
        Self {
            b: [b0, -2.0 * b0, b0],
            a: [-2.0 * cos / a0, (1.0 - alpha) / a0],
            state: None,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let [x1, x2, y1, y2] = self.state.unwrap_or([x, x, 0.0, 0.0]);
        let y = self.b[0] * x + self.b[1] * x1 + self.b[2] * x2 - self.a[0] * y1 - self.a[1] * y2;
        self.state = Some([x, x1, y, y1]);
        y
    }
}

/// One open input stream. Dropping it stops the capture.
struct Capture {
    /// `None` only in tests, which have no audio device.
    _stream: Option<cpal::Stream>,
    shared: Arc<Mutex<Shared>>,
    sample_rate: u32,
}

fn lock(shared: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn build_stream<T: SizedSample + Send + 'static>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    shared: &Arc<Mutex<Shared>>,
    level: &Arc<AtomicU32>,
    max_samples: usize,
) -> Result<cpal::Stream, cpal::Error>
where
    f32: cpal::FromSample<T>,
{
    let channels = usize::from(config.channels.max(1));
    let data_shared = Arc::clone(shared);
    let error_shared = Arc::clone(shared);
    let level = Arc::clone(level);
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            let mut guard = lock(&data_shared);
            let mut energy = 0.0f32;
            let mut count = 0usize;
            for frame in data.chunks(channels) {
                if guard.mono.len() >= max_samples {
                    break;
                }
                let sum: f32 = frame.iter().map(|s| s.to_sample::<f32>()).sum();
                let mono = guard.filter.process(sum / frame.len() as f32);
                energy += mono * mono;
                count += 1;
                guard.mono.push(mono);
            }
            if count > 0 {
                // Keeps the loudest buffer until the UI takes it, so short
                // peaks between frames still show. Non-negative f32 bits
                // order like the numbers, so an integer max works.
                let rms = (energy / count as f32).sqrt();
                level.fetch_max(rms.to_bits(), Ordering::Relaxed);
            }
        },
        move |error| {
            lock(&error_shared).on_stream_error(&error);
        },
        None,
    )
}

impl Capture {
    fn open(max_seconds: u32, level: &Arc<AtomicU32>) -> Result<Self, String> {
        let device = cpal::default_host()
            .default_input_device()
            .ok_or("No microphone found. Connect one and try again.")?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("Cannot use the microphone: {e}"))?;
        let sample_rate = supported.sample_rate();
        let format = supported.sample_format();
        let max_samples = sample_rate as usize * (max_seconds as usize + 1);
        let shared = Arc::new(Mutex::new(Shared::new(sample_rate, max_samples)));
        let stream = open_steady(&supported, |config| match format {
            SampleFormat::F32 => build_stream::<f32>(&device, config, &shared, level, max_samples),
            SampleFormat::I16 => build_stream::<i16>(&device, config, &shared, level, max_samples),
            SampleFormat::U16 => build_stream::<u16>(&device, config, &shared, level, max_samples),
            SampleFormat::I32 => build_stream::<i32>(&device, config, &shared, level, max_samples),
            other => Err(cpal::Error::with_message(
                ErrorKind::UnsupportedConfig,
                format!("unsupported sample format {other}"),
            )),
        })
        .map_err(|e| format!("Could not open the microphone: {e}"))?;
        stream
            .play()
            .map_err(|e| format!("Could not start recording: {e}"))?;
        Ok(Self {
            _stream: Some(stream),
            shared,
            sample_rate,
        })
    }

    /// Stops the stream and returns what it captured as 16 kHz mono samples.
    fn into_samples(self) -> Vec<i16> {
        let (mono, glitches) = {
            let mut guard = lock(&self.shared);
            (std::mem::take(&mut guard.mono), guard.glitches)
        };
        let rate = self.sample_rate;
        drop(self);
        if glitches > 0 {
            log::warn!("the microphone stream recovered from {glitches} glitch(es)");
        }
        resample_to_16k(&mono, rate)
    }
}

type Open = fn(u32, &Arc<AtomicU32>) -> Result<Capture, String>;

/// A running recording. It outlives its input stream: when the device changes
/// or stalls, `keep_alive` opens the microphone again and carries on.
/// Dropping it stops the capture.
pub struct Recorder {
    /// `None` between losing the microphone and opening it again.
    capture: Option<Capture>,
    /// What earlier streams of this recording captured, at 16 kHz.
    earlier: Vec<i16>,
    /// Why the last stream was lost.
    lost: Option<String>,
    reopens: u32,
    /// No attempt to reopen before this.
    retry_at: Option<Instant>,
    /// Samples seen from the current stream, and when that last changed.
    progress: (usize, Instant),
    open: Open,
    max_seconds: u32,
    level: Arc<AtomicU32>,
}

impl Recorder {
    /// Starts capturing from the default input device.
    /// `level` receives the loudest buffer's RMS (0 to 1) as `f32` bits until
    /// the reader resets it.
    pub fn start(max_seconds: u32, level: &Arc<AtomicU32>) -> Result<Self, String> {
        Self::start_with(Capture::open, max_seconds, level)
    }

    fn start_with(open: Open, max_seconds: u32, level: &Arc<AtomicU32>) -> Result<Self, String> {
        Ok(Self {
            capture: Some(open(max_seconds, level)?),
            earlier: Vec::new(),
            lost: None,
            reopens: 0,
            retry_at: None,
            progress: (0, Instant::now()),
            open,
            max_seconds,
            level: Arc::clone(level),
        })
    }

    /// Call regularly while recording. Reopens the microphone when its stream
    /// failed or stalled; an error means it is gone for good, and `finish`
    /// still returns what was recorded before that.
    pub fn keep_alive(&mut self, now: Instant) -> Result<(), String> {
        if let Some(capture) = &self.capture {
            let (samples, failure) = {
                let guard = lock(&capture.shared);
                (guard.mono.len(), guard.failure.clone())
            };
            if samples != self.progress.0 {
                self.progress = (samples, now);
            }
            let stalled = now.saturating_duration_since(self.progress.1) >= STALLED;
            let Some(why) = failure.or_else(|| stalled.then(|| NO_AUDIO.into())) else {
                return Ok(());
            };
            self.lost = Some(why);
            // Closed before reopening: some devices allow one stream at a time.
            if let Some(capture) = self.capture.take() {
                self.earlier.extend(capture.into_samples());
            }
        }
        if self.retry_at.is_some_and(|at| now < at) {
            return Ok(());
        }
        let lost = || self.lost.clone().unwrap_or_else(|| NO_AUDIO.into());
        if self.reopens >= MAX_REOPENS {
            return Err(lost());
        }
        self.reopens += 1;
        match (self.open)(self.max_seconds, &self.level) {
            Ok(capture) => {
                log::warn!("the microphone stream was lost and opened again");
                self.capture = Some(capture);
                self.progress = (0, now);
                self.retry_at = None;
                Ok(())
            }
            // The device may still be switching; the next call tries again.
            Err(_) if self.reopens < MAX_REOPENS => {
                self.retry_at = Some(now + REOPEN_WAIT);
                Ok(())
            }
            Err(_) => Err(lost()),
        }
    }

    /// Stops the capture and returns 16 kHz mono samples. A lost microphone is
    /// an error only when nothing usable was recorded before it.
    pub fn finish(mut self) -> Result<Vec<i16>, String> {
        let mut samples = std::mem::take(&mut self.earlier);
        let mut lost = self.lost.take();
        if let Some(capture) = self.capture.take() {
            lost = lock(&capture.shared).failure.take().or(lost);
            samples.extend(capture.into_samples());
        }
        match (check_usable(&samples), lost) {
            (Ok(()), _) => Ok(samples),
            (Err(_), Some(lost)) => Err(lost),
            (Err(unusable), None) => Err(unusable),
        }
    }
}

fn check_usable(samples: &[i16]) -> Result<(), String> {
    if (samples.len() as f32) < MIN_SECONDS * TARGET_RATE as f32 {
        return Err("Recording was too short".into());
    }
    let peak = samples
        .iter()
        .map(|s| s.saturating_abs())
        .max()
        .unwrap_or(0);
    if peak < SILENCE_PEAK {
        if cfg!(target_os = "macos") {
            return Err(
                "The microphone captured only silence. Allow Microphone access in System Settings → Privacy & Security → Microphone, and check the input device and volume."
                    .into(),
            );
        }
        return Err(
            "The microphone captured only silence. Check the input device and volume.".into(),
        );
    }
    Ok(())
}

/// Averages the input over each output sample's span: cheap and enough for speech recognition.
pub fn resample_to_16k(input: &[f32], rate: u32) -> Vec<i16> {
    let to_i16 = |v: f32| (v.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
    if rate == 0 || input.is_empty() {
        return Vec::new();
    }
    if rate == TARGET_RATE {
        return input.iter().map(|v| to_i16(*v)).collect();
    }
    let ratio = f64::from(rate) / f64::from(TARGET_RATE);
    let out_len = (input.len() as f64 / ratio).floor() as usize;
    (0..out_len)
        .map(|i| {
            let start = (i as f64 * ratio) as usize;
            let end = (((i + 1) as f64 * ratio).ceil() as usize).clamp(start + 1, input.len());
            let span = &input[start..end];
            to_i16(span.iter().sum::<f32>() / span.len() as f32)
        })
        .collect()
}

/// A 16-bit mono PCM WAV file.
pub fn encode_wav(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + samples.len() * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    fn tone(hz: f32, rate: u32, i: usize) -> f32 {
        0.1 * (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin()
    }

    /// RMS of the filtered signal's second half, after the filter settles.
    fn filtered_rms(rate: u32, input: impl Fn(usize) -> f32) -> f32 {
        let mut filter = SpeechFilter::new(rate);
        let out: Vec<f32> = (0..rate as usize)
            .map(|i| filter.process(input(i)))
            .collect();
        rms(&out[out.len() / 2..])
    }

    #[test]
    fn speech_filter_removes_an_offset_without_a_click() {
        let mut filter = SpeechFilter::new(48_000);
        let out: Vec<f32> = (0..4800).map(|_| filter.process(-0.22)).collect();
        assert!(
            out.iter().all(|s| s.abs() < 1e-6),
            "offset leaks: {:?}",
            &out[..4]
        );
    }

    #[test]
    fn speech_filter_keeps_voice_and_cuts_hum() {
        let rate = 48_000;
        let full = 0.1 / 2f32.sqrt();
        let voice = filtered_rms(rate, |i| tone(300.0, rate, i) - 0.22);
        assert!((voice - full).abs() < full * 0.03, "voice rms {voice}");
        let hum = filtered_rms(rate, |i| tone(50.0, rate, i) - 0.22);
        assert!(hum < full * 0.1, "hum rms {hum}");
    }

    #[test]
    fn a_recording_survives_glitches_the_stream_recovers_from() {
        let mut shared = Shared::new(16_000, 16);
        for kind in [
            ErrorKind::Xrun,
            ErrorKind::DeviceChanged,
            ErrorKind::RealtimeDenied,
        ] {
            shared.on_stream_error(&kind.into());
        }
        assert_eq!(shared.failure, None);
        assert_eq!(shared.glitches, 3);
    }

    #[test]
    fn a_lost_microphone_fails_the_recording_with_the_first_cause() {
        let mut shared = Shared::new(16_000, 16);
        shared.on_stream_error(&ErrorKind::Xrun.into());
        shared.on_stream_error(&cpal::Error::with_message(
            ErrorKind::DeviceNotAvailable,
            "unplugged",
        ));
        shared.on_stream_error(&ErrorKind::BackendError.into());
        assert_eq!(
            shared.failure.as_deref(),
            Some("Microphone error: unplugged")
        );
    }

    /// A stream that captured half a second of sound.
    fn fake_capture(_: u32, _: &Arc<AtomicU32>) -> Result<Capture, String> {
        let mut shared = Shared::new(TARGET_RATE, 8_000);
        shared.mono.resize(8_000, 0.5);
        Ok(Capture {
            _stream: None,
            shared: Arc::new(Mutex::new(shared)),
            sample_rate: TARGET_RATE,
        })
    }

    fn recorder() -> Recorder {
        Recorder::start_with(fake_capture, 5, &Arc::default()).unwrap()
    }

    fn break_stream(recorder: &Recorder) {
        let capture = recorder.capture.as_ref().unwrap();
        lock(&capture.shared).on_stream_error(&ErrorKind::StreamInvalidated.into());
    }

    #[test]
    fn a_changed_device_is_reopened_and_keeps_the_earlier_audio() {
        let mut recorder = recorder();
        break_stream(&recorder);
        assert_eq!(recorder.keep_alive(Instant::now()), Ok(()));
        assert_eq!(recorder.finish().unwrap().len(), 16_000);
    }

    #[test]
    fn a_stalled_stream_is_reopened() {
        let mut recorder = recorder();
        let start = Instant::now();
        recorder.keep_alive(start).unwrap();
        recorder.keep_alive(start + STALLED / 2).unwrap();
        assert_eq!(recorder.reopens, 0);
        recorder.keep_alive(start + STALLED).unwrap();
        assert_eq!(recorder.reopens, 1);
    }

    #[test]
    fn a_microphone_gone_for_good_still_returns_what_was_said() {
        let mut recorder = recorder();
        recorder.open = |_, _| Err("no device".into());
        break_stream(&recorder);
        let mut now = Instant::now();
        for attempt in 1..MAX_REOPENS {
            assert_eq!(recorder.keep_alive(now), Ok(()));
            assert_eq!(recorder.keep_alive(now), Ok(()), "waits before retrying");
            assert_eq!(recorder.reopens, attempt);
            now += REOPEN_WAIT;
        }
        let error = recorder.keep_alive(now).unwrap_err();
        assert!(error.starts_with("Microphone error"), "{error}");
        assert_eq!(recorder.finish().unwrap().len(), 8_000);
    }

    #[test]
    fn a_microphone_lost_before_any_speech_reports_why() {
        let recorder = recorder();
        break_stream(&recorder);
        lock(&recorder.capture.as_ref().unwrap().shared)
            .mono
            .clear();
        let error = recorder.finish().unwrap_err();
        assert!(error.starts_with("Microphone error"), "{error}");
    }

    #[test]
    fn a_refused_buffer_size_falls_back_to_the_default() {
        let supported = SupportedStreamConfig::new(
            1,
            48_000,
            SupportedBufferSize::Range { min: 64, max: 1024 },
            SampleFormat::F32,
        );
        let used = open_steady(&supported, |config| match config.buffer_size {
            BufferSize::Fixed(frames) => {
                assert!((64..=512).contains(&frames), "{frames}");
                Err(ErrorKind::UnsupportedConfig.into())
            }
            BufferSize::Default => Ok("default"),
        });
        assert_eq!(used, Ok("default"));
    }

    #[test]
    fn wav_header_is_correct() {
        let wav = encode_wav(&[1, -1, 256], 16_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 36 + 6);
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(wav[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 32_000);
        assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 6);
        assert_eq!(wav.len(), 44 + 6);
        assert_eq!(i16::from_le_bytes(wav[44..46].try_into().unwrap()), 1);
        assert_eq!(i16::from_le_bytes(wav[46..48].try_into().unwrap()), -1);
    }

    #[test]
    fn resampling_keeps_duration() {
        let input = vec![0.5f32; 48_000];
        let out = resample_to_16k(&input, 48_000);
        assert_eq!(out.len(), 16_000);
        assert!(out.iter().all(|s| (*s - 16_383).abs() < 2));
        assert_eq!(resample_to_16k(&vec![0.0; 44_100], 44_100).len(), 16_000);
        assert_eq!(resample_to_16k(&vec![0.0; 8_000], 16_000).len(), 8_000);
        assert!(resample_to_16k(&[], 48_000).is_empty());
    }

    #[test]
    fn upsampling_does_not_panic() {
        assert_eq!(resample_to_16k(&vec![0.1; 800], 8_000).len(), 1_600);
    }

    #[test]
    fn rejects_short_and_silent_recordings() {
        assert!(
            check_usable(&[1000; 100])
                .unwrap_err()
                .contains("too short")
        );
        assert!(
            check_usable(&vec![0; 16_000])
                .unwrap_err()
                .contains("silence")
        );
        assert!(check_usable(&vec![1000; 16_000]).is_ok());
    }
}

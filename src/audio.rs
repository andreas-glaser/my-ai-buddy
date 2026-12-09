//! Microphone capture and WAV encoding. Audio lives in memory only.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SizedSample};

pub const TARGET_RATE: u32 = 16_000;
const MIN_SECONDS: f32 = 0.3;
/// Below this peak (of 32767) the recording is treated as silence.
const SILENCE_PEAK: i16 = 8;

struct Shared {
    mono: Vec<f32>,
    failure: Option<String>,
    filter: SpeechFilter,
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

/// An open input stream. Dropping it stops the capture.
pub struct Recorder {
    _stream: cpal::Stream,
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
            lock(&error_shared).failure = Some(format!("Microphone error: {error}"));
        },
        None,
    )
}

impl Recorder {
    /// Starts capturing from the default input device.
    /// `level` receives the loudest buffer's RMS (0 to 1) as `f32` bits until
    /// the reader resets it.
    pub fn start(max_seconds: u32, level: &Arc<AtomicU32>) -> Result<Self, String> {
        let device = cpal::default_host()
            .default_input_device()
            .ok_or("No microphone found. Connect one and try again.")?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("Cannot use the microphone: {e}"))?;
        let sample_rate = supported.sample_rate();
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let shared = Arc::new(Mutex::new(Shared {
            mono: Vec::new(),
            failure: None,
            filter: SpeechFilter::new(sample_rate),
        }));
        let max_samples = sample_rate as usize * (max_seconds as usize + 1);
        let stream = match format {
            SampleFormat::F32 => build_stream::<f32>(&device, config, &shared, level, max_samples),
            SampleFormat::I16 => build_stream::<i16>(&device, config, &shared, level, max_samples),
            SampleFormat::U16 => build_stream::<u16>(&device, config, &shared, level, max_samples),
            SampleFormat::I32 => build_stream::<i32>(&device, config, &shared, level, max_samples),
            other => return Err(format!("Unsupported microphone sample format: {other}")),
        }
        .map_err(|e| format!("Could not open the microphone: {e}"))?;
        stream
            .play()
            .map_err(|e| format!("Could not start recording: {e}"))?;
        Ok(Self {
            _stream: stream,
            shared,
            sample_rate,
        })
    }

    /// A device failure that happened while recording, if any.
    pub fn failure(&self) -> Option<String> {
        lock(&self.shared).failure.clone()
    }

    /// Stops the capture and returns 16 kHz mono samples.
    pub fn finish(self) -> Result<Vec<i16>, String> {
        let (mono, failure) = {
            let mut guard = lock(&self.shared);
            (std::mem::take(&mut guard.mono), guard.failure.take())
        };
        let rate = self.sample_rate;
        drop(self);
        if let Some(failure) = failure {
            return Err(failure);
        }
        let samples = resample_to_16k(&mono, rate);
        check_usable(&samples)?;
        Ok(samples)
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

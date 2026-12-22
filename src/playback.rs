//! Decoding and playing speech audio from the text-to-speech server.
//! The WAV bytes are untrusted: every size is checked before it is used.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

use crate::audio::{is_recoverable, open_steady};

const MIN_RATE: u32 = 8_000;
const MAX_RATE: u32 = 192_000;
const MAX_CHANNELS: u16 = 8;
const MAX_SECONDS: u64 = 30 * 60;

const FORMAT_PCM: u16 = 1;
const FORMAT_FLOAT: u16 = 3;
const FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// Mono audio, samples in -1..1.
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl Clip {
    pub fn seconds(&self) -> f32 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.samples.len() as f32 / self.sample_rate as f32
    }
}

fn unplayable(why: &str) -> String {
    format!("The voice server sent audio this app cannot play ({why}).")
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[derive(Clone, Copy)]
struct Format {
    float: bool,
    channels: u16,
    rate: u32,
    bits: u16,
}

fn parse_format(body: &[u8]) -> Result<Format, String> {
    if body.len() < 16 {
        return Err(unplayable("damaged format header"));
    }
    let mut tag = le16(body, 0);
    if tag == FORMAT_EXTENSIBLE {
        if body.len() < 26 {
            return Err(unplayable("damaged format header"));
        }
        tag = le16(body, 24);
    }
    let float = match tag {
        FORMAT_PCM => false,
        FORMAT_FLOAT => true,
        other => return Err(unplayable(&format!("encoding {other}"))),
    };
    let format = Format {
        float,
        channels: le16(body, 2),
        rate: le32(body, 4),
        bits: le16(body, 14),
    };
    let bits_ok = if float {
        format.bits == 32
    } else {
        matches!(format.bits, 8 | 16 | 24 | 32)
    };
    if !bits_ok {
        return Err(unplayable(&format!("{} bits per sample", format.bits)));
    }
    if !(1..=MAX_CHANNELS).contains(&format.channels) {
        return Err(unplayable(&format!("{} channels", format.channels)));
    }
    if !(MIN_RATE..=MAX_RATE).contains(&format.rate) {
        return Err(unplayable(&format!("{} Hz", format.rate)));
    }
    Ok(format)
}

// Reuse(audio, wav): decode untrusted WAV bytes (PCM or float, any channels) to mono
/// Decodes a WAV file to mono samples.
pub fn decode_wav(bytes: &[u8]) -> Result<Clip, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(unplayable("not a WAV file"));
    }
    let mut format: Option<Format> = None;
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = le32(bytes, pos + 4) as usize;
        let start = pos + 8;
        let available = bytes.len() - start;
        if id == b"fmt " {
            format = Some(parse_format(&bytes[start..start + size.min(available)])?);
        } else if id == b"data" {
            let format = format.ok_or_else(|| unplayable("no format header"))?;
            // Streaming servers write 0, 0xFFFFFFFF, or a size past the end.
            let len = if size == 0 || size == 0xFFFF_FFFF || size > available {
                available
            } else {
                size
            };
            return decode_data(format, &bytes[start..start + len]);
        }
        // Chunks are padded to an even size.
        let Some(next) = start
            .checked_add(size)
            .and_then(|n| n.checked_add(size & 1))
        else {
            break;
        };
        pos = next;
    }
    Err(unplayable("no audio data"))
}

fn decode_data(format: Format, data: &[u8]) -> Result<Clip, String> {
    let channels = usize::from(format.channels);
    let width = usize::from(format.bits / 8);
    let frame_bytes = channels * width;
    let frames = data.len() / frame_bytes;
    if frames == 0 {
        return Err(unplayable("no audio data"));
    }
    if frames as u64 > MAX_SECONDS * u64::from(format.rate) {
        return Err(unplayable("longer than 30 minutes"));
    }
    let sample = |b: &[u8]| -> f32 {
        let v = match (format.float, format.bits) {
            (true, _) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            (_, 8) => (f32::from(b[0]) - 128.0) / 128.0,
            (_, 16) => f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0,
            (_, 24) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
            _ => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        };
        if v.is_finite() {
            v.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    };
    let samples = data[..frames * frame_bytes]
        .chunks_exact(frame_bytes)
        .map(|frame| frame.chunks_exact(width).map(sample).sum::<f32>() / channels as f32)
        .collect();
    Ok(Clip {
        samples,
        sample_rate: format.rate,
    })
}

/// Linear interpolation: enough for speech.
pub fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == 0 || to == 0 || samples.is_empty() {
        return Vec::new();
    }
    if from == to {
        return samples.to_vec();
    }
    let out_len = (samples.len() as u64 * u64::from(to) / u64::from(from)) as usize;
    let step = f64::from(from) / f64::from(to);
    let last = samples.len() - 1;
    (0..out_len)
        .map(|i| {
            let at = i as f64 * step;
            let index = (at as usize).min(last);
            let frac = (at - index as f64) as f32;
            let next = samples[(index + 1).min(last)];
            samples[index] + (next - samples[index]) * frac
        })
        .collect()
}

/// Mono samples waiting for the output callback.
#[derive(Default)]
struct Queue {
    samples: VecDeque<f32>,
}

impl Queue {
    fn push(&mut self, samples: &[f32]) {
        self.samples.extend(samples);
    }

    /// The next sample, or silence when empty.
    fn pop(&mut self) -> f32 {
        self.samples.pop_front().unwrap_or(0.0)
    }

    fn remaining(&self) -> usize {
        self.samples.len()
    }

    fn clear(&mut self) {
        self.samples.clear();
    }
}

fn lock(queue: &Mutex<Queue>) -> std::sync::MutexGuard<'_, Queue> {
    queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Active-speech RMS floor (-45 dBFS); quieter frames are treated as pauses
/// when measuring loudness so silence does not distort normalization.
const ACTIVE_SAMPLE_FLOOR: f32 = 0.0056;
/// Target active-speech RMS (~-13.2 dBFS), matching typical desktop speech volume.
const TARGET_RMS: f32 = 0.22;
/// Maximum automatic boost (+18 dB) so silent or noisy clips are never blasted.
const MAX_NORMALIZE_GAIN: f32 = 8.0;
const MIN_NORMALIZE_GAIN: f32 = 0.5;
/// Maximum user volume/boost multiplier (300%).
pub const MAX_GAIN: f32 = 3.0;

/// Smooth soft-knee limiter: linear up to `0.85`, then curves asymptotically
/// toward ±1.0 so normalizing or boosting quiet voices never hard-clips.
pub fn soft_limit(sample: f32) -> f32 {
    const KNEE: f32 = 0.85;
    const HEADROOM: f32 = 1.0 - KNEE;
    if !sample.is_finite() {
        return 0.0;
    }
    let abs = sample.abs();
    if abs <= KNEE {
        sample
    } else {
        sample.signum() * (KNEE + HEADROOM * ((abs - KNEE) / HEADROOM).tanh())
    }
}

/// Normalizes a clip's active-speech loudness to a consistent desktop level
/// with soft-knee peak protection. Leaves near-silence untouched.
pub fn normalize_clip(clip: &mut Clip) {
    if clip.samples.is_empty() {
        return;
    }
    let mut active_sum = 0.0f64;
    let mut active_count = 0usize;
    let mut total_sum = 0.0f64;
    for &s in &clip.samples {
        let v = f64::from(s);
        let sq = v * v;
        total_sum += sq;
        if s.abs() >= ACTIVE_SAMPLE_FLOOR {
            active_sum += sq;
            active_count += 1;
        }
    }
    let rms = if active_count >= 16 {
        (active_sum / active_count as f64).sqrt() as f32
    } else {
        (total_sum / clip.samples.len() as f64).sqrt() as f32
    };
    if rms < 1e-5 {
        return;
    }
    let gain = (TARGET_RMS / rms).clamp(MIN_NORMALIZE_GAIN, MAX_NORMALIZE_GAIN);
    for sample in &mut clip.samples {
        *sample = soft_limit(*sample * gain);
    }
}

/// Applies a user volume/boost gain (0.0 to 3.0) with soft-knee limiting.
pub fn apply_gain(clip: &mut Clip, gain: f32) {
    let gain = if gain.is_finite() {
        gain.clamp(0.0, MAX_GAIN)
    } else {
        1.0
    };
    if (gain - 1.0).abs() < 1e-4 {
        return;
    }
    for sample in &mut clip.samples {
        *sample = soft_limit(*sample * gain);
    }
}

/// Writes the same mono sample to every channel of each frame, applying live
/// gain (with soft limiting) or outputting silence while paused.
fn write_frames<T: Sample + FromSample<f32>>(
    queue: &mut Queue,
    data: &mut [T],
    channels: usize,
    gain: f32,
    paused: bool,
) {
    if paused {
        data.fill(0.0f32.to_sample::<T>());
        return;
    }
    let gain = if gain.is_finite() {
        gain.clamp(0.0, MAX_GAIN)
    } else {
        1.0
    };
    for frame in data.chunks_mut(channels) {
        let value = soft_limit(queue.pop() * gain).to_sample::<T>();
        frame.fill(value);
    }
}

/// The queue would never drain after a lost output; the reader sees this and stops.
fn on_stream_error(failed: &AtomicBool, error: &cpal::Error) {
    if !is_recoverable(error) {
        failed.store(true, Ordering::Relaxed);
    }
}

fn build_stream<T: SizedSample + FromSample<f32> + Send + 'static>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    queue: &Arc<Mutex<Queue>>,
    gain: &Arc<AtomicU32>,
    paused: &Arc<AtomicBool>,
    failed: &Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::Error> {
    let channels = usize::from(config.channels.max(1));
    let queue = Arc::clone(queue);
    let gain = Arc::clone(gain);
    let paused = Arc::clone(paused);
    let failed = Arc::clone(failed);
    device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let live_gain = f32::from_bits(gain.load(Ordering::Relaxed));
            let is_paused = paused.load(Ordering::Relaxed);
            write_frames(&mut lock(&queue), data, channels, live_gain, is_paused);
        },
        move |error| on_stream_error(&failed, &error),
        None,
    )
}

// Reuse(audio, playback): play mono clips on the default output device with live gain and pause
/// An open output stream with a queue of audio. The stream may not be `Send`:
/// create, use, and drop a `Player` on one thread.
pub struct Player {
    _stream: cpal::Stream,
    queue: Arc<Mutex<Queue>>,
    gain: Arc<AtomicU32>,
    paused: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    sample_rate: u32,
}

impl Player {
    /// Opens the default output device with its default configuration.
    pub fn open() -> Result<Player, String> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("No speakers or headphones found.")?;
        let supported = device
            .default_output_config()
            .map_err(|e| format!("Cannot use the speakers: {e}"))?;
        let sample_rate = supported.sample_rate();
        let format = supported.sample_format();
        let queue = Arc::new(Mutex::new(Queue::default()));
        let gain = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let paused = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let stream = open_steady(&supported, |config| match format {
            SampleFormat::F32 => {
                build_stream::<f32>(&device, config, &queue, &gain, &paused, &failed)
            }
            SampleFormat::I16 => {
                build_stream::<i16>(&device, config, &queue, &gain, &paused, &failed)
            }
            SampleFormat::U16 => {
                build_stream::<u16>(&device, config, &queue, &gain, &paused, &failed)
            }
            SampleFormat::I32 => {
                build_stream::<i32>(&device, config, &queue, &gain, &paused, &failed)
            }
            other => Err(cpal::Error::with_message(
                cpal::ErrorKind::UnsupportedConfig,
                format!("unsupported sample format {other}"),
            )),
        })
        .map_err(|e| format!("Could not open the speakers: {e}"))?;
        stream
            .play()
            .map_err(|e| format!("Could not start playback: {e}"))?;
        Ok(Player {
            _stream: stream,
            queue,
            gain,
            paused,
            failed,
            sample_rate,
        })
    }

    /// Sets the live playback gain (0.0 to 3.0). Takes effect on the next audio callback.
    pub fn set_gain(&self, gain: f32) {
        let clamped = if gain.is_finite() {
            gain.clamp(0.0, MAX_GAIN)
        } else {
            1.0
        };
        self.gain.store(clamped.to_bits(), Ordering::Relaxed);
    }

    /// Pauses or resumes draining the output queue without dropping buffered audio.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Appends the clip to the queue, resampled to the device rate.
    pub fn play(&self, clip: &Clip) {
        let samples = resample(&clip.samples, clip.sample_rate, self.sample_rate);
        lock(&self.queue).push(&samples);
    }

    /// Appends `duration_ms` of silence to the queue (e.g. between paragraphs).
    pub fn play_silence(&self, duration_ms: u32) {
        if duration_ms == 0 || self.sample_rate == 0 {
            return;
        }
        let count = (u64::from(self.sample_rate) * u64::from(duration_ms) / 1000) as usize;
        if count > 0 {
            lock(&self.queue).push(&vec![0.0; count]);
        }
    }

    /// Audio still queued, in seconds.
    pub fn remaining_seconds(&self) -> f32 {
        lock(&self.queue).remaining() as f32 / self.sample_rate.max(1) as f32
    }

    pub fn is_idle(&self) -> bool {
        lock(&self.queue).remaining() == 0
    }

    /// The device reported an error; nothing more will play.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    /// Drops everything queued at once.
    pub fn stop(&self) {
        lock(&self.queue).clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_lost_output_stops_playback() {
        let failed = AtomicBool::new(false);
        on_stream_error(&failed, &cpal::ErrorKind::Xrun.into());
        on_stream_error(&failed, &cpal::ErrorKind::DeviceChanged.into());
        assert!(!failed.load(Ordering::Relaxed));
        on_stream_error(&failed, &cpal::ErrorKind::DeviceNotAvailable.into());
        assert!(failed.load(Ordering::Relaxed));
    }

    fn fmt_chunk(tag: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
        let align = channels * (bits / 8);
        let mut c = b"fmt ".to_vec();
        c.extend_from_slice(&16u32.to_le_bytes());
        c.extend_from_slice(&tag.to_le_bytes());
        c.extend_from_slice(&channels.to_le_bytes());
        c.extend_from_slice(&rate.to_le_bytes());
        c.extend_from_slice(&(rate * u32::from(align)).to_le_bytes());
        c.extend_from_slice(&align.to_le_bytes());
        c.extend_from_slice(&bits.to_le_bytes());
        c
    }

    fn data_chunk(data: &[u8], declared: Option<u32>) -> Vec<u8> {
        let mut c = b"data".to_vec();
        c.extend_from_slice(&declared.unwrap_or(data.len() as u32).to_le_bytes());
        c.extend_from_slice(data);
        c
    }

    fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = chunks.concat();
        let mut w = b"RIFF".to_vec();
        w.extend_from_slice(&(body.len() as u32 + 4).to_le_bytes());
        w.extend_from_slice(b"WAVE");
        w.extend(body);
        w
    }

    fn wav(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        riff(&[fmt_chunk(tag, channels, rate, bits), data_chunk(data, None)])
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    fn err(bytes: &[u8]) -> String {
        decode_wav(bytes).unwrap_err()
    }

    #[test]
    fn decodes_8_bit_unsigned() {
        let clip = decode_wav(&wav(1, 1, 8000, 8, &[128, 255, 0])).unwrap();
        assert_eq!(clip.sample_rate, 8000);
        assert!(close(clip.samples[0], 0.0));
        assert!(close(clip.samples[1], 127.0 / 128.0));
        assert!(close(clip.samples[2], -1.0));
    }

    #[test]
    fn decodes_16_bit() {
        let data: Vec<u8> = [16_384i16, -32_768, 0]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let clip = decode_wav(&wav(1, 1, 24_000, 16, &data)).unwrap();
        assert_eq!(clip.sample_rate, 24_000);
        assert!(close(clip.samples[0], 0.5));
        assert!(close(clip.samples[1], -1.0));
        assert!(close(clip.samples[2], 0.0));
    }

    #[test]
    fn decodes_24_bit_with_sign() {
        let clip = decode_wav(&wav(1, 1, 16_000, 24, &[0, 0, 0x40, 0, 0, 0x80])).unwrap();
        assert!(close(clip.samples[0], 0.5));
        assert!(close(clip.samples[1], -1.0));
    }

    #[test]
    fn decodes_32_bit_int() {
        let data: Vec<u8> = [i32::MIN / 2, 0]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let clip = decode_wav(&wav(1, 1, 16_000, 32, &data)).unwrap();
        assert!(close(clip.samples[0], -0.5));
        assert!(close(clip.samples[1], 0.0));
    }

    #[test]
    fn decodes_32_bit_float_and_sanitizes() {
        let data: Vec<u8> = [0.25f32, f32::NAN, 7.0, f32::NEG_INFINITY]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let clip = decode_wav(&wav(3, 1, 16_000, 32, &data)).unwrap();
        assert_eq!(clip.samples, vec![0.25, 0.0, 1.0, 0.0]);
    }

    #[test]
    fn decodes_extensible_pcm_and_float() {
        for (sub, bits, data) in [
            (1u16, 16u16, 16_384i16.to_le_bytes().to_vec()),
            (3, 32, 0.5f32.to_le_bytes().to_vec()),
        ] {
            let mut f = b"fmt ".to_vec();
            f.extend_from_slice(&40u32.to_le_bytes());
            f.extend_from_slice(&0xFFFEu16.to_le_bytes());
            f.extend_from_slice(&1u16.to_le_bytes());
            f.extend_from_slice(&24_000u32.to_le_bytes());
            f.extend_from_slice(&(24_000 * u32::from(bits / 8)).to_le_bytes());
            f.extend_from_slice(&(bits / 8).to_le_bytes());
            f.extend_from_slice(&bits.to_le_bytes());
            f.extend_from_slice(&22u16.to_le_bytes());
            f.extend_from_slice(&bits.to_le_bytes());
            f.extend_from_slice(&4u32.to_le_bytes());
            f.extend_from_slice(&sub.to_le_bytes());
            f.extend_from_slice(&[0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
            let clip = decode_wav(&riff(&[f, data_chunk(&data, None)])).unwrap();
            assert!(close(clip.samples[0], 0.5), "sub-format {sub}");
        }
    }

    #[test]
    fn extensible_with_other_sub_format_is_rejected() {
        let mut f = b"fmt ".to_vec();
        f.extend_from_slice(&40u32.to_le_bytes());
        f.extend_from_slice(&0xFFFEu16.to_le_bytes());
        f.extend_from_slice(&[
            1, 0, 0x80, 0x5D, 0, 0, 0, 0, 0, 0, 2, 0, 16, 0, 22, 0, 16, 0,
        ]);
        f.extend_from_slice(&[0; 4]);
        f.extend_from_slice(&6u16.to_le_bytes()); // A-law
        f.extend_from_slice(&[0; 14]);
        let bytes = riff(&[f, data_chunk(&[0, 0], None)]);
        assert!(err(&bytes).contains("encoding 6"));
    }

    #[test]
    fn streaming_sizes_read_to_the_end_in_whole_frames() {
        let samples: Vec<u8> = [1000i16, 2000, 3000]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        for declared in [0, 0xFFFF_FFFF, 1_000_000] {
            let mut data = samples.clone();
            data.push(7); // half a frame at the end
            let bytes = riff(&[
                fmt_chunk(1, 1, 16_000, 16),
                data_chunk(&data, Some(declared)),
            ]);
            assert_eq!(
                decode_wav(&bytes).unwrap().samples.len(),
                3,
                "size {declared}"
            );
        }
    }

    #[test]
    fn skips_unknown_chunks_with_odd_padding() {
        let mut junk = b"LIST".to_vec();
        junk.extend_from_slice(&3u32.to_le_bytes());
        junk.extend_from_slice(&[1, 2, 3, 0]); // 3 bytes plus the pad byte
        let data: Vec<u8> = 16_384i16.to_le_bytes().to_vec();
        let bytes = riff(&[junk, fmt_chunk(1, 1, 16_000, 16), data_chunk(&data, None)]);
        let clip = decode_wav(&bytes).unwrap();
        assert!(close(clip.samples[0], 0.5));
    }

    #[test]
    fn rejects_empty_garbage_and_truncated_input() {
        assert!(err(&[]).contains("cannot play"));
        assert!(err(b"hello world, definitely not audio").contains("not a WAV"));
        assert!(err(b"RIFF\0\0\0\0WAVE").contains("no audio data"));
        let good = wav(1, 1, 16_000, 16, &[0; 8]);
        for cut in 0..44 {
            assert!(decode_wav(&good[..cut]).is_err(), "cut at {cut}");
        }
        // data before fmt
        let bytes = riff(&[data_chunk(&[0; 4], None), fmt_chunk(1, 1, 16_000, 16)]);
        assert!(err(&bytes).contains("no format"));
        // a chunk size that overflows the walk
        let mut huge = b"RIFF\0\0\0\0WAVEJUNK".to_vec();
        huge.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        assert!(decode_wav(&huge).is_err());
    }

    #[test]
    fn rejects_unsupported_shapes() {
        assert!(err(&wav(1, 9, 16_000, 16, &[0; 18])).contains("9 channels"));
        assert!(err(&wav(1, 0, 16_000, 16, &[0; 4])).contains("0 channels"));
        assert!(err(&wav(1, 1, 4_000, 16, &[0; 4])).contains("4000 Hz"));
        assert!(err(&wav(1, 1, 400_000, 16, &[0; 4])).contains("400000 Hz"));
        assert!(err(&wav(1, 1, 16_000, 12, &[0; 4])).contains("12 bits"));
        assert!(err(&wav(3, 1, 16_000, 16, &[0; 4])).contains("16 bits"));
        assert!(err(&wav(2, 1, 16_000, 4, &[0; 4])).contains("encoding 2"));
    }

    #[test]
    fn refuses_more_than_thirty_minutes() {
        let at_cap = 30 * 60 * 8_000usize;
        let too_long = vec![128u8; at_cap + 1];
        assert!(err(&wav(1, 1, 8_000, 8, &too_long)).contains("30 minutes"));
        assert_eq!(
            decode_wav(&wav(1, 1, 8_000, 8, &too_long[..at_cap]))
                .unwrap()
                .samples
                .len(),
            at_cap
        );
    }

    #[test]
    fn a_huge_claimed_size_allocates_only_what_is_present() {
        // Claims 4 GiB at 192 kHz, 8 channels, 32 bit; carries one frame.
        let bytes = riff(&[
            fmt_chunk(1, 8, 192_000, 32),
            data_chunk(&[0; 32], Some(0xFFFF_FFFE)),
        ]);
        assert_eq!(decode_wav(&bytes).unwrap().samples.len(), 1);
    }

    #[test]
    fn downmixes_stereo_by_averaging() {
        let data: Vec<u8> = [16_384i16, -16_384, 32_767, 0]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let clip = decode_wav(&wav(1, 2, 16_000, 16, &data)).unwrap();
        assert_eq!(clip.samples.len(), 2);
        assert!(close(clip.samples[0], 0.0));
        assert!(close(clip.samples[1], 0.5));
    }

    #[test]
    fn clip_seconds() {
        let clip = Clip {
            samples: vec![0.0; 12_000],
            sample_rate: 24_000,
        };
        assert!(close(clip.seconds(), 0.5));
    }

    #[test]
    fn resample_doubles_length_and_keeps_endpoints() {
        let input: Vec<f32> = (0..100).map(|i| i as f32 / 100.0).collect();
        let out = resample(&input, 24_000, 48_000);
        assert_eq!(out.len(), 200);
        assert!(close(out[0], input[0]));
        assert!(close(out[1], 0.005)); // midpoint
        assert!(close(out[199], input[99]));
        assert_eq!(resample(&input, 48_000, 24_000).len(), 50);
    }

    #[test]
    fn resample_same_rate_is_identity_and_edges_are_safe() {
        let input = vec![0.1, -0.2, 0.3];
        assert_eq!(resample(&input, 16_000, 16_000), input);
        assert!(resample(&[], 16_000, 48_000).is_empty());
        assert!(resample(&input, 0, 48_000).is_empty());
        assert!(resample(&input, 16_000, 0).is_empty());
        assert_eq!(resample(&[0.5], 8_000, 48_000), vec![0.5; 6]);
    }

    #[test]
    fn queue_pushes_pops_counts_and_clears() {
        let mut q = Queue::default();
        assert_eq!(q.pop(), 0.0);
        q.push(&[0.1, 0.2, 0.3]);
        assert_eq!(q.remaining(), 3);
        assert_eq!(q.pop(), 0.1);
        q.clear();
        assert_eq!(q.remaining(), 0);
        assert_eq!(q.pop(), 0.0);
    }

    #[test]
    fn output_copies_mono_to_every_channel_then_goes_silent() {
        let mut q = Queue::default();
        q.push(&[0.5, -0.5]);
        let mut out = [9.0f32; 9];
        write_frames(&mut q, &mut out, 3, 1.0, false);
        assert_eq!(out, [0.5, 0.5, 0.5, -0.5, -0.5, -0.5, 0.0, 0.0, 0.0]);
        assert_eq!(q.remaining(), 0);
    }

    #[test]
    fn output_converts_to_integer_formats() {
        let mut q = Queue::default();
        q.push(&[0.5]);
        let mut signed = [1i16; 4];
        write_frames(&mut q, &mut signed, 2, 1.0, false);
        assert_eq!(signed[0], 16_384);
        assert_eq!(signed[1], 16_384);
        assert_eq!(signed[2], 0);
        let mut unsigned = [1u16; 2];
        write_frames(&mut Queue::default(), &mut unsigned, 2, 1.0, false);
        assert_eq!(unsigned, [32_768, 32_768]); // silence is the midpoint
    }

    #[test]
    fn pause_outputs_silence_without_draining_queue() {
        let mut q = Queue::default();
        q.push(&[0.4, -0.4]);
        let mut out = [1.0f32; 4];
        write_frames(&mut q, &mut out, 2, 1.0, true);
        assert_eq!(out, [0.0; 4]);
        assert_eq!(q.remaining(), 2, "paused audio stays queued");
        write_frames(&mut q, &mut out, 2, 1.0, false);
        assert_eq!(out, [0.4, 0.4, -0.4, -0.4]);
        assert_eq!(q.remaining(), 0);
    }

    #[test]
    fn gain_boosts_quiet_samples_and_soft_limits_peaks() {
        let mut q = Queue::default();
        q.push(&[0.2, 0.8]);
        let mut out = [0.0f32; 2];
        write_frames(&mut q, &mut out, 1, 2.0, false);
        assert!(close(out[0], 0.4), "linear below knee: {}", out[0]);
        assert!(
            out[1] > 0.85 && out[1] < 1.0,
            "boosted peak is softly limited: {}",
            out[1]
        );
        assert_eq!(soft_limit(f32::NAN), 0.0);
    }

    #[test]
    fn normalize_lifts_quiet_speech_and_ignores_silence() {
        let mut quiet = Clip {
            samples: (0..2400)
                .map(|i| {
                    if i < 1200 {
                        0.0 // leading silence should not pull active RMS down
                    } else {
                        0.05 * (i as f32 * 0.1).sin()
                    }
                })
                .collect(),
            sample_rate: 24_000,
        };
        normalize_clip(&mut quiet);
        let active: Vec<f32> = quiet.samples[1200..].to_vec();
        let rms = (active.iter().map(|s| s * s).sum::<f32>() / active.len() as f32).sqrt();
        assert!(
            (rms - TARGET_RMS).abs() < 0.02,
            "normalized active rms {rms} near {TARGET_RMS}"
        );
        assert!(
            quiet.samples.iter().all(|s| s.abs() <= 1.0),
            "never clips past 1.0"
        );

        let mut silent = Clip {
            samples: vec![0.0; 100],
            sample_rate: 24_000,
        };
        normalize_clip(&mut silent);
        assert!(silent.samples.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn apply_gain_scales_and_limits_safely() {
        let mut clip = Clip {
            samples: vec![0.25, -0.25, 0.9],
            sample_rate: 24_000,
        };
        apply_gain(&mut clip, 2.0);
        assert!(close(clip.samples[0], 0.5));
        assert!(close(clip.samples[1], -0.5));
        assert!(clip.samples[2] > 0.9 && clip.samples[2] < 1.0);
    }
}

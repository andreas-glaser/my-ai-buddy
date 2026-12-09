//! Decoding an audio file the speech server refused as too long, so it can be
//! sent in pieces: Symphonia decodes (plus `symphonia-opus` for Opus), the
//! samples are mixed down to mono, resampled to 16 kHz, and cut into pieces of
//! at most a minute at the quietest spot. Everything streams: only the piece in
//! progress is ever held in memory. Nothing here logs or keeps audio.

use std::io::Cursor;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::common::Tier;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;

use crate::audio::TARGET_RATE;

const RATE: usize = TARGET_RATE as usize;
/// The longest piece sent to the server.
const MAX_PIECE_SECS: usize = 60;
/// A piece is never cut before this.
const MIN_PIECE_SECS: usize = 40;
/// The cut is looked for in frames of this length.
const FRAME: usize = RATE / 10;
const MAX_PIECE: usize = MAX_PIECE_SECS * RATE;
const MIN_PIECE: usize = MIN_PIECE_SECS * RATE;
/// Pieces quieter than this RMS (of 32767) are not sent: a server may invent
/// text for silence.
const SILENT_RMS: f64 = 20.0;
/// Pieces shorter than this are not worth a request.
const MIN_SENT: usize = RATE / 10;
/// The most audio that is split.
const MAX_AUDIO_SECS: u64 = 3 * 3600;
const MAX_SAMPLES: u64 = MAX_AUDIO_SECS * TARGET_RATE as u64;
/// Pieces are about this long on average, for estimating how many there are.
const TYPICAL_PIECE_SECS: f64 = 50.0;
/// Highest input sample rate taken.
const MAX_INPUT_RATE: u32 = 384_000;
/// Consecutive undecodable packets before the file is given up on.
const MAX_BAD_PACKETS: u32 = 200;

/// Why a piece could not be produced.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// The caller's cancel flag was set.
    Cancelled,
    /// The file could not be decoded; the text says why, without content.
    Failed(String),
}

fn failed<T>(why: impl Into<String>) -> Result<T, Error> {
    Err(Error::Failed(why.into()))
}

// ---------------------------------------------------------------- splitting

/// Cuts a stream of 16 kHz mono samples into pieces of at most
/// [`MAX_PIECE_SECS`]. Once a full piece's length is buffered, it is cut at the
/// middle of the quietest stretch of 100 ms frames between
/// [`MIN_PIECE_SECS`] and [`MAX_PIECE_SECS`], so words are not split; with no
/// clearly quiet stretch it is cut at the maximum.
#[derive(Default)]
pub struct Splitter {
    buf: Vec<i16>,
}

impl Splitter {
    pub fn push(&mut self, samples: &[i16]) {
        self.buf.extend_from_slice(samples);
    }

    /// The next piece, once enough is buffered.
    pub fn next_piece(&mut self) -> Option<Vec<i16>> {
        if self.buf.len() < MAX_PIECE {
            return None;
        }
        let cut = cut_point(&self.buf[MIN_PIECE..MAX_PIECE]) + MIN_PIECE;
        let rest = self.buf.split_off(cut);
        Some(std::mem::replace(&mut self.buf, rest))
    }

    /// Whatever is left at the end of the stream (call [`Self::next_piece`]
    /// until it returns `None` first).
    pub fn finish(&mut self) -> Option<Vec<i16>> {
        (!self.buf.is_empty()).then(|| std::mem::take(&mut self.buf))
    }
}

/// Where to cut inside `window` (the span from the minimum to the maximum
/// piece length): the middle of the quietest run of frames, or the end when no
/// frame is clearly quieter than the rest.
fn cut_point(window: &[i16]) -> usize {
    let energies: Vec<f64> = window
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(|frame| frame.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>())
        .collect();
    let mean = energies.iter().sum::<f64>() / energies.len().max(1) as f64;
    let Some((best, &lowest)) = energies
        .iter()
        .enumerate()
        .min_by(|a, b| a.1.total_cmp(b.1))
    else {
        return window.len();
    };
    // Less than half the average energy is a pause; anything flatter is not.
    if lowest > mean * 0.5 {
        return window.len();
    }
    let quiet = |e: f64| e <= lowest * 2.0 + 1.0;
    let mut first = best;
    while first > 0 && quiet(energies[first - 1]) {
        first -= 1;
    }
    let mut last = best;
    while last + 1 < energies.len() && quiet(energies[last + 1]) {
        last += 1;
    }
    (first + last + 1) * FRAME / 2
}

/// Whether a piece is too quiet or too short to be worth sending.
pub fn is_silent(piece: &[i16]) -> bool {
    if piece.len() < MIN_SENT {
        return true;
    }
    let energy: f64 = piece.iter().map(|s| f64::from(*s).powi(2)).sum();
    (energy / piece.len() as f64).sqrt() < SILENT_RMS
}

// -------------------------------------------------------------- resampling

/// Zero crossings of the low-pass kernel on each side of a sample: longer is
/// a sharper transition band, 16 keeps speech up to about 6 kHz intact.
const KERNEL_CROSSINGS: f64 = 16.0;
/// The low-pass sits at this fraction of the output's Nyquist frequency.
const CUTOFF: f64 = 0.95;
/// A resampling table larger than this (in samples, 16 MB) is refused. Common
/// rates need a few thousand; only odd rates with no common factor get near it.
const MAX_TABLE: usize = 4_000_000;

/// Streaming mono resampler to 16 kHz: a polyphase windowed-sinc (Blackman)
/// low-pass, so frequencies above 8 kHz are removed before decimation
/// instead of aliasing into speech.
pub struct Resampler {
    /// Output samples per `m` input samples, in lowest terms.
    l: usize,
    m: usize,
    /// Taps on each side of the output position.
    half: usize,
    /// `l` rows of `2 * half` taps, one per fractional phase.
    table: Vec<f32>,
    buf: Vec<f32>,
    /// The input index of `buf[0]`.
    start: i64,
    /// The next output sample's index.
    next: u64,
    total_in: u64,
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

impl Resampler {
    pub fn new(rate: u32) -> Result<Self, String> {
        if rate == 0 || rate > MAX_INPUT_RATE {
            return Err(format!("a sample rate of {rate} Hz is not supported"));
        }
        let g = gcd(rate as usize, RATE);
        let (l, m) = (RATE / g, rate as usize / g);
        let scale = CUTOFF * (f64::from(TARGET_RATE) / f64::from(rate)).min(1.0);
        let half = (KERNEL_CROSSINGS / scale).ceil() as usize;
        if l * 2 * half > MAX_TABLE {
            return Err(format!("a sample rate of {rate} Hz is not supported"));
        }
        let mut table = Vec::with_capacity(l * 2 * half);
        for phase in 0..l {
            let frac = phase as f64 / l as f64;
            let start = table.len();
            for k in 0..2 * half {
                let d = k as f64 - (half as f64 - 1.0) - frac;
                let x = d / half as f64;
                let window = if x.abs() >= 1.0 {
                    0.0
                } else {
                    let a = std::f64::consts::PI * x;
                    0.42 + 0.5 * a.cos() + 0.08 * (2.0 * a).cos()
                };
                let arg = std::f64::consts::PI * scale * d;
                let sinc = if arg.abs() < 1e-12 {
                    1.0
                } else {
                    arg.sin() / arg
                };
                table.push((scale * sinc * window) as f32);
            }
            let sum: f32 = table[start..].iter().sum();
            if sum.abs() > 1e-6 {
                table[start..].iter_mut().for_each(|t| *t /= sum);
            }
        }
        Ok(Self {
            l,
            m,
            half,
            table,
            buf: vec![0.0; half - 1],
            start: -(half as i64 - 1),
            next: 0,
            total_in: 0,
        })
    }

    /// Takes more input; appends the output that is ready to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend_from_slice(input);
        self.total_in += input.len() as u64;
        self.run(out, None);
    }

    /// Ends the stream: flushes the tail.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        self.buf.extend(std::iter::repeat_n(0.0, self.half));
        self.run(out, Some(self.total_in));
    }

    fn run(&mut self, out: &mut Vec<f32>, end: Option<u64>) {
        let taps = 2 * self.half;
        loop {
            let pos = self.next * self.m as u64;
            if end.is_some_and(|total| pos >= total * self.l as u64) {
                break;
            }
            let center = (pos / self.l as u64) as i64;
            let phase = (pos % self.l as u64) as usize;
            if center + self.half as i64 >= self.start + self.buf.len() as i64 {
                break;
            }
            let from = (center - self.half as i64 + 1 - self.start) as usize;
            let row = &self.table[phase * taps..(phase + 1) * taps];
            let acc: f32 = row
                .iter()
                .zip(&self.buf[from..from + taps])
                .map(|(t, x)| t * x)
                .sum();
            out.push(acc);
            self.next += 1;
        }
        let keep = (self.next * self.m as u64 / self.l as u64) as i64 - self.half as i64 + 1;
        if keep > self.start {
            let drop = ((keep - self.start) as usize).min(self.buf.len());
            self.buf.drain(..drop);
            self.start += drop as i64;
        }
    }
}

fn to_i16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
}

// ---------------------------------------------------------------- decoding

fn codecs() -> &'static CodecRegistry {
    static REGISTRY: OnceLock<CodecRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut registry);
        // A fallback, so a first-party Opus decoder would take over by itself.
        registry.register_audio_decoder_at_tier::<symphonia_opus::OpusDecoder>(Tier::Fallback);
        registry
    })
}

/// An audio file being decoded to 16 kHz mono pieces.
pub struct Decoder<'a> {
    reader: Box<dyn FormatReader + 'a>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    /// Set from the first decoded buffer: the input rate and its resampler.
    resampler: Option<(u32, Option<Resampler>)>,
    splitter: Splitter,
    interleaved: Vec<f32>,
    mono: Vec<f32>,
    resampled: Vec<f32>,
    samples: u64,
    duration_secs: Option<f64>,
    bad_packets: u32,
    ended: bool,
}

impl<'a> Decoder<'a> {
    /// Opens the file's bytes; `extension` is only a hint to the prober.
    pub fn open(bytes: &'a [u8], extension: &str) -> Result<Self, String> {
        let source = MediaSourceStream::new(
            Box::new(Cursor::new(bytes)),
            MediaSourceStreamOptions::default(),
        );
        let mut hint = Hint::new();
        hint.with_extension(extension);
        let reader = symphonia::default::get_probe()
            .probe(
                &hint,
                source,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| {
                format!(
                    "this {} file's format was not recognized ({e})",
                    label(extension)
                )
            })?;
        let track = reader
            .default_track(TrackType::Audio)
            .ok_or("it has no audio track")?;
        let Some(CodecParameters::Audio(params)) = &track.codec_params else {
            return Err("its audio track has unknown parameters".into());
        };
        let decoder = codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| {
                format!(
                    "this {} stream could not be decoded ({e})",
                    label(extension)
                )
            })?;
        let duration_secs = match (track.num_frames, params.sample_rate) {
            (Some(frames), Some(rate)) if rate > 0 => Some(frames as f64 / f64::from(rate)),
            _ => track
                .time_base
                .zip(track.duration)
                .and_then(|(base, duration)| base.calc_duration(duration))
                .map(|time| time.as_secs_f64()),
        };
        if duration_secs.is_some_and(|secs| secs > MAX_AUDIO_SECS as f64) {
            return Err(too_long_text());
        }
        let track_id = track.id;
        Ok(Self {
            reader,
            decoder,
            track_id,
            resampler: None,
            splitter: Splitter::default(),
            interleaved: Vec::new(),
            mono: Vec::new(),
            resampled: Vec::new(),
            samples: 0,
            duration_secs,
            bad_packets: 0,
            ended: false,
        })
    }

    /// How many pieces to expect, when the container states its length.
    pub fn estimated_pieces(&self) -> Option<usize> {
        self.duration_secs
            .map(|secs| ((secs / TYPICAL_PIECE_SECS).ceil() as usize).max(1))
    }

    /// Decoded audio so far, in milliseconds.
    pub fn decoded_ms(&self) -> u64 {
        self.samples * 1000 / u64::from(TARGET_RATE)
    }

    /// The next piece of at most a minute; `None` at the end of the file.
    pub fn next_piece(&mut self, cancel: &AtomicBool) -> Result<Option<Vec<i16>>, Error> {
        loop {
            if let Some(piece) = self.splitter.next_piece() {
                return Ok(Some(piece));
            }
            if self.ended {
                return Ok(self.splitter.finish());
            }
            if cancel.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            self.read_packet()?;
        }
    }

    fn read_packet(&mut self) -> Result<(), Error> {
        let packet = match self.reader.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => return self.end(),
            Err(SymphoniaError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return self.end();
            }
            Err(e) => return failed(format!("the file could not be read ({e})")),
        };
        if packet.track_id != self.track_id {
            return Ok(());
        }
        let buffer = match self.decoder.decode(&packet) {
            Ok(buffer) => buffer,
            // A damaged packet is skipped; a stream of them is not worth going on with.
            Err(SymphoniaError::DecodeError(_)) => {
                self.bad_packets += 1;
                return if self.bad_packets > MAX_BAD_PACKETS {
                    failed("the audio is damaged")
                } else {
                    Ok(())
                };
            }
            Err(e) => return failed(format!("the audio could not be decoded ({e})")),
        };
        self.bad_packets = 0;
        let rate = buffer.spec().rate();
        let channels = buffer.spec().channels().count().max(1);
        buffer.copy_to_vec_interleaved::<f32>(&mut self.interleaved);
        self.mono.clear();
        self.mono.extend(
            self.interleaved
                .chunks_exact(channels)
                .map(|frame| frame.iter().sum::<f32>() / channels as f32),
        );
        if self.resampler.is_none() {
            let resampler = if rate == TARGET_RATE {
                None
            } else {
                Some(Resampler::new(rate).map_err(Error::Failed)?)
            };
            self.resampler = Some((rate, resampler));
        }
        let Some((first_rate, resampler)) = &mut self.resampler else {
            return Ok(());
        };
        if *first_rate != rate {
            return failed("the sample rate changes inside the file");
        }
        self.resampled.clear();
        match resampler {
            Some(resampler) => resampler.process(&self.mono, &mut self.resampled),
            None => self.resampled.extend_from_slice(&self.mono),
        }
        self.push_resampled()
    }

    fn end(&mut self) -> Result<(), Error> {
        self.ended = true;
        self.resampled.clear();
        if let Some((_, Some(resampler))) = &mut self.resampler {
            resampler.finish(&mut self.resampled);
        }
        self.push_resampled()
    }

    fn push_resampled(&mut self) -> Result<(), Error> {
        self.samples += self.resampled.len() as u64;
        if self.samples > MAX_SAMPLES {
            return failed(too_long_text());
        }
        let pcm: Vec<i16> = self.resampled.iter().copied().map(to_i16).collect();
        self.splitter.push(&pcm);
        Ok(())
    }
}

fn label(extension: &str) -> String {
    if extension.is_empty() {
        "audio".into()
    } else {
        extension.to_ascii_uppercase()
    }
}

fn too_long_text() -> String {
    format!("the audio is longer than {} hours", MAX_AUDIO_SECS / 3600)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio;

    fn tone(hz: f64, rate: u32, samples: usize, amplitude: f64) -> Vec<f32> {
        (0..samples)
            .map(|i| {
                (amplitude * (2.0 * std::f64::consts::PI * hz * i as f64 / f64::from(rate)).sin())
                    as f32
            })
            .collect()
    }

    /// All pieces of a finished signal.
    fn split_all(samples: &[i16]) -> Vec<Vec<i16>> {
        let mut splitter = Splitter::default();
        splitter.push(samples);
        let mut pieces = Vec::new();
        while let Some(piece) = splitter.next_piece() {
            pieces.push(piece);
        }
        pieces.extend(splitter.finish());
        pieces
    }

    fn pcm(samples: &[f32]) -> Vec<i16> {
        samples.iter().copied().map(to_i16).collect()
    }

    fn resample(input: &[f32], rate: u32, chunk: usize) -> Vec<f32> {
        let mut resampler = Resampler::new(rate).unwrap();
        let mut out = Vec::new();
        for part in input.chunks(chunk) {
            resampler.process(part, &mut out);
        }
        resampler.finish(&mut out);
        out
    }

    fn rms(samples: &[f32]) -> f64 {
        (samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
    }

    /// A 16 kHz tone with silence in `gaps` (seconds).
    fn with_gaps(seconds: usize, gaps: &[(f64, f64)]) -> Vec<i16> {
        let mut samples = pcm(&tone(440.0, TARGET_RATE, seconds * RATE, 0.5));
        for (from, to) in gaps {
            for s in &mut samples[(from * RATE as f64) as usize..(to * RATE as f64) as usize] {
                *s = 0;
            }
        }
        samples
    }

    #[test]
    fn pieces_are_cut_at_the_quiet_gaps() {
        let signal = with_gaps(150, &[(49.8, 50.2), (99.8, 100.2)]);
        let pieces = split_all(&signal);
        assert_eq!(pieces.len(), 3);
        assert!(pieces.iter().all(|p| p.len() <= MAX_PIECE));
        let ends: Vec<f64> = pieces
            .iter()
            .scan(0, |at, p| {
                *at += p.len();
                Some(*at as f64 / RATE as f64)
            })
            .collect();
        assert!((49.8..=50.2).contains(&ends[0]), "first cut {}", ends[0]);
        assert!((99.8..=100.2).contains(&ends[1]), "second cut {}", ends[1]);
        assert_eq!(pieces.concat(), signal, "no sample lost or repeated");
    }

    #[test]
    fn without_a_gap_pieces_are_cut_at_exactly_a_minute() {
        let signal = pcm(&tone(440.0, TARGET_RATE, 150 * RATE, 0.5));
        let pieces = split_all(&signal);
        let lengths: Vec<usize> = pieces.iter().map(Vec::len).collect();
        assert_eq!(lengths, vec![MAX_PIECE, MAX_PIECE, 30 * RATE]);
        assert_eq!(pieces.concat(), signal);
    }

    #[test]
    fn streaming_in_small_chunks_cuts_like_all_at_once() {
        let signal = with_gaps(130, &[(52.0, 52.3)]);
        let mut splitter = Splitter::default();
        let mut pieces = Vec::new();
        for chunk in signal.chunks(12_345) {
            splitter.push(chunk);
            while let Some(piece) = splitter.next_piece() {
                pieces.push(piece);
            }
        }
        pieces.extend(splitter.finish());
        assert_eq!(pieces, split_all(&signal));
    }

    #[test]
    fn silent_and_tiny_pieces_are_skipped() {
        assert!(is_silent(&vec![0; 30 * RATE]));
        assert!(is_silent(&vec![3; 30 * RATE]), "faint noise");
        assert!(is_silent(&[20_000; 10]), "too short to send");
        assert!(!is_silent(&pcm(&tone(300.0, TARGET_RATE, RATE, 0.3))));
        let signal = with_gaps(10, &[(0.0, 10.0)]);
        assert!(split_all(&signal).iter().all(|p| is_silent(p)));
    }

    #[test]
    fn resampling_48k_keeps_length_and_frequency() {
        let input = tone(1000.0, 48_000, 48_000, 0.5);
        let out = resample(&input, 48_000, 4096);
        assert_eq!(out.len(), 16_000);
        let crossings = out.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((999..=1001).contains(&crossings), "{crossings} cycles");
        let level = rms(&out[200..out.len() - 200]);
        assert!((level - 0.5 / 2f64.sqrt()).abs() < 0.01, "level {level}");
    }

    #[test]
    fn resampling_removes_what_would_alias() {
        let input = tone(12_000.0, 48_000, 48_000, 0.5);
        let out = resample(&input, 48_000, 4096);
        let kept = rms(&out[200..out.len() - 200]);
        assert!(kept < 0.5 / 2f64.sqrt() * 0.01, "12 kHz leaves {kept} rms");
    }

    #[test]
    fn resampling_44_1k_and_chunking_do_not_change_the_result() {
        let input = tone(500.0, 44_100, 44_100, 0.4);
        let whole = resample(&input, 44_100, input.len());
        let chunked = resample(&input, 44_100, 1001);
        assert_eq!(whole.len(), 16_000);
        assert_eq!(whole.len(), chunked.len());
        assert!(
            whole
                .iter()
                .zip(&chunked)
                .all(|(a, b)| (a - b).abs() < 1e-5)
        );
    }

    #[test]
    fn upsampling_works_and_odd_rates_are_refused() {
        assert_eq!(
            resample(&tone(300.0, 8_000, 8_000, 0.4), 8_000, 999).len(),
            16_000
        );
        assert!(Resampler::new(0).is_err());
        assert!(Resampler::new(MAX_INPUT_RATE + 1).is_err());
    }

    fn wav_bytes(samples: &[i16], rate: u32) -> Vec<u8> {
        audio::encode_wav(samples, rate)
    }

    fn all_pieces(decoder: &mut Decoder<'_>) -> Vec<Vec<i16>> {
        let cancel = AtomicBool::new(false);
        let mut pieces = Vec::new();
        while let Some(piece) = decoder.next_piece(&cancel).unwrap() {
            pieces.push(piece);
        }
        pieces
    }

    #[test]
    fn a_wav_decodes_through_symphonia() {
        let samples = pcm(&tone(440.0, 16_000, 20_000, 0.5));
        let bytes = wav_bytes(&samples, 16_000);
        let mut decoder = Decoder::open(&bytes, "wav").unwrap();
        assert_eq!(decoder.estimated_pieces(), Some(1));
        let pieces = all_pieces(&mut decoder);
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0].len(), 20_000);
        let worst = pieces[0]
            .iter()
            .zip(&samples)
            .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
            .max()
            .unwrap();
        assert!(worst <= 2, "samples differ by {worst}");
        assert_eq!(decoder.decoded_ms(), 1250);
    }

    #[test]
    fn a_wav_at_48k_comes_out_at_16k() {
        let bytes = wav_bytes(&pcm(&tone(1000.0, 48_000, 96_000, 0.5)), 48_000);
        let mut decoder = Decoder::open(&bytes, "wav").unwrap();
        let pieces = all_pieces(&mut decoder);
        assert_eq!(pieces.concat().len(), 32_000);
        assert_eq!(decoder.decoded_ms(), 2000);
    }

    #[test]
    fn a_long_wav_comes_out_in_pieces_under_a_minute() {
        let bytes = wav_bytes(&with_gaps(130, &[(50.0, 50.4)]), 16_000);
        let mut decoder = Decoder::open(&bytes, "wav").unwrap();
        assert_eq!(decoder.estimated_pieces(), Some(3));
        let pieces = all_pieces(&mut decoder);
        assert!(pieces.iter().all(|p| p.len() <= MAX_PIECE));
        assert_eq!(pieces.concat().len(), 130 * RATE);
    }

    #[test]
    fn what_cannot_be_decoded_is_explained_without_its_content() {
        let err = Decoder::open(&[7u8; 4096], "opus").err().unwrap();
        assert!(err.contains("OPUS"), "{err}");
        let mut bytes = wav_bytes(&[1, 2, 3, 4], 16_000);
        bytes.truncate(10);
        assert!(Decoder::open(&bytes, "wav").is_err());
    }

    #[test]
    fn cancelling_stops_the_decoder() {
        let bytes = wav_bytes(&vec![1000; 40_000], 16_000);
        let mut decoder = Decoder::open(&bytes, "wav").unwrap();
        let cancel = AtomicBool::new(true);
        assert_eq!(decoder.next_piece(&cancel), Err(Error::Cancelled));
    }

    /// One second of a generated 440 Hz sine (ffmpeg, libopus, 16 kbps, no
    /// metadata): no speech, no personal data.
    #[test]
    fn an_ogg_opus_file_decodes_to_16k_mono() {
        let bytes = include_bytes!("testdata/sine-440hz.opus");
        let mut decoder = Decoder::open(bytes, "opus").unwrap();
        let samples = all_pieces(&mut decoder).concat();
        assert!(
            (15_000..=17_000).contains(&samples.len()),
            "{}",
            samples.len()
        );
        let middle: Vec<f32> = samples[2000..samples.len() - 2000]
            .iter()
            .map(|s| f32::from(*s))
            .collect();
        let crossings = middle
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        let seconds = middle.len() as f64 / RATE as f64;
        let hz = crossings as f64 / seconds;
        assert!((430.0..450.0).contains(&hz), "decoded a {hz} Hz tone");
        assert!(rms(&middle) > 1000.0, "the tone is audible");
    }

    #[test]
    fn the_opus_decoder_is_registered() {
        let registry = codecs();
        assert!(
            registry
                .get_audio_decoder(symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS)
                .is_some()
        );
    }
}

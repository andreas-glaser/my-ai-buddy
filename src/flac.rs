//! A small FLAC encoder for recordings: 16 kHz mono 16-bit, lossless, about
//! a third smaller than WAV on speech. Written in-house like the WAV encoder:
//! fixed predictors and Rice coding need no codec crate (RFC 9639).

use crate::audio::TARGET_RATE;

const BLOCK: usize = 4096;
const MAX_ORDER: usize = 4;
const MAX_PARTITION_ORDER: u32 = 5;
/// 15 is the escape code of 4-bit Rice parameters.
const MAX_RICE: u32 = 14;
const SAMPLE_BITS: u32 = 16;

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    pending: u64,
    count: u32,
}

impl BitWriter {
    /// Appends the low `bits` (at most 32) of `value`, highest first.
    fn put(&mut self, value: u32, bits: u32) {
        let mask = (1u64 << bits) - 1;
        self.pending = (self.pending << bits) | (u64::from(value) & mask);
        self.count += bits;
        while self.count >= 8 {
            self.count -= 8;
            self.bytes.push((self.pending >> self.count) as u8);
        }
    }

    fn put_sample(&mut self, sample: i32) {
        self.put(sample as u32, SAMPLE_BITS);
    }

    fn put_rice(&mut self, value: u32, parameter: u32) {
        let mut zeros = value >> parameter;
        while zeros > 0 {
            let run = zeros.min(32);
            self.put(0, run);
            zeros -= run;
        }
        self.put(1, 1);
        self.put(value, parameter);
    }

    fn align(&mut self) {
        if self.count > 0 {
            self.put(0, 8 - self.count);
        }
    }
}

fn crc8(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |crc, byte| {
        (0..8).fold(crc ^ byte, |crc, _| {
            (crc << 1) ^ if crc & 0x80 != 0 { 0x07 } else { 0 }
        })
    })
}

fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |crc, byte| {
        (0..8).fold(crc ^ (u16::from(*byte) << 8), |crc, _| {
            (crc << 1) ^ if crc & 0x8000 != 0 { 0x8005 } else { 0 }
        })
    })
}

/// The frame number in FLAC's UTF-8 style coding.
fn put_frame_number(out: &mut BitWriter, number: u32) {
    if number < 0x80 {
        out.put(number, 8);
        return;
    }
    // Continuation bytes carry 6 bits each; the first byte holds the rest.
    let mut extra = 1;
    while number >> (6 * extra + 6 - extra) != 0 {
        extra += 1;
    }
    let lead = (0xFF00u32 >> (extra + 1)) & 0xFF;
    out.put(lead | (number >> (6 * extra)), 8);
    for i in (0..extra).rev() {
        out.put(0x80 | ((number >> (6 * i)) & 0x3F), 8);
    }
}

/// Signed values folded to unsigned: 0, -1, 1, -2, 2, ...
fn fold(value: i32) -> u32 {
    ((value << 1) ^ (value >> 31)) as u32
}

/// The best Rice parameter for these residuals, and the bits they then take.
fn rice_parameter(residuals: &[u32]) -> (u32, u64) {
    let sum: u64 = residuals.iter().map(|r| u64::from(*r)).sum();
    let mean = sum / residuals.len().max(1) as u64;
    let guess = (64 - mean.leading_zeros()).min(MAX_RICE);
    let cost = |parameter: u32| {
        let quotients: u64 = residuals.iter().map(|r| u64::from(r >> parameter)).sum();
        quotients + residuals.len() as u64 * u64::from(parameter + 1)
    };
    (guess.saturating_sub(1)..=guess)
        .map(|parameter| (parameter, cost(parameter)))
        .min_by_key(|(_, bits)| *bits)
        .unwrap_or((0, cost(0)))
}

/// Rice parameters for the partitions of one block, and the total bits.
fn partitions(residuals: &[u32], block: usize, order: usize, split: u32) -> (Vec<u32>, u64) {
    let size = block >> split;
    let mut parameters = Vec::with_capacity(1 << split);
    let mut bits = 0;
    let mut start = 0;
    for index in 0..1usize << split {
        // The first partition is shorter by the warm-up samples.
        let end = (index + 1) * size - order;
        let (parameter, cost) = rice_parameter(&residuals[start..end]);
        parameters.push(parameter);
        bits += cost + 4;
        start = end;
    }
    (parameters, bits)
}

fn put_subframe(out: &mut BitWriter, block: &[i16]) {
    let samples: Vec<i32> = block.iter().map(|s| i32::from(*s)).collect();
    if samples.iter().all(|s| *s == samples[0]) {
        out.put(0, 8); // constant
        out.put_sample(samples[0]);
        return;
    }
    // Each order's residual is the difference of the one before it.
    let mut residual = samples.clone();
    let mut best = (0, residual.clone());
    let size = |r: &[i32]| r.iter().map(|v| u64::from(v.unsigned_abs())).sum::<u64>();
    let mut smallest = size(&residual);
    for order in 1..=MAX_ORDER.min(samples.len() - 1) {
        residual = residual.windows(2).map(|w| w[1] - w[0]).collect();
        let total = size(&residual);
        if total < smallest {
            smallest = total;
            best = (order, residual.clone());
        }
    }
    let (order, residual) = best;
    let folded: Vec<u32> = residual.into_iter().map(fold).collect();
    let choice = (0..=MAX_PARTITION_ORDER)
        .filter(|split| samples.len().is_multiple_of(1 << split) && samples.len() >> split > order)
        .map(|split| (split, partitions(&folded, samples.len(), order, split)))
        .min_by_key(|(_, (_, bits))| *bits);
    let verbatim_bits = samples.len() as u64 * u64::from(SAMPLE_BITS);
    let overhead = order as u64 * u64::from(SAMPLE_BITS) + 6;
    let Some((split, (parameters, _))) =
        choice.filter(|(_, (_, bits))| bits + overhead < verbatim_bits)
    else {
        out.put(1 << 1, 8); // verbatim
        samples.iter().for_each(|s| out.put_sample(*s));
        return;
    };
    out.put((0b001000 | order as u32) << 1, 8);
    samples[..order].iter().for_each(|s| out.put_sample(*s));
    out.put(0, 2); // Rice coding with 4-bit parameters
    out.put(split, 4);
    let mut start = 0;
    for (index, parameter) in parameters.into_iter().enumerate() {
        let end = (index + 1) * (samples.len() >> split) - order;
        out.put(parameter, 4);
        folded[start..end]
            .iter()
            .for_each(|r| out.put_rice(*r, parameter));
        start = end;
    }
}

fn put_frame(out: &mut Vec<u8>, number: u32, block: &[i16]) {
    let mut frame = BitWriter::default();
    frame.put(0xFFF8, 16); // sync code, fixed block size
    // Block size from a 16-bit field after the frame number; 16 kHz.
    frame.put(0x75, 8);
    frame.put(0x08, 8); // mono, 16 bits per sample
    put_frame_number(&mut frame, number);
    frame.put(block.len() as u32 - 1, 16);
    let header = crc8(&frame.bytes);
    frame.put(u32::from(header), 8);
    put_subframe(&mut frame, block);
    frame.align();
    let footer = crc16(&frame.bytes);
    frame.put(u32::from(footer), 16);
    out.extend_from_slice(&frame.bytes);
}

// Reuse(audio, flac, encode): compress 16 kHz mono samples losslessly
/// A FLAC file of 16 kHz mono samples.
pub fn encode(samples: &[i16]) -> Vec<u8> {
    let mut head = BitWriter::default();
    head.put(u32::from_be_bytes(*b"fLaC"), 32);
    head.put(0x80, 8); // the last metadata block: STREAMINFO
    head.put(34, 24);
    head.put(BLOCK as u32, 16);
    head.put(BLOCK as u32, 16);
    head.put(0, 24); // smallest and largest frame: unknown
    head.put(0, 24);
    head.put(TARGET_RATE, 20);
    head.put(0, 3); // channels - 1
    head.put(SAMPLE_BITS - 1, 5);
    let total = samples.len() as u64;
    head.put((total >> 32) as u32, 4);
    head.put(total as u32, 32);
    let mut out = head.bytes;
    out.extend_from_slice(&[0; 16]); // MD5: not computed
    for (number, block) in samples.chunks(BLOCK).enumerate() {
        put_frame(&mut out, number as u32, block);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_decode::Decoder;
    use std::sync::atomic::AtomicBool;

    fn decode(bytes: &[u8]) -> Vec<i16> {
        let mut decoder = Decoder::open(bytes, "flac").unwrap();
        let cancel = AtomicBool::new(false);
        let mut out = Vec::new();
        while let Some(piece) = decoder.next_piece(&cancel).unwrap() {
            out.extend(piece);
        }
        out
    }

    fn assert_lossless(samples: &[i16]) {
        let decoded = decode(&encode(samples));
        assert_eq!(decoded.len(), samples.len());
        // The decoder goes through f32 and back, which may round by one.
        let worst = decoded
            .iter()
            .zip(samples)
            .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
            .max();
        assert!(worst <= Some(1), "samples differ by {worst:?}");
    }

    fn noise(len: usize, shift: u32) -> Vec<i16> {
        let mut state = 0x1234_5678u32;
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((state >> 16) as i16) >> shift
            })
            .collect()
    }

    fn hum(len: usize) -> Vec<i16> {
        (0..len)
            .zip(noise(len, 9))
            .map(|(i, n)| ((i as f32 * 0.05).sin() * 6000.0) as i16 + n)
            .collect()
    }

    #[test]
    fn speech_like_sound_shrinks_and_comes_back() {
        let samples = hum(3 * BLOCK + 777);
        let bytes = encode(&samples);
        assert!(
            bytes.len() < samples.len() * 2 * 6 / 10,
            "{} bytes for {} samples",
            bytes.len(),
            samples.len()
        );
        assert_lossless(&samples);
    }

    #[test]
    fn hard_signals_survive() {
        assert_lossless(&noise(2 * BLOCK, 0));
        assert_lossless(&vec![0; BLOCK + 1]);
        let square: Vec<i16> = (0..BLOCK)
            .map(|i| if i % 2 == 0 { i16::MIN } else { i16::MAX })
            .collect();
        assert_lossless(&square);
        let mut click = vec![0; BLOCK];
        click[2000] = i16::MIN;
        assert_lossless(&click);
    }

    #[test]
    fn every_short_last_block_survives() {
        for extra in [1, 2, 3, 4, 5, 15, 16, 17, 31, 33] {
            assert_lossless(&hum(BLOCK + extra));
        }
    }

    #[test]
    fn frame_numbers_past_one_and_two_bytes_decode() {
        assert_lossless(&hum(2100 * BLOCK));
        let coded = |n| {
            let mut out = BitWriter::default();
            put_frame_number(&mut out, n);
            out.bytes
        };
        assert_eq!(coded(0x7F), [0x7F]);
        assert_eq!(coded(0x80), [0xC2, 0x80]);
        assert_eq!(coded(0x7FF), [0xDF, 0xBF]);
        assert_eq!(coded(0x800), [0xE0, 0xA0, 0x80]);
        assert_eq!(coded(0xFFFF), [0xEF, 0xBF, 0xBF]);
    }

    #[test]
    fn checksums_match_known_values() {
        assert_eq!(crc8(b"123456789"), 0xF4);
        assert_eq!(crc16(b"123456789"), 0xFEE8);
    }
}

//! Pure-Rust QOA (Quite OK Audio) frame encoder and decoder.
//!
//! Implements the exact QOA adaptive LMS algorithm by Dominic Szablewski (MIT):
//! - Zero external / C dependencies
//! - Zero lookahead latency (each 20 ms chunk is a self-contained QOA frame)
//! - ~4.75× compression at 48 kHz stereo (960 samples/ch: 808 B vs 3,840 B PCM, ~323 kbps)

use std::fmt;

pub const QOA_LMS_LEN: usize = 4;
pub const QOA_SLICE_LEN: usize = 20;
pub const QOA_SLICES_PER_FRAME: usize = 256;
pub const QOA_FRAME_LEN: usize = QOA_SLICES_PER_FRAME * QOA_SLICE_LEN;
pub const QOA_MAX_CHANNELS: usize = 8;
pub const QOA_FRAME_HEADER_BYTES: usize = 8;
pub const QOA_LMS_STATE_BYTES: usize = QOA_LMS_LEN * 2 * 2;

const QOA_MAX_SAMPLERATE: u32 = 0x00ff_ffff;

/// Quantization lookup table mapping clamped `scaled + 8` (`0..=16`) to 3-bit quantized index (`0..=7`).
pub const QOA_QUANT_TAB: [i32; 17] = [
    7, 7, 7, 5, 5, 3, 3, 1, // -8..-1
    0, // 0
    0, 2, 2, 4, 4, 6, 6, 6, // 1..8
];

/// Scalefactor lookup table: `round((s + 1)^2.75)` for `s in 0..16`.
pub const QOA_SCALEFACTOR_TAB: [i32; 16] = [
    1, 7, 21, 45, 84, 138, 211, 304, 421, 562, 731, 928, 1157, 1419, 1715, 2048,
];

/// Fixed-point 16-bit reciprocal table: `ceil(65536 / QOA_SCALEFACTOR_TAB[s])`.
pub const QOA_RECIPROCAL_TAB: [i32; 16] = [
    65536, 9363, 3121, 1457, 781, 475, 311, 216, 156, 117, 90, 71, 57, 47, 39, 32,
];

/// Dequantization lookup table: `round_half_away_from_zero(sf * [0.75, -0.75, 2.5, -2.5, 4.5, -4.5, 7, -7])`.
pub const QOA_DEQUANT_TAB: [[i32; 8]; 16] = [
    [1, -1, 3, -3, 5, -5, 7, -7],
    [5, -5, 18, -18, 32, -32, 49, -49],
    [16, -16, 53, -53, 95, -95, 147, -147],
    [34, -34, 113, -113, 203, -203, 315, -315],
    [63, -63, 210, -210, 378, -378, 588, -588],
    [104, -104, 345, -345, 621, -621, 966, -966],
    [158, -158, 528, -528, 950, -950, 1477, -1477],
    [228, -228, 760, -760, 1368, -1368, 2128, -2128],
    [316, -316, 1053, -1053, 1895, -1895, 2947, -2947],
    [422, -422, 1405, -1405, 2529, -2529, 3934, -3934],
    [548, -548, 1828, -1828, 3290, -3290, 5117, -5117],
    [696, -696, 2320, -2320, 4176, -4176, 6496, -6496],
    [868, -868, 2893, -2893, 5207, -5207, 8099, -8099],
    [1064, -1064, 3548, -3548, 6386, -6386, 9933, -9933],
    [1286, -1286, 4288, -4288, 7718, -7718, 12005, -12005],
    [1536, -1536, 5120, -5120, 9216, -9216, 14336, -14336],
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QoaError {
    InvalidChannels(u8),
    InvalidSampleRate(u32),
    InvalidSampleCount(usize),
    UnalignedPcmBytes(usize),
    TruncatedFrame { expected: usize, actual: usize },
    InvalidFrameSize { declared: usize, expected: usize },
}

impl fmt::Display for QoaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidChannels(c) => {
                write!(f, "invalid QOA channel count {c} (expected 1..={QOA_MAX_CHANNELS})")
            }
            Self::InvalidSampleRate(r) => {
                write!(f, "invalid QOA sample rate {r} (expected 1..={QOA_MAX_SAMPLERATE})")
            }
            Self::InvalidSampleCount(n) => {
                write!(f, "invalid QOA frame sample count {n} (expected 1..={QOA_FRAME_LEN})")
            }
            Self::UnalignedPcmBytes(len) => {
                write!(f, "PCM byte length {len} is not aligned to channel frame size")
            }
            Self::TruncatedFrame { expected, actual } => {
                write!(f, "truncated QOA frame: expected {expected} bytes, got {actual}")
            }
            Self::InvalidFrameSize { declared, expected } => {
                write!(f, "invalid QOA frame size header: declared {declared}, expected {expected}")
            }
        }
    }
}

impl std::error::Error for QoaError {}

/// Per-channel 4-tap Least Mean Squares (LMS) adaptive predictor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QoaLms {
    pub history: [i32; QOA_LMS_LEN],
    pub weights: [i32; QOA_LMS_LEN],
}

impl Default for QoaLms {
    fn default() -> Self {
        Self::new()
    }
}

impl QoaLms {
    #[inline]
    pub const fn new() -> Self {
        Self {
            history: [0; QOA_LMS_LEN],
            weights: [0, 0, -(1 << 13), 1 << 14],
        }
    }

    #[inline]
    pub fn predict(&self) -> i32 {
        let mut prediction: i64 = 0;
        for i in 0..QOA_LMS_LEN {
            prediction += i64::from(self.weights[i]) * i64::from(self.history[i]);
        }
        (prediction >> 13) as i32
    }

    #[inline]
    pub fn update(&mut self, sample: i32, residual: i32) {
        let delta = residual >> 4;
        for i in 0..QOA_LMS_LEN {
            self.weights[i] += if self.history[i] < 0 { -delta } else { delta };
        }
        for i in 0..(QOA_LMS_LEN - 1) {
            self.history[i] = self.history[i + 1];
        }
        self.history[QOA_LMS_LEN - 1] = sample;
    }

    #[inline]
    fn clamp_state_to_i16(&mut self) {
        for h in &mut self.history {
            *h = (*h).clamp(i32::from(i16::MIN), i32::from(i16::MAX));
        }
        for w in &mut self.weights {
            *w = (*w).clamp(i32::from(i16::MIN), i32::from(i16::MAX));
        }
    }
}

#[inline]
fn clamp_s16(v: i32) -> i32 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX))
}

#[inline]
fn qoa_div(v: i32, scalefactor: usize) -> i32 {
    let reciprocal = QOA_RECIPROCAL_TAB[scalefactor];
    let n = ((i64::from(v) * i64::from(reciprocal) + (1 << 15)) >> 16) as i32;
    let v_sign = i32::from(v > 0) - i32::from(v < 0);
    let n_sign = i32::from(n > 0) - i32::from(n < 0);
    n + v_sign - n_sign
}

/// Computes the exact serialized byte size of a QOA frame for `channels` and `samples_per_channel`.
#[inline]
pub fn qoa_frame_size(channels: usize, samples_per_channel: usize) -> usize {
    let slices = samples_per_channel.div_ceil(QOA_SLICE_LEN);
    QOA_FRAME_HEADER_BYTES + channels * QOA_LMS_STATE_BYTES + slices * channels * 8
}

/// Stateful per-channel QOA frame encoder.
#[derive(Debug, Clone)]
pub struct QoaEncoder {
    rate: u32,
    channels: u8,
    lms: [QoaLms; QOA_MAX_CHANNELS],
    prev_scalefactor: [usize; QOA_MAX_CHANNELS],
    scratch_pcm: Vec<i16>,
}

impl QoaEncoder {
    pub fn new(rate: u32, channels: u8) -> Result<Self, QoaError> {
        if channels == 0 || usize::from(channels) > QOA_MAX_CHANNELS {
            return Err(QoaError::InvalidChannels(channels));
        }
        if rate == 0 || rate > QOA_MAX_SAMPLERATE {
            return Err(QoaError::InvalidSampleRate(rate));
        }
        Ok(Self {
            rate,
            channels,
            lms: [QoaLms::new(); QOA_MAX_CHANNELS],
            prev_scalefactor: [0; QOA_MAX_CHANNELS],
            scratch_pcm: Vec::new(),
        })
    }

    #[inline]
    pub fn rate(&self) -> u32 {
        self.rate
    }

    #[inline]
    pub fn channels(&self) -> u8 {
        self.channels
    }

    /// Resets per-channel LMS predictors and scalefactor hints (e.g., on mute or silence gap).
    pub fn reset(&mut self) {
        self.lms = [QoaLms::new(); QOA_MAX_CHANNELS];
        self.prev_scalefactor = [0; QOA_MAX_CHANNELS];
    }

    /// Encodes interleaved `i16` PCM samples into a self-contained QOA frame appended to `out`.
    /// Returns the number of bytes appended.
    pub fn encode_frame_into(&mut self, pcm: &[i16], out: &mut Vec<u8>) -> Result<usize, QoaError> {
        let channels = usize::from(self.channels);
        if pcm.is_empty() || pcm.len() % channels != 0 {
            return Err(QoaError::InvalidSampleCount(pcm.len() / channels));
        }
        let samples = pcm.len() / channels;
        if samples == 0 || samples > QOA_FRAME_LEN {
            return Err(QoaError::InvalidSampleCount(samples));
        }

        let fsize = qoa_frame_size(channels, samples);
        out.reserve(fsize);

        // 8-byte big-endian QOA frame header:
        // [0] channels (u8), [1..4] samplerate (u24 BE), [4..6] samples (u16 BE), [6..8] fsize (u16 BE)
        out.push(self.channels);
        out.push(((self.rate >> 16) & 0xff) as u8);
        out.push(((self.rate >> 8) & 0xff) as u8);
        out.push((self.rate & 0xff) as u8);
        out.extend_from_slice(&(samples as u16).to_be_bytes());
        out.extend_from_slice(&(fsize as u16).to_be_bytes());

        // Write initial per-channel LMS state (16 bytes/ch: 4x i16 history + 4x i16 weights BE).
        // Clamp state in-place so encoder and decoder begin every frame identically.
        for c in 0..channels {
            self.lms[c].clamp_state_to_i16();
            for h in self.lms[c].history {
                out.extend_from_slice(&(h as i16).to_be_bytes());
            }
            for w in self.lms[c].weights {
                out.extend_from_slice(&(w as i16).to_be_bytes());
            }
        }

        // Encode interleaved 20-sample slices per channel.
        let mut sample_index = 0usize;
        while sample_index < samples {
            let slice_len = (samples - sample_index).min(QOA_SLICE_LEN);
            for c in 0..channels {
                let prev_sf = self.prev_scalefactor[c];
                let mut best_rank = u64::MAX;
                let mut best_slice = 0u64;
                let mut best_lms = self.lms[c];
                let mut best_sf = prev_sf;

                for sfi in 0..16 {
                    let sf = (sfi + prev_sf) & 15;
                    let mut lms = self.lms[c];
                    let mut slice = sf as u64;
                    let mut current_rank = 0u64;

                    for si in 0..slice_len {
                        let sample = i32::from(pcm[(sample_index + si) * channels + c]);
                        let predicted = lms.predict();
                        let residual = sample - predicted;
                        let scaled = qoa_div(residual, sf);
                        let clamped = scaled.clamp(-8, 8);
                        let quantized = QOA_QUANT_TAB[(clamped + 8) as usize];
                        let dequantized = QOA_DEQUANT_TAB[sf][quantized as usize];
                        let reconstructed = clamp_s16(predicted + dequantized);

                        let weights_penalty = ((i64::from(lms.weights[0]) * i64::from(lms.weights[0])
                            + i64::from(lms.weights[1]) * i64::from(lms.weights[1])
                            + i64::from(lms.weights[2]) * i64::from(lms.weights[2])
                            + i64::from(lms.weights[3]) * i64::from(lms.weights[3]))
                            >> 18)
                            - 0x8ff;
                        let weights_penalty = weights_penalty.max(0) as u64;

                        let error = i64::from(sample - reconstructed);
                        let error_sq = (error * error) as u64;
                        current_rank = current_rank
                            .saturating_add(error_sq)
                            .saturating_add(weights_penalty.saturating_mul(weights_penalty));
                        if current_rank > best_rank {
                            break;
                        }

                        lms.update(reconstructed, dequantized);
                        slice = (slice << 3) | (quantized as u64);
                    }

                    if current_rank < best_rank {
                        best_rank = current_rank;
                        best_slice = slice;
                        best_lms = lms;
                        best_sf = sf;
                    }
                }

                self.prev_scalefactor[c] = best_sf;
                self.lms[c] = best_lms;
                // Left-align partial final slices so sample 0 is always at bits 59..57.
                best_slice <<= (QOA_SLICE_LEN - slice_len) * 3;
                out.extend_from_slice(&best_slice.to_be_bytes());
            }
            sample_index += QOA_SLICE_LEN;
        }

        Ok(fsize)
    }

    /// Encodes interleaved `i16` PCM samples into a newly allocated QOA frame.
    pub fn encode_frame(&mut self, pcm: &[i16]) -> Result<Vec<u8>, QoaError> {
        let channels = usize::from(self.channels);
        let samples = pcm.len() / channels;
        let mut out = Vec::with_capacity(qoa_frame_size(channels, samples.min(QOA_FRAME_LEN)));
        self.encode_frame_into(pcm, &mut out)?;
        Ok(out)
    }

    /// Encodes interleaved s16le PCM bytes into a QOA frame appended to `out` (reusing internal scratch).
    pub fn encode_s16le_into(
        &mut self,
        pcm_le: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<usize, QoaError> {
        let frame_bytes = usize::from(self.channels) * 2;
        if pcm_le.is_empty() || pcm_le.len() % frame_bytes != 0 {
            return Err(QoaError::UnalignedPcmBytes(pcm_le.len()));
        }
        let sample_count = pcm_le.len() / 2;
        self.scratch_pcm.clear();
        self.scratch_pcm.reserve(sample_count);
        for chunk in pcm_le.chunks_exact(2) {
            self.scratch_pcm.push(i16::from_le_bytes([chunk[0], chunk[1]]));
        }
        let pcm = std::mem::take(&mut self.scratch_pcm);
        let res = self.encode_frame_into(&pcm, out);
        self.scratch_pcm = pcm;
        res
    }

    /// Encodes interleaved s16le PCM bytes into a newly allocated QOA frame.
    pub fn encode_s16le(&mut self, pcm_le: &[u8]) -> Result<Vec<u8>, QoaError> {
        let mut out = Vec::new();
        self.encode_s16le_into(pcm_le, &mut out)?;
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedQoaFrame {
    pub rate: u32,
    pub channels: u8,
    pub samples: usize,
    pub pcm: Vec<i16>,
}

/// Decodes a single self-contained QOA frame back into interleaved `i16` PCM samples.
pub fn decode_qoa_frame(bytes: &[u8]) -> Result<DecodedQoaFrame, QoaError> {
    if bytes.len() < QOA_FRAME_HEADER_BYTES {
        return Err(QoaError::TruncatedFrame {
            expected: QOA_FRAME_HEADER_BYTES,
            actual: bytes.len(),
        });
    }

    let channels = bytes[0];
    if channels == 0 || usize::from(channels) > QOA_MAX_CHANNELS {
        return Err(QoaError::InvalidChannels(channels));
    }
    let rate = (u32::from(bytes[1]) << 16) | (u32::from(bytes[2]) << 8) | u32::from(bytes[3]);
    if rate == 0 {
        return Err(QoaError::InvalidSampleRate(rate));
    }
    let samples = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
    if samples == 0 || samples > QOA_FRAME_LEN {
        return Err(QoaError::InvalidSampleCount(samples));
    }
    let declared_fsize = usize::from(u16::from_be_bytes([bytes[6], bytes[7]]));
    let channels_usize = usize::from(channels);
    let expected_fsize = qoa_frame_size(channels_usize, samples);
    if declared_fsize != expected_fsize {
        return Err(QoaError::InvalidFrameSize {
            declared: declared_fsize,
            expected: expected_fsize,
        });
    }
    if bytes.len() < expected_fsize {
        return Err(QoaError::TruncatedFrame {
            expected: expected_fsize,
            actual: bytes.len(),
        });
    }

    let mut offset = QOA_FRAME_HEADER_BYTES;
    let mut lms = [QoaLms::new(); QOA_MAX_CHANNELS];
    for c in 0..channels_usize {
        for i in 0..QOA_LMS_LEN {
            lms[c].history[i] = i32::from(i16::from_be_bytes([bytes[offset], bytes[offset + 1]]));
            offset += 2;
        }
        for i in 0..QOA_LMS_LEN {
            lms[c].weights[i] = i32::from(i16::from_be_bytes([bytes[offset], bytes[offset + 1]]));
            offset += 2;
        }
    }

    let mut pcm = vec![0i16; samples * channels_usize];
    let mut sample_index = 0usize;
    while sample_index < samples {
        let slice_len = (samples - sample_index).min(QOA_SLICE_LEN);
        for c in 0..channels_usize {
            let mut slice = u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap());
            offset += 8;

            let sf = ((slice >> 60) & 0x0f) as usize;
            slice <<= 4;

            for si in 0..slice_len {
                let predicted = lms[c].predict();
                let quantized = ((slice >> 61) & 0x07) as usize;
                let dequantized = QOA_DEQUANT_TAB[sf][quantized];
                let reconstructed = clamp_s16(predicted + dequantized);

                pcm[(sample_index + si) * channels_usize + c] = reconstructed as i16;
                lms[c].update(reconstructed, dequantized);
                slice <<= 3;
            }
        }
        sample_index += QOA_SLICE_LEN;
    }

    Ok(DecodedQoaFrame {
        rate,
        channels,
        samples,
        pcm,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    fn compute_snr_db(orig: &[i16], decoded: &[i16]) -> f64 {
        assert_eq!(orig.len(), decoded.len());
        let mut sig_pow = 0.0f64;
        let mut err_pow = 0.0f64;
        for (&a, &b) in orig.iter().zip(decoded.iter()) {
            let af = f64::from(a);
            let diff = af - f64::from(b);
            sig_pow += af * af;
            err_pow += diff * diff;
        }
        if err_pow == 0.0 {
            return 120.0;
        }
        10.0 * (sig_pow / err_pow).log10()
    }

    #[test]
    fn roundtrip_48khz_stereo_440_880_sine_snr_and_compression() {
        let rate = 48_000u32;
        let channels = 2u8;
        let chunk_samples = 960usize; // 20 ms
        let num_chunks = 10usize;
        let mut enc = QoaEncoder::new(rate, channels).unwrap();

        let mut all_orig = Vec::with_capacity(chunk_samples * num_chunks * 2);
        let mut all_dec = Vec::with_capacity(chunk_samples * num_chunks * 2);
        let mut total_pcm_bytes = 0usize;
        let mut total_qoa_bytes = 0usize;

        for chunk in 0..num_chunks {
            let mut pcm = Vec::with_capacity(chunk_samples * 2);
            for i in 0..chunk_samples {
                let t = (chunk * chunk_samples + i) as f64 / f64::from(rate);
                let l = (20_000.0 * (2.0 * PI * 440.0 * t).sin()).round() as i16;
                let r = (20_000.0 * (2.0 * PI * 880.0 * t).sin()).round() as i16;
                pcm.push(l);
                pcm.push(r);
            }
            let frame = enc.encode_frame(&pcm).unwrap();
            assert_eq!(frame.len(), 808, "960 stereo samples must encode to exactly 808 bytes");
            total_pcm_bytes += pcm.len() * 2;
            total_qoa_bytes += frame.len();

            let dec = decode_qoa_frame(&frame).unwrap();
            assert_eq!(dec.rate, rate);
            assert_eq!(dec.channels, channels);
            assert_eq!(dec.samples, chunk_samples);
            all_orig.extend_from_slice(&pcm);
            all_dec.extend_from_slice(&dec.pcm);
        }

        let snr = compute_snr_db(&all_orig, &all_dec);
        let ratio = total_pcm_bytes as f64 / total_qoa_bytes as f64;
        assert!(
            snr >= 30.0,
            "48kHz stereo 440/880Hz sine SNR too low: {snr:.2} dB"
        );
        assert!(
            ratio >= 4.0,
            "compression ratio too low: {ratio:.3}x"
        );
    }

    #[test]
    fn roundtrip_mixed_speech_like_chirp_snr_and_compression() {
        let rate = 48_000u32;
        let channels = 2u8;
        let chunk_samples = 960usize;
        let num_chunks = 12usize;
        let mut enc = QoaEncoder::new(rate, channels).unwrap();

        let mut all_orig = Vec::new();
        let mut all_dec = Vec::new();
        let mut total_pcm_bytes = 0usize;
        let mut total_qoa_bytes = 0usize;

        for chunk in 0..num_chunks {
            let mut pcm = Vec::with_capacity(chunk_samples * 2);
            for i in 0..chunk_samples {
                let idx = (chunk * chunk_samples + i) as f64;
                let t = idx / f64::from(rate);
                // Speech-like formant + logarithmic pitch glide (180 Hz -> 900 Hz)
                let env = 0.5 + 0.5 * (2.0 * PI * 4.5 * t).sin();
                let f0 = 180.0 + 720.0 * (t / 0.25);
                let l_val = env
                    * (12_000.0 * (2.0 * PI * f0 * t).sin()
                        + 6_000.0 * (2.0 * PI * (2.0 * f0) * t + 0.3).sin()
                        + 3_000.0 * (2.0 * PI * (3.0 * f0) * t + 0.8).sin());
                let r_val = env
                    * (11_000.0 * (2.0 * PI * (f0 * 1.12) * t + 0.2).sin()
                        + 5_500.0 * (2.0 * PI * (2.24 * f0) * t + 1.1).sin()
                        + 2_500.0 * (2.0 * PI * (3.36 * f0) * t + 1.7).sin());
                pcm.push(l_val.round().clamp(-32768.0, 32767.0) as i16);
                pcm.push(r_val.round().clamp(-32768.0, 32767.0) as i16);
            }
            let frame = enc.encode_frame(&pcm).unwrap();
            total_pcm_bytes += pcm.len() * 2;
            total_qoa_bytes += frame.len();
            let dec = decode_qoa_frame(&frame).unwrap();
            all_orig.extend_from_slice(&pcm);
            all_dec.extend_from_slice(&dec.pcm);
        }

        let snr = compute_snr_db(&all_orig, &all_dec);
        let ratio = total_pcm_bytes as f64 / total_qoa_bytes as f64;
        assert!(snr >= 30.0, "mixed chirp SNR too low: {snr:.2} dB");
        assert!(ratio >= 4.0, "mixed chirp ratio too low: {ratio:.3}x");
    }

    #[test]
    fn handles_mono_stereo_non_multiple_of_20_and_silence() {
        for &channels in &[1u8, 2u8] {
            for &samples in &[1usize, 17, 19, 20, 21, 960, 1024] {
                let mut enc = QoaEncoder::new(48_000, channels).unwrap();
                let mut pcm = Vec::with_capacity(samples * usize::from(channels));
                for i in 0..samples {
                    let t = i as f64 / 48_000.0;
                    for c in 0..usize::from(channels) {
                        let freq = 300.0 + (c as f64) * 220.0;
                        pcm.push((16_000.0 * (2.0 * PI * freq * t).sin()).round() as i16);
                    }
                }
                let frame = enc.encode_frame(&pcm).unwrap();
                let dec = decode_qoa_frame(&frame).unwrap();
                assert_eq!(dec.rate, 48_000);
                assert_eq!(dec.channels, channels);
                assert_eq!(dec.samples, samples);
                assert_eq!(dec.pcm.len(), pcm.len());
                if samples >= 17 {
                    let snr = compute_snr_db(&pcm, &dec.pcm);
                    assert!(
                        snr >= 25.0,
                        "channels={channels} samples={samples} SNR={snr:.2} dB"
                    );
                }
            }
        }

        // Pure silence
        let mut enc = QoaEncoder::new(48_000, 2).unwrap();
        let silence = vec![0i16; 960 * 2];
        let frame = enc.encode_frame(&silence).unwrap();
        let dec = decode_qoa_frame(&frame).unwrap();
        assert_eq!(dec.samples, 960);
        let max_abs = dec.pcm.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(max_abs <= 2, "silence decoded residual too large: {max_abs}");
    }

    #[test]
    fn handles_full_scale_clipping_and_s16le_helper() {
        let mut enc = QoaEncoder::new(48_000, 2).unwrap();
        let mut pcm = Vec::with_capacity(960 * 2);
        for i in 0..960 {
            let v = if (i / 4) % 2 == 0 { i16::MAX } else { i16::MIN };
            pcm.push(v);
            pcm.push(if i % 2 == 0 { i16::MIN } else { i16::MAX });
        }
        let mut pcm_le = Vec::with_capacity(pcm.len() * 2);
        for &s in &pcm {
            pcm_le.extend_from_slice(&s.to_le_bytes());
        }

        let mut enc2 = QoaEncoder::new(48_000, 2).unwrap();
        let f1 = enc.encode_frame(&pcm).unwrap();
        let f2 = enc2.encode_s16le(&pcm_le).unwrap();
        assert_eq!(f1, f2, "encode_s16le must produce bit-identical bytes to encode_frame");

        // Second consecutive full-scale frame checks LMS state clamping & stability across frames
        let f3 = enc.encode_frame(&pcm).unwrap();
        let dec1 = decode_qoa_frame(&f1).unwrap();
        let dec3 = decode_qoa_frame(&f3).unwrap();
        assert_eq!(dec1.samples, 960);
        assert_eq!(dec3.samples, 960);

        // Reset restores fresh predictor state
        enc.reset();
        let f_reset = enc.encode_frame(&pcm).unwrap();
        assert_eq!(f_reset, f1);
    }

    #[test]
    fn rejects_malformed_and_truncated_frames() {
        assert!(matches!(
            decode_qoa_frame(&[]),
            Err(QoaError::TruncatedFrame { .. })
        ));
        assert!(matches!(
            decode_qoa_frame(&[2, 0, 0xbb, 0x80, 0, 20]),
            Err(QoaError::TruncatedFrame { .. })
        ));
        // Invalid channels = 0 and 9
        assert!(matches!(
            decode_qoa_frame(&[0, 0, 0xbb, 0x80, 0, 20, 0, 40]),
            Err(QoaError::InvalidChannels(0))
        ));
        assert!(matches!(
            decode_qoa_frame(&[9, 0, 0xbb, 0x80, 0, 20, 0, 40]),
            Err(QoaError::InvalidChannels(9))
        ));
        // Invalid sample rate = 0
        assert!(matches!(
            decode_qoa_frame(&[2, 0, 0, 0, 0, 20, 0, 56]),
            Err(QoaError::InvalidSampleRate(0))
        ));
        // Invalid sample count = 0 and > QOA_FRAME_LEN
        assert!(matches!(
            decode_qoa_frame(&[2, 0, 0xbb, 0x80, 0, 0, 0, 40]),
            Err(QoaError::InvalidSampleCount(0))
        ));
        let over = (QOA_FRAME_LEN as u16 + 1).to_be_bytes();
        assert!(matches!(
            decode_qoa_frame(&[1, 0, 0xbb, 0x80, over[0], over[1], 0, 40]),
            Err(QoaError::InvalidSampleCount(_))
        ));

        // Valid frame then mutate declared fsize and truncate bytes
        let mut enc = QoaEncoder::new(48_000, 2).unwrap();
        let valid = enc.encode_frame(&vec![100i16; 40]).unwrap();
        let mut bad_fsize = valid.clone();
        bad_fsize[7] ^= 1;
        assert!(matches!(
            decode_qoa_frame(&bad_fsize),
            Err(QoaError::InvalidFrameSize { .. })
        ));
        assert!(matches!(
            decode_qoa_frame(&valid[..valid.len() - 1]),
            Err(QoaError::TruncatedFrame { .. })
        ));
    }

    #[test]
    fn lookup_tables_match_official_qoa_spec_formulas() {
        let muls = [0.75f64, -0.75, 2.5, -2.5, 4.5, -4.5, 7.0, -7.0];
        for s in 0..16 {
            let expected_sf = ((s as f64 + 1.0).powf(2.75)).round() as i32;
            assert_eq!(QOA_SCALEFACTOR_TAB[s], expected_sf);
            let expected_rec = (65536 + expected_sf - 1) / expected_sf;
            assert_eq!(QOA_RECIPROCAL_TAB[s], expected_rec);
            for (q, &m) in muls.iter().enumerate() {
                let expected_deq = (f64::from(expected_sf) * m).round() as i32;
                assert_eq!(QOA_DEQUANT_TAB[s][q], expected_deq);
            }
        }
    }
}

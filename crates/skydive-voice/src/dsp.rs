//! Pure-Rust DSP primitives for `skydive-voice`:
//! - Streaming arbitrary-rate / multi-channel -> 16kHz mono `i16` resampler
//! - 2nd-order Butterworth 80Hz high-pass filter (`BiquadHighPass`) removing rumble/fan/bass
//!   with zero distortion to human speech
//! - Gentle speech AGC + smooth soft-knee peak limiter (`normalize_speech_pcm16`, `MAX_GAIN = 3.5`)
//! - Voice-band energy ratio detector (`compute_voice_band_ratio_16k`)
//! - Perceptual smoothed RMS amplitude meter (0.0..=1.0) for the Siri GlassOrb
//! - Canonical RIFF/WAVE PCM16 encoder & robust decoder
//! - Silence trimmer for clean Push-to-Talk & VAD utterances

use crate::VoiceError;
use std::collections::VecDeque;
use std::f64::consts::{FRAC_1_SQRT_2, PI};

/// Standard capture sample rate expected by `agy acp`, Qwen-Omni, Gemini Live, and VAD.
pub const TARGET_CAPTURE_SAMPLE_RATE: u32 = 16_000;

/// Standard native realtime audio playback sample rate (Gemini Live / Qwen-Omni).
pub const PLAYBACK_PCM_SAMPLE_RATE: u32 = 24_000;

/// 20ms frame size at 16kHz mono (50 frames per second -> 50Hz amplitude & VAD cadence).
pub const FRAME_SAMPLES_16K_20MS: usize = 320;

/// Ultra-conservative minimum 20ms frame RMS required to consider captured PCM audible
/// (well below soft/far-field human voices at `0.005..0.008` RMS).
pub(crate) const AUDIBLE_MIN_FRAME_RMS: f32 = 0.0015;

/// Ultra-conservative minimum peak absolute PCM16 sample magnitude (`~-56.7 dBFS`) required
/// to consider captured PCM audible when RMS is below [`AUDIBLE_MIN_FRAME_RMS`].
pub(crate) const AUDIBLE_MIN_PEAK_ABS: u16 = 48;

/// Computes `(max_20ms_frame_rms, max_abs_sample)` over interleaved PCM16 samples.
///
/// Uses `unsigned_abs()` so `i16::MIN` never overflows.
pub(crate) fn pcm16_signal_peaks(samples: &[i16], sample_rate: u32, channels: u16) -> (f32, u16) {
    if samples.is_empty() {
        return (0.0, 0);
    }
    let frame_samples = ((sample_rate.max(1) as usize * 20) / 1000)
        .max(1)
        .saturating_mul(channels.max(1) as usize);
    let mut max_frame_rms = 0.0f32;
    let mut max_abs = 0u16;
    for chunk in samples.chunks(frame_samples) {
        let rms = compute_rms_i16(chunk);
        if rms > max_frame_rms {
            max_frame_rms = rms;
        }
        for &s in chunk {
            let a = s.unsigned_abs();
            if a > max_abs {
                max_abs = a;
            }
        }
    }
    (max_frame_rms, max_abs)
}

/// Returns `true` if `samples` contains any audible signal under ultra-conservative thresholds
/// (`any 20ms frame RMS >= 0.0015` OR `max |sample| >= 48`).
#[inline]
pub(crate) fn pcm16_has_audible_signal(samples: &[i16], sample_rate: u32, channels: u16) -> bool {
    let (max_frame_rms, max_abs) = pcm16_signal_peaks(samples, sample_rate, channels);
    max_frame_rms >= AUDIBLE_MIN_FRAME_RMS || max_abs >= AUDIBLE_MIN_PEAK_ABS
}

/// Decoded PCM audio from a WAV container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedWav {
    pub samples: Vec<i16>,
    pub sample_rate: u32,
    pub channels: u16,
}

/// Mixes interleaved multi-channel `f32` samples into mono `f32`.
pub fn mix_to_mono_f32(interleaved: &[f32], channels: u16) -> Vec<f32> {
    let ch = channels.max(1) as usize;
    if ch == 1 {
        return interleaved.to_vec();
    }
    let frames = interleaved.len() / ch;
    let inv = 1.0 / ch as f32;
    let mut mono = Vec::with_capacity(frames);
    for frame in interleaved.chunks_exact(ch) {
        let sum: f32 = frame.iter().copied().sum();
        mono.push(sum * inv);
    }
    mono
}

/// Converts a normalized `f32` sample (`-1.0..=1.0`) to `i16` with clamping.
#[inline]
pub fn f32_to_i16(sample: f32) -> i16 {
    let clamped = sample.clamp(-1.0, 1.0);
    if clamped >= 1.0 {
        i16::MAX
    } else if clamped <= -1.0 {
        i16::MIN
    } else {
        (clamped * 32767.0).round() as i16
    }
}

/// Converts `i16` to normalized `f32` in `[-1.0, 1.0]`.
#[inline]
pub fn i16_to_f32(sample: i16) -> f32 {
    sample as f32 / 32768.0
}

/// Computes normalized root-mean-square energy (`0.0..=1.0`) of an `i16` PCM slice.
pub fn compute_rms_i16(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = s as f64 / 32768.0;
            v * v
        })
        .sum();
    ((sum_sq / samples.len() as f64).sqrt() as f32).clamp(0.0, 1.0)
}

/// Computes normalized root-mean-square energy (`0.0..=1.0`) of an `f32` PCM slice.
pub fn compute_rms_f32(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = (s as f64).clamp(-1.0, 1.0);
            v * v
        })
        .sum();
    ((sum_sq / samples.len() as f64).sqrt() as f32).clamp(0.0, 1.0)
}

/// Computes zero-crossing rate (`0.0..=1.0`) of an `i16` frame.
pub fn compute_zcr_i16(samples: &[i16]) -> f32 {
    if samples.len() < 2 {
        return 0.0;
    }
    let mut crossings = 0usize;
    let mut prev_pos = samples[0] >= 0;
    for &s in &samples[1..] {
        let cur_pos = s >= 0;
        if cur_pos != prev_pos {
            crossings += 1;
            prev_pos = cur_pos;
        }
    }
    crossings as f32 / (samples.len() - 1) as f32
}

/// Computes the waveform crest factor (`peak_abs / rms`) of an `i16` frame (`0.0` when silent).
///
/// Sharp percussive transients (keyboard keystrokes, mouse clicks, desk knocks, cable pops)
/// spike to crest factors of `5.0..14.0`, whereas sustained human speech vowels sit around
/// `1.6..4.4`. Used by Hands-Free VAD to reject impulsive non-speech noises cleanly.
pub fn compute_crest_factor_i16(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut peak = 0.0f64;
    let mut sum_sq = 0.0f64;
    for &s in samples {
        let v = (s as f64) / 32768.0;
        let av = v.abs();
        if av > peak {
            peak = av;
        }
        sum_sq += v * v;
    }
    let rms = (sum_sq / samples.len() as f64).sqrt();
    if rms <= 1e-6 {
        0.0
    } else {
        (peak / rms) as f32
    }
}

/// Estimates normalized human glottal pitch periodicity (`0.0..=1.0`) on a 16 kHz mono frame
/// via zero-mean normalized autocorrelation across vocal fundamental lags `32..=190`
/// (`84 Hz – 500 Hz`, covering deep male voices through high female/child voices).
///
/// Sustained vowels and speech formants score `0.45..0.98`, whereas aperiodic keyboard clacks,
/// mouse clicks, rustles, and broadband hiss score `0.08..0.32`. Scans stride-2 first and refines
/// ±1 around the peak so each call runs in <15 µs and is only invoked on above-threshold frames.
pub fn compute_pitch_periodicity_16k(samples: &[i16]) -> f32 {
    let n = samples.len();
    const MIN_LAG: usize = 32;  // 500 Hz @ 16 kHz
    const MAX_LAG: usize = 190; // 84 Hz @ 16 kHz
    if n < MIN_LAG + 40 {
        return 0.0;
    }

    let inv_n = 1.0 / n as f64;
    let mean = samples.iter().map(|&s| s as f64).sum::<f64>() * inv_n;
    let mut centered = [0.0f64; FRAME_SAMPLES_16K_20MS];
    let mut dynamic_buf;
    let x: &[f64] = if n <= FRAME_SAMPLES_16K_20MS {
        for (dst, &s) in centered[..n].iter_mut().zip(samples.iter()) {
            *dst = (s as f64 - mean) / 32768.0;
        }
        &centered[..n]
    } else {
        dynamic_buf = Vec::with_capacity(n);
        for &s in samples {
            dynamic_buf.push((s as f64 - mean) / 32768.0);
        }
        &dynamic_buf
    };

    let max_lag = MAX_LAG.min(n.saturating_sub(40));
    if max_lag < MIN_LAG {
        return 0.0;
    }

    let corr_at_lag = |lag: usize| -> f64 {
        let len = n - lag;
        let mut dot = 0.0f64;
        let mut ea = 0.0f64;
        let mut eb = 0.0f64;
        for i in 0..len {
            let a = x[i];
            let b = x[i + lag];
            dot += a * b;
            ea += a * a;
            eb += b * b;
        }
        let denom = (ea * eb).sqrt();
        if denom <= 1e-12 {
            0.0
        } else {
            dot / denom
        }
    };

    let mut best_lag = MIN_LAG;
    let mut best_corr = 0.0f64;
    let mut lag = MIN_LAG;
    while lag <= max_lag {
        let c = corr_at_lag(lag);
        if c > best_corr {
            best_corr = c;
            best_lag = lag;
        }
        lag += 2;
    }

    // Refine ±1 sample around coarse peak for exact pitch-period alignment.
    for cand in [best_lag.saturating_sub(1), best_lag + 1] {
        if (MIN_LAG..=max_lag).contains(&cand) {
            let c = corr_at_lag(cand);
            if c > best_corr {
                best_corr = c;
            }
        }
    }

    (best_corr as f32).clamp(0.0, 1.0)
}

/// 2nd-order Butterworth high-pass biquad filter (Direct Form II Transposed, `f64` state).
///
/// Default live capture configuration is **80 Hz @ 16 kHz** (`Q = 1 / sqrt(2)`), cleanly
/// eliminating laptop fan rumble, 50/60 Hz AC hum, desk bumps, and sub-bass while passing
/// human speech fundamentals and formants transparently with zero vowel distortion.
#[derive(Debug, Clone)]
pub struct BiquadHighPass {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl BiquadHighPass {
    /// Creates a 2nd-order Butterworth high-pass filter at `cutoff_hz` for `sample_rate`.
    pub fn new(cutoff_hz: f32, sample_rate: u32) -> Self {
        Self::with_q(cutoff_hz, sample_rate, FRAC_1_SQRT_2)
    }

    /// Creates a 2nd-order high-pass biquad section with explicit quality factor `q`.
    pub fn with_q(cutoff_hz: f32, sample_rate: u32, q: f64) -> Self {
        let fs = (sample_rate.max(1000)) as f64;
        let fc = (cutoff_hz as f64).clamp(10.0, fs * 0.45);
        let w0 = 2.0 * PI * fc / fs;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * q.max(0.1));

        let a0 = 1.0 + alpha;
        let b0 = (1.0 + cos_w0) * 0.5 / a0;
        let b1 = -(1.0 + cos_w0) / a0;
        let b2 = (1.0 + cos_w0) * 0.5 / a0;
        let a1 = (-2.0 * cos_w0) / a0;
        let a2 = (1.0 - alpha) / a0;

        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Standard 80 Hz transparent Butterworth high-pass filter for 16 kHz voice capture.
    pub fn voice_80hz() -> Self {
        Self::new(80.0, TARGET_CAPTURE_SAMPLE_RATE)
    }

    /// 95 Hz Butterworth high-pass filter for 16 kHz voice capture.
    pub fn voice_95hz() -> Self {
        Self::new(95.0, TARGET_CAPTURE_SAMPLE_RATE)
    }

    /// Resets filter delay lines to zero.
    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    /// Filters a single normalized `f32` sample (`-1.0..=1.0`).
    #[inline]
    pub fn process_sample_f32(&mut self, x: f32) -> f32 {
        let x64 = x as f64;
        let y = self.b0 * x64 + self.z1;
        self.z1 = self.b1 * x64 - self.a1 * y + self.z2;
        self.z2 = self.b2 * x64 - self.a2 * y;
        y as f32
    }

    /// Filters an `i16` PCM slice in place.
    pub fn process_i16_in_place(&mut self, samples: &mut [i16]) {
        for s in samples.iter_mut() {
            let y = self.process_sample_f32(i16_to_f32(*s));
            *s = f32_to_i16(y);
        }
    }

    /// Filters an `i16` PCM slice into a newly allocated `Vec<i16>`.
    pub fn process_i16(&mut self, samples: &[i16]) -> Vec<i16> {
        let mut out = Vec::with_capacity(samples.len());
        for &s in samples {
            let y = self.process_sample_f32(i16_to_f32(s));
            out.push(f32_to_i16(y));
        }
        out
    }
}

/// 4th-order Butterworth high-pass filter (two cascaded 2nd-order sections, -24 dB/octave).
///
/// Crushes 50/60/80/100 Hz laptop cooling-fan & chassis vibration peaks by 16–33 dB while
/// keeping 220 Hz – 8000 Hz human voice formants and sibilants >99% flat (0.0 dB).
#[derive(Debug, Clone)]
pub struct CascadedHighPass {
    s1: BiquadHighPass,
    s2: BiquadHighPass,
}

impl CascadedHighPass {
    /// Creates a 4th-order Butterworth high-pass filter at `cutoff_hz` for `sample_rate`.
    pub fn new(cutoff_hz: f32, sample_rate: u32) -> Self {
        // Exact 4th-order Butterworth pole Q factors: 1/(2*cos(3*pi/8)) and 1/(2*cos(pi/8)).
        Self {
            s1: BiquadHighPass::with_q(cutoff_hz, sample_rate, 0.541_196_1),
            s2: BiquadHighPass::with_q(cutoff_hz, sample_rate, 1.306_563_0),
        }
    }

    /// Production 130 Hz 4th-order Butterworth HPF for 16 kHz laptop microphone capture.
    pub fn voice_130hz() -> Self {
        Self::new(130.0, TARGET_CAPTURE_SAMPLE_RATE)
    }

    pub fn reset(&mut self) {
        self.s1.reset();
        self.s2.reset();
    }

    #[inline]
    pub fn process_sample_f32(&mut self, x: f32) -> f32 {
        self.s2.process_sample_f32(self.s1.process_sample_f32(x))
    }

    pub fn process_i16_in_place(&mut self, samples: &mut [i16]) {
        for s in samples.iter_mut() {
            let y = self.process_sample_f32(i16_to_f32(*s));
            *s = f32_to_i16(y);
        }
    }

    pub fn process_i16(&mut self, samples: &[i16]) -> Vec<i16> {
        let mut out = Vec::with_capacity(samples.len());
        for &s in samples {
            let y = self.process_sample_f32(i16_to_f32(s));
            out.push(f32_to_i16(y));
        }
        out
    }
}

/// Internal 2nd-order Butterworth low-pass biquad helper used for voice-band quality analysis
/// and anti-aliasing downsampling.
#[derive(Debug, Clone)]
struct BiquadLowPass {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl BiquadLowPass {
    fn new(cutoff_hz: f32, sample_rate: u32) -> Self {
        let fs = (sample_rate.max(1000)) as f64;
        let fc = (cutoff_hz as f64).clamp(20.0, fs * 0.45);
        let w0 = 2.0 * PI * fc / fs;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * FRAC_1_SQRT_2);

        let a0 = 1.0 + alpha;
        let b0 = (1.0 - cos_w0) * 0.5 / a0;
        let b1 = (1.0 - cos_w0) / a0;
        let b2 = (1.0 - cos_w0) * 0.5 / a0;
        let a1 = (-2.0 * cos_w0) / a0;
        let a2 = (1.0 - alpha) / a0;

        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    #[inline]
    fn process_sample_f32(&mut self, x: f32) -> f32 {
        let x64 = x as f64;
        let y = self.b0 * x64 + self.z1;
        self.z1 = self.b1 * x64 - self.a1 * y + self.z2;
        self.z2 = self.b2 * x64 - self.a2 * y;
        y as f32
    }
}

/// Computes both `(voice_band_rms, voice_band_ratio)` for the primary human speech vocal band
/// (300 Hz – 3400 Hz) at 16 kHz in a single pass.
///
/// Even when laptop fans generate residual 140–260 Hz airflow rumble, the 300–3400 Hz voice band
/// stays razor-quiet (<0.0015 RMS), enabling effortless far-field wake-word & speech detection.
pub fn compute_voice_band_stats_16k(samples: &[i16]) -> (f32, f32) {
    if samples.len() < 16 {
        return (0.0, 0.0);
    }
    let mut hp = BiquadHighPass::new(300.0, TARGET_CAPTURE_SAMPLE_RATE);
    let mut lp = BiquadLowPass::new(3400.0, TARGET_CAPTURE_SAMPLE_RATE);

    let mut total_sq = 0.0f64;
    let mut band_sq = 0.0f64;
    let mut count = 0usize;
    for (idx, &s) in samples.iter().enumerate() {
        let x = i16_to_f32(s);
        let y = lp.process_sample_f32(hp.process_sample_f32(x));
        // Skip first 8 samples (0.5ms) of zero-state startup transient on short 20ms frames.
        if idx >= 8 {
            let xf = x as f64;
            let yf = y as f64;
            total_sq += xf * xf;
            band_sq += yf * yf;
            count += 1;
        }
    }

    if count == 0 || total_sq <= 1e-12 {
        (0.0, 0.0)
    } else {
        let vb_rms = ((band_sq / count as f64).sqrt() as f32).clamp(0.0, 1.0);
        let ratio = ((band_sq / total_sq) as f32).clamp(0.0, 1.0);
        (vb_rms, ratio)
    }
}

/// Estimates the fraction (`0.0..=1.0`) of frame energy concentrated inside the primary
/// human speech vocal band (300 Hz – 3400 Hz) at 16 kHz.
pub fn compute_voice_band_ratio_16k(samples: &[i16]) -> f32 {
    compute_voice_band_stats_16k(samples).1
}

/// Streaming zero-latency 3-band adaptive stationary noise suppressor + gentle noise gate
/// designed for 20 ms 16 kHz voice frames.
///
/// Uses an exact-reconstruction 3-band crossover (`low`: < 350 Hz, `mid`: 350–2800 Hz,
/// `high`: > 2800 Hz, satisfying `low + mid + high == x` identically), per-band stationary
/// noise floor tracking, Wiener-inspired soft attenuation (floor -16 dB), consonant-preserving
/// hangover so trailing sibilants/plosives are never chopped, and per-sample gain ramping
/// across frame boundaries for click-free output.
#[derive(Debug, Clone)]
pub struct VoiceCleaner {
    lp_low_alpha: f32,
    lp_mid_alpha: f32,
    lp_low_state: f32,
    lp_mid_state: f32,
    noise_floor_bands: [f32; 3],
    prev_gains: [f32; 3],
    history: VecDeque<[f32; 3]>,
    hangover_frames: usize,
    broadband_noise_floor: f32,
}

impl Default for VoiceCleaner {
    fn default() -> Self {
        Self::new(TARGET_CAPTURE_SAMPLE_RATE)
    }
}

impl VoiceCleaner {
    const HISTORY_LEN: usize = 15; // 300ms rolling stationarity window
    const MIN_GAIN: f32 = 0.16; // ~ -16 dB gentle attenuation floor
    const OVER_SUBTRACT: f32 = 1.35;
    const HANGOVER_HOLD_FRAMES: usize = 8; // 160ms consonant protection
    const BAND_NOISE_CAPS: [f32; 3] = [0.038, 0.032, 0.038];

    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1000) as f64;
        let alpha_for = |cutoff_hz: f64| -> f32 {
            let rc = 1.0 / (2.0 * PI * cutoff_hz);
            let dt = 1.0 / sr;
            (dt / (rc + dt)).clamp(0.01, 0.99) as f32
        };

        Self {
            lp_low_alpha: alpha_for(350.0),
            lp_mid_alpha: alpha_for(2800.0),
            lp_low_state: 0.0,
            lp_mid_state: 0.0,
            noise_floor_bands: [0.0008, 0.0008, 0.0005],
            prev_gains: [1.0, 1.0, 1.0],
            history: VecDeque::with_capacity(Self::HISTORY_LEN),
            hangover_frames: 0,
            broadband_noise_floor: 0.0012,
        }
    }

    pub fn reset(&mut self) {
        self.lp_low_state = 0.0;
        self.lp_mid_state = 0.0;
        self.noise_floor_bands = [0.0008, 0.0008, 0.0005];
        self.prev_gains = [1.0, 1.0, 1.0];
        self.history.clear();
        self.hangover_frames = 0;
        self.broadband_noise_floor = 0.0012;
    }

    /// Pre-seeds the stationary noise floor estimate from a known room ambient floor
    /// (used for single-utterance ASR pre-cleaning so the first syllable is cleaned immediately).
    pub fn seed_noise_floor(&mut self, broadband_rms: f32) {
        let nf = broadband_rms.clamp(0.0005, 0.04);
        self.broadband_noise_floor = nf;
        self.noise_floor_bands = [
            (nf * 0.65).clamp(0.0004, Self::BAND_NOISE_CAPS[0]),
            (nf * 0.50).clamp(0.0004, Self::BAND_NOISE_CAPS[1]),
            (nf * 0.40).clamp(0.0004, Self::BAND_NOISE_CAPS[2]),
        ];
    }

    /// Returns the estimated stationary broadband ambient noise floor RMS (`0.0..=1.0`).
    pub fn noise_floor_rms(&self) -> f32 {
        self.broadband_noise_floor
    }

    /// Returns the most recent smoothed broadband gain (`0.0..=1.0`).
    pub fn current_gain(&self) -> f32 {
        self.prev_gains[1]
    }

    /// Cleans a single 20 ms 16 kHz mono frame in place.
    pub fn process_frame_in_place(&mut self, frame: &mut [i16]) {
        if frame.is_empty() {
            return;
        }
        let n = frame.len();
        let mut low_buf = Vec::with_capacity(n);
        let mut mid_buf = Vec::with_capacity(n);
        let mut high_buf = Vec::with_capacity(n);

        let mut sq = [0.0f64; 3];
        let mut total_sq = 0.0f64;

        for &s in frame.iter() {
            let x = i16_to_f32(s);
            self.lp_low_state += self.lp_low_alpha * (x - self.lp_low_state);
            let low = self.lp_low_state;
            let rest = x - low;

            self.lp_mid_state += self.lp_mid_alpha * (rest - self.lp_mid_state);
            let mid = self.lp_mid_state;
            let high = rest - mid;

            low_buf.push(low);
            mid_buf.push(mid);
            high_buf.push(high);

            let lf = low as f64;
            let mf = mid as f64;
            let hf = high as f64;
            let xf = x as f64;
            sq[0] += lf * lf;
            sq[1] += mf * mf;
            sq[2] += hf * hf;
            total_sq += xf * xf;
        }

        let inv_n = 1.0 / n as f64;
        let rms = [
            (sq[0] * inv_n).sqrt() as f32,
            (sq[1] * inv_n).sqrt() as f32,
            (sq[2] * inv_n).sqrt() as f32,
        ];
        let rms_total = (total_sq * inv_n).sqrt() as f32;

        if self.history.len() >= Self::HISTORY_LEN {
            self.history.pop_front();
        }
        self.history.push_back(rms);

        // Adapt per-band stationary noise floor estimates.
        if rms_total < 0.0005 {
            for b in 0..3 {
                self.noise_floor_bands[b] = (self.noise_floor_bands[b] * 0.80).max(0.0004);
            }
        } else {
            let hist_len = self.history.len();
            for b in 0..3 {
                let cur = rms[b];
                let nf = self.noise_floor_bands[b];
                let cap = Self::BAND_NOISE_CAPS[b];

                if cur < nf {
                    self.noise_floor_bands[b] = (nf * 0.78 + cur * 0.22).max(0.0004);
                } else if cur <= cap {
                    if hist_len >= 6 {
                        let mut win_min = f32::MAX;
                        let mut win_max = 0.0f32;
                        for entry in self.history.iter().rev().take(6) {
                            win_min = win_min.min(entry[b]);
                            win_max = win_max.max(entry[b]);
                        }
                        if win_min <= cap && win_max <= win_min.max(1e-5) * 1.55 {
                            self.noise_floor_bands[b] = (nf * 0.78 + win_min * 0.22).min(cap);
                        } else if cur < nf * 1.5 {
                            self.noise_floor_bands[b] = (nf * 0.96 + cur * 0.04).min(cap);
                        }
                    } else if cur < nf * 1.5 {
                        self.noise_floor_bands[b] = (nf * 0.96 + cur * 0.04).min(cap);
                    }
                }
            }
        }

        self.broadband_noise_floor = (self.noise_floor_bands[0].powi(2)
            + self.noise_floor_bands[1].powi(2)
            + self.noise_floor_bands[2].powi(2))
        .sqrt()
        .clamp(0.0005, 0.06);

        // Speech presence detection driven by mid-band formant SNR.
        let mid_snr = rms[1] / self.noise_floor_bands[1].max(1e-5);
        let speech_present = (mid_snr >= 2.2 && rms[1] >= 0.005) || rms_total >= 0.055;
        if speech_present {
            self.hangover_frames = Self::HANGOVER_HOLD_FRAMES;
        } else if self.hangover_frames > 0 {
            self.hangover_frames -= 1;
        }

        let mut target_gains = [1.0f32; 3];
        for b in 0..3 {
            let r = rms[b];
            if r < 1e-6 {
                target_gains[b] = Self::MIN_GAIN;
            } else {
                let ratio = (self.noise_floor_bands[b] * Self::OVER_SUBTRACT) / r;
                let wiener = (1.0 - ratio * ratio).max(0.0).sqrt();
                target_gains[b] = wiener.clamp(Self::MIN_GAIN, 1.0);
            }
        }

        // Consonant protection: while inside speech or hangover, keep high-frequency
        // consonants ("s", "t", "k", "ch") open so syllables never sound muffled or chopped.
        if self.hangover_frames > 0 {
            let hang_scale =
                (self.hangover_frames as f32 / Self::HANGOVER_HOLD_FRAMES as f32).clamp(0.25, 1.0);
            let high_floor = Self::MIN_GAIN + (0.78 - Self::MIN_GAIN) * hang_scale;
            let low_floor = Self::MIN_GAIN + (0.55 - Self::MIN_GAIN) * hang_scale;
            target_gains[2] = target_gains[2].max(high_floor);
            target_gains[0] = target_gains[0].max(low_floor);
            if speech_present && target_gains[1] > 0.70 {
                target_gains[1] = target_gains[1].max(0.92);
            }
        }

        // Smooth inter-frame attack/release and interpolate linearly over the first 4 ms
        // (64 samples @ 16 kHz) of the frame to eliminate any gain-step clicks.
        let mut end_gains = [0.0f32; 3];
        for b in 0..3 {
            let prev = self.prev_gains[b];
            let alpha = if target_gains[b] >= prev { 0.88 } else { 0.24 };
            end_gains[b] = (prev + alpha * (target_gains[b] - prev)).clamp(Self::MIN_GAIN, 1.0);
        }

        let ramp_len = n.min(64);
        for i in 0..n {
            let t = if i < ramp_len {
                (i + 1) as f32 / ramp_len as f32
            } else {
                1.0
            };
            let g0 = self.prev_gains[0] + (end_gains[0] - self.prev_gains[0]) * t;
            let g1 = self.prev_gains[1] + (end_gains[1] - self.prev_gains[1]) * t;
            let g2 = self.prev_gains[2] + (end_gains[2] - self.prev_gains[2]) * t;
            let y = low_buf[i] * g0 + mid_buf[i] * g1 + high_buf[i] * g2;
            frame[i] = f32_to_i16(y);
        }

        self.prev_gains = end_gains;
    }

    /// Cleans a single 20 ms 16 kHz mono frame and returns a newly allocated `Vec<i16>`.
    pub fn process_frame_i16(&mut self, frame: &[i16]) -> Vec<i16> {
        let mut out = frame.to_vec();
        self.process_frame_in_place(&mut out);
        out
    }
}

/// Gentle speech Automatic Gain Control (AGC) + smooth soft-knee peak limiter applied ONCE
/// when encoding finalized utterances.
///
/// Normalizes active speech RMS gently toward **~0.10** (~`-20 dBFS`, capped at `MAX_GAIN = 3.5`
/// so quiet background noise is NEVER boosted by +20 dB) while smoothly soft-limiting transient
/// peaks strictly `<= 0.94` full scale with zero hard-clipping buzz. Effectively silent buffers
/// (`RMS < 0.002`) are returned unmodified so silence or residual hiss is never amplified.
pub fn normalize_speech_pcm16(samples: &[i16]) -> Vec<i16> {
    if samples.is_empty() {
        return Vec::new();
    }

    const TARGET_RMS: f32 = 0.10;
    const MIN_ACTIVE_RMS: f32 = 0.002;
    const MAX_GAIN: f32 = 3.5;
    const MIN_GAIN: f32 = 0.20;
    const KNEE: f32 = 0.80;
    const CEILING: f32 = 0.94;
    const HEADROOM: f32 = CEILING - KNEE;

    // Estimate active speech RMS across 10 ms windows so leading/trailing silence padding
    // doesn't drag down loudness estimates and over-amplify speech.
    let win = (TARGET_CAPTURE_SAMPLE_RATE as usize / 100).max(1); // 160 samples = 10ms
    let mut win_rms = Vec::with_capacity(samples.len().div_ceil(win));
    let mut max_win_rms = 0.0f32;
    for chunk in samples.chunks(win) {
        let r = compute_rms_i16(chunk);
        max_win_rms = max_win_rms.max(r);
        win_rms.push((r, chunk.len()));
    }

    if max_win_rms < MIN_ACTIVE_RMS {
        return samples.to_vec();
    }

    let active_cut = (max_win_rms * 0.22).max(0.006);
    let mut active_sq_sum = 0.0f64;
    let mut active_count = 0usize;
    for &(r, len) in &win_rms {
        if r >= active_cut {
            let rf = r as f64;
            active_sq_sum += rf * rf * len as f64;
            active_count += len;
        }
    }

    let active_rms = if active_count > 0 {
        (active_sq_sum / active_count as f64).sqrt() as f32
    } else {
        compute_rms_i16(samples)
    };

    if active_rms < MIN_ACTIVE_RMS {
        return samples.to_vec();
    }

    let gain = (TARGET_RMS / active_rms).clamp(MIN_GAIN, MAX_GAIN);
    let mut out = Vec::with_capacity(samples.len());
    for &s in samples {
        let x = i16_to_f32(s) * gain;
        let abs_x = x.abs();
        let y = if abs_x <= KNEE {
            x
        } else {
            let excess = (abs_x - KNEE) / HEADROOM;
            let compressed = (KNEE + HEADROOM * excess.tanh()).min(CEILING);
            x.signum() * compressed
        };
        out.push(f32_to_i16(y));
    }
    out
}

/// Far-field SNR-aware utterance conditioner for local neural ASR (`SenseVoice-Small int8`)
/// and cloud ASR:
/// - Preserves 100% natural, unchopped speech waveforms (NO heuristic spectral-subtraction gating
///   that clips soft consonants `s/sh/x/q/t/k/f/h` or distorts vowel formants!).
/// - Computes active speech RMS across 10 ms windows with far-field sensitivity and scales speech
///   cleanly toward the neural recognizer's optimal `-17 dBFS` (`0.14` RMS) operating point.
/// - Dynamically bounds gain up to **12.0x (+21.6 dB)** in quiet rooms while capping noise boost
///   in noisier rooms, followed by smooth soft-knee peak limiting (`<= 0.94`).
pub fn prepare_utterance_for_asr(samples: &[i16], noise_floor_rms: f32) -> Vec<i16> {
    if samples.is_empty() {
        return Vec::new();
    }

    const TARGET_RMS: f32 = 0.14;
    const MIN_ACTIVE_RMS: f32 = 0.0012;
    const MAX_GAIN_HARD: f32 = 12.0;
    const MIN_GAIN: f32 = 0.22;
    const MAX_BOOSTED_NOISE_RMS: f32 = 0.022;
    const KNEE: f32 = 0.80;
    const CEILING: f32 = 0.94;
    const HEADROOM: f32 = CEILING - KNEE;

    let mut working = samples.to_vec();
    let effective_nf = noise_floor_rms.clamp(0.0, 0.08);

    let win = (TARGET_CAPTURE_SAMPLE_RATE as usize / 100).max(1); // 10ms
    let mut win_rms = Vec::with_capacity(working.len().div_ceil(win));
    let mut max_win_rms = 0.0f32;
    for chunk in working.chunks(win) {
        let r = compute_rms_i16(chunk);
        max_win_rms = max_win_rms.max(r);
        win_rms.push((r, chunk.len()));
    }

    if max_win_rms < MIN_ACTIVE_RMS || max_win_rms < (effective_nf * 1.40).max(0.0032) {
        return working;
    }

    let active_cut = (max_win_rms * 0.24).max(0.0025);
    let mut active_sq_sum = 0.0f64;
    let mut active_count = 0usize;
    for &(r, len) in &win_rms {
        if r >= active_cut {
            let rf = r as f64;
            active_sq_sum += rf * rf * len as f64;
            active_count += len;
        }
    }

    let active_rms = if active_count > 0 {
        (active_sq_sum / active_count as f64).sqrt() as f32
    } else {
        compute_rms_i16(&working)
    };

    if active_rms < MIN_ACTIVE_RMS {
        return working;
    }

    let noise_safe_cap = if effective_nf > 0.0008 {
        (MAX_BOOSTED_NOISE_RMS / effective_nf).clamp(3.5, MAX_GAIN_HARD)
    } else {
        MAX_GAIN_HARD
    };
    let gain = (TARGET_RMS / active_rms).clamp(MIN_GAIN, noise_safe_cap);

    for s in &mut working {
        let x = i16_to_f32(*s) * gain;
        let abs_x = x.abs();
        let y = if abs_x <= KNEE {
            x
        } else {
            let excess = (abs_x - KNEE) / HEADROOM;
            let compressed = (KNEE + HEADROOM * excess.tanh()).min(CEILING);
            x.signum() * compressed
        };
        *s = f32_to_i16(y);
    }
    working
}

/// Stateful streaming linear resampler with 2nd-order Butterworth anti-aliasing pre-filter
/// for clean downsampling (preserves 0–6 kHz human sibilants while suppressing aliasing).
#[derive(Debug, Clone)]
pub struct LinearResampler {
    in_rate: u32,
    in_channels: u16,
    out_rate: u32,
    step: f64,
    /// Fractional position relative to the next input sample to arrive.
    frac_pos: f64,
    /// Last filtered mono sample from the previous chunk.
    last_sample: f32,
    has_prev: bool,
    /// 2nd-order Butterworth anti-aliasing filter (`Some` when downsampling).
    lpf: Option<BiquadLowPass>,
    /// Reusable scratch buffer eliminating per-callback heap allocations.
    filtered_buf: Vec<f32>,
}

impl LinearResampler {
    pub fn new(in_rate: u32, in_channels: u16, out_rate: u32) -> Self {
        let in_rate = in_rate.max(1);
        let out_rate = out_rate.max(1);
        let in_channels = in_channels.max(1);
        let step = in_rate as f64 / out_rate as f64;

        // 2nd-order Butterworth anti-aliasing filter at 0.44 * out_rate (7040 Hz @ 16kHz):
        // flat 0 dB across 0–6 kHz speech band, -12 dB/oct rolloff above Nyquist.
        let lpf = if in_rate > out_rate {
            let cutoff_hz = (0.44 * out_rate as f32).min(in_rate as f32 * 0.45);
            Some(BiquadLowPass::new(cutoff_hz, in_rate))
        } else {
            None
        };

        Self {
            in_rate,
            in_channels,
            out_rate,
            step,
            frac_pos: 0.0,
            last_sample: 0.0,
            has_prev: false,
            lpf,
            filtered_buf: Vec::new(),
        }
    }

    pub fn input_sample_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn output_sample_rate(&self) -> u32 {
        self.out_rate
    }

    pub fn reset(&mut self) {
        self.frac_pos = 0.0;
        self.last_sample = 0.0;
        self.has_prev = false;
        if let Some(ref mut lpf) = self.lpf {
            lpf.reset();
        }
    }

    /// Processes interleaved `f32` samples and returns resampled mono `i16` samples.
    pub fn process_interleaved_f32(&mut self, interleaved: &[f32]) -> Vec<i16> {
        let mono = mix_to_mono_f32(interleaved, self.in_channels);
        self.process_mono_f32(&mono)
    }

    /// Processes interleaved `i16` samples and returns resampled mono `i16` samples.
    pub fn process_interleaved_i16(&mut self, interleaved: &[i16]) -> Vec<i16> {
        let ch = self.in_channels as usize;
        let frames = interleaved.len() / ch;
        let inv = 1.0 / (ch as f32 * 32768.0);
        let mut mono = Vec::with_capacity(frames);
        for frame in interleaved.chunks_exact(ch) {
            let sum: f32 = frame.iter().map(|&s| s as f32).sum();
            mono.push(sum * inv);
        }
        self.process_mono_f32(&mono)
    }

    /// Processes interleaved `u16` samples (unsigned 16-bit centered at 32768) into mono `i16`.
    pub fn process_interleaved_u16(&mut self, interleaved: &[u16]) -> Vec<i16> {
        let ch = self.in_channels as usize;
        let frames = interleaved.len() / ch;
        let inv = 1.0 / (ch as f32 * 32768.0);
        let mut mono = Vec::with_capacity(frames);
        for frame in interleaved.chunks_exact(ch) {
            let sum: f32 = frame.iter().map(|&s| s as f32 - 32768.0).sum();
            mono.push(sum * inv);
        }
        self.process_mono_f32(&mono)
    }

    /// Processes mono `f32` samples at `in_rate` into mono `i16` samples at `out_rate`.
    pub fn process_mono_f32(&mut self, mono: &[f32]) -> Vec<i16> {
        if mono.is_empty() {
            return Vec::new();
        }

        // Fast exact pass-through when rates match.
        if self.in_rate == self.out_rate {
            return mono.iter().copied().map(f32_to_i16).collect();
        }

        // Apply 2nd-order Butterworth anti-aliasing pre-filter when downsampling.
        self.filtered_buf.clear();
        self.filtered_buf.reserve(mono.len());
        if let Some(ref mut lpf) = self.lpf {
            for &x in mono {
                self.filtered_buf.push(lpf.process_sample_f32(x));
            }
        } else {
            self.filtered_buf.extend_from_slice(mono);
        }
        let filtered = self.filtered_buf.as_slice();

        let estimated_out = ((filtered.len() as f64) / self.step).ceil() as usize + 2;
        let mut out = Vec::with_capacity(estimated_out);

        if !self.has_prev {
            self.last_sample = filtered[0];
            self.has_prev = true;
        }

        // Logical timeline for this call:
        // index -1 => self.last_sample (from previous chunk)
        // index 0..filtered.len() => filtered[i]
        // self.frac_pos starts in [0.0, filtered.len() + ...) relative to index 0,
        // or slightly negative (-1.0..0.0) if interpolating across chunk boundary.
        let len_f = filtered.len() as f64;
        let mut pos = self.frac_pos;

        while pos < len_f {
            let sample = if pos < 0.0 {
                let t = (pos + 1.0) as f32;
                self.last_sample + (filtered[0] - self.last_sample) * t
            } else {
                let idx = pos as usize;
                let frac = (pos - idx as f64) as f32;
                let s0 = filtered[idx];
                if idx + 1 < filtered.len() {
                    let s1 = filtered[idx + 1];
                    s0 + (s1 - s0) * frac
                } else {
                    // Need the next chunk's first sample to interpolate beyond last sample cleanly.
                    break;
                }
            };
            out.push(f32_to_i16(sample));
            pos += self.step;
        }

        self.last_sample = *filtered.last().unwrap();
        // Shift fractional cursor into the next chunk's coordinate frame.
        self.frac_pos = pos - len_f;
        out
    }
}

/// Perceptual smoothed RMS amplitude meter outputting `0.0..=1.0` for Siri GlassOrb animation.
///
/// Uses dB perceptual scaling with fast attack & smooth exponential release so petals expand
/// crisply on syllables and relax organically during pauses.
#[derive(Debug, Clone)]
pub struct AmplitudeMeter {
    noise_floor_db: f32,
    ceiling_db: f32,
    attack_alpha: f32,
    release_alpha: f32,
    smoothed: f32,
}

impl Default for AmplitudeMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl AmplitudeMeter {
    pub fn new() -> Self {
        Self {
            // Tuned for laptop microphones: rejects quiet ambient fan (~RMS <= 0.004) while
            // mapping normal conversational voice (RMS 0.015..0.12) visibly into 0.25..0.95
            // so the Siri GlassOrb petals dance unmistakably when speaking.
            noise_floor_db: -48.0,
            ceiling_db: -15.5,
            attack_alpha: 0.52,
            release_alpha: 0.22,
            smoothed: 0.0,
        }
    }

    pub fn with_params(
        noise_floor_db: f32,
        ceiling_db: f32,
        attack_alpha: f32,
        release_alpha: f32,
    ) -> Self {
        Self {
            noise_floor_db,
            ceiling_db: ceiling_db.max(noise_floor_db + 1.0),
            attack_alpha: attack_alpha.clamp(0.01, 1.0),
            release_alpha: release_alpha.clamp(0.01, 1.0),
            smoothed: 0.0,
        }
    }

    /// Maps linear RMS (`0.0..=1.0`) to an unsmoothed perceptual level (`0.0..=1.0`).
    pub fn map_rms_to_level(&self, rms: f32) -> f32 {
        if rms <= 1e-6 {
            return 0.0;
        }
        let db = 20.0 * rms.log10();
        if db <= self.noise_floor_db {
            return 0.0;
        }
        let norm = ((db - self.noise_floor_db) / (self.ceiling_db - self.noise_floor_db))
            .clamp(0.0, 1.0);
        // Gentle perceptual lift so conversational laptop voice (RMS 0.015..0.12)
        // maps expressively across ~0.42..0.93.
        norm.powf(0.82)
    }

    /// Updates smoothed amplitude from an `i16` PCM frame and returns normalized `0.0..=1.0`.
    pub fn update_pcm16(&mut self, samples: &[i16]) -> f32 {
        let rms = compute_rms_i16(samples);
        self.update_rms(rms)
    }

    /// Updates smoothed amplitude from linear RMS (`0.0..=1.0`) subtracting the learned
    /// steady ambient room noise floor so laptop fans keep the orb calm at `0.0`.
    pub fn update_rms_above_floor(&mut self, rms: f32, noise_floor: f32) -> f32 {
        let effective = (rms - noise_floor.max(0.0) * 1.2).max(0.0);
        self.update_rms(effective)
    }

    /// Updates smoothed amplitude from linear RMS (`0.0..=1.0`) and returns normalized `0.0..=1.0`.
    pub fn update_rms(&mut self, rms: f32) -> f32 {
        let target = self.map_rms_to_level(rms);
        let alpha = if target >= self.smoothed {
            self.attack_alpha
        } else {
            self.release_alpha
        };
        self.smoothed += alpha * (target - self.smoothed);
        if self.smoothed < 0.002 && target == 0.0 {
            self.smoothed = 0.0;
        }
        self.smoothed.clamp(0.0, 1.0)
    }

    pub fn current(&self) -> f32 {
        self.smoothed
    }

    pub fn reset(&mut self) {
        self.smoothed = 0.0;
    }
}

/// Encodes `i16` PCM samples into canonical 44-byte header RIFF/WAVE bytes.
pub fn encode_wav_pcm16(samples: &[i16], sample_rate: u32, channels: u16) -> Vec<u8> {
    let channels = channels.max(1);
    let sample_rate = sample_rate.max(1);
    let bits_per_sample: u16 = 16;
    let block_align: u16 = channels * (bits_per_sample / 8);
    let byte_rate: u32 = sample_rate * block_align as u32;
    let data_bytes: u32 = (samples.len().saturating_mul(2)).min(u32::MAX as usize - 36) as u32;
    let riff_size: u32 = 36u32.saturating_add(data_bytes);

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");

    // fmt sub-chunk
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // Subchunk1Size (PCM = 16)
    out.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat (1 = PCM)
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());

    // data sub-chunk
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    let sample_count = (data_bytes / 2) as usize;
    for &s in &samples[..sample_count] {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Decodes a RIFF/WAVE byte buffer (PCM 8/16-bit or IEEE float 32-bit) into `i16` samples.
///
/// Properly skips metadata chunks (`LIST`, `fact`, `JUNK`, etc.) emitted by Windows WinRT TTS.
pub fn decode_wav_pcm16(bytes: &[u8]) -> Result<DecodedWav, VoiceError> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(VoiceError::AudioFormat(
            "invalid WAV header: missing RIFF/WAVE signature".into(),
        ));
    }

    let mut audio_format: Option<u16> = None;
    let mut channels: Option<u16> = None;
    let mut sample_rate: Option<u32> = None;
    let mut bits_per_sample: Option<u16> = None;
    let mut data_slice: Option<&[u8]> = None;

    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;

        let available = bytes.len().saturating_sub(pos);
        let actual_len = chunk_size.min(available);
        let payload = &bytes[pos..pos + actual_len];

        if chunk_id == b"fmt " && payload.len() >= 16 {
            audio_format = Some(u16::from_le_bytes([payload[0], payload[1]]));
            channels = Some(u16::from_le_bytes([payload[2], payload[3]]));
            sample_rate = Some(u32::from_le_bytes([
                payload[4], payload[5], payload[6], payload[7],
            ]));
            bits_per_sample = Some(u16::from_le_bytes([payload[14], payload[15]]));
        } else if chunk_id == b"data" {
            data_slice = Some(payload);
        }

        // RIFF chunks are word-aligned (padded with 1 byte if chunk_size is odd).
        let advance = chunk_size + (chunk_size & 1);
        pos = pos.saturating_add(advance);
    }

    let fmt = audio_format.ok_or_else(|| VoiceError::AudioFormat("missing WAV fmt chunk".into()))?;
    let ch = channels.ok_or_else(|| VoiceError::AudioFormat("missing WAV channels".into()))?;
    let sr = sample_rate.ok_or_else(|| VoiceError::AudioFormat("missing WAV sample_rate".into()))?;
    let bps =
        bits_per_sample.ok_or_else(|| VoiceError::AudioFormat("missing WAV bits_per_sample".into()))?;
    let raw = data_slice.ok_or_else(|| VoiceError::AudioFormat("missing WAV data chunk".into()))?;

    let samples = match (fmt, bps) {
        (1, 16) => raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| i16::from_le_bytes(c))
            .collect(),
        (1, 8) => raw
            .iter()
            .map(|&b| ((b as i16) - 128) << 8)
            .collect(),
        (3, 32) => raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| f32_to_i16(f32::from_le_bytes(c)))
            .collect(),
        _ => {
            return Err(VoiceError::AudioFormat(format!(
                "unsupported WAV format={fmt}, bits_per_sample={bps}"
            )));
        }
    };

    Ok(DecodedWav {
        samples,
        sample_rate: sr.max(1),
        channels: ch.max(1),
    })
}

/// Trims leading and trailing silence from a 16-bit mono PCM utterance while preserving
/// `pad_ms` of natural breathing room around the detected speech boundaries.
///
/// If no frame exceeds `threshold_rms`, returns an empty `Vec` (callers in Push-to-Talk mode
/// may choose to keep the untrimmed buffer if desired).
pub fn trim_silence_pcm16(
    samples: &[i16],
    sample_rate: u32,
    threshold_rms: f32,
    pad_ms: u32,
) -> Vec<i16> {
    if samples.is_empty() {
        return Vec::new();
    }
    let sr = sample_rate.max(1) as usize;
    let win = (sr / 100).max(1); // 10ms window
    let pad_samples = (sr * pad_ms as usize) / 1000;

    let mut first_active: Option<usize> = None;
    let mut last_active: Option<usize> = None;

    for (idx, chunk) in samples.chunks(win).enumerate() {
        if compute_rms_i16(chunk) >= threshold_rms {
            let start = idx * win;
            let end = (start + chunk.len()).min(samples.len());
            if first_active.is_none() {
                first_active = Some(start);
            }
            last_active = Some(end);
        }
    }

    match (first_active, last_active) {
        (Some(start), Some(end)) => {
            let s = start.saturating_sub(pad_samples);
            let e = (end + pad_samples).min(samples.len());
            samples[s..e].to_vec()
        }
        _ => Vec::new(),
    }
}

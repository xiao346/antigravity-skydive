//! Real-time WASAPI Loopback Reference Acoustic Echo Canceller (AEC) for `skydive-voice`.
//!
//! Eliminates speaker playback bleed (Douyin, YouTube, QQMusic, browser audio, Skydive TTS)
//! in `VoiceTriggerMode::HandsFreeVad` WITHOUT touching `PushToTalkRightAlt` (0% CPU in Alt mode)
//! and WITHOUT distorting near-end human speech:
//! - **Passive WASAPI Loopback Capture** (`WasapiLoopbackCapture`): captures the exact digital
//!   output waveform `x[n]` from the Windows default `eRender` / `eConsole` endpoint via
//!   `AUDCLNT_STREAMFLAGS_LOOPBACK`, resampled to 16 kHz mono `i16` into a bounded
//!   [`LoopbackReferenceBuffer`] with automatic recovery on device change or disconnect.
//! - **Exact Pass-Through When Quiet**: when loopback reference RMS `< 0.004`, bypasses AEC
//!   completely for bit-identical microphone output (`0%` speech alteration).
//! - **Automatic Acoustic Delay Tracking (`0..160ms`)**: coarse 4x box-averaged normalized
//!   cross-correlation + full-rate 16 kHz fine refinement tracks speaker-to-mic acoustic + buffer
//!   latency automatically.
//! - **128-tap Normalized LMS (NLMS) Adaptive FIR Filter** (`mu = 0.22`, `eps = 1e-4`,
//!   per-frame `leakage = 0.9995`): predicts and subtracts speaker echo `e[n] = y[n] - w^T x[n - d]`.
//! - **Double-Talk Detector (DTD) + Echo Coherence Gate**: immediately freezes adaptation when
//!   uncorrelated near-end human speech appears so human voice is never cancelled, while
//!   classifying pure speaker playback as `echo_dominated = true` so Hands-Free VAD refuses
//!   to false-trigger.

use crate::dsp::{f32_to_i16, i16_to_f32, FRAME_SAMPLES_16K_20MS, TARGET_CAPTURE_SAMPLE_RATE};
use crate::VoiceError;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Number of 16 kHz loopback history samples kept in [`AcousticEchoCanceller`] (256 ms > 240 ms).
const REF_HISTORY_LEN: usize = 4096;

/// Rolling microphone history length used for robust multi-frame delay cross-correlation (80 ms).
const MIC_HISTORY_LEN: usize = 1280;

/// Coarse 4x decimation factor for fast 0..160 ms acoustic delay search.
const COARSE_DECIM: usize = 4;

/// Coarse correlation window length (240 coarse samples = 960 full-rate samples = 60 ms).
const COARSE_WIN: usize = 240;

/// Number of recent 20 ms loopback frames tracked for silence-bypass detection (200 ms > 160 ms max delay).
const RECENT_RMS_FRAMES: usize = 10;

/// Maximum unread samples retained in [`LoopbackReferenceBuffer`] before dropping stale backlog (60 ms).
const MAX_LOOPBACK_BACKLOG_SAMPLES: usize = FRAME_SAMPLES_16K_20MS * 3;

/// Target jitter cushion retained when trimming excess backlog (40 ms).
const TARGET_LOOPBACK_CUSHION_SAMPLES: usize = FRAME_SAMPLES_16K_20MS * 2;

/// Duration without new loopback packets after which partial buffered tail is drained as silence.
const LOOPBACK_IDLE_FLUSH_MS: u64 = 45;

/// Tuning parameters for [`AcousticEchoCanceller`].
#[derive(Debug, Clone)]
pub struct AecConfig {
    /// Expected capture/reference sample rate (16000 Hz).
    pub sample_rate: u32,
    /// Number of NLMS FIR filter taps (default 128 = 8 ms at 16 kHz).
    pub filter_taps: usize,
    /// NLMS adaptation step size `mu` (`0.0 < mu < 2.0`, default `0.22`).
    pub mu: f32,
    /// Regularization constant `eps` preventing divide-by-zero (default `1e-4`).
    pub eps: f32,
    /// Gentle leakage factor applied per adapted frame (default `0.9995`).
    pub leakage: f32,
    /// Maximum acoustic + WASAPI buffer delay tracked automatically in ms (default `160`).
    pub max_delay_ms: usize,
    /// Anti-causal tap cushion placed ahead of the estimated peak lag to absorb small jitter
    /// without needing filter resets (default `12` taps = 0.75 ms).
    pub pre_delay_taps: usize,
    /// Below this loopback RMS, AEC performs an exact bit-identical pass-through (default `0.004`).
    pub silent_loopback_rms: f32,
    /// Minimum loopback RMS required to update acoustic delay estimates (default `0.006`).
    pub delay_track_min_rms: f32,
}

impl Default for AecConfig {
    fn default() -> Self {
        Self {
            sample_rate: TARGET_CAPTURE_SAMPLE_RATE,
            filter_taps: 128,
            mu: 0.22,
            eps: 1e-4,
            leakage: 0.9995,
            max_delay_ms: 160,
            pre_delay_taps: 12,
            silent_loopback_rms: 0.004,
            delay_track_min_rms: 0.006,
        }
    }
}

/// Per-frame output returned by [`AcousticEchoCanceller::process_frame`].
#[derive(Debug, Clone)]
pub struct AecFrameResult {
    /// Echo-cancelled 16 kHz mono PCM frame (exact bit-identical copy of mic input when quiet).
    pub cleaned_pcm: Vec<i16>,
    /// Active loopback speaker reference RMS (`0.0..=1.0`).
    pub loopback_rms: f32,
    /// Fraction of mic RMS removed by echo cancellation (`0.0..=1.0`, `1 - rms(e)/rms(y)`).
    pub echo_cancelled_ratio: f32,
    /// `true` when the frame is dominated by speaker playback echo rather than near-end human voice.
    pub echo_dominated: bool,
}

/// Pure-Rust delay-aligned 128-tap NLMS Acoustic Echo Canceller with Double-Talk Detection
/// and Echo Coherence gating.
#[derive(Debug, Clone)]
pub struct AcousticEchoCanceller {
    cfg: AecConfig,
    max_delay_samples: usize,
    /// Rolling 16 kHz loopback reference samples (newest at end).
    ref_history: Vec<f32>,
    /// Rolling 16 kHz microphone samples for robust multi-frame delay estimation (newest at end).
    mic_history: Vec<f32>,
    /// NLMS weights stored in chronological slice order (`weights_rev[L-1]` corresponds to `w[0]`)
    /// so `dot(&weights_rev, &ref_history[start..start+L])` is contiguous and SIMD-friendly.
    weights_rev: Vec<f32>,
    /// Current estimated speaker-to-mic lag in samples (`0..=max_delay_samples`).
    delay_samples: usize,
    /// Whether an acoustic delay peak has been locked onto.
    delay_locked: bool,
    /// Candidate new delay & confirmation streak to prevent spurious jumps on transient noise.
    pending_delay: usize,
    pending_delay_streak: usize,
    /// Rolling ring of the last 10 loopback frame RMS values (200 ms) for silence-bypass gating.
    recent_ref_rms: [f32; RECENT_RMS_FRAMES],
    recent_rms_cursor: usize,
    /// Frame counter for amortized periodic delay re-verification.
    frame_counter: u64,
    /// Number of frames where NLMS actively adapted since last reset/unlock.
    adapted_frames: u32,
    /// Adaptive floor of `res_rms / echo_est_rms` learned during pure-echo frames (absorbs
    /// cheap laptop speaker nonlinear harmonic distortion and late >8ms room reverb tails
    /// without falsely triggering DTD or Hands-Free VAD).
    echo_residual_ratio: f32,
    /// Remaining double-talk hangover frames where adaptation remains frozen.
    dtd_hangover_frames: u8,
    /// Latest double-talk detector state.
    last_double_talk: bool,
    /// Reusable scratch buffers to keep per-frame allocations near zero.
    mic_f32_buf: Vec<f32>,
    y_hat_buf: Vec<f32>,
    err_frozen_buf: Vec<f32>,
    err_adapted_buf: Vec<f32>,
    ref_dec_buf: Vec<f32>,
    ref_dec_prefix_sq: Vec<f32>,
    mic_dec_buf: Vec<f32>,
}

impl Default for AcousticEchoCanceller {
    fn default() -> Self {
        Self::new(AecConfig::default())
    }
}

impl AcousticEchoCanceller {
    pub fn new(mut cfg: AecConfig) -> Self {
        cfg.sample_rate = cfg.sample_rate.max(8_000);
        cfg.filter_taps = cfg.filter_taps.clamp(16, 256);
        cfg.mu = cfg.mu.clamp(0.01, 1.5);
        cfg.eps = cfg.eps.max(1e-7);
        cfg.leakage = cfg.leakage.clamp(0.95, 1.0);
        cfg.pre_delay_taps = cfg.pre_delay_taps.min(cfg.filter_taps / 4);

        let requested_max_delay = (cfg.sample_rate as usize * cfg.max_delay_ms) / 1000;
        let max_supported_delay = REF_HISTORY_LEN
            .saturating_sub(MIC_HISTORY_LEN)
            .saturating_sub(cfg.filter_taps);
        let max_delay_samples = requested_max_delay.min(max_supported_delay);
        let taps = cfg.filter_taps;

        Self {
            cfg,
            max_delay_samples,
            ref_history: vec![0.0; REF_HISTORY_LEN],
            mic_history: vec![0.0; MIC_HISTORY_LEN],
            weights_rev: vec![0.0; taps],
            delay_samples: 0,
            delay_locked: false,
            pending_delay: 0,
            pending_delay_streak: 0,
            recent_ref_rms: [0.0; RECENT_RMS_FRAMES],
            recent_rms_cursor: 0,
            frame_counter: 0,
            adapted_frames: 0,
            echo_residual_ratio: 0.32,
            dtd_hangover_frames: 0,
            last_double_talk: false,
            mic_f32_buf: Vec::with_capacity(FRAME_SAMPLES_16K_20MS),
            y_hat_buf: Vec::with_capacity(FRAME_SAMPLES_16K_20MS),
            err_frozen_buf: Vec::with_capacity(FRAME_SAMPLES_16K_20MS),
            err_adapted_buf: Vec::with_capacity(FRAME_SAMPLES_16K_20MS),
            ref_dec_buf: Vec::with_capacity((MIC_HISTORY_LEN + max_delay_samples) / COARSE_DECIM + 4),
            ref_dec_prefix_sq: Vec::with_capacity(
                (MIC_HISTORY_LEN + max_delay_samples) / COARSE_DECIM + 5,
            ),
            mic_dec_buf: Vec::with_capacity(COARSE_WIN),
        }
    }

    pub fn with_default_config() -> Self {
        Self::new(AecConfig::default())
    }

    pub fn config(&self) -> &AecConfig {
        &self.cfg
    }

    /// Returns the currently tracked acoustic speaker-to-mic delay in 16 kHz samples.
    pub fn estimated_delay_samples(&self) -> usize {
        self.delay_samples
    }

    /// Returns `true` if a reliable acoustic delay peak has been locked.
    pub fn is_delay_locked(&self) -> bool {
        self.delay_locked
    }

    /// Returns `true` if the most recent active frame triggered the Double-Talk Detector.
    pub fn is_double_talk(&self) -> bool {
        self.last_double_talk
    }

    /// Resets adaptive weights, rolling buffers, delay lock, and DTD state.
    pub fn reset(&mut self) {
        self.ref_history.fill(0.0);
        self.mic_history.fill(0.0);
        self.weights_rev.fill(0.0);
        self.delay_samples = 0;
        self.delay_locked = false;
        self.pending_delay = 0;
        self.pending_delay_streak = 0;
        self.recent_ref_rms = [0.0; RECENT_RMS_FRAMES];
        self.recent_rms_cursor = 0;
        self.frame_counter = 0;
        self.adapted_frames = 0;
        self.echo_residual_ratio = 0.32;
        self.dtd_hangover_frames = 0;
        self.last_double_talk = false;
    }

    /// Processes one 16 kHz mono microphone frame (typically 320 samples / 20 ms) together with
    /// the corresponding live WASAPI loopback speaker reference frame.
    pub fn process_frame(&mut self, mic_frame: &[i16], loopback_frame: &[i16]) -> AecFrameResult {
        let n = mic_frame.len();
        if n == 0 {
            return AecFrameResult {
                cleaned_pcm: Vec::new(),
                loopback_rms: 0.0,
                echo_cancelled_ratio: 0.0,
                echo_dominated: false,
            };
        }

        // Convert incoming microphone frame to normalized f32 and append into rolling mic history.
        self.mic_f32_buf.clear();
        self.mic_f32_buf.reserve(n);
        let mut mic_sq_sum = 0.0f64;
        for &s in mic_frame {
            let v = i16_to_f32(s);
            self.mic_f32_buf.push(v);
            mic_sq_sum += (v as f64) * (v as f64);
        }
        let mic_rms = (mic_sq_sum / n as f64).sqrt() as f32;
        push_history_slice(&mut self.mic_history, &self.mic_f32_buf);

        // Append incoming loopback reference into rolling reference history & measure current RMS.
        let current_loopback_rms = self.push_loopback_frame(loopback_frame, n);
        self.recent_ref_rms[self.recent_rms_cursor] = current_loopback_rms;
        self.recent_rms_cursor = (self.recent_rms_cursor + 1) % RECENT_RMS_FRAMES;
        let max_recent_ref_rms = self
            .recent_ref_rms
            .iter()
            .copied()
            .fold(0.0f32, f32::max);

        self.frame_counter = self.frame_counter.wrapping_add(1);

        // 1) EXACT BIT-IDENTICAL PASS-THROUGH WHEN SPEAKERS ARE QUIET:
        // Zero CPU, zero alteration to near-end human speech!
        if max_recent_ref_rms < self.cfg.silent_loopback_rms {
            self.last_double_talk = false;
            self.dtd_hangover_frames = 0;
            return AecFrameResult {
                cleaned_pcm: mic_frame.to_vec(),
                loopback_rms: current_loopback_rms,
                echo_cancelled_ratio: 0.0,
                echo_dominated: false,
            };
        }

        // If frame is unusually large (longer than history), split or pass through safely.
        let taps = self.cfg.filter_taps;
        if n + self.max_delay_samples + taps > REF_HISTORY_LEN {
            return AecFrameResult {
                cleaned_pcm: mic_frame.to_vec(),
                loopback_rms: current_loopback_rms,
                echo_cancelled_ratio: 0.0,
                echo_dominated: false,
            };
        }

        // 2) AUTOMATIC ACOUSTIC DELAY TRACKING (0..160ms):
        // Runs immediately while unlocked, periodically every ~300ms when locked, or via fast
        // local drift check every 100ms.
        let should_full_delay_scan = max_recent_ref_rms >= self.cfg.delay_track_min_rms
            && mic_rms >= 0.003
            && (!self.delay_locked
                || (self.dtd_hangover_frames == 0 && self.frame_counter.is_multiple_of(15)));

        if should_full_delay_scan {
            self.update_delay_estimate(true);
        } else if self.delay_locked
            && max_recent_ref_rms >= self.cfg.delay_track_min_rms
            && mic_rms >= 0.003
            && self.dtd_hangover_frames == 0
            && self.frame_counter.is_multiple_of(5)
        {
            self.update_delay_estimate(false);
        }

        // Measure the loopback reference RMS specifically aligned at the estimated acoustic delay.
        let delayed_ref_rms = self.delayed_window_rms(n, self.delay_samples);
        let active_ref_rms = current_loopback_rms.max(delayed_ref_rms);

        // If the sound wave at `delay_samples` is currently silent (e.g. speaker just started and
        // sound hasn't reached the mic yet, or speaker stopped and echo tail passed): bypass NLMS.
        if delayed_ref_rms < self.cfg.silent_loopback_rms * 0.5 || mic_rms < 1e-4 {
            self.last_double_talk = false;
            return AecFrameResult {
                cleaned_pcm: mic_frame.to_vec(),
                loopback_rms: active_ref_rms,
                echo_cancelled_ratio: 0.0,
                echo_dominated: false,
            };
        }

        // 3) EVALUATE FROZEN NLMS PREDICTION FIRST (for clean, leak-free Double-Talk Detection):
        let base_delay = self.delay_samples.saturating_sub(self.cfg.pre_delay_taps);
        self.y_hat_buf.clear();
        self.err_frozen_buf.clear();
        self.y_hat_buf.reserve(n);
        self.err_frozen_buf.reserve(n);

        let mut y_hat_sq = 0.0f64;
        let mut err_frozen_sq = 0.0f64;
        let mut dot_y_yhat = 0.0f64;

        for t in 0..n {
            let x_end = REF_HISTORY_LEN - n + t - base_delay;
            let x_slice = &self.ref_history[x_end + 1 - taps..=x_end];
            let y_hat = dot_f32(&self.weights_rev, x_slice);
            let y = self.mic_f32_buf[t];
            let e = y - y_hat;
            self.y_hat_buf.push(y_hat);
            self.err_frozen_buf.push(e);

            let yh64 = y_hat as f64;
            let e64 = e as f64;
            let y64 = y as f64;
            y_hat_sq += yh64 * yh64;
            err_frozen_sq += e64 * e64;
            dot_y_yhat += y64 * yh64;
        }

        let echo_est_rms = (y_hat_sq / n as f64).sqrt() as f32;
        let res_frozen_rms = (err_frozen_sq / n as f64).sqrt() as f32;
        let corr_y_yhat = if mic_sq_sum > 1e-10 && y_hat_sq > 1e-10 {
            (dot_y_yhat / (mic_sq_sum * y_hat_sq).sqrt()).clamp(-1.0, 1.0) as f32
        } else {
            0.0
        };
        let erle_frozen = if mic_rms > 1e-5 {
            (1.0 - res_frozen_rms / mic_rms).clamp(0.0, 1.0)
        } else {
            0.0
        };

        // Fast local coherence between raw mic (or frozen residual) and delayed speaker reference.
        let corr_mic_ref = self.local_max_abs_corr(&self.mic_f32_buf, self.delay_samples, 8, 24);
        let corr_res_frozen_ref =
            self.local_max_abs_corr(&self.err_frozen_buf, self.delay_samples, 8, 24);

        // If locked filter ERLE suddenly collapsed despite active speakers (e.g. WASAPI buffer
        // jumped asynchronously), trigger an immediate delay re-scan!
        let delay_before_rescan = self.delay_samples;
        if self.delay_locked
            && self.adapted_frames >= 6
            && erle_frozen < 0.15
            && corr_y_yhat < 0.40
            && delayed_ref_rms >= self.cfg.delay_track_min_rms
            && self.dtd_hangover_frames == 0
        {
            self.update_delay_estimate(true);
        }
        let delay_just_jumped = self.delay_samples != delay_before_rescan;
        let active_base_delay = self.delay_samples.saturating_sub(self.cfg.pre_delay_taps);

        // 4) DOUBLE-TALK DETECTOR (DTD):
        // Freeze filter adaptation immediately whenever uncorrelated near-end human voice appears,
        // while allowing adaptation on pure speaker volume jumps (corr_y_yhat >= 0.93) and
        // tolerating steady nonlinear laptop speaker distortion / late room reverb via
        // `echo_residual_ratio`.
        let filter_weight_energy: f32 = self.weights_rev.iter().map(|&w| w * w).sum();
        let filter_warm = !delay_just_jumped && self.adapted_frames >= 3 && filter_weight_energy > 1e-4;

        let raw_double_talk = if delay_just_jumped {
            false
        } else if filter_warm && echo_est_rms >= 0.003 {
            let pure_gain_jump = corr_y_yhat >= 0.93 || corr_res_frozen_ref >= 0.55;
            if pure_gain_jump {
                false
            } else {
                let res_ratio_floor = (self.echo_residual_ratio * 1.55).clamp(0.45, 0.80);
                let mic_exceeds_echo =
                    mic_rms > echo_est_rms * 1.60 && mic_rms > 0.015 && corr_y_yhat < 0.86;
                let residual_jumped = res_frozen_rms > (echo_est_rms * res_ratio_floor).max(0.016)
                    && corr_res_frozen_ref < 0.34
                    && corr_y_yhat < 0.91;
                let low_echo_coherence = corr_y_yhat < 0.55
                    && corr_mic_ref < 0.42
                    && res_frozen_rms > 0.014;
                mic_exceeds_echo || residual_jumped || low_echo_coherence
            }
        } else {
            // Cold filter: freeze if clearly uncorrelated near-end human voice arrives as playback starts.
            mic_rms > 0.018
                && corr_mic_ref < 0.28
                && mic_rms > delayed_ref_rms * 0.28
        };

        if raw_double_talk {
            self.dtd_hangover_frames = 4; // 80ms hangover across inter-syllable dips
        } else if self.dtd_hangover_frames > 0 {
            self.dtd_hangover_frames -= 1;
        }
        let double_talk = raw_double_talk || self.dtd_hangover_frames > 0;
        self.last_double_talk = double_talk;

        // 5) 128-TAP NORMALIZED LMS (NLMS) ADAPTATION (frozen cleanly during double-talk!):
        let (final_err_slice, res_rms) = if double_talk {
            // Keep converged weights frozen AND still subtract predicted speaker echo!
            // Guard against unconverged filter inflating speech energy.
            if filter_warm && res_frozen_rms <= mic_rms * 1.08 {
                (&self.err_frozen_buf[..], res_frozen_rms)
            } else {
                (&self.mic_f32_buf[..], mic_rms)
            }
        } else {
            let adapted_rms = self.run_nlms_adapt_frame(n, active_base_delay);
            self.adapted_frames = self.adapted_frames.saturating_add(1);
            // Smoothly track steady-state nonlinear/reverb residual floor during pure echo frames.
            if filter_warm && echo_est_rms >= 0.008 && corr_y_yhat >= 0.78 {
                let cur_ratio = (adapted_rms / echo_est_rms).clamp(0.10, 0.62);
                let alpha = if cur_ratio > self.echo_residual_ratio {
                    0.18
                } else {
                    0.08
                };
                self.echo_residual_ratio =
                    (self.echo_residual_ratio * (1.0 - alpha) + cur_ratio * alpha)
                        .clamp(0.15, 0.58);
            }
            // Output safety guard during early startup transients: never amplify raw mic.
            if adapted_rms <= mic_rms * 1.12 {
                (&self.err_adapted_buf[..], adapted_rms)
            } else if res_frozen_rms <= mic_rms * 1.08 {
                (&self.err_frozen_buf[..], res_frozen_rms)
            } else {
                (&self.mic_f32_buf[..], mic_rms)
            }
        };

        let echo_cancelled_ratio = if mic_rms > 1e-5 {
            (1.0 - res_rms / mic_rms).clamp(0.0, 1.0)
        } else {
            0.0
        };

        // 6) ECHO-DOMINATED CLASSIFICATION:
        // - Pure speaker playback (converged OR initial startup frames with clear echo correlation)
        //   -> `echo_dominated = true` (blocks Hands-Free VAD false triggers!).
        // - Near-end human voice (double-talk with significant uncorrelated residual)
        //   -> `echo_dominated = false` (lets Hands-Free VAD trigger immediately on clean `e[n]`!).
        let corr_res_final_ref = if double_talk {
            corr_res_frozen_ref
        } else {
            self.local_max_abs_corr(final_err_slice, self.delay_samples, 8, 24)
        };

        let strong_uncorrelated_near_end = raw_double_talk
            && res_rms >= 0.010
            && corr_res_final_ref < 0.34;

        let echo_dominated = if strong_uncorrelated_near_end {
            false
        } else if !raw_double_talk {
            let converged_echo = echo_cancelled_ratio >= 0.35
                || (filter_warm && corr_y_yhat >= 0.72 && res_rms <= mic_rms * 0.75);
            let correlated_echo = corr_mic_ref >= 0.36 || corr_res_final_ref >= 0.35;
            let tiny_residual_during_playback =
                active_ref_rms >= 0.015 && res_rms < 0.010 && (corr_mic_ref >= 0.28 || filter_warm);
            converged_echo || correlated_echo || tiny_residual_during_playback
        } else {
            // Weak residual during DTD hangover without strong uncorrelated speech.
            res_rms < 0.009 && (echo_cancelled_ratio >= 0.45 || corr_mic_ref >= 0.40)
        };

        let mut cleaned_pcm = Vec::with_capacity(n);
        for &s in final_err_slice {
            cleaned_pcm.push(f32_to_i16(s));
        }

        AecFrameResult {
            cleaned_pcm,
            loopback_rms: active_ref_rms,
            echo_cancelled_ratio,
            echo_dominated,
        }
    }

    /// Runs sample-by-sample 128-tap NLMS adaptation across the current frame, applying gentle
    /// per-frame leakage (`0.9995`) at the end of the frame so steady-state ERLE stays high
    /// (>20 dB) without weight windup.
    fn run_nlms_adapt_frame(&mut self, n: usize, base_delay: usize) -> f32 {
        let taps = self.cfg.filter_taps;
        let mu = self.cfg.mu;
        let eps = self.cfg.eps;

        self.err_adapted_buf.clear();
        self.err_adapted_buf.reserve(n);

        // Initialize sliding energy norm_sq = ||x_vec||^2 for t = 0.
        let first_end = REF_HISTORY_LEN - n - base_delay;
        let first_start = first_end + 1 - taps;
        let mut norm_sq: f32 = self.ref_history[first_start..=first_end]
            .iter()
            .map(|&v| v * v)
            .sum();

        let mut err_sq_sum = 0.0f64;

        for t in 0..n {
            let x_end = REF_HISTORY_LEN - n + t - base_delay;
            let x_start = x_end + 1 - taps;

            if t > 0 {
                let x_old = self.ref_history[x_start - 1];
                let x_new = self.ref_history[x_end];
                norm_sq = (norm_sq + x_new * x_new - x_old * x_old).max(0.0);
            }

            let x_slice = &self.ref_history[x_start..=x_end];
            let y_hat = dot_f32(&self.weights_rev, x_slice);
            let e = self.mic_f32_buf[t] - y_hat;
            self.err_adapted_buf.push(e);
            err_sq_sum += (e as f64) * (e as f64);

            if norm_sq > 1e-6 {
                let step = (mu * e) / (norm_sq + eps);
                for (w, &x) in self.weights_rev.iter_mut().zip(x_slice.iter()) {
                    *w = (*w + step * x).clamp(-4.0, 4.0);
                }
            }
        }

        // Apply per-frame leakage (0.9995) to prevent unbounded drift while preserving zero-bias ERLE.
        let leak = self.cfg.leakage;
        if leak < 1.0 {
            for w in &mut self.weights_rev {
                *w *= leak;
            }
        }

        (err_sq_sum / n as f64).sqrt() as f32
    }

    fn push_loopback_frame(&mut self, loopback_frame: &[i16], target_len: usize) -> f32 {
        let shift = target_len.min(REF_HISTORY_LEN);
        if shift < REF_HISTORY_LEN {
            self.ref_history.copy_within(shift.., 0);
        }
        let dst_start = REF_HISTORY_LEN - shift;
        let src_offset = target_len.saturating_sub(shift);
        let mut sq_sum = 0.0f64;
        for i in 0..shift {
            let s = loopback_frame.get(src_offset + i).copied().unwrap_or(0);
            let v = i16_to_f32(s);
            self.ref_history[dst_start + i] = v;
            sq_sum += (v as f64) * (v as f64);
        }
        (sq_sum / shift.max(1) as f64).sqrt() as f32
    }

    fn delayed_window_rms(&self, n: usize, delay: usize) -> f32 {
        let taps = self.cfg.filter_taps;
        let end = REF_HISTORY_LEN.saturating_sub(delay);
        let start = end.saturating_sub(n + taps);
        if end <= start {
            return 0.0;
        }
        let slice = &self.ref_history[start..end];
        let sq: f64 = slice.iter().map(|&v| (v as f64) * (v as f64)).sum();
        (sq / slice.len() as f64).sqrt() as f32
    }

    /// Computes maximum absolute normalized cross-correlation between a 20 ms signal `sig`
    /// and delayed loopback slices around `center_delay` (`[-neg_rad, +pos_rad]`, stride 2).
    fn local_max_abs_corr(
        &self,
        sig: &[f32],
        center_delay: usize,
        neg_rad: usize,
        pos_rad: usize,
    ) -> f32 {
        let n = sig.len();
        if n < 16 {
            return 0.0;
        }
        let sig_e: f64 = sig.iter().map(|&v| (v as f64) * (v as f64)).sum();
        if sig_e <= 1e-10 {
            return 0.0;
        }

        let lo = center_delay.saturating_sub(neg_rad);
        let hi = (center_delay + pos_rad).min(self.max_delay_samples);
        let mut best = 0.0f32;

        let mut d = lo;
        while d <= hi {
            let ref_end = REF_HISTORY_LEN - d;
            if ref_end >= n {
                let ref_slice = &self.ref_history[ref_end - n..ref_end];
                let mut dot = 0.0f64;
                let mut ref_e = 0.0f64;
                for (&a, &b) in sig.iter().zip(ref_slice.iter()) {
                    let af = a as f64;
                    let bf = b as f64;
                    dot += af * bf;
                    ref_e += bf * bf;
                }
                if ref_e > 1e-10 {
                    let ncc = (dot.abs() / (sig_e * ref_e).sqrt()).min(1.0) as f32;
                    if ncc > best {
                        best = ncc;
                    }
                }
            }
            d += 2;
        }
        best
    }

    /// Estimates the exact speaker-to-mic acoustic delay in `0..=max_delay_samples` using:
    /// - Full scan: 4x box-averaged coarse cross-correlation over 60 ms window + full-rate 16 kHz
    ///   fine refinement around the coarse peak.
    /// - Local scan: full-rate 16 kHz check within ±24 samples of the locked delay.
    fn update_delay_estimate(&mut self, full_scan: bool) {
        let fine_win = 640usize.min(MIC_HISTORY_LEN);
        let mic_fine = &self.mic_history[MIC_HISTORY_LEN - fine_win..MIC_HISTORY_LEN];
        let mic_fine_e: f64 = mic_fine.iter().map(|&v| (v as f64) * (v as f64)).sum();
        if mic_fine_e < 1e-7 {
            return;
        }

        let (search_lo, search_hi) = if full_scan {
            let win_full = COARSE_WIN * COARSE_DECIM; // 960 samples (60ms)
            let mic_src = &self.mic_history[MIC_HISTORY_LEN - win_full..MIC_HISTORY_LEN];

            self.mic_dec_buf.clear();
            let mut mic_dec_e = 0.0f32;
            for chunk in mic_src.as_chunks::<COARSE_DECIM>().0 {
                let avg = (chunk[0] + chunk[1] + chunk[2] + chunk[3]) * 0.25;
                self.mic_dec_buf.push(avg);
                mic_dec_e += avg * avg;
            }
            if mic_dec_e < 1e-8 {
                return;
            }

            let max_coarse_lag = self.max_delay_samples / COARSE_DECIM;
            let ref_span_full = (COARSE_WIN + max_coarse_lag) * COARSE_DECIM;
            if ref_span_full > REF_HISTORY_LEN {
                return;
            }
            let ref_src = &self.ref_history[REF_HISTORY_LEN - ref_span_full..REF_HISTORY_LEN];

            self.ref_dec_buf.clear();
            self.ref_dec_prefix_sq.clear();
            self.ref_dec_prefix_sq.push(0.0);
            let mut running_sq = 0.0f32;
            for chunk in ref_src.as_chunks::<COARSE_DECIM>().0 {
                let avg = (chunk[0] + chunk[1] + chunk[2] + chunk[3]) * 0.25;
                self.ref_dec_buf.push(avg);
                running_sq += avg * avg;
                self.ref_dec_prefix_sq.push(running_sq);
            }

            let total_ref_dec = self.ref_dec_buf.len();
            let mut best_cd = 0usize;
            let mut best_coarse_ncc = 0.0f32;

            for cd in 0..=max_coarse_lag {
                let r_start = total_ref_dec - COARSE_WIN - cd;
                let r_end = r_start + COARSE_WIN;
                let ref_e = (self.ref_dec_prefix_sq[r_end] - self.ref_dec_prefix_sq[r_start])
                    .max(0.0);
                if ref_e < 1e-8 {
                    continue;
                }
                let dot = dot_f32(&self.mic_dec_buf, &self.ref_dec_buf[r_start..r_end]);
                let ncc = dot.abs() / (mic_dec_e * ref_e).sqrt();
                if ncc > best_coarse_ncc {
                    best_coarse_ncc = ncc;
                    best_cd = cd;
                }
            }

            if best_coarse_ncc < 0.22 {
                return;
            }

            let center = best_cd * COARSE_DECIM;
            (
                center.saturating_sub(COARSE_DECIM + 2),
                (center + COARSE_DECIM + 2).min(self.max_delay_samples),
            )
        } else {
            (
                self.delay_samples.saturating_sub(24),
                (self.delay_samples + 24).min(self.max_delay_samples),
            )
        };

        let eval_fine_ncc = |lag: usize| -> f32 {
            let r_end = REF_HISTORY_LEN - lag;
            if r_end < fine_win {
                return 0.0;
            }
            let ref_slice = &self.ref_history[r_end - fine_win..r_end];
            let mut dot = 0.0f64;
            let mut ref_e = 0.0f64;
            for (&a, &b) in mic_fine.iter().zip(ref_slice.iter()) {
                let af = a as f64;
                let bf = b as f64;
                dot += af * bf;
                ref_e += bf * bf;
            }
            if ref_e <= 1e-10 {
                0.0
            } else {
                (dot.abs() / (mic_fine_e * ref_e).sqrt()).min(1.0) as f32
            }
        };

        let mut best_lag = search_lo;
        let mut best_ncc = 0.0f32;
        for d in search_lo..=search_hi {
            let ncc = eval_fine_ncc(d);
            if ncc > best_ncc {
                best_ncc = ncc;
                best_lag = d;
            }
        }

        if best_ncc < 0.30 {
            return;
        }

        if !self.delay_locked {
            // Initial lock: snap immediately and reset weights trained at old delay=0.
            let jumped = best_lag.abs_diff(self.delay_samples) > self.cfg.pre_delay_taps;
            self.delay_samples = best_lag;
            self.delay_locked = true;
            self.pending_delay = best_lag;
            self.pending_delay_streak = 0;
            if jumped {
                self.weights_rev.fill(0.0);
                self.adapted_frames = 0;
            }
            return;
        }

        let delta = best_lag.abs_diff(self.delay_samples);
        if delta <= self.cfg.pre_delay_taps {
            // Small sub-millisecond drift is already absorbed cleanly by our pre_delay_taps + NLMS.
            self.pending_delay_streak = 0;
            return;
        }

        let current_ncc = eval_fine_ncc(self.delay_samples);
        let clearly_better = best_ncc > current_ncc + 0.10 || current_ncc < 0.24;
        if !clearly_better {
            self.pending_delay_streak = 0;
            return;
        }

        // Require 2 consistent confirmations before jumping locked delay (or immediate if current
        // correlation completely vanished due to sudden WASAPI buffer jump).
        if current_ncc < 0.18 && best_ncc >= 0.45 {
            self.apply_locked_delay_jump(best_lag);
        } else if self.pending_delay.abs_diff(best_lag) <= 6 {
            self.pending_delay_streak += 1;
            if self.pending_delay_streak >= 2 {
                self.apply_locked_delay_jump(best_lag);
            }
        } else {
            self.pending_delay = best_lag;
            self.pending_delay_streak = 1;
        }
    }

    fn apply_locked_delay_jump(&mut self, new_delay: usize) {
        self.delay_samples = new_delay;
        self.pending_delay = new_delay;
        self.pending_delay_streak = 0;
        // Gently damp existing weights so pure WASAPI buffer jitter keeps partial convergence
        // while genuine acoustic path changes re-converge rapidly.
        for w in &mut self.weights_rev {
            *w *= 0.5;
        }
        self.adapted_frames = self.adapted_frames.min(2);
    }
}

#[inline]
fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
    let mut sum = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        sum += x * y;
    }
    sum
}

#[inline]
fn push_history_slice(history: &mut [f32], new_samples: &[f32]) {
    let h_len = history.len();
    let n = new_samples.len();
    if n == 0 || h_len == 0 {
        return;
    }
    if n >= h_len {
        history.copy_from_slice(&new_samples[n - h_len..]);
    } else {
        history.copy_within(n.., 0);
        history[h_len - n..].copy_from_slice(new_samples);
    }
}

struct LoopbackRingInner {
    samples: VecDeque<i16>,
    last_push_at: Option<Instant>,
}

/// Bounded lock-minimal ring buffer carrying live 16 kHz mono digital speaker output from
/// [`WasapiLoopbackCapture`] to [`crate::capture::CaptureProcessor`].
pub struct LoopbackReferenceBuffer {
    inner: Mutex<LoopbackRingInner>,
}

impl Default for LoopbackReferenceBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl LoopbackReferenceBuffer {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(LoopbackRingInner {
                samples: VecDeque::with_capacity(MAX_LOOPBACK_BACKLOG_SAMPLES + FRAME_SAMPLES_16K_20MS),
                last_push_at: None,
            }),
        }
    }

    /// Appends newly resampled 16 kHz mono speaker samples, bounding maximum unread lag so
    /// clock drift between speaker and mic endpoints never accumulates.
    pub fn push_16k(&self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            guard.samples.extend(samples.iter().copied());
            if guard.samples.len() > MAX_LOOPBACK_BACKLOG_SAMPLES {
                let excess = guard.samples.len() - TARGET_LOOPBACK_CUSHION_SAMPLES;
                guard.samples.drain(..excess);
            }
            guard.last_push_at = Some(Instant::now());
        }
    }

    /// Zero-allocation pop into `out` (typically 320 samples = 20 ms).
    /// Returns `true` if any non-zero speaker audio was populated, `false` when completely silent.
    pub fn pop_frame_16k_into(&self, out: &mut [i16]) -> bool {
        out.fill(0);
        if out.is_empty() {
            return false;
        }
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };

        let out_len = out.len();
        if guard.samples.len() >= out_len {
            if guard.samples.len() > MAX_LOOPBACK_BACKLOG_SAMPLES {
                let excess = guard.samples.len() - TARGET_LOOPBACK_CUSHION_SAMPLES;
                guard.samples.drain(..excess);
            }
            let take = out_len.min(guard.samples.len());
            let mut any_nonzero = false;
            for (dst, src) in out.iter_mut().zip(guard.samples.drain(..take)) {
                *dst = src;
                if src != 0 {
                    any_nonzero = true;
                }
            }
            return any_nonzero;
        }

        if guard.samples.is_empty() {
            return false;
        }

        let stale = guard
            .last_push_at
            .map(|t| t.elapsed() >= Duration::from_millis(LOOPBACK_IDLE_FLUSH_MS))
            .unwrap_or(true);
        if stale {
            let take = guard.samples.len().min(out_len);
            let mut any_nonzero = false;
            for (dst, src) in out.iter_mut().zip(guard.samples.drain(..take)) {
                *dst = src;
                if src != 0 {
                    any_nonzero = true;
                }
            }
            guard.last_push_at = None;
            return any_nonzero;
        }
        false
    }

    /// Pops `out_len` (typically 320 = 20 ms) 16 kHz loopback samples for the AEC.
    ///
    /// Automatically maintains a jitter-free cushion during active playback without splicing
    /// zero-holes into continuous waveforms, and returns exact zeros when playback is idle.
    pub fn pop_frame_16k(&self, out_len: usize) -> Vec<i16> {
        let mut out = vec![0i16; out_len];
        let _ = self.pop_frame_16k_into(&mut out);
        out
    }

    /// Clears all buffered loopback samples immediately.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.samples.clear();
            guard.last_push_at = None;
        }
    }

    /// Returns the number of unread 16 kHz samples currently queued (diagnostics / tests).
    pub fn buffered_samples(&self) -> usize {
        self.inner.lock().map(|g| g.samples.len()).unwrap_or(0)
    }
}

/// Active background Windows WASAPI Loopback capture stream (`AUDCLNT_STREAMFLAGS_LOOPBACK`).
///
/// Only spawned while capturing in [`skydive_protocol::VoiceTriggerMode::HandsFreeVad`] so
/// Push-to-Talk (`Alt`) mode incurs exact 0% CPU overhead.
pub struct WasapiLoopbackCapture {
    stop_flag: Arc<AtomicBool>,
    stop_tx: mpsc::Sender<()>,
    running: Arc<AtomicBool>,
    endpoint_name: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl WasapiLoopbackCapture {
    /// Spawns a passive WASAPI loopback capture worker on the default `eRender` / `eConsole`
    /// endpoint, feeding 16 kHz mono PCM into `buffer` with automatic device-change recovery.
    pub fn spawn(buffer: Arc<LoopbackReferenceBuffer>) -> Result<Self, VoiceError> {
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), VoiceError>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(false));
        let endpoint_name = Arc::new(Mutex::new(None));

        let stop_flag_bg = Arc::clone(&stop_flag);
        let running_bg = Arc::clone(&running);
        let endpoint_bg = Arc::clone(&endpoint_name);
        let buf_bg = Arc::clone(&buffer);

        let thread = std::thread::Builder::new()
            .name("skydive-voice-loopback".into())
            .spawn(move || {
                platform::run_loopback_worker(
                    buf_bg,
                    endpoint_bg,
                    running_bg,
                    &ready_tx,
                    stop_rx,
                    stop_flag_bg,
                );
            })
            .map_err(|e| {
                VoiceError::CaptureFailed(format!("failed to spawn WASAPI loopback thread: {e}"))
            })?;

        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(Self {
                stop_flag,
                stop_tx,
                running,
                endpoint_name,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Release);
                let _ = stop_tx.send(());
                let _ = thread.join();
                Err(VoiceError::CaptureFailed(
                    "timed out waiting for WASAPI loopback initialization".into(),
                ))
            }
        }
    }

    /// Returns `true` if the loopback thread is actively monitoring the default render endpoint.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Returns the OS friendly name of the render endpoint currently being tapped.
    pub fn endpoint_name(&self) -> Option<String> {
        self.endpoint_name.lock().ok().and_then(|g| g.clone())
    }
}

impl Drop for WasapiLoopbackCapture {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = self.stop_tx.send(());
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use crate::dsp::LinearResampler;
    use std::ffi::c_void;
    use std::ptr::{addr_of, read_unaligned};
    use tracing::{debug, info, warn};
    use windows::core::{GUID, PWSTR};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::{
        eConsole, eMultimedia, eRender, IAudioCaptureClient, IAudioClient, IMMDevice,
        IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX,
        WAVEFORMATEXTENSIBLE,
    };
    use windows::Win32::Media::KernelStreaming::{
        KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };

    const WAVE_FORMAT_PCM_TAG: u32 = 1;
    const WAVE_FORMAT_IEEE_FLOAT_TAG: u32 = 3;
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID: GUID =
        GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    /// 100 ms shared-mode loopback buffer duration in 100-nanosecond units.
    const LOOPBACK_BUFFER_DURATION_HNS: i64 = 1_000_000;

    /// Polling intervals for shared-mode loopback capture:
    /// - 8 ms while active speaker audio is streaming (low-latency AEC alignment),
    /// - 22 ms while speakers are completely silent (cuts idle loopback CPU ~3x).
    const LOOPBACK_POLL_ACTIVE: Duration = Duration::from_millis(8);
    const LOOPBACK_POLL_IDLE: Duration = Duration::from_millis(22);

    /// Check every ~4 seconds whether the Windows default render endpoint changed.
    const ENDPOINT_CHANGE_CHECK_POLLS: u32 = 200;

    struct ComMtaGuard(bool);
    impl ComMtaGuard {
        fn enter() -> Self {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            Self(hr.is_ok())
        }
    }
    impl Drop for ComMtaGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct CoTaskMemGuard(*mut c_void);
    impl Drop for CoTaskMemGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CoTaskMemFree(Some(self.0 as *const c_void)) };
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum SampleKind {
        F32,
        I16,
        I32,
    }

    fn pwstr_to_string_and_free(ptr: PWSTR) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let s = unsafe { ptr.to_string().ok() };
        unsafe { CoTaskMemFree(Some(ptr.0 as *const c_void)) };
        s
    }

    fn device_friendly_name(device: &IMMDevice) -> Option<String> {
        let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
        let prop = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.ok()?;
        let pwstr = unsafe { PropVariantToStringAlloc(&prop) }.ok()?;
        pwstr_to_string_and_free(pwstr)
    }

    fn get_default_render_device(enumerator: &IMMDeviceEnumerator) -> Result<(IMMDevice, String, String), VoiceError> {
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
            .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) })
            .map_err(|e| {
                VoiceError::DeviceUnavailable(format!(
                    "GetDefaultAudioEndpoint(eRender, eConsole) failed: {e}"
                ))
            })?;
        let id = unsafe { device.GetId().ok() }
            .and_then(pwstr_to_string_and_free)
            .unwrap_or_default();
        let name = device_friendly_name(&device).unwrap_or_else(|| "default-render".into());
        Ok((device, id, name))
    }

    fn parse_mix_format(mix_fmt: *const WAVEFORMATEX) -> Result<(u32, u16, SampleKind), VoiceError> {
        if mix_fmt.is_null() {
            return Err(VoiceError::AudioFormat(
                "WASAPI loopback GetMixFormat returned null".into(),
            ));
        }
        unsafe {
            let tag = read_unaligned(addr_of!((*mix_fmt).wFormatTag)) as u32;
            let channels = read_unaligned(addr_of!((*mix_fmt).nChannels));
            let sample_rate = read_unaligned(addr_of!((*mix_fmt).nSamplesPerSec));
            let bits = read_unaligned(addr_of!((*mix_fmt).wBitsPerSample));
            let cb_size = read_unaligned(addr_of!((*mix_fmt).cbSize));

            if channels == 0 || sample_rate == 0 {
                return Err(VoiceError::AudioFormat(
                    "invalid WASAPI loopback mix format (zero rate or channels)".into(),
                ));
            }

            let kind = match tag {
                WAVE_FORMAT_IEEE_FLOAT_TAG if bits == 32 => SampleKind::F32,
                WAVE_FORMAT_PCM_TAG if bits == 16 => SampleKind::I16,
                WAVE_FORMAT_PCM_TAG if bits == 32 => SampleKind::I32,
                WAVE_FORMAT_EXTENSIBLE if cb_size >= 22 => {
                    let ext = mix_fmt as *const WAVEFORMATEXTENSIBLE;
                    let sub_format = read_unaligned(addr_of!((*ext).SubFormat));
                    if sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID && bits == 32 {
                        SampleKind::F32
                    } else if sub_format == KSDATAFORMAT_SUBTYPE_PCM && bits == 16 {
                        SampleKind::I16
                    } else if sub_format == KSDATAFORMAT_SUBTYPE_PCM && bits == 32 {
                        SampleKind::I32
                    } else {
                        return Err(VoiceError::AudioFormat(format!(
                            "unsupported WASAPI loopback WAVEFORMATEXTENSIBLE subformat ({bits}-bit)"
                        )));
                    }
                }
                other => {
                    return Err(VoiceError::AudioFormat(format!(
                        "unsupported WASAPI loopback format tag={other} bits={bits}"
                    )));
                }
            };

            Ok((sample_rate, channels, kind))
        }
    }

    struct ActiveLoopbackStream {
        endpoint_id: String,
        endpoint_name: String,
        in_rate: u32,
        in_channels: u16,
        sample_kind: SampleKind,
        audio_client: IAudioClient,
        capture_client: IAudioCaptureClient,
    }

    impl ActiveLoopbackStream {
        fn open(enumerator: &IMMDeviceEnumerator) -> Result<Self, VoiceError> {
            let (device, endpoint_id, endpoint_name) = get_default_render_device(enumerator)?;
            let audio_client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
                .map_err(|e| {
                    VoiceError::CaptureFailed(format!("Activate(IAudioClient) failed: {e}"))
                })?;

            let mix_fmt = unsafe { audio_client.GetMixFormat() }.map_err(|e| {
                VoiceError::CaptureFailed(format!("WASAPI loopback GetMixFormat failed: {e}"))
            })?;
            let _fmt_guard = CoTaskMemGuard(mix_fmt as *mut c_void);
            let (in_rate, in_channels, sample_kind) = parse_mix_format(mix_fmt)?;

            unsafe {
                audio_client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK,
                    LOOPBACK_BUFFER_DURATION_HNS,
                    0,
                    mix_fmt,
                    None,
                )
            }
            .map_err(|e| {
                VoiceError::CaptureFailed(format!(
                    "IAudioClient::Initialize(SHARED|LOOPBACK) failed: {e}"
                ))
            })?;

            let capture_client: IAudioCaptureClient =
                unsafe { audio_client.GetService() }.map_err(|e| {
                    VoiceError::CaptureFailed(format!(
                        "GetService(IAudioCaptureClient) for loopback failed: {e}"
                    ))
                })?;

            unsafe { audio_client.Start() }.map_err(|e| {
                VoiceError::CaptureFailed(format!("WASAPI loopback Start failed: {e}"))
            })?;

            Ok(Self {
                endpoint_id,
                endpoint_name,
                in_rate,
                in_channels,
                sample_kind,
                audio_client,
                capture_client,
            })
        }
    }

    impl Drop for ActiveLoopbackStream {
        fn drop(&mut self) {
            let _ = unsafe { self.audio_client.Stop() };
        }
    }

    pub fn run_loopback_worker(
        buffer: Arc<LoopbackReferenceBuffer>,
        endpoint_name_out: Arc<Mutex<Option<String>>>,
        running_flag: Arc<AtomicBool>,
        ready_tx: &mpsc::Sender<Result<(), VoiceError>>,
        stop_rx: mpsc::Receiver<()>,
        stop_flag: Arc<AtomicBool>,
    ) {
        let _com = ComMtaGuard::enter();
        let enumerator: IMMDeviceEnumerator =
            match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                Ok(e) => e,
                Err(e) => {
                    let _ = ready_tx.send(Err(VoiceError::CaptureFailed(format!(
                        "MMDeviceEnumerator init failed for loopback: {e}"
                    ))));
                    return;
                }
            };

        let mut ready_sent = false;
        let mut backoff_ms = 200u64;
        let mut f32_scratch: Vec<f32> = Vec::with_capacity(2048);
        let mut i16_scratch: Vec<i16> = Vec::with_capacity(2048);

        while !stop_flag.load(Ordering::Acquire) {
            let stream = match ActiveLoopbackStream::open(&enumerator) {
                Ok(s) => s,
                Err(err) => {
                    if !ready_sent {
                        let _ = ready_tx.send(Err(err));
                        break;
                    }
                    warn!(
                        error = %err,
                        retry_ms = backoff_ms,
                        "WASAPI loopback reconnect failed; retrying shortly"
                    );
                    match stop_rx.recv_timeout(Duration::from_millis(backoff_ms)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                    backoff_ms = (backoff_ms * 2).min(2_000);
                    continue;
                }
            };

            backoff_ms = 200;
            info!(
                endpoint = %stream.endpoint_name,
                sample_rate = stream.in_rate,
                channels = stream.in_channels,
                format = ?stream.sample_kind,
                "Started passive WASAPI loopback reference capture for Hands-Free AEC"
            );

            if let Ok(mut name_guard) = endpoint_name_out.lock() {
                *name_guard = Some(stream.endpoint_name.clone());
            }
            running_flag.store(true, Ordering::Release);
            if !ready_sent {
                let _ = ready_tx.send(Ok(()));
                ready_sent = true;
            }

            let mut resampler = LinearResampler::new(
                stream.in_rate,
                stream.in_channels,
                TARGET_CAPTURE_SAMPLE_RATE,
            );
            let mut poll_ticks: u32 = 0;
            let mut silent_polls: u32 = 0;
            let mut needs_reopen = false;

            while !stop_flag.load(Ordering::Acquire) {
                let mut saw_active_audio = false;

                // Drain every packet currently available in the shared-mode loopback queue.
                loop {
                    let packet_frames = match unsafe { stream.capture_client.GetNextPacketSize() } {
                        Ok(n) => n,
                        Err(e) => {
                            warn!("WASAPI loopback GetNextPacketSize error (reconnecting): {e}");
                            needs_reopen = true;
                            break;
                        }
                    };
                    if packet_frames == 0 {
                        break;
                    }

                    let mut data_ptr: *mut u8 = std::ptr::null_mut();
                    let mut num_frames: u32 = 0;
                    let mut flags: u32 = 0;

                    if let Err(e) = unsafe {
                        stream.capture_client.GetBuffer(
                            &mut data_ptr,
                            &mut num_frames,
                            &mut flags,
                            None,
                            None,
                        )
                    } {
                        warn!("WASAPI loopback GetBuffer error (reconnecting): {e}");
                        needs_reopen = true;
                        break;
                    }

                    let total_samples =
                        (num_frames as usize).saturating_mul(stream.in_channels as usize);
                    let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0
                        || data_ptr.is_null();

                    // Fast zero-CPU skip when Windows marks the loopback packet silent:
                    // avoids allocating/resampling 48kHz zeros 125 times/sec when no audio plays!
                    if total_samples == 0 || is_silent {
                        let _ = unsafe { stream.capture_client.ReleaseBuffer(num_frames) };
                        if silent_polls == 6 {
                            resampler.reset();
                        }
                        continue;
                    }

                    saw_active_audio = true;
                    let pcm_16k = match stream.sample_kind {
                        SampleKind::F32 => {
                            f32_scratch.clear();
                            let bytes = unsafe {
                                std::slice::from_raw_parts(data_ptr, total_samples * 4)
                            };
                            f32_scratch.reserve(total_samples);
                            for &chunk in bytes.as_chunks::<4>().0 {
                                f32_scratch.push(f32::from_ne_bytes(chunk));
                            }
                            resampler.process_interleaved_f32(&f32_scratch)
                        }
                        SampleKind::I16 => {
                            i16_scratch.clear();
                            let bytes = unsafe {
                                std::slice::from_raw_parts(data_ptr, total_samples * 2)
                            };
                            i16_scratch.reserve(total_samples);
                            for &chunk in bytes.as_chunks::<2>().0 {
                                i16_scratch.push(i16::from_ne_bytes(chunk));
                            }
                            resampler.process_interleaved_i16(&i16_scratch)
                        }
                        SampleKind::I32 => {
                            f32_scratch.clear();
                            let bytes = unsafe {
                                std::slice::from_raw_parts(data_ptr, total_samples * 4)
                            };
                            f32_scratch.reserve(total_samples);
                            const SCALE: f32 = 1.0 / 2_147_483_648.0;
                            for &chunk in bytes.as_chunks::<4>().0 {
                                f32_scratch.push(i32::from_ne_bytes(chunk) as f32 * SCALE);
                            }
                            resampler.process_interleaved_f32(&f32_scratch)
                        }
                    };

                    let _ = unsafe { stream.capture_client.ReleaseBuffer(num_frames) };

                    if !pcm_16k.is_empty() {
                        buffer.push_16k(&pcm_16k);
                    }
                }

                if needs_reopen {
                    break;
                }

                if saw_active_audio {
                    silent_polls = 0;
                } else {
                    silent_polls = silent_polls.saturating_add(1);
                }

                // Periodically detect Windows default render endpoint switches (e.g. speakers -> headset).
                poll_ticks = poll_ticks.wrapping_add(1);
                if poll_ticks.is_multiple_of(ENDPOINT_CHANGE_CHECK_POLLS) {
                    if let Ok((_, cur_id, cur_name)) = get_default_render_device(&enumerator) {
                        if !cur_id.is_empty() && cur_id != stream.endpoint_id {
                            info!(
                                old_endpoint = %stream.endpoint_name,
                                new_endpoint = %cur_name,
                                "Default Windows render endpoint changed; reconnecting loopback AEC reference"
                            );
                            needs_reopen = true;
                            break;
                        }
                    }
                }

                let sleep_dur = if silent_polls >= 10 {
                    LOOPBACK_POLL_IDLE
                } else {
                    LOOPBACK_POLL_ACTIVE
                };
                match stop_rx.recv_timeout(sleep_dur) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }

            drop(stream);
            buffer.clear();

            if !needs_reopen || stop_flag.load(Ordering::Acquire) {
                break;
            }

            match stop_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }

        running_flag.store(false, Ordering::Release);
        buffer.clear();
        if let Ok(mut name_guard) = endpoint_name_out.lock() {
            *name_guard = None;
        }
        debug!("Stopped passive WASAPI loopback reference capture");
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub fn run_loopback_worker(
        buffer: Arc<LoopbackReferenceBuffer>,
        endpoint_name_out: Arc<Mutex<Option<String>>>,
        running_flag: Arc<AtomicBool>,
        ready_tx: &mpsc::Sender<Result<(), VoiceError>>,
        _stop_rx: mpsc::Receiver<()>,
        _stop_flag: Arc<AtomicBool>,
    ) {
        running_flag.store(false, Ordering::Release);
        buffer.clear();
        if let Ok(mut name_guard) = endpoint_name_out.lock() {
            *name_guard = None;
        }
        let _ = ready_tx.send(Err(VoiceError::DeviceUnavailable(
            "WASAPI loopback capture is only available on Windows".into(),
        )));
    }
}

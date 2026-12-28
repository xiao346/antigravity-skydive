//! Pure-Rust adaptive Energy + Zero-Crossing Rate (ZCR) Voice Activity Detector
//! with speaker-echo suppression gate for Hands-Free barge-in on Windows laptops.
//!
//! Zero 500MB model downloads and zero C++ ONNX native linker friction!
//! Optional `sherpa-onnx` / Silero neural VAD can still override this via
//! [`crate::extension::OfflineVadHook`].

use crate::dsp::{
    compute_crest_factor_i16, compute_pitch_periodicity_16k, compute_rms_i16,
    compute_voice_band_stats_16k, compute_zcr_i16, FRAME_SAMPLES_16K_20MS,
};
use std::collections::VecDeque;

/// Tuning parameters for [`AdaptiveVad`].
#[derive(Debug, Clone)]
pub struct VadConfig {
    /// Expected sample rate (16000 Hz).
    pub sample_rate: u32,
    /// Frame duration in ms (default 20ms -> 320 samples @ 16kHz).
    pub frame_ms: u32,
    /// Minimum RMS floor required for human speech (filters quiet laptop fans).
    pub min_speech_rms: f32,
    /// Speech threshold multiplier relative to the running ambient noise floor.
    pub noise_multiplier: f32,
    /// Minimum zero-crossing rate for voiced speech (filters DC thumps).
    pub zcr_min: f32,
    /// Maximum zero-crossing rate for voiced speech (filters white-noise hiss/clicks).
    pub zcr_max: f32,
    /// Consecutive voiced frames needed to confirm speech onset in quiet state.
    pub speech_start_frames: usize,
    /// Consecutive quiet frames needed to finish a longer/multi-clause utterance without clipping.
    pub speech_end_silence_frames: usize,
    /// Faster trailing silence frame count used for short single-phrase utterances (<=900ms speech,
    /// e.g. `"sky"`, `"暂停"`, `"打开浏览器"`), cutting ~120ms off wake & command latency.
    pub speech_end_silence_frames_short: usize,
    /// Maximum waveform crest factor (`peak / rms`) allowed for onset speech frames
    /// (rejects sharp impulsive keyboard clicks, mouse clicks, and desk taps).
    pub max_onset_crest_factor: f32,
    /// Minimum normalized pitch autocorrelation (`0.0..=1.0`) required on quiet-room onset frames
    /// to distinguish periodic human vowels from aperiodic keystrokes, clicks, and rustles.
    pub min_onset_periodicity: f32,
    /// Minimum 300–3400 Hz voice-band energy ratio required on quiet-room onset frames.
    pub min_onset_voice_band_ratio: f32,
    /// Pre-roll ring buffer length (frames prepended on speech onset so first syllable isn't lost).
    pub pre_roll_frames: usize,
    /// Hard utterance duration cap in milliseconds to bound memory usage.
    pub max_utterance_ms: u32,
    /// Multiplier applied to speech onset threshold while AI TTS playback is active.
    pub echo_gate_multiplier: f32,
    /// Fraction of live speaker playback RMS added to required mic RMS during TTS playback.
    pub echo_playback_coupling: f32,
    /// Consecutive strong voiced frames required to confirm user barge-in over active TTS.
    pub echo_barge_in_frames: usize,
    /// Acoustic room reverb tail (ms) after playback stops where echo gate stays active.
    pub echo_tail_ms: u32,
    /// Minimum system speaker render peak (`0.0..=1.0`) above which music/video anti-bleed
    /// protection engages in Hands-Free VAD mode.
    pub system_playback_threshold: f32,
    /// Fraction of live system speaker render peak added to required mic RMS when music/video
    /// is playing through the laptop speakers.
    pub system_playback_coupling: f32,
    /// Consecutive voice-band frames required to trigger Hands-Free speech while speakers play.
    pub system_playback_start_frames: usize,
    /// Minimum 300–3000 Hz voice-band energy ratio (`0.0..=1.0`) required while system speakers
    /// are playing loudly (rejects music bass, drums, cymbals, and broadband noise).
    pub system_voice_band_min_ratio: f32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            sample_rate: 16_000,
            frame_ms: 20,
            min_speech_rms: 0.0075,
            noise_multiplier: 2.35,
            zcr_min: 0.012,
            zcr_max: 0.48,
            speech_start_frames: 4,             // 80ms continuous voiced vowel (rejects 15-45ms clicks/keys)
            speech_end_silence_frames: 17,      // 340ms crisp endpoint for normal multi-clause sentences
            speech_end_silence_frames_short: 13, // 260ms ultra-snappy endpoint for short commands & "sky"
            max_onset_crest_factor: 5.0,        // keystrokes/clicks spike 5.5-13.0; vowels sit 1.7-4.3
            min_onset_periodicity: 0.38,        // human vowels score 0.48-0.95; clicks/rustles 0.08-0.30
            min_onset_voice_band_ratio: 0.28,   // focuses onset on 300-3400 Hz vocal formants
            pre_roll_frames: 20,                // 400ms (guarantees unvoiced "s"+"k" onset is never lost)
            max_utterance_ms: 30_000,
            echo_gate_multiplier: 3.2,
            echo_playback_coupling: 0.45,
            echo_barge_in_frames: 5, // 100ms
            echo_tail_ms: 180,
            system_playback_threshold: 0.08,
            system_playback_coupling: 0.050,
            system_playback_start_frames: 4, // 80ms
            system_voice_band_min_ratio: 0.34,
        }
    }
}

/// Real-time speaker playback context supplied to the echo-suppression gate.
#[derive(Debug, Clone, Copy, Default)]
pub struct EchoContext {
    /// Whether AI TTS / PCM playback is currently playing through speakers.
    pub tts_playing: bool,
    /// Live normalized RMS (`0.0..=1.0`) of Skydive's own outgoing TTS/PCM speaker audio.
    pub playback_rms: f32,
    /// Milliseconds elapsed since Skydive's own speaker playback most recently stopped.
    pub ms_since_playback_end: u32,
    /// Live normalized peak/RMS (`0.0..=1.0`) of OS default render speaker output
    /// (e.g. QQMusic, Douyin, YouTube, browser videos) from WASAPI loopback / meter telemetry.
    pub system_playback_rms: f32,
    /// `true` when the Acoustic Echo Canceller classifies the current frame as dominated by
    /// speaker playback echo rather than uncorrelated near-end human speech.
    pub echo_dominated: bool,
}

impl EchoContext {
    pub fn echo_gate_active(&self, echo_tail_ms: u32) -> bool {
        self.tts_playing || self.ms_since_playback_end < echo_tail_ms
    }

    pub fn system_audio_active(&self, min_level: f32) -> bool {
        self.system_playback_rms >= min_level
    }
}

/// Output transition produced by [`AdaptiveVad::process_frame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VadDecision {
    /// Ambient silence (or speaker echo suppressed by the echo gate).
    Silence,
    /// Speech onset confirmed; includes buffered pre-roll samples and whether this interrupted TTS.
    SpeechStarted {
        pre_roll: Vec<i16>,
        barge_in: bool,
    },
    /// Ongoing utterance continues.
    SpeechContinue,
    /// Utterance finished (trailing silence reached or max duration hit).
    SpeechEnded,
}

/// Frame-by-frame adaptive energy + voice-band + pitch-periodicity + crest-factor VAD
/// with speaker echo-suppression gate and keyboard/click activity protection.
#[derive(Debug, Clone)]
pub struct AdaptiveVad {
    cfg: VadConfig,
    noise_floor_rms: f32,
    vb_noise_floor_rms: f32,
    in_speech: bool,
    voiced_streak: usize,
    silence_streak: usize,
    utterance_frames: usize,
    utterance_voiced_frames: usize,
    pre_roll: VecDeque<Vec<i16>>,
}

impl AdaptiveVad {
    pub fn new(cfg: VadConfig) -> Self {
        let cap = cfg.pre_roll_frames.max(1);
        Self {
            cfg,
            noise_floor_rms: 0.0025,
            vb_noise_floor_rms: 0.0012,
            in_speech: false,
            voiced_streak: 0,
            silence_streak: 0,
            utterance_frames: 0,
            utterance_voiced_frames: 0,
            pre_roll: VecDeque::with_capacity(cap),
        }
    }

    pub fn config(&self) -> &VadConfig {
        &self.cfg
    }

    pub fn noise_floor_rms(&self) -> f32 {
        self.noise_floor_rms
    }

    pub fn voice_band_noise_floor_rms(&self) -> f32 {
        self.vb_noise_floor_rms
    }

    pub fn is_in_speech(&self) -> bool {
        self.in_speech
    }

    /// Number of genuinely voiced speech frames detected in the current (or just-finished) utterance.
    pub fn utterance_voiced_frames(&self) -> usize {
        self.utterance_voiced_frames
    }

    /// Computes the active RMS threshold given the current ambient noise floor and echo context.
    pub fn effective_threshold(&self, echo: EchoContext) -> f32 {
        let base = self
            .cfg
            .min_speech_rms
            .max(self.noise_floor_rms * self.cfg.noise_multiplier);

        if echo.echo_gate_active(self.cfg.echo_tail_ms) {
            let tts_rms = echo.playback_rms.clamp(0.0, 1.0);
            let sys = echo.system_playback_rms.clamp(0.0, 1.0);
            let scaled = base * self.cfg.echo_gate_multiplier;
            let coupling =
                tts_rms * self.cfg.echo_playback_coupling + sys * self.cfg.system_playback_coupling;
            (scaled + coupling).min(0.85)
        } else if echo.system_audio_active(self.cfg.system_playback_threshold) {
            let sys = echo.system_playback_rms.clamp(0.0, 1.0);
            (base * 1.15 + sys * self.cfg.system_playback_coupling).min(0.075)
        } else {
            base
        }
    }

    /// Resets transient speech tracking while keeping learned ambient noise floor.
    pub fn reset_utterance(&mut self) {
        self.in_speech = false;
        self.voiced_streak = 0;
        self.silence_streak = 0;
        self.utterance_frames = 0;
        self.utterance_voiced_frames = 0;
        self.pre_roll.clear();
    }

    /// Processes a single 16kHz mono PCM frame (typically 320 samples / 20ms).
    pub fn process_frame(&mut self, frame: &[i16], echo: EchoContext) -> VadDecision {
        self.process_frame_with_input_guard(frame, echo, false)
    }

    /// Processes a single 16kHz mono PCM frame with optional hardware keyboard/mouse click guard.
    ///
    /// When `recent_input_activity` is `true` (physical key press or mouse click within ~180ms),
    /// onset detection tightens energy, crest-factor, and harmonic periodicity requirements so
    /// typing/clicking never triggers false recognition while clear near-end speech still passes.
    pub fn process_frame_with_input_guard(
        &mut self,
        frame: &[i16],
        echo: EchoContext,
        recent_input_activity: bool,
    ) -> VadDecision {
        if frame.is_empty() {
            return VadDecision::Silence;
        }

        let rms = compute_rms_i16(frame);
        let zcr = compute_zcr_i16(frame);
        let (vb_rms, vb_ratio) = compute_voice_band_stats_16k(frame);
        let echo_active = echo.echo_gate_active(self.cfg.echo_tail_ms);
        let system_active =
            !echo_active && echo.system_audio_active(self.cfg.system_playback_threshold);
        let base_threshold = self.effective_threshold(echo);
        let base_vb_threshold = (self.cfg.min_speech_rms * 0.68)
            .max(self.vb_noise_floor_rms * 2.55);

        let zcr_speech_like = if system_active {
            zcr >= self.cfg.zcr_min.max(0.015) && zcr <= 0.35
        } else {
            zcr >= self.cfg.zcr_min && zcr <= self.cfg.zcr_max
        };

        if !self.in_speech {
            // When the Acoustic Echo Canceller confirms this frame is speaker playback echo,
            // refuse to trigger speech onset AND protect both `pre_roll` and `noise_floor_rms`
            // from being polluted by speaker audio!
            if echo.echo_dominated {
                self.voiced_streak = 0;
                self.pre_roll.clear();
                return VadDecision::Silence;
            }

            // Update pre-roll ring buffer before checking speech onset (reusing allocation when full).
            let cap = self.cfg.pre_roll_frames.max(1);
            if self.pre_roll.len() >= cap {
                if let Some(mut recycled) = self.pre_roll.pop_front() {
                    recycled.clear();
                    recycled.extend_from_slice(frame);
                    self.pre_roll.push_back(recycled);
                }
            } else {
                self.pre_roll.push_back(frame.to_vec());
            }

            // Tighten acoustic proof during active typing/clicking (~180ms hardware window).
            let onset_threshold = if recent_input_activity && !echo_active {
                (base_threshold * 1.85).max(0.018)
            } else {
                base_threshold
            };
            let onset_vb_threshold = if recent_input_activity && !echo_active {
                (base_vb_threshold * 1.85).max(0.013)
            } else {
                base_vb_threshold
            };
            let min_vb_ratio = if system_active || echo_active {
                self.cfg.system_voice_band_min_ratio
            } else if recent_input_activity {
                self.cfg.min_onset_voice_band_ratio.max(0.36)
            } else {
                self.cfg.min_onset_voice_band_ratio
            };

            let energy_candidate = if system_active || echo_active {
                rms >= onset_threshold && zcr_speech_like && vb_ratio >= min_vb_ratio
            } else {
                zcr_speech_like
                    && vb_ratio >= min_vb_ratio
                    && (vb_rms >= onset_vb_threshold || rms >= onset_threshold)
            };

            // Only pay the ~10us crest-factor + pitch-periodicity computation on energy candidates!
            let frame_voiced = if energy_candidate {
                let crest = compute_crest_factor_i16(frame);
                let periodicity = compute_pitch_periodicity_16k(frame);
                let max_crest = if recent_input_activity {
                    self.cfg.max_onset_crest_factor.min(4.3)
                } else {
                    self.cfg.max_onset_crest_factor
                };
                let min_periodicity = if recent_input_activity {
                    self.cfg.min_onset_periodicity.max(0.52)
                } else {
                    self.cfg.min_onset_periodicity
                };
                crest <= max_crest && periodicity >= min_periodicity
            } else {
                false
            };

            if frame_voiced {
                self.voiced_streak += 1;
                let mut required = if echo_active {
                    self.cfg.echo_barge_in_frames.max(1)
                } else if system_active {
                    self.cfg.system_playback_start_frames.max(1)
                } else {
                    self.cfg.speech_start_frames.max(1)
                };
                if recent_input_activity && !echo_active {
                    required = (required + 1).max(5);
                }

                if self.voiced_streak >= required {
                    self.in_speech = true;
                    self.utterance_voiced_frames = self.voiced_streak;
                    self.voiced_streak = 0;
                    self.silence_streak = 0;
                    self.utterance_frames = self.pre_roll.len();

                    // Drain pre-roll frames (excluding the current frame, which caller appends
                    // cleanly or includes via returned pre_roll - we return everything BEFORE
                    // current frame so caller doesn't duplicate current frame!).
                    let mut pre_roll_samples = Vec::with_capacity(
                        self.pre_roll.len().saturating_sub(1) * FRAME_SAMPLES_16K_20MS,
                    );
                    let prior_count = self.pre_roll.len().saturating_sub(1);
                    for f in self.pre_roll.drain(..prior_count) {
                        pre_roll_samples.extend_from_slice(&f);
                    }
                    self.pre_roll.clear();

                    return VadDecision::SpeechStarted {
                        pre_roll: pre_roll_samples,
                        barge_in: echo.tts_playing,
                    };
                }
            } else {
                self.voiced_streak = 0;
                // Only adapt ambient noise floor when speakers & keyboard/mouse are quiet so
                // keystrokes, TTS, or music bleed never distort the learned room floor.
                if !echo_active && !system_active && !recent_input_activity {
                    if rms < base_threshold * 1.15 {
                        self.noise_floor_rms =
                            (self.noise_floor_rms * 0.95 + rms * 0.05).clamp(0.0005, 0.05);
                    }
                    if vb_rms < base_vb_threshold * 1.15 {
                        self.vb_noise_floor_rms =
                            (self.vb_noise_floor_rms * 0.95 + vb_rms * 0.05).clamp(0.0003, 0.025);
                    }
                }
            }

            VadDecision::Silence
        } else {
            self.utterance_frames += 1;

            // Gentle hysteresis while already inside speech so soft word endings aren't clipped
            // even while background music/video is playing through laptop speakers.
            let base_keep = self
                .cfg
                .min_speech_rms
                .max(self.noise_floor_rms * self.cfg.noise_multiplier);
            let keep_threshold = if system_active {
                (base_keep * 0.85
                    + echo.system_playback_rms.clamp(0.0, 1.0)
                        * (self.cfg.system_playback_coupling * 0.65))
                    .min(0.055)
            } else {
                base_keep * 0.68
            };
            let energy_still_voiced = if system_active || echo_active {
                rms >= keep_threshold
            } else {
                let has_vocal_or_sibilant = vb_ratio >= 0.22 || (zcr >= 0.28 && vb_rms >= base_vb_threshold * 0.85);
                vb_rms >= base_vb_threshold * 0.72 || (rms >= keep_threshold && has_vocal_or_sibilant)
            };
            let mut still_voiced = !echo.echo_dominated
                && energy_still_voiced
                && (zcr_speech_like || rms >= keep_threshold * 1.8);

            // Guard against keystrokes/mouse clicks immediately after speech stalling end-of-speech!
            if still_voiced && recent_input_activity {
                let crest = compute_crest_factor_i16(frame);
                let periodicity = compute_pitch_periodicity_16k(frame);
                if crest > 4.6 || periodicity < 0.42 {
                    still_voiced = false;
                }
            }

            if still_voiced {
                self.silence_streak = 0;
                self.utterance_voiced_frames += 1;
            } else {
                self.silence_streak += 1;
            }

            // Adaptive end-of-speech pause: snappy 300ms for short single commands / wake words
            // (<= 900ms actual voiced speech) and generous 420ms for longer natural sentences.
            let end_silence_frames = if self.utterance_voiced_frames <= 45 {
                self.cfg
                    .speech_end_silence_frames_short
                    .min(self.cfg.speech_end_silence_frames)
                    .max(1)
            } else {
                self.cfg.speech_end_silence_frames.max(1)
            };

            let max_frames = (self.cfg.max_utterance_ms / self.cfg.frame_ms.max(1)).max(1) as usize;
            if self.silence_streak >= end_silence_frames || self.utterance_frames >= max_frames {
                let voiced_snapshot = self.utterance_voiced_frames;
                self.reset_utterance();
                self.utterance_voiced_frames = voiced_snapshot;
                VadDecision::SpeechEnded
            } else {
                VadDecision::SpeechContinue
            }
        }
    }
}

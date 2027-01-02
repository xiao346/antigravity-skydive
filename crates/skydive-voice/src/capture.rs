//! Real Windows microphone capture (`cpal` primary with automatic self-healing reconnect +
//! optional opt-in WASAPI `AudioCategory_Communications`) and clean 20ms framing pipeline.
//!
//! Features:
//! - Smart microphone selection that trusts Windows OS default input whenever it is not an
//!   explicit system loopback/stereo-mix trap (`立体声混音`, `Stereo Mix`, `What U Hear`,
//!   `CABLE Output`, `VoiceMeeter Output`) while protecting modern virtual-processed headsets
//!   and microphones (`HyperX Virtual Surround Sound`, `NVIDIA Broadcast`, `SteelSeries Sonar`,
//!   `Krisp`, etc.) and deprioritizing passive/often-unplugged ports (`Line In`, `S/PDIF`).
//! - Zero-overhead hot-follow of Windows default capture endpoint changes plus non-blocking
//!   runtime preferred-device switching without touching the real-time audio callback.
//! - Rock-solid `cpal` default capture backend with automatic self-healing reconnect on stream
//!   errors or audio stalls so microphone capture NEVER silently dies.
//! - Transparent single-stage 80 Hz 2nd-order Butterworth high-pass filter (`BiquadHighPass`)
//!   that eliminates fan/AC rumble and desk thumps with ZERO distortion to human vowels,
//!   followed by gentle AGC + soft-knee peak limiting (`normalize_speech_pcm16`, applied ONCE
//!   when encoding finalized WAV utterances).
//! - Automatic Windows system audio ducking (`SystemAudioDucker`) during Push-to-Talk,
//!   click-to-talk, AND Hands-Free VAD speech onset with smooth ~100ms restoration on finish /
//!   stop / mode switch / RAII Drop.
//! - Always-warm 280ms circular pre-roll ring buffer in Push-to-Talk mode so the very first
//!   syllable is NEVER clipped even when Alt hold detection or UI clicks introduce slight delay.
//! - Adaptive click-to-talk (`toggle_ptt`) trailing-silence auto-stop (~1.4s) driven by the
//!   pre-session & rolling noise floor + voice-band quality check so ambient noise never traps
//!   the mic in infinite recording.

use crate::aec::{AcousticEchoCanceller, LoopbackReferenceBuffer};
use crate::dsp::{
    compute_rms_i16, compute_voice_band_ratio_16k, compute_zcr_i16, encode_wav_pcm16,
    pcm16_signal_peaks, prepare_utterance_for_asr, trim_silence_pcm16, AmplitudeMeter,
    BiquadHighPass, CascadedHighPass, LinearResampler, AUDIBLE_MIN_FRAME_RMS,
    AUDIBLE_MIN_PEAK_ABS, FRAME_SAMPLES_16K_20MS, TARGET_CAPTURE_SAMPLE_RATE,
};
use crate::ducking::SystemAudioDucker;
use crate::extension::SpeechExtensionHooks;
use crate::playback::{AudioPlayer, PlaybackTelemetry};
use crate::vad::{AdaptiveVad, EchoContext, VadConfig, VadDecision};
use crate::{VoiceError, VoiceEvent};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use skydive_protocol::{now_ms, VoiceTriggerMode};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

/// Default pre-roll ring buffer length (ms) kept warm during Push-to-Talk idle.
pub const DEFAULT_PTT_PRE_ROLL_MS: u32 = 280;

/// Default trailing silence auto-stop timeout (ms) when listening is triggered via UI mic click.
pub const DEFAULT_PTT_CLICK_SILENCE_STOP_MS: u32 = 1400;

/// Minimum adaptive RMS floor for click-to-talk speech activity detection.
const MIN_CLICK_SPEECH_RMS: f32 = 0.011;

/// Rolling noise floor multiplier for adaptive click-to-talk speech activity detection.
const CLICK_NOISE_FLOOR_MULTIPLIER: f32 = 2.0;

/// Minimum 300–3000 Hz voice-band energy ratio required for click-to-talk speech continuation.
const CLICK_VOICE_BAND_MIN_RATIO: f32 = 0.28;

/// Maximum silence/callback stall duration before `cpal` capture triggers a self-healing reconnect.
const CPAL_STREAM_STALL_TIMEOUT_MS: u64 = 4_000;

/// Monitor loop tick interval for checking Windows default capture endpoint ID changes when
/// auto-following (`16 * 120ms ≈ 1.92s`, <0.1ms per check with zero device enumeration when unchanged).
const DEFAULT_ENDPOINT_CHECK_TICKS: u32 = 16;

/// Duration (ms) after a physical keystroke or mouse click during which Hands-Free VAD arms
/// stricter anti-keystroke acoustic verification.
const PHYSICAL_INPUT_GUARD_WINDOW_MS: u64 = 180;

/// Configuration knobs for the capture & framing pipeline.
#[derive(Debug, Clone)]
pub struct CaptureConfig {
    /// VAD configuration used in [`VoiceTriggerMode::HandsFreeVad`].
    pub vad: VadConfig,
    /// Automatically cut off AI TTS playback when the user presses Alt/F2 or clicks mic to talk.
    pub stop_tts_on_ptt: bool,
    /// Minimum utterance duration in ms for Push-to-Talk to emit `UtteranceWav`.
    pub min_ptt_utterance_ms: u32,
    /// Maximum utterance duration in ms for Push-to-Talk to bound memory usage.
    pub max_ptt_utterance_ms: u32,
    /// Circular pre-roll buffer kept warm while PTT is idle (ms, default 280ms).
    pub ptt_pre_roll_ms: u32,
    /// Trailing silence auto-stop duration (ms) for click-to-talk `toggle_ptt()` sessions (default 1400ms).
    pub ptt_click_silence_stop_ms: u32,
    /// Silence trimming threshold RMS for finalized WAV utterances.
    pub trim_threshold_rms: f32,
    /// Padding preserved on each side of trimmed speech (ms).
    pub trim_pad_ms: u32,
    /// Preferred input device name substring (`None` = smart physical mic selection).
    pub preferred_input_device: Option<String>,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            vad: VadConfig::default(),
            stop_tts_on_ptt: true,
            min_ptt_utterance_ms: 60,
            max_ptt_utterance_ms: 30_000,
            ptt_pre_roll_ms: DEFAULT_PTT_PRE_ROLL_MS,
            ptt_click_silence_stop_ms: DEFAULT_PTT_CLICK_SILENCE_STOP_MS,
            trim_threshold_rms: 0.0038,
            trim_pad_ms: 100,
            preferred_input_device: None,
        }
    }
}

/// Deterministic 16kHz frame processor shared by live WASAPI / `cpal` capture AND unit tests.
pub(crate) struct CaptureProcessor {
    cfg: CaptureConfig,
    trigger_mode: VoiceTriggerMode,
    ptt_active: bool,
    ptt_recording: bool,
    ptt_auto_stop_on_silence: bool,
    ptt_voiced_frames_seen: usize,
    ptt_saw_speech: bool,
    ptt_silence_frames: usize,
    ptt_session_noise_floor: f32,
    ptt_rolling_noise_floor: f32,
    ptt_peak_speech_rms: f32,
    ambient_noise_floor: f32,
    ptt_pre_roll_frames: usize,
    ptt_pre_roll: VecDeque<Vec<i16>>,
    ptt_active_flag: Arc<AtomicBool>,
    mic_muted: Arc<AtomicBool>,
    vad_recording: bool,
    vad: AdaptiveVad,
    /// Transparent 80 Hz 2nd-order HPF for ASR audio (preserves male voice fundamentals 90–140 Hz!).
    asr_high_pass: BiquadHighPass,
    /// Steep 130 Hz 4th-order HPF dedicated to Hands-Free VAD & orb meter (crushes 60–110 Hz laptop fan!).
    vad_high_pass: CascadedHighPass,
    loopback_high_pass: CascadedHighPass,
    aec: AcousticEchoCanceller,
    loopback_buffer: Arc<LoopbackReferenceBuffer>,
    meter: AmplitudeMeter,
    pending_16k: Vec<i16>,
    pending_loopback_16k: Vec<i16>,
    asr_frame_scratch: Vec<i16>,
    frame_scratch: Vec<i16>,
    loopback_scratch: Vec<i16>,
    /// Separate pre-roll buffer holding clean 80Hz-HPF audio for ASR (synced 1:1 with VAD pre-roll).
    asr_pre_roll: VecDeque<Vec<i16>>,
    utterance_buf: Vec<i16>,
    events: broadcast::Sender<VoiceEvent>,
    telemetry: Arc<PlaybackTelemetry>,
    extensions: Arc<Mutex<SpeechExtensionHooks>>,
    ducker: Arc<SystemAudioDucker>,
    input_activity_probe: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
    synthetic_input_activity_ms: Arc<AtomicU64>,
    on_barge_in: Arc<dyn Fn() + Send + Sync>,
}

impl CaptureProcessor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: CaptureConfig,
        trigger_mode: VoiceTriggerMode,
        events: broadcast::Sender<VoiceEvent>,
        telemetry: Arc<PlaybackTelemetry>,
        extensions: Arc<Mutex<SpeechExtensionHooks>>,
        ptt_active_flag: Arc<AtomicBool>,
        mic_muted: Arc<AtomicBool>,
        ducker: Arc<SystemAudioDucker>,
        loopback_buffer: Arc<LoopbackReferenceBuffer>,
        on_barge_in: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let vad = AdaptiveVad::new(cfg.vad.clone());
        let ptt_pre_roll_frames = (cfg.ptt_pre_roll_ms / 20).max(1) as usize;
        let vad_pre_roll_cap = cfg.vad.pre_roll_frames.max(1);
        Self {
            cfg,
            trigger_mode,
            ptt_active: false,
            ptt_recording: false,
            ptt_auto_stop_on_silence: false,
            ptt_voiced_frames_seen: 0,
            ptt_saw_speech: false,
            ptt_silence_frames: 0,
            ptt_session_noise_floor: 0.003,
            ptt_rolling_noise_floor: 0.003,
            ptt_peak_speech_rms: 0.0,
            ambient_noise_floor: 0.003,
            ptt_pre_roll_frames,
            ptt_pre_roll: VecDeque::with_capacity(ptt_pre_roll_frames),
            ptt_active_flag,
            mic_muted,
            vad_recording: false,
            vad,
            asr_high_pass: BiquadHighPass::voice_80hz(),
            vad_high_pass: CascadedHighPass::voice_130hz(),
            loopback_high_pass: CascadedHighPass::voice_130hz(),
            aec: AcousticEchoCanceller::with_default_config(),
            loopback_buffer,
            meter: AmplitudeMeter::new(),
            pending_16k: Vec::with_capacity(FRAME_SAMPLES_16K_20MS * 2),
            pending_loopback_16k: Vec::with_capacity(FRAME_SAMPLES_16K_20MS * 2),
            asr_frame_scratch: Vec::with_capacity(FRAME_SAMPLES_16K_20MS),
            frame_scratch: Vec::with_capacity(FRAME_SAMPLES_16K_20MS),
            loopback_scratch: Vec::with_capacity(FRAME_SAMPLES_16K_20MS),
            asr_pre_roll: VecDeque::with_capacity(vad_pre_roll_cap),
            utterance_buf: Vec::with_capacity(TARGET_CAPTURE_SAMPLE_RATE as usize * 4),
            events,
            telemetry,
            extensions,
            ducker,
            input_activity_probe: None,
            synthetic_input_activity_ms: Arc::new(AtomicU64::new(0)),
            on_barge_in,
        }
    }

    pub fn set_input_activity_probe(&mut self, probe: Arc<dyn Fn() -> u64 + Send + Sync>) {
        self.input_activity_probe = Some(probe);
    }

    pub fn notify_physical_input_activity_ms(&self, ts_ms: u64) {
        self.synthetic_input_activity_ms
            .store(ts_ms, Ordering::Relaxed);
    }

    fn is_recent_physical_input(&self) -> bool {
        let probe_ts = self
            .input_activity_probe
            .as_ref()
            .map(|p| p())
            .unwrap_or(0);
        let synth_ts = self.synthetic_input_activity_ms.load(Ordering::Relaxed);
        let latest = probe_ts.max(synth_ts);
        if latest == 0 {
            return false;
        }
        now_ms().saturating_sub(latest) <= PHYSICAL_INPUT_GUARD_WINDOW_MS
    }

    pub fn reset_aec(&mut self) {
        self.aec.reset();
        self.loopback_high_pass.reset();
        self.pending_loopback_16k.clear();
        self.loopback_buffer.clear();
    }

    pub fn set_muted(&mut self, muted: bool) -> bool {
        self.mic_muted.store(muted, Ordering::Release);
        if muted {
            // If a Hands-Free VAD or click-to-talk PTT utterance was mid-capture when the user
            // clicked Mute, cleanly abort/discard it WITHOUT emitting SpeechEnded or UtteranceWav,
            // restore any ducked system audio, and emit calm 0.0 level so the orb stops jittering.
            let mut aborted_recording = false;
            if self.vad_recording {
                self.vad_recording = false;
                aborted_recording = true;
            }
            if self.ptt_recording || self.ptt_active {
                self.ptt_active = false;
                self.ptt_recording = false;
                self.ptt_auto_stop_on_silence = false;
                self.ptt_voiced_frames_seen = 0;
                self.ptt_saw_speech = false;
                self.ptt_silence_frames = 0;
                self.ptt_peak_speech_rms = 0.0;
                self.ptt_active_flag.store(false, Ordering::Release);
                self.ptt_pre_roll.clear();
                aborted_recording = true;
            }
            if aborted_recording {
                self.utterance_buf.clear();
                self.ducker.restore_async();
            }
            self.vad.reset_utterance();
            self.asr_pre_roll.clear();
            self.pending_16k.clear();
            self.pending_loopback_16k.clear();
            self.loopback_buffer.clear();
            self.meter.reset();
            let _ = self.events.send(VoiceEvent::Amplitude(0.0));
        }
        muted
    }

    pub fn set_trigger_mode(&mut self, mode: VoiceTriggerMode) {
        if mode == VoiceTriggerMode::PushToTalkRightAlt {
            // Automatically clear temporary mute so Push-to-Talk is never silently muted.
            self.mic_muted.store(false, Ordering::Release);
        }
        if self.trigger_mode == mode {
            return;
        }
        // Cleanly close any half-open recording when switching modes and restore ducked audio.
        if self.ptt_recording {
            self.finish_ptt_utterance();
        }
        if self.vad_recording {
            self.finish_vad_utterance();
        }
        self.ducker.restore_async();
        self.ptt_pre_roll.clear();
        self.asr_pre_roll.clear();
        self.vad.reset_utterance();
        self.reset_aec();
        self.meter.reset();
        self.trigger_mode = mode;
        let _ = self.events.send(VoiceEvent::Amplitude(0.0));
    }

    /// Sets Push-to-Talk hold state (e.g., from Alt / F2 keyboard hook).
    /// Hold-to-talk never auto-stops on silence; releasing the key finalizes the utterance.
    pub fn set_ptt_active(&mut self, active: bool) {
        if active {
            if !self.ptt_recording {
                self.start_ptt(false);
            } else {
                // If already recording via click-to-talk and user holds Alt, convert cleanly to hold mode.
                self.ptt_auto_stop_on_silence = false;
            }
        } else if self.ptt_recording {
            self.finish_ptt_utterance();
        } else {
            self.ptt_active = false;
            self.ptt_active_flag.store(false, Ordering::Release);
            self.ducker.restore_async();
        }
    }

    /// Toggles click-to-talk listening state (for the UI microphone button).
    ///
    /// - Clicking once starts listening immediately (seeding the 280ms pre-roll buffer, ducking
    ///   loud system audio) and enables adaptive automatic completion after ~1.4s of trailing
    ///   pause once speech is heard.
    /// - Clicking again immediately finalizes and emits normalized `UtteranceWav`.
    ///
    /// Returns `true` if listening is now active, `false` if listening was stopped.
    pub fn toggle_ptt(&mut self) -> bool {
        if self.ptt_recording {
            self.finish_ptt_utterance();
            false
        } else {
            self.start_ptt(true);
            true
        }
    }

    fn start_ptt(&mut self, auto_stop_on_silence: bool) {
        if self.vad_recording {
            self.vad_recording = false;
            self.vad.reset_utterance();
            self.utterance_buf.clear();
        }

        // Duck loud music/video apps out of the way immediately while user speaks.
        self.ducker.duck_async();

        // Instant push-to-interrupt if AI is currently speaking; also discard any echo in pre-roll.
        if self.cfg.stop_tts_on_ptt && self.telemetry.is_playing.load(Ordering::Acquire) {
            (self.on_barge_in)();
            self.ptt_pre_roll.clear();
            let _ = self.events.send(VoiceEvent::BargeInDetected);
        }

        self.ptt_active = true;
        self.ptt_recording = true;
        self.ptt_auto_stop_on_silence = auto_stop_on_silence;
        self.ptt_voiced_frames_seen = 0;
        self.ptt_saw_speech = false;
        self.ptt_silence_frames = 0;
        let baseline_noise = self
            .ambient_noise_floor
            .max(self.vad.noise_floor_rms())
            .clamp(0.001, 0.08);
        self.ptt_session_noise_floor = baseline_noise;
        self.ptt_rolling_noise_floor = baseline_noise;
        self.ptt_peak_speech_rms = 0.0;
        self.ptt_active_flag.store(true, Ordering::Release);

        self.utterance_buf.clear();
        self.meter.reset();

        // Drain the warm 280ms pre-roll ring buffer so the very first syllable is NEVER clipped.
        let mut pre_roll = Vec::with_capacity(self.ptt_pre_roll.len() * FRAME_SAMPLES_16K_20MS);
        while let Some(f) = self.ptt_pre_roll.pop_front() {
            pre_roll.extend_from_slice(&f);
        }

        let _ = self.events.send(VoiceEvent::SpeechStarted);
        if !pre_roll.is_empty() {
            self.utterance_buf.extend_from_slice(&pre_roll);
            let _ = self.events.send(VoiceEvent::PcmChunk16k(pre_roll));
        }
    }

    /// Feeds raw 16kHz mono `i16` samples into the 20ms frame processor.
    pub fn push_pcm_16k(&mut self, samples: &[i16]) {
        self.pending_16k.extend_from_slice(samples);
        while self.pending_16k.len() >= FRAME_SAMPLES_16K_20MS {
            let frame: Vec<i16> = self.pending_16k.drain(..FRAME_SAMPLES_16K_20MS).collect();
            self.process_frame_20ms(&frame);
        }
    }

    /// Feeds 16kHz mono `i16` samples with an explicit [`EchoContext`] (useful for tests).
    pub fn push_pcm_16k_with_echo(&mut self, samples: &[i16], echo: EchoContext) {
        self.pending_16k.extend_from_slice(samples);
        while self.pending_16k.len() >= FRAME_SAMPLES_16K_20MS {
            let frame: Vec<i16> = self.pending_16k.drain(..FRAME_SAMPLES_16K_20MS).collect();
            self.process_frame_20ms_with_echo_and_loopback(&frame, None, echo);
        }
    }

    /// Feeds aligned 16kHz mono microphone and loopback speaker reference samples directly
    /// into the live capture + AEC + Hands-Free VAD pipeline (for deterministic integration tests).
    pub fn push_pcm_16k_with_loopback(&mut self, mic_samples: &[i16], loopback_samples: &[i16]) {
        self.pending_16k.extend_from_slice(mic_samples);
        self.pending_loopback_16k
            .extend_from_slice(loopback_samples);
        if self.pending_loopback_16k.len() < self.pending_16k.len() {
            self.pending_loopback_16k.resize(self.pending_16k.len(), 0);
        }
        while self.pending_16k.len() >= FRAME_SAMPLES_16K_20MS {
            let frame: Vec<i16> = self.pending_16k.drain(..FRAME_SAMPLES_16K_20MS).collect();
            let lb_frame: Vec<i16> = self
                .pending_loopback_16k
                .drain(..FRAME_SAMPLES_16K_20MS)
                .collect();
            let echo = self.telemetry.echo_context();
            self.process_frame_20ms_with_echo_and_loopback(&frame, Some(&lb_frame), echo);
        }
    }

    fn process_frame_20ms(&mut self, frame: &[i16]) {
        let echo = self.telemetry.echo_context();
        self.process_frame_20ms_with_echo_and_loopback(frame, None, echo);
    }

    fn process_frame_20ms_with_echo_and_loopback(
        &mut self,
        raw_frame: &[i16],
        explicit_loopback: Option<&[i16]>,
        echo: EchoContext,
    ) {
        // One-click temporary mute ("临时闭麦") in Hands-Free mode:
        // discard incoming mic frames immediately BEFORE HPF / AEC / VAD accumulation so zero
        // VAD triggers, zero SpeechStarted/SpeechEnded events, and zero system audio ducking
        // can fire while keeping the underlying cpal stream open and warm (0ms unmute).
        if !self.ptt_recording
            && self.trigger_mode == VoiceTriggerMode::HandsFreeVad
            && self.mic_muted.load(Ordering::Acquire)
        {
            if self.vad_recording {
                self.vad_recording = false;
                self.utterance_buf.clear();
                self.ducker.restore_async();
            }
            self.vad.reset_utterance();
            self.loopback_buffer.clear();
            self.meter.reset();
            let _ = self.events.send(VoiceEvent::Amplitude(0.0));
            return;
        }

        // Dual-path filtering:
        // 1) `asr_frame_scratch`: transparent 80 Hz 2nd-order HPF preserving full male/female
        //    voice bass & Mandarin 3rd-tone contours for maximum neural ASR accuracy.
        // 2) `frame_scratch`: steep 130 Hz 4th-order HPF crushing 60–110 Hz laptop fan resonance
        //    by 16–33 dB for razor-clean Hands-Free VAD & calm orb metering.
        self.asr_frame_scratch.clear();
        self.asr_frame_scratch.extend_from_slice(raw_frame);
        self.asr_high_pass.process_i16_in_place(&mut self.asr_frame_scratch);

        self.frame_scratch.clear();
        self.frame_scratch.extend_from_slice(raw_frame);
        self.vad_high_pass.process_i16_in_place(&mut self.frame_scratch);

        // Explicit PTT / UI-mic session takes priority regardless of background trigger mode.
        if self.ptt_recording {
            let rms = compute_rms_i16(&self.frame_scratch);
            let amp = self.meter.update_rms_above_floor(rms, self.ambient_noise_floor);
            let _ = self.events.send(VoiceEvent::Amplitude(amp));
            let _ = self
                .events
                .send(VoiceEvent::PcmChunk16k(self.asr_frame_scratch.clone()));

            let max_samples =
                (TARGET_CAPTURE_SAMPLE_RATE as usize * self.cfg.max_ptt_utterance_ms as usize)
                    / 1000;
            if self.utterance_buf.len() < max_samples {
                self.utterance_buf.extend_from_slice(&self.asr_frame_scratch);
            } else {
                self.finish_ptt_utterance();
                return;
            }

            if self.ptt_auto_stop_on_silence {
                let frame_copy = self.frame_scratch.clone();
                self.update_click_to_talk_auto_stop(&frame_copy);
            }
            return;
        }

        match self.trigger_mode {
            VoiceTriggerMode::PushToTalkRightAlt => {
                // Keep ambient noise floor calibrated during PTT idle (when speakers are quiet)
                // so click-to-talk knows the exact room floor from frame 1.
                if echo.echo_gate_active(self.cfg.vad.echo_tail_ms) {
                    // Never allow active AI TTS playback bleed into the user's PTT pre-roll.
                    self.ptt_pre_roll.clear();
                } else {
                    let rms = compute_rms_i16(&self.frame_scratch);
                    // Only absorb plausible ambient room noise (< 0.08) so pre-roll speech
                    // right before pressing Alt doesn't inflate the noise floor.
                    if rms < 0.08 {
                        let alpha = if rms < self.ambient_noise_floor {
                            0.18
                        } else {
                            0.06
                        };
                        self.ambient_noise_floor =
                            (self.ambient_noise_floor * (1.0 - alpha) + rms * alpha)
                                .clamp(0.0005, 0.05);
                    }

                    if self.ptt_pre_roll.len() >= self.ptt_pre_roll_frames {
                        if let Some(mut recycled) = self.ptt_pre_roll.pop_front() {
                            recycled.clear();
                            recycled.extend_from_slice(&self.asr_frame_scratch);
                            self.ptt_pre_roll.push_back(recycled);
                        }
                    } else {
                        self.ptt_pre_roll.push_back(self.asr_frame_scratch.clone());
                    }
                }
            }
            VoiceTriggerMode::HandsFreeVad => {
                // Feed the 130Hz 4th-order HPF mic frame + matched WASAPI loopback reference
                // through the delay-aligned 128-tap NLMS Acoustic Echo Canceller (zero-alloc
                // fast bypass when speakers are quiet!).
                let frame_len = self.frame_scratch.len();
                self.loopback_scratch.resize(frame_len, 0);
                let loopback_has_audio = match explicit_loopback {
                    Some(slice) => {
                        let copy_n = slice.len().min(frame_len);
                        self.loopback_scratch[..copy_n].copy_from_slice(&slice[..copy_n]);
                        self.loopback_scratch[copy_n..].fill(0);
                        slice.iter().any(|&s| s != 0)
                    }
                    None => self.loopback_buffer.pop_frame_16k_into(&mut self.loopback_scratch),
                };
                if loopback_has_audio {
                    self.loopback_high_pass
                        .process_i16_in_place(&mut self.loopback_scratch);
                } else {
                    self.loopback_high_pass.reset();
                }

                let aec_res = self
                    .aec
                    .process_frame(&self.frame_scratch, &self.loopback_scratch);
                let frame = aec_res.cleaned_pcm.as_slice();
                // Use full-bodied 80Hz-HPF audio for ASR when speakers are quiet (preserving male
                // voice bass & Mandarin tones!), and AEC-cleaned audio when speakers are active!
                let use_aec_for_asr = loopback_has_audio && aec_res.loopback_rms >= 0.004;

                let mut echo = echo;
                echo.system_playback_rms = echo.system_playback_rms.max(aec_res.loopback_rms);
                echo.echo_dominated = echo.echo_dominated || aec_res.echo_dominated;

                if !self.vad_recording {
                    if echo.echo_dominated {
                        self.asr_pre_roll.clear();
                    } else {
                        let asr_slice: &[i16] = if use_aec_for_asr {
                            frame
                        } else {
                            self.asr_frame_scratch.as_slice()
                        };
                        let cap = self.cfg.vad.pre_roll_frames.max(1);
                        if self.asr_pre_roll.len() >= cap {
                            if let Some(mut recycled) = self.asr_pre_roll.pop_front() {
                                recycled.clear();
                                recycled.extend_from_slice(asr_slice);
                                self.asr_pre_roll.push_back(recycled);
                            }
                        } else {
                            self.asr_pre_roll.push_back(asr_slice.to_vec());
                        }
                    }
                }

                let echo_gated = echo.echo_gate_active(self.cfg.vad.echo_tail_ms);
                let system_gated =
                    echo.system_audio_active(self.cfg.vad.system_playback_threshold);
                let rms = compute_rms_i16(frame);
                let live_threshold = self.vad.effective_threshold(echo);
                let decision = self.evaluate_vad_frame(frame, echo);

                if !echo_gated
                    && !system_gated
                    && !echo.echo_dominated
                    && !self.vad_recording
                    && rms < 0.08
                {
                    let alpha = if rms < self.ambient_noise_floor {
                        0.18
                    } else {
                        0.05
                    };
                    self.ambient_noise_floor =
                        (self.ambient_noise_floor * (1.0 - alpha) + rms * alpha)
                            .clamp(0.0005, 0.05);
                }

                // Subtract steady laptop fan floor before orb amplitude mapping so quiet idle stays
                // calm at 0.0 while real near-end voice makes the crystal orb bloom expressively!
                let amp = if self.vad_recording
                    || matches!(decision, VadDecision::SpeechStarted { .. })
                {
                    self.meter.update_rms_above_floor(rms, self.ambient_noise_floor)
                } else if echo.echo_dominated {
                    self.meter.update_rms(0.0)
                } else if echo_gated {
                    if rms >= live_threshold {
                        self.meter.update_rms_above_floor(rms, self.ambient_noise_floor)
                    } else {
                        self.meter.update_rms(0.0)
                    }
                } else if system_gated {
                    if rms >= live_threshold * 0.85 {
                        self.meter.update_rms_above_floor(rms, self.ambient_noise_floor)
                    } else {
                        self.meter.update_rms(0.0)
                    }
                } else {
                    self.meter.update_rms_above_floor(rms, self.ambient_noise_floor)
                };
                let _ = self.events.send(VoiceEvent::Amplitude(amp));

                match decision {
                    VadDecision::Silence => {}
                    VadDecision::SpeechStarted { pre_roll, barge_in } => {
                        if barge_in {
                            (self.on_barge_in)();
                            let _ = self.events.send(VoiceEvent::BargeInDetected);
                        }
                        // Duck loud background music/videos while the user finishes speaking
                        // in Hands-Free mode too (restored cleanly in finish_vad_utterance).
                        self.ducker.duck_async();
                        self.vad_recording = true;
                        self.utterance_buf.clear();
                        let _ = self.events.send(VoiceEvent::SpeechStarted);

                        let clean_pre_roll = if !self.asr_pre_roll.is_empty() {
                            let prior = self.asr_pre_roll.len().saturating_sub(1);
                            let mut buf = Vec::with_capacity(prior * FRAME_SAMPLES_16K_20MS);
                            for f in self.asr_pre_roll.drain(..prior) {
                                buf.extend_from_slice(&f);
                            }
                            self.asr_pre_roll.clear();
                            buf
                        } else {
                            pre_roll
                        };

                        if !clean_pre_roll.is_empty() {
                            self.utterance_buf.extend_from_slice(&clean_pre_roll);
                            let _ = self.events.send(VoiceEvent::PcmChunk16k(clean_pre_roll));
                        }
                        let asr_slice: &[i16] = if use_aec_for_asr {
                            frame
                        } else {
                            self.asr_frame_scratch.as_slice()
                        };
                        self.utterance_buf.extend_from_slice(asr_slice);
                        let _ = self.events.send(VoiceEvent::PcmChunk16k(asr_slice.to_vec()));
                    }
                    VadDecision::SpeechContinue => {
                        let asr_slice: &[i16] = if use_aec_for_asr {
                            frame
                        } else {
                            self.asr_frame_scratch.as_slice()
                        };
                        self.utterance_buf.extend_from_slice(asr_slice);
                        let _ = self.events.send(VoiceEvent::PcmChunk16k(asr_slice.to_vec()));
                    }
                    VadDecision::SpeechEnded => {
                        let asr_slice: &[i16] = if use_aec_for_asr {
                            frame
                        } else {
                            self.asr_frame_scratch.as_slice()
                        };
                        self.utterance_buf.extend_from_slice(asr_slice);
                        self.finish_vad_utterance();
                    }
                }
            }
        }
    }

    /// Adaptive click-to-talk (`toggle_ptt`) end-of-speech detector immune to ambient noise.
    ///
    /// Uses `speech_thresh = max(0.011, trim_threshold_rms, noise_floor * 2.0)` plus a 300–3000 Hz
    /// voice-band + ZCR quality check and rolling quiet-frame noise floor tracking so soft voices
    /// are never dropped while background noise still auto-stops cleanly after ~1.4s pause.
    fn update_click_to_talk_auto_stop(&mut self, frame: &[i16]) {
        let rms = compute_rms_i16(frame);
        let zcr = compute_zcr_i16(frame);
        let voice_band_ratio = compute_voice_band_ratio_16k(frame);

        let noise_floor = self
            .ptt_session_noise_floor
            .max(self.ptt_rolling_noise_floor);
        let speech_thresh = self
            .cfg
            .trim_threshold_rms
            .max(MIN_CLICK_SPEECH_RMS)
            .max(noise_floor * CLICK_NOISE_FLOOR_MULTIPLIER);

        let voice_band_ok = zcr >= self.cfg.vad.zcr_min
            && zcr <= self.cfg.vad.zcr_max
            && voice_band_ratio >= CLICK_VOICE_BAND_MIN_RATIO;

        // If user already spoke loudly and RMS dropped down into steady low-level ambient
        // background (< 24% of user's own peak speech and < 0.06), treat it as non-speech
        // and let the rolling noise floor learn it so sudden post-speech noise never causes
        // infinite recording.
        let clearly_below_user_speech = self.ptt_saw_speech
            && self.ptt_peak_speech_rms >= 0.06
            && rms < (self.ptt_peak_speech_rms * 0.24).min(0.055);

        let is_speech_frame = !clearly_below_user_speech
            && rms >= speech_thresh
            && (voice_band_ok || rms >= speech_thresh * 2.4);

        if is_speech_frame {
            self.ptt_voiced_frames_seen += 1;
            self.ptt_peak_speech_rms = self.ptt_peak_speech_rms.max(rms);
            // Require 2 consecutive voiced frames (40ms) to ignore mouse-click transients.
            if self.ptt_voiced_frames_seen >= 2 {
                self.ptt_saw_speech = true;
            }
            self.ptt_silence_frames = 0;
        } else {
            self.ptt_voiced_frames_seen = 0;
            // Track rolling noise floor on non-speech frames so ambient sound levels stay accurate.
            if rms < 0.08 {
                let alpha = if rms < self.ptt_rolling_noise_floor {
                    0.20
                } else {
                    0.12
                };
                self.ptt_rolling_noise_floor =
                    (self.ptt_rolling_noise_floor * (1.0 - alpha) + rms * alpha).clamp(0.001, 0.08);
            }

            if self.ptt_saw_speech {
                self.ptt_silence_frames += 1;
                let stop_frames = (self.cfg.ptt_click_silence_stop_ms / 20).max(1) as usize;
                if self.ptt_silence_frames >= stop_frames {
                    self.finish_ptt_utterance();
                }
            }
        }
    }

    fn evaluate_vad_frame(&mut self, frame: &[i16], echo: EchoContext) -> VadDecision {
        let recent_input = self.is_recent_physical_input();
        // If an optional offline neural VAD hook (e.g. sherpa-onnx Silero) is mounted,
        // consult it while still respecting our hardware speaker-echo energy gate.
        let ext_vad = self.extensions.lock().ok().and_then(|g| g.vad.clone());
        if let Some(hook) = ext_vad {
            let prob = hook.speech_probability(frame);
            let rms = compute_rms_i16(frame);
            let echo_ok = !echo.echo_dominated
                && ((!echo.echo_gate_active(self.cfg.vad.echo_tail_ms)
                    && !echo.system_audio_active(self.cfg.vad.system_playback_threshold))
                    || rms >= self.vad.effective_threshold(echo));
            if prob < 0.5 || !echo_ok {
                // Feed silent synthetic frame to let AdaptiveVad drive hang-over timer cleanly.
                let silent = vec![0i16; frame.len()];
                return self
                    .vad
                    .process_frame_with_input_guard(&silent, echo, recent_input);
            }
        }
        self.vad
            .process_frame_with_input_guard(frame, echo, recent_input)
    }

    fn finish_ptt_utterance(&mut self) {
        let trim_noise = self
            .ptt_session_noise_floor
            .max(self.ptt_rolling_noise_floor);

        self.ptt_active = false;
        self.ptt_recording = false;
        self.ptt_auto_stop_on_silence = false;
        self.ptt_voiced_frames_seen = 0;
        self.ptt_saw_speech = false;
        self.ptt_silence_frames = 0;
        self.ptt_peak_speech_rms = 0.0;
        self.ptt_active_flag.store(false, Ordering::Release);
        self.ptt_pre_roll.clear();
        self.meter.reset();

        // Smoothly ramp ducked system audio sessions back to their exact original volume.
        self.ducker.restore_async();

        let _ = self.events.send(VoiceEvent::Amplitude(0.0));
        let _ = self.events.send(VoiceEvent::SpeechEnded);

        let min_samples =
            (TARGET_CAPTURE_SAMPLE_RATE as usize * self.cfg.min_ptt_utterance_ms as usize) / 1000;
        let raw = std::mem::take(&mut self.utterance_buf);
        if raw.len() < min_samples {
            return;
        }

        // Ultra-conservative dead-mic / pure-silence guard: never drop soft/far-field human
        // speech (0.005..0.008 RMS), while cleanly catching muted/unplugged/wrong-jack mics so
        // blank audio is never dispatched to the AI brain.
        let (max_frame_rms, max_abs) = pcm16_signal_peaks(&raw, TARGET_CAPTURE_SAMPLE_RATE, 1);
        if max_frame_rms < AUDIBLE_MIN_FRAME_RMS && max_abs < AUDIBLE_MIN_PEAK_ABS {
            let duration_ms = ((raw.len() as u64 * 1000) / TARGET_CAPTURE_SAMPLE_RATE as u64)
                .min(u32::MAX as u64) as u32;
            debug!(
                duration_ms,
                peak_rms = max_frame_rms,
                max_abs,
                "PTT capture contained no audible signal; emitting SilentCapture instead of UtteranceWav"
            );
            let _ = self.events.send(VoiceEvent::SilentCapture {
                duration_ms,
                peak_rms: max_frame_rms,
            });
            return;
        }

        let adaptive_trim_rms = self.cfg.trim_threshold_rms.max(trim_noise * 1.45);
        let trimmed = trim_silence_pcm16(
            &raw,
            TARGET_CAPTURE_SAMPLE_RATE,
            adaptive_trim_rms,
            self.cfg.trim_pad_ms,
        );
        // Never silently drop a soft-spoken PTT command: keep raw samples if trim emptied it.
        let final_pcm = if trimmed.len() >= min_samples {
            trimmed
        } else {
            raw
        };
        let normalized = prepare_utterance_for_asr(&final_pcm, trim_noise);
        let wav = encode_wav_pcm16(&normalized, TARGET_CAPTURE_SAMPLE_RATE, 1);
        let _ = self.events.send(VoiceEvent::UtteranceWav(wav));
    }

    fn finish_vad_utterance(&mut self) {
        self.vad_recording = false;
        self.ducker.restore_async();
        let _ = self.events.send(VoiceEvent::SpeechEnded);

        let raw = std::mem::take(&mut self.utterance_buf);
        let min_vad_samples = (TARGET_CAPTURE_SAMPLE_RATE as usize * 120) / 1000;
        let min_voiced_frames = self.cfg.vad.speech_start_frames.max(2);
        if raw.len() < min_vad_samples || self.vad.utterance_voiced_frames() < min_voiced_frames {
            return;
        }
        let noise_floor = self.vad.noise_floor_rms();
        // Gentle consonant-safe trim (never clips quiet opening s/sh/x/q/f/h/t/k syllables!):
        let adaptive_trim_rms = (self.cfg.trim_threshold_rms * 0.65)
            .max(self.vad.voice_band_noise_floor_rms() * 1.45)
            .min(0.0075);
        let trimmed = trim_silence_pcm16(
            &raw,
            TARGET_CAPTURE_SAMPLE_RATE,
            adaptive_trim_rms,
            self.cfg.trim_pad_ms.max(140),
        );
        // Never silently discard a soft/far-field VAD utterance (such as quiet "sky"):
        // fall back to the captured raw buffer if silence trimming was too tight!
        let final_pcm = if trimmed.len() >= min_vad_samples {
            trimmed
        } else {
            raw
        };
        let normalized = prepare_utterance_for_asr(&final_pcm, noise_floor);
        let wav = encode_wav_pcm16(&normalized, TARGET_CAPTURE_SAMPLE_RATE, 1);
        let _ = self.events.send(VoiceEvent::UtteranceWav(wav));
    }
}

pub(crate) enum CaptureControl {
    Stop,
    DevicePreferenceChanged,
}

/// Active input capture stream hosted on a dedicated OS thread.
pub(crate) struct CaptureWorker {
    stop_flag: Arc<AtomicBool>,
    ctrl_tx: mpsc::Sender<CaptureControl>,
    thread: Option<JoinHandle<()>>,
}

impl CaptureWorker {
    pub fn spawn(
        preferred_device: Arc<Mutex<Option<String>>>,
        device_change_gen: Arc<AtomicU64>,
        processor: Arc<Mutex<CaptureProcessor>>,
        active_flag: Arc<AtomicBool>,
        active_device_name: Arc<Mutex<Option<String>>>,
        active_backend_name: Arc<Mutex<Option<String>>>,
    ) -> Result<Self, VoiceError> {
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), VoiceError>>();
        let (ctrl_tx, ctrl_rx) = mpsc::channel::<CaptureControl>();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_flag_bg = Arc::clone(&stop_flag);

        let thread = std::thread::Builder::new()
            .name("skydive-voice-capture".into())
            .spawn(move || {
                let mut ready_sent = false;
                match open_and_run_cpal_capture(
                    preferred_device,
                    device_change_gen,
                    processor,
                    Arc::clone(&active_device_name),
                    Arc::clone(&active_backend_name),
                    &ready_tx,
                    &mut ready_sent,
                    ctrl_rx,
                    stop_flag_bg,
                ) {
                    Ok(()) => {}
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
                active_flag.store(false, Ordering::Release);
                if let Ok(mut name_guard) = active_device_name.lock() {
                    *name_guard = None;
                }
                if let Ok(mut backend_guard) = active_backend_name.lock() {
                    *backend_guard = None;
                }
            })
            .map_err(|e| {
                VoiceError::CaptureFailed(format!("failed to spawn capture thread: {e}"))
            })?;

        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(Self {
                stop_flag,
                ctrl_tx,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Release);
                let _ = ctrl_tx.send(CaptureControl::Stop);
                let _ = thread.join();
                Err(VoiceError::CaptureFailed(
                    "timed out waiting for microphone stream initialization".into(),
                ))
            }
        }
    }

    /// Wakes the capture monitor thread immediately (non-blocking) to re-evaluate the preferred
    /// input device and reconnect only if the resolved target device actually changed.
    pub fn notify_device_change(&self) {
        let _ = self.ctrl_tx.send(CaptureControl::DevicePreferenceChanged);
    }
}

impl Drop for CaptureWorker {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = self.ctrl_tx.send(CaptureControl::Stop);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn has_mic_or_headset_keyword(lc: &str) -> bool {
    const MIC_KEYWORDS: &[&str] = &[
        "麦克风",
        "话筒",
        "耳麦",
        "阵列",
        "microphone",
        "headset",
        "surround",
        "hyperx",
        "nvidia broadcast",
        "rtx voice",
        "krisp",
        "sonar",
        "wave link",
        "hands-free",
        "usb audio",
        "array",
    ];
    if MIC_KEYWORDS.iter().any(|kw| lc.contains(kw)) {
        return true;
    }
    lc.split(|c: char| !c.is_alphanumeric())
        .any(|token| token == "mic")
}

fn is_passive_aux_port_name(name: &str) -> bool {
    let lc = name.to_lowercase();
    const PASSIVE_AUX_KEYWORDS: &[&str] = &[
        "line in",
        "line-in",
        "线路输入",
        "spdif",
        "s/pdif",
        "digital audio",
        "aux in",
        "aux-in",
        "cd audio",
        "midi",
    ];
    PASSIVE_AUX_KEYWORDS.iter().any(|kw| lc.contains(kw))
}

/// Returns `true` if the audio endpoint name looks like an explicit system loopback / stereo-mix
/// trap (such as Windows `立体声混音 (Realtek(R) Audio)`, `Stereo Mix`, or `CABLE Output`)
/// rather than a real microphone or headset.
pub fn is_loopback_device_name(name: &str) -> bool {
    let lc = name.to_lowercase();
    const EXPLICIT_LOOPBACK_KEYWORDS: &[&str] = &[
        "立体声混音",
        "stereo mix",
        "stereomix",
        "what u hear",
        "您听到的声音",
        "wave out mix",
        "mixage stéréo",
        "loopback",
        "cable output",
        "voicemeeter out",
        "voicemeeter aux output",
    ];
    if EXPLICIT_LOOPBACK_KEYWORDS.iter().any(|kw| lc.contains(kw)) {
        return true;
    }
    const VIRTUAL_CABLE_KEYWORDS: &[&str] = &["virtual audio cable", "vb-audio virtual"];
    if VIRTUAL_CABLE_KEYWORDS.iter().any(|kw| lc.contains(kw)) {
        return !has_mic_or_headset_keyword(&lc);
    }
    false
}

/// Returns `true` if the audio endpoint name strongly indicates a real microphone or headset
/// (including driver-processed virtual mics/headsets like `HyperX Virtual Surround Sound`,
/// `NVIDIA Broadcast (Virtual Microphone)`, `SteelSeries Sonar`, and `Krisp`).
pub fn is_physical_mic_name(name: &str) -> bool {
    if is_loopback_device_name(name) {
        return false;
    }
    let lc = name.to_lowercase();
    has_mic_or_headset_keyword(&lc)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputDeviceChoice {
    UseDefault,
    UseCandidate(usize),
}

/// Deterministic input device selector shared by live WASAPI / `cpal` capture and unit tests.
///
/// Priority:
/// 1. Explicit `preferred` match (exact case-insensitive first, then substring) if found.
/// 2. OS `default_name` (`UseDefault`) whenever present AND NOT an explicit loopback trap.
/// 3. Escaping a missing or loopback default:
///    a) First real microphone/headset (`is_physical_mic_name`) among `candidates`.
///    b) First generic non-loopback, non-passive-aux device among `candidates`.
///    c) First remaining non-loopback device (including passive ports like `Line In`/`S/PDIF`).
/// 4. Fallback to `default_name` or first candidate if no non-loopback device exists.
pub(crate) fn choose_input_device(
    default_name: Option<&str>,
    candidates: &[String],
    preferred: Option<&str>,
) -> Option<InputDeviceChoice> {
    if let Some(pref) = preferred.map(str::trim).filter(|p| !p.is_empty()) {
        let pref_lc = pref.to_lowercase();
        if let Some(idx) = candidates
            .iter()
            .position(|name| name.to_lowercase() == pref_lc)
            .or_else(|| {
                candidates
                    .iter()
                    .position(|name| name.to_lowercase().contains(&pref_lc))
            })
        {
            return Some(InputDeviceChoice::UseCandidate(idx));
        }
    }

    if let Some(def) = default_name {
        if !is_loopback_device_name(def) {
            return Some(InputDeviceChoice::UseDefault);
        }
    }

    // Default input device is missing OR is an explicit loopback/stereo-mix trap:
    // rank fallback candidates with real mics first, generic inputs next, and passive ports last.
    if let Some(idx) = candidates.iter().position(|n| is_physical_mic_name(n)) {
        return Some(InputDeviceChoice::UseCandidate(idx));
    }
    if let Some(idx) = candidates
        .iter()
        .position(|n| !is_loopback_device_name(n) && !is_passive_aux_port_name(n))
    {
        return Some(InputDeviceChoice::UseCandidate(idx));
    }
    if let Some(idx) = candidates.iter().position(|n| !is_loopback_device_name(n)) {
        return Some(InputDeviceChoice::UseCandidate(idx));
    }

    if default_name.is_some() {
        Some(InputDeviceChoice::UseDefault)
    } else if !candidates.is_empty() {
        Some(InputDeviceChoice::UseCandidate(0))
    } else {
        None
    }
}

/// Lists available OS audio input device names safely.
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    match host.input_devices() {
        Ok(devs) => devs.filter_map(|d| d.name().ok()).collect(),
        Err(_) => Vec::new(),
    }
}

/// Lists available OS audio output device names safely.
pub fn list_output_devices() -> Vec<String> {
    let host = cpal::default_host();
    match host.output_devices() {
        Ok(devs) => devs.filter_map(|d| d.name().ok()).collect(),
        Err(_) => Vec::new(),
    }
}

/// Returns the device name that [`select_input_device`] would open on this machine.
pub fn select_best_input_device_name(preferred: Option<&str>) -> Option<String> {
    select_input_device(preferred)
        .ok()
        .and_then(|d| d.name().ok())
}

fn select_input_device(preferred: Option<&str>) -> Result<cpal::Device, VoiceError> {
    let host = cpal::default_host();

    let default_dev = host.default_input_device();
    let default_name = default_dev.as_ref().and_then(|d| d.name().ok());

    let mut all_candidates: Vec<(cpal::Device, String, bool)> = Vec::new();
    if let Ok(devs) = host.input_devices() {
        for dev in devs {
            if let Ok(name) = dev.name() {
                let usable = dev.default_input_config().is_ok();
                all_candidates.push((dev, name, usable));
            }
        }
    }

    // Prefer endpoints that expose a valid input config so disabled jacks aren't chosen.
    let usable_candidates: Vec<(cpal::Device, String)> = all_candidates
        .iter()
        .filter(|(_, _, ok)| *ok)
        .map(|(d, n, _)| (d.clone(), n.clone()))
        .collect();
    let pool: Vec<(cpal::Device, String)> = if !usable_candidates.is_empty() {
        usable_candidates
    } else {
        all_candidates
            .into_iter()
            .map(|(d, n, _)| (d, n))
            .collect()
    };
    let names: Vec<String> = pool.iter().map(|(_, n)| n.clone()).collect();

    match choose_input_device(default_name.as_deref(), &names, preferred) {
        Some(InputDeviceChoice::UseDefault) => {
            if let Some(dev) = default_dev {
                if let Some(ref def_name) = default_name {
                    if is_loopback_device_name(def_name) {
                        warn!(
                            device = %def_name,
                            "Only loopback default input device is available; using fallback"
                        );
                    }
                }
                Ok(dev)
            } else {
                pool.into_iter().next().map(|(d, _)| d).ok_or_else(|| {
                    VoiceError::DeviceUnavailable("no microphone input device found".into())
                })
            }
        }
        Some(InputDeviceChoice::UseCandidate(idx)) => {
            let (dev, chosen_name) = pool.into_iter().nth(idx).ok_or_else(|| {
                VoiceError::DeviceUnavailable("selected microphone index out of bounds".into())
            })?;
            let has_preferred = preferred.map(str::trim).is_some_and(|p| !p.is_empty());
            if let Some(ref def_name) = default_name {
                if !has_preferred && is_loopback_device_name(def_name) {
                    info!(
                        skipped_default = %def_name,
                        chosen_mic = %chosen_name,
                        "Escaped Windows loopback/stereo-mix trap; selected microphone"
                    );
                }
            }
            Ok(dev)
        }
        None => Err(VoiceError::DeviceUnavailable(
            "no microphone input device found".into(),
        )),
    }
}

fn open_cpal_input_stream(
    preferred_device: Option<&str>,
    processor: Arc<Mutex<CaptureProcessor>>,
    stream_errored: Arc<AtomicBool>,
    last_callback_ms: Arc<AtomicU64>,
) -> Result<(cpal::Stream, String), VoiceError> {
    let device = select_input_device(preferred_device)?;
    let dev_name = device.name().unwrap_or_else(|_| "unknown-mic".into());
    let supported = device.default_input_config().map_err(|e| {
        VoiceError::DeviceUnavailable(format!("default_input_config failed: {e}"))
    })?;

    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let in_rate = config.sample_rate.0;
    let in_channels = config.channels;

    info!(
        device = %dev_name,
        sample_rate = in_rate,
        channels = in_channels,
        format = ?sample_format,
        backend = "cpal",
        "Starting clean cpal microphone capture"
    );

    let err_flag = Arc::clone(&stream_errored);
    let err_fn = move |err: cpal::StreamError| {
        warn!("cpal capture stream error (scheduling self-healing reconnect): {err}");
        err_flag.store(true, Ordering::Release);
    };

    let stream = match sample_format {
        SampleFormat::F32 => {
            let mut resampler =
                LinearResampler::new(in_rate, in_channels, TARGET_CAPTURE_SAMPLE_RATE);
            let proc = Arc::clone(&processor);
            let last_cb = Arc::clone(&last_callback_ms);
            device.build_input_stream(
                &config,
                move |data: &[f32], _| {
                    last_cb.store(now_ms(), Ordering::Relaxed);
                    let pcm = resampler.process_interleaved_f32(data);
                    if !pcm.is_empty() {
                        if let Ok(mut guard) = proc.lock() {
                            guard.push_pcm_16k(&pcm);
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        SampleFormat::I16 => {
            let mut resampler =
                LinearResampler::new(in_rate, in_channels, TARGET_CAPTURE_SAMPLE_RATE);
            let proc = Arc::clone(&processor);
            let last_cb = Arc::clone(&last_callback_ms);
            device.build_input_stream(
                &config,
                move |data: &[i16], _| {
                    last_cb.store(now_ms(), Ordering::Relaxed);
                    let pcm = resampler.process_interleaved_i16(data);
                    if !pcm.is_empty() {
                        if let Ok(mut guard) = proc.lock() {
                            guard.push_pcm_16k(&pcm);
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        SampleFormat::U16 => {
            let mut resampler =
                LinearResampler::new(in_rate, in_channels, TARGET_CAPTURE_SAMPLE_RATE);
            let proc = Arc::clone(&processor);
            let last_cb = Arc::clone(&last_callback_ms);
            device.build_input_stream(
                &config,
                move |data: &[u16], _| {
                    last_cb.store(now_ms(), Ordering::Relaxed);
                    let pcm = resampler.process_interleaved_u16(data);
                    if !pcm.is_empty() {
                        if let Ok(mut guard) = proc.lock() {
                            guard.push_pcm_16k(&pcm);
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        other => {
            return Err(VoiceError::AudioFormat(format!(
                "unsupported cpal sample format: {other:?}"
            )));
        }
    }
    .map_err(|e| VoiceError::CaptureFailed(format!("build_input_stream failed: {e}")))?;

    stream
        .play()
        .map_err(|e| VoiceError::CaptureFailed(format!("input stream play failed: {e}")))?;

    Ok((stream, dev_name))
}

#[cfg(windows)]
mod default_endpoint {
    use std::ffi::c_void;
    use windows::core::PWSTR;
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::{
        eCapture, eConsole, eMultimedia, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };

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

    /// Lightweight Windows default capture endpoint ID probe hosted strictly on the dedicated
    /// `skydive-voice-capture` worker thread (NEVER touched by the real-time `cpal` audio callback).
    pub(super) struct DefaultCaptureEndpointProbe {
        // Declared BEFORE `_com` so the COM interface is released before `CoUninitialize()`.
        enumerator: Option<IMMDeviceEnumerator>,
        _com: ComMtaGuard,
    }

    impl DefaultCaptureEndpointProbe {
        pub(super) fn new() -> Self {
            let com = ComMtaGuard::enter();
            let enumerator =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok();
            Self {
                enumerator,
                _com: com,
            }
        }

        /// Queries only the current Windows default capture endpoint ID (`eCapture`, `eConsole`,
        /// falling back to `eMultimedia`) with zero device-list enumeration (<0.1ms).
        pub(super) fn current_default_capture_id(&self) -> Option<String> {
            let enumerator = self.enumerator.as_ref()?;
            let device = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
                .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eMultimedia) })
                .ok()?;
            let id_pwstr = unsafe { device.GetId() }.ok()?;
            pwstr_to_string_and_free(id_pwstr).filter(|s| !s.is_empty())
        }

        /// Checks whether the Windows default capture endpoint ID changed relative to `observed_id`.
        ///
        /// When unchanged (the 99.99% steady state), returns `None` immediately with zero
        /// property-store queries and zero device enumeration. Only when the endpoint ID actually
        /// changed does it update `*observed_id` and return `Some(friendly_name)`.
        pub(super) fn check_default_capture_changed(
            &self,
            observed_id: &mut Option<String>,
        ) -> Option<Option<String>> {
            let enumerator = self.enumerator.as_ref()?;
            let device = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
                .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eMultimedia) })
                .ok()?;
            let id_pwstr = unsafe { device.GetId() }.ok()?;
            let cur_id = pwstr_to_string_and_free(id_pwstr).filter(|s| !s.is_empty())?;
            if observed_id.as_deref() == Some(cur_id.as_str()) {
                return None;
            }
            *observed_id = Some(cur_id);
            Some(device_friendly_name(&device))
        }
    }
}

#[cfg(not(windows))]
mod default_endpoint {
    pub(super) struct DefaultCaptureEndpointProbe;

    impl DefaultCaptureEndpointProbe {
        pub(super) fn new() -> Self {
            Self
        }

        pub(super) fn current_default_capture_id(&self) -> Option<String> {
            None
        }

        pub(super) fn check_default_capture_changed(
            &self,
            _observed_id: &mut Option<String>,
        ) -> Option<Option<String>> {
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn open_and_run_cpal_capture(
    preferred_device: Arc<Mutex<Option<String>>>,
    device_change_gen: Arc<AtomicU64>,
    processor: Arc<Mutex<CaptureProcessor>>,
    active_device_name: Arc<Mutex<Option<String>>>,
    active_backend_name: Arc<Mutex<Option<String>>>,
    ready_tx: &mpsc::Sender<Result<(), VoiceError>>,
    ready_sent: &mut bool,
    ctrl_rx: mpsc::Receiver<CaptureControl>,
    stop_flag: Arc<AtomicBool>,
) -> Result<(), VoiceError> {
    let endpoint_probe = default_endpoint::DefaultCaptureEndpointProbe::new();
    let mut reconnect_backoff_ms = 250u64;

    loop {
        if stop_flag.load(Ordering::Acquire) {
            break;
        }

        // Snapshot generation BEFORE reading preference and OS default ID BEFORE opening stream
        // so any concurrent preference change or device switch is caught immediately in monitor loop.
        let mut observed_gen = device_change_gen.load(Ordering::Acquire);
        let cur_preferred = preferred_device.lock().ok().and_then(|g| g.clone());
        let mut observed_default_id = endpoint_probe.current_default_capture_id();

        let stream_errored = Arc::new(AtomicBool::new(false));
        let last_callback_ms = Arc::new(AtomicU64::new(now_ms()));

        let (stream, dev_name) = match open_cpal_input_stream(
            cur_preferred.as_deref(),
            Arc::clone(&processor),
            Arc::clone(&stream_errored),
            Arc::clone(&last_callback_ms),
        ) {
            Ok(pair) => pair,
            Err(err) => {
                if !*ready_sent {
                    // Fail fast on initial start_capture() so missing-device errors propagate cleanly.
                    return Err(err);
                }
                warn!(
                    error = %err,
                    retry_ms = reconnect_backoff_ms,
                    "cpal microphone reconnect failed; retrying shortly"
                );
                match ctrl_rx.recv_timeout(Duration::from_millis(reconnect_backoff_ms)) {
                    Ok(CaptureControl::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Ok(CaptureControl::DevicePreferenceChanged) => {
                        reconnect_backoff_ms = 250;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        reconnect_backoff_ms = (reconnect_backoff_ms * 2).min(2_000);
                    }
                }
                continue;
            }
        };

        reconnect_backoff_ms = 250;

        if let Ok(mut name_guard) = active_device_name.lock() {
            *name_guard = Some(dev_name.clone());
        }
        if let Ok(mut backend_guard) = active_backend_name.lock() {
            *backend_guard = Some("cpal".into());
        }

        if !*ready_sent {
            let _ = ready_tx.send(Ok(()));
            *ready_sent = true;
        } else {
            info!(device = %dev_name, "cpal microphone capture connected");
        }

        // Monitor stream health, runtime preference switches, and OS default hot-follow cheaply.
        let mut needs_reconnect = false;
        let mut reconnect_delay_ms = 200u64;
        let mut monitor_ticks: u32 = 0;

        loop {
            let mut pref_wakeup = false;
            match ctrl_rx.recv_timeout(Duration::from_millis(120)) {
                Ok(CaptureControl::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(CaptureControl::DevicePreferenceChanged) => {
                    pref_wakeup = true;
                    // Coalesce rapid preference updates while respecting Stop immediately.
                    let mut stop_requested = false;
                    loop {
                        match ctrl_rx.try_recv() {
                            Ok(CaptureControl::DevicePreferenceChanged) => {}
                            Ok(CaptureControl::Stop) | Err(mpsc::TryRecvError::Disconnected) => {
                                stop_requested = true;
                                break;
                            }
                            Err(mpsc::TryRecvError::Empty) => break,
                        }
                    }
                    if stop_requested {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }

            if stop_flag.load(Ordering::Acquire) {
                break;
            }

            if stream_errored.load(Ordering::Acquire) {
                needs_reconnect = true;
                break;
            }

            // 1) Runtime preferred-device switch: re-evaluate immediately when `device_change_gen`
            //    advanced and reconnect ONLY if the resolved target device differs from `dev_name`.
            let latest_gen = device_change_gen.load(Ordering::Acquire);
            if latest_gen != observed_gen {
                observed_gen = latest_gen;
                let new_preferred = preferred_device.lock().ok().and_then(|g| g.clone());
                let target = select_best_input_device_name(new_preferred.as_deref());
                if target.as_deref() != Some(dev_name.as_str()) {
                    info!(
                        old_device = %dev_name,
                        new_device = ?target,
                        preferred = ?new_preferred,
                        "Preferred input device changed; switching capture stream"
                    );
                    needs_reconnect = true;
                    reconnect_delay_ms = 0;
                    break;
                }
                if new_preferred.is_none() {
                    observed_default_id = endpoint_probe.current_default_capture_id();
                }
            }
            if pref_wakeup {
                continue;
            }

            // 2) Auto-follow Windows default capture endpoint (~2s cadence, <0.1ms ID check,
            //    0 device enumeration when unchanged).
            monitor_ticks = monitor_ticks.wrapping_add(1);
            if monitor_ticks.is_multiple_of(DEFAULT_ENDPOINT_CHECK_TICKS) {
                let is_auto = preferred_device
                    .lock()
                    .ok()
                    .map(|g| g.is_none())
                    .unwrap_or(true);
                if is_auto {
                    if let Some(new_default_name) =
                        endpoint_probe.check_default_capture_changed(&mut observed_default_id)
                    {
                        let target = select_best_input_device_name(None);
                        let os_default_is_non_loopback = new_default_name
                            .as_deref()
                            .is_some_and(|n| !is_loopback_device_name(n));
                        if target.as_deref() != Some(dev_name.as_str())
                            || os_default_is_non_loopback
                        {
                            info!(
                                old_device = %dev_name,
                                new_default = ?new_default_name,
                                resolved_target = ?target,
                                "Windows default capture endpoint changed; hot-following new microphone"
                            );
                            needs_reconnect = true;
                            reconnect_delay_ms = 0;
                            break;
                        }
                    }
                }
            }

            // 3) Self-healing reconnect if audio callbacks stall.
            let stalled_ms = now_ms().saturating_sub(last_callback_ms.load(Ordering::Relaxed));
            if stalled_ms >= CPAL_STREAM_STALL_TIMEOUT_MS {
                warn!(
                    stalled_ms,
                    "cpal capture delivered no audio callbacks; triggering self-healing reconnect"
                );
                needs_reconnect = true;
                break;
            }
        }

        drop(stream);

        if !needs_reconnect || stop_flag.load(Ordering::Acquire) {
            break;
        }

        // Brief interruptible pause before rebuilding after stream error/stall (0ms on planned switch).
        if reconnect_delay_ms > 0 {
            match ctrl_rx.recv_timeout(Duration::from_millis(reconnect_delay_ms)) {
                Ok(CaptureControl::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(CaptureControl::DevicePreferenceChanged)
                | Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    debug!("Stopped cpal microphone capture");
    Ok(())
}

/// Helper building an `Arc<dyn Fn() + Send + Sync>` barge-in hook for `CaptureProcessor`.
pub(crate) fn make_barge_in_callback(player: Arc<AudioPlayer>) -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(move || {
        let _ = player.stop_immediately();
    })
}

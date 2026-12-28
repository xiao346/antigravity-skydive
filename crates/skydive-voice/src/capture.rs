//! Real Windows microphone capture (`cpal` primary with automatic self-healing reconnect +
//! optional opt-in WASAPI `AudioCategory_Communications`) and clean 20ms framing pipeline.
//!
//! Features:
//! - Smart physical microphone selection that automatically escapes Windows virtual/loopback
//!   traps (`立体声混音`, `Stereo Mix`, `What U Hear`, `Virtual`, `CABLE Output`) and prefers a
//!   real physical mic (`麦克风`, `Microphone`, `Mic`, `Array`, `Headset`, `USB Audio`).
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
    prepare_utterance_for_asr, trim_silence_pcm16, AmplitudeMeter, BiquadHighPass,
    CascadedHighPass, LinearResampler, FRAME_SAMPLES_16K_20MS, TARGET_CAPTURE_SAMPLE_RATE,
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

/// Active input capture stream hosted on a dedicated OS thread.
pub(crate) struct CaptureWorker {
    stop_flag: Arc<AtomicBool>,
    stop_tx: mpsc::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl CaptureWorker {
    pub fn spawn(
        preferred_device: Option<String>,
        processor: Arc<Mutex<CaptureProcessor>>,
        active_flag: Arc<AtomicBool>,
        active_device_name: Arc<Mutex<Option<String>>>,
        active_backend_name: Arc<Mutex<Option<String>>>,
    ) -> Result<Self, VoiceError> {
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), VoiceError>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_flag_bg = Arc::clone(&stop_flag);

        let thread = std::thread::Builder::new()
            .name("skydive-voice-capture".into())
            .spawn(move || {
                let mut ready_sent = false;
                match open_and_run_cpal_capture(
                    preferred_device,
                    processor,
                    Arc::clone(&active_device_name),
                    Arc::clone(&active_backend_name),
                    &ready_tx,
                    &mut ready_sent,
                    stop_rx,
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
                stop_tx,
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
                    "timed out waiting for microphone stream initialization".into(),
                ))
            }
        }
    }
}

impl Drop for CaptureWorker {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = self.stop_tx.send(());
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

/// Returns `true` if the audio endpoint name looks like a virtual loopback / stereo-mix trap
/// (such as Windows `立体声混音 (Realtek(R) Audio)` or `Stereo Mix`) rather than a real mic.
pub fn is_loopback_device_name(name: &str) -> bool {
    let lc = name.to_lowercase();
    const LOOPBACK_KEYWORDS: &[&str] = &[
        "立体声混音",
        "stereo mix",
        "what u hear",
        "loopback",
        "virtual",
        "cable output",
        "wave out mix",
        "mixage stéréo",
        "voicemeeter out",
    ];
    LOOPBACK_KEYWORDS.iter().any(|kw| lc.contains(kw))
}

/// Returns `true` if the audio endpoint name strongly indicates a real physical microphone.
pub fn is_physical_mic_name(name: &str) -> bool {
    if is_loopback_device_name(name) {
        return false;
    }
    let lc = name.to_lowercase();
    const MIC_KEYWORDS: &[&str] = &[
        "麦克风",
        "话筒",
        "耳麦",
        "阵列",
        "microphone",
        "headset",
        "array",
        "usb audio",
    ];
    if MIC_KEYWORDS.iter().any(|kw| lc.contains(kw)) {
        return true;
    }
    lc.split(|c: char| !c.is_alphanumeric())
        .any(|token| token == "mic")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputDeviceChoice {
    UseDefault,
    UseCandidate(usize),
}

/// Deterministic input device selector shared by live WASAPI / `cpal` capture and unit tests.
///
/// Priority:
/// 1. Explicit `preferred` substring match if provided and found.
/// 2. OS `default_name` if present AND NOT a loopback/stereo-mix trap.
/// 3. First real physical microphone (`is_physical_mic_name`) among `candidates`.
/// 4. First non-loopback input device among `candidates`.
/// 5. Fallback to `default_name` or first candidate if no non-loopback device exists.
pub(crate) fn choose_input_device(
    default_name: Option<&str>,
    candidates: &[String],
    preferred: Option<&str>,
) -> Option<InputDeviceChoice> {
    if let Some(pref) = preferred.map(str::trim).filter(|p| !p.is_empty()) {
        let pref_lc = pref.to_lowercase();
        if let Some(idx) = candidates
            .iter()
            .position(|name| name.to_lowercase().contains(&pref_lc))
        {
            return Some(InputDeviceChoice::UseCandidate(idx));
        }
    }

    if let Some(def) = default_name {
        if !is_loopback_device_name(def) {
            return Some(InputDeviceChoice::UseDefault);
        }
    }

    // Default input device is missing OR is a loopback/stereo-mix trap: actively hunt for a real mic!
    if let Some(idx) = candidates.iter().position(|n| is_physical_mic_name(n)) {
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
                            "Only loopback/virtual default input device is available; using fallback"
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
            if let Some(ref def_name) = default_name {
                if preferred.is_none() && is_loopback_device_name(def_name) {
                    info!(
                        skipped_default = %def_name,
                        chosen_mic = %chosen_name,
                        "Escaped Windows loopback/stereo-mix trap; selected physical microphone"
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

#[allow(clippy::too_many_arguments)]
fn open_and_run_cpal_capture(
    preferred_device: Option<String>,
    processor: Arc<Mutex<CaptureProcessor>>,
    active_device_name: Arc<Mutex<Option<String>>>,
    active_backend_name: Arc<Mutex<Option<String>>>,
    ready_tx: &mpsc::Sender<Result<(), VoiceError>>,
    ready_sent: &mut bool,
    stop_rx: mpsc::Receiver<()>,
    stop_flag: Arc<AtomicBool>,
) -> Result<(), VoiceError> {
    let mut reconnect_backoff_ms = 250u64;

    loop {
        if stop_flag.load(Ordering::Acquire) {
            break;
        }

        let stream_errored = Arc::new(AtomicBool::new(false));
        let last_callback_ms = Arc::new(AtomicU64::new(now_ms()));

        let (stream, dev_name) = match open_cpal_input_stream(
            preferred_device.as_deref(),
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
                match stop_rx.recv_timeout(Duration::from_millis(reconnect_backoff_ms)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                reconnect_backoff_ms = (reconnect_backoff_ms * 2).min(2_000);
                continue;
            }
        };

        reconnect_backoff_ms = 250;

        if let Ok(mut name_guard) = active_device_name.lock() {
            *name_guard = Some(dev_name);
        }
        if let Ok(mut backend_guard) = active_backend_name.lock() {
            *backend_guard = Some("cpal".into());
        }

        if !*ready_sent {
            let _ = ready_tx.send(Ok(()));
            *ready_sent = true;
        } else {
            info!("cpal microphone capture self-healed and reconnected");
        }

        // Monitor stream health cheaply until stopped or a stream error/stall occurs.
        let mut needs_reconnect = false;
        loop {
            match stop_rx.recv_timeout(Duration::from_millis(120)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    if stream_errored.load(Ordering::Acquire) {
                        needs_reconnect = true;
                        break;
                    }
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
            }
        }

        drop(stream);

        if !needs_reconnect || stop_flag.load(Ordering::Acquire) {
            break;
        }

        // Brief interruptible pause before rebuilding the audio input stream.
        match stop_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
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

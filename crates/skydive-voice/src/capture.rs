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
    normalize_speech_pcm16, trim_silence_pcm16, AmplitudeMeter, BiquadHighPass, LinearResampler,
    FRAME_SAMPLES_16K_20MS, TARGET_CAPTURE_SAMPLE_RATE,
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
    /// Optional opt-in to Windows WASAPI `AudioCategory_Communications` APO (`false` by default;
    /// `cpal` raw physical mic capture is the default so vendor Communications APOs never mute
    /// or narrow user speech).
    pub enable_wasapi_communications_apo: bool,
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
            trim_threshold_rms: 0.008,
            trim_pad_ms: 160,
            preferred_input_device: None,
            enable_wasapi_communications_apo: false,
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
    high_pass: BiquadHighPass,
    loopback_high_pass: BiquadHighPass,
    aec: AcousticEchoCanceller,
    loopback_buffer: Arc<LoopbackReferenceBuffer>,
    meter: AmplitudeMeter,
    pending_16k: Vec<i16>,
    pending_loopback_16k: Vec<i16>,
    utterance_buf: Vec<i16>,
    events: broadcast::Sender<VoiceEvent>,
    telemetry: Arc<PlaybackTelemetry>,
    extensions: Arc<Mutex<SpeechExtensionHooks>>,
    ducker: Arc<SystemAudioDucker>,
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
            high_pass: BiquadHighPass::new(80.0, TARGET_CAPTURE_SAMPLE_RATE),
            loopback_high_pass: BiquadHighPass::new(80.0, TARGET_CAPTURE_SAMPLE_RATE),
            aec: AcousticEchoCanceller::with_default_config(),
            loopback_buffer,
            meter: AmplitudeMeter::new(),
            pending_16k: Vec::with_capacity(FRAME_SAMPLES_16K_20MS * 2),
            pending_loopback_16k: Vec::with_capacity(FRAME_SAMPLES_16K_20MS * 2),
            utterance_buf: Vec::with_capacity(TARGET_CAPTURE_SAMPLE_RATE as usize * 4),
            events,
            telemetry,
            extensions,
            ducker,
            on_barge_in,
        }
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

        // Single transparent 80 Hz 2nd-order Butterworth high-pass filter:
        // removes laptop fan rumble, 50/60 Hz AC hum, and desk thumps with ZERO distortion
        // or attenuation to human vowels and consonants.
        let mut cleaned = raw_frame.to_vec();
        self.high_pass.process_i16_in_place(&mut cleaned);
        let frame = cleaned.as_slice();

        // Explicit PTT / UI-mic session takes priority regardless of background trigger mode.
        if self.ptt_recording {
            let amp = self.meter.update_pcm16(frame);
            let _ = self.events.send(VoiceEvent::Amplitude(amp));
            let _ = self.events.send(VoiceEvent::PcmChunk16k(frame.to_vec()));

            let max_samples =
                (TARGET_CAPTURE_SAMPLE_RATE as usize * self.cfg.max_ptt_utterance_ms as usize)
                    / 1000;
            if self.utterance_buf.len() < max_samples {
                self.utterance_buf.extend_from_slice(frame);
            } else {
                self.finish_ptt_utterance();
                return;
            }

            if self.ptt_auto_stop_on_silence {
                self.update_click_to_talk_auto_stop(frame);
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
                    let rms = compute_rms_i16(frame);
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
                                .clamp(0.001, 0.08);
                    }

                    if self.ptt_pre_roll.len() >= self.ptt_pre_roll_frames {
                        self.ptt_pre_roll.pop_front();
                    }
                    self.ptt_pre_roll.push_back(frame.to_vec());
                }
            }
            VoiceTriggerMode::HandsFreeVad => {
                // Feed the 80Hz HPF mic frame + aligned WASAPI loopback reference through the
                // delay-aligned 128-tap NLMS Acoustic Echo Canceller (exact bit-identical bypass
                // when speakers are quiet, 0% CPU in Alt mode).
                let mut loopback_hpf = match explicit_loopback {
                    Some(slice) => slice.to_vec(),
                    None => self.loopback_buffer.pop_frame_16k(frame.len()),
                };
                if loopback_hpf.iter().any(|&s| s != 0) {
                    self.loopback_high_pass.process_i16_in_place(&mut loopback_hpf);
                } else {
                    self.loopback_high_pass.reset();
                }

                let aec_res = self.aec.process_frame(frame, &loopback_hpf);
                let frame = aec_res.cleaned_pcm.as_slice();

                let mut echo = echo;
                echo.system_playback_rms = echo.system_playback_rms.max(aec_res.loopback_rms);
                echo.echo_dominated = echo.echo_dominated || aec_res.echo_dominated;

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
                            .clamp(0.001, 0.08);
                }

                // Only calm the GlassOrb on speaker echo bleed; whenever live near-end human voice
                // energy is present, let the crystal orb respond naturally.
                let amp = if self.vad_recording
                    || matches!(decision, VadDecision::SpeechStarted { .. })
                {
                    self.meter.update_pcm16(frame)
                } else if echo.echo_dominated {
                    self.meter.update_rms(0.0)
                } else if echo_gated {
                    if rms >= live_threshold {
                        self.meter.update_pcm16(frame)
                    } else {
                        self.meter.update_rms(0.0)
                    }
                } else if system_gated {
                    if rms >= live_threshold * 0.85 {
                        self.meter.update_pcm16(frame)
                    } else {
                        self.meter.update_rms(0.0)
                    }
                } else {
                    self.meter.update_pcm16(frame)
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

                        if !pre_roll.is_empty() {
                            self.utterance_buf.extend_from_slice(&pre_roll);
                            let _ = self.events.send(VoiceEvent::PcmChunk16k(pre_roll));
                        }
                        self.utterance_buf.extend_from_slice(frame);
                        let _ = self.events.send(VoiceEvent::PcmChunk16k(frame.to_vec()));
                    }
                    VadDecision::SpeechContinue => {
                        self.utterance_buf.extend_from_slice(frame);
                        let _ = self.events.send(VoiceEvent::PcmChunk16k(frame.to_vec()));
                    }
                    VadDecision::SpeechEnded => {
                        self.utterance_buf.extend_from_slice(frame);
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
                return self.vad.process_frame(&silent, echo);
            }
        }
        self.vad.process_frame(frame, echo)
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

        let adaptive_trim_rms = self.cfg.trim_threshold_rms.max(trim_noise * 1.6);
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
        let normalized = normalize_speech_pcm16(&final_pcm);
        let wav = encode_wav_pcm16(&normalized, TARGET_CAPTURE_SAMPLE_RATE, 1);
        let _ = self.events.send(VoiceEvent::UtteranceWav(wav));
    }

    fn finish_vad_utterance(&mut self) {
        self.vad_recording = false;
        self.ducker.restore_async();
        let _ = self.events.send(VoiceEvent::SpeechEnded);

        let raw = std::mem::take(&mut self.utterance_buf);
        if raw.is_empty() {
            return;
        }
        let adaptive_trim_rms = self
            .cfg
            .trim_threshold_rms
            .max(self.vad.noise_floor_rms() * 1.6);
        let trimmed = trim_silence_pcm16(
            &raw,
            TARGET_CAPTURE_SAMPLE_RATE,
            adaptive_trim_rms,
            self.cfg.trim_pad_ms,
        );
        if trimmed.is_empty() {
            return;
        }
        let normalized = normalize_speech_pcm16(&trimmed);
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
        enable_wasapi_communications_apo: bool,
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
                match open_and_run_capture(
                    preferred_device,
                    enable_wasapi_communications_apo,
                    processor,
                    Arc::clone(&active_device_name),
                    Arc::clone(&active_backend_name),
                    &ready_tx,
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

#[allow(clippy::too_many_arguments)]
fn open_and_run_capture(
    preferred_device: Option<String>,
    enable_wasapi_communications_apo: bool,
    processor: Arc<Mutex<CaptureProcessor>>,
    active_device_name: Arc<Mutex<Option<String>>>,
    active_backend_name: Arc<Mutex<Option<String>>>,
    ready_tx: &mpsc::Sender<Result<(), VoiceError>>,
    stop_rx: mpsc::Receiver<()>,
    stop_flag: Arc<AtomicBool>,
) -> Result<(), VoiceError> {
    let mut ready_sent = false;

    #[cfg(windows)]
    if enable_wasapi_communications_apo {
        match wasapi_comms::try_open_and_run(
            preferred_device.as_deref(),
            Arc::clone(&processor),
            Arc::clone(&active_device_name),
            Arc::clone(&active_backend_name),
            ready_tx,
            &mut ready_sent,
            Arc::clone(&stop_flag),
        ) {
            Ok(()) => return Ok(()),
            Err(reason) => {
                if stop_flag.load(Ordering::Acquire) {
                    return Ok(());
                }
                warn!(
                    reason = %reason,
                    "Opt-in WASAPI Communications capture failed/disconnected; falling back seamlessly to self-healing cpal"
                );
            }
        }
    }
    #[cfg(not(windows))]
    let _ = enable_wasapi_communications_apo;

    open_and_run_cpal_capture(
        preferred_device,
        processor,
        active_device_name,
        active_backend_name,
        ready_tx,
        &mut ready_sent,
        stop_rx,
        stop_flag,
    )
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

#[cfg(windows)]
mod wasapi_comms {
    use super::*;
    use std::ffi::c_void;
    use std::ptr::{addr_of, read_unaligned};
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::Audio::{
        eCapture, eCommunications, eConsole, AudioCategory_Communications, AudioClientProperties,
        IAudioCaptureClient, IAudioClient2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        AUDCLNT_STREAMOPTIONS_NONE, DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
    };
    use windows::Win32::Media::KernelStreaming::{
        KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    const WAVE_FORMAT_PCM_TAG: u32 = 1;
    const WAVE_FORMAT_IEEE_FLOAT_TAG: u32 = 3;
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID: GUID =
        GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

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

    struct EventHandleGuard(HANDLE);
    impl Drop for EventHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum SampleKind {
        F32,
        I16,
    }

    fn device_friendly_name(device: &IMMDevice) -> Option<String> {
        let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
        let prop = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.ok()?;
        let pwstr = unsafe { PropVariantToStringAlloc(&prop) }.ok()?;
        if pwstr.is_null() {
            return None;
        }
        let s = unsafe { pwstr.to_string().ok() };
        unsafe { CoTaskMemFree(Some(pwstr.0 as *const c_void)) };
        s
    }

    fn select_wasapi_capture_device(
        enumerator: &IMMDeviceEnumerator,
        preferred: Option<&str>,
    ) -> Result<(IMMDevice, String), String> {
        let default_dev = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
            .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eCommunications) })
            .ok();
        let default_name = default_dev.as_ref().and_then(device_friendly_name);

        let collection = unsafe { enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) }
            .map_err(|e| format!("EnumAudioEndpoints(eCapture) failed: {e}"))?;
        let count = unsafe { collection.GetCount() }
            .map_err(|e| format!("IMMDeviceCollection::GetCount failed: {e}"))?;

        let mut pool: Vec<(IMMDevice, String)> = Vec::with_capacity(count as usize);
        for i in 0..count {
            if let Ok(dev) = unsafe { collection.Item(i) } {
                if let Some(name) = device_friendly_name(&dev) {
                    pool.push((dev, name));
                }
            }
        }

        let names: Vec<String> = pool.iter().map(|(_, n)| n.clone()).collect();
        match choose_input_device(default_name.as_deref(), &names, preferred) {
            Some(InputDeviceChoice::UseDefault) => {
                if let Some(dev) = default_dev {
                    let name = default_name.unwrap_or_else(|| "unknown-mic".into());
                    Ok((dev, name))
                } else {
                    pool.into_iter()
                        .next()
                        .ok_or_else(|| "no active WASAPI capture endpoint found".into())
                }
            }
            Some(InputDeviceChoice::UseCandidate(idx)) => pool
                .into_iter()
                .nth(idx)
                .ok_or_else(|| "selected WASAPI capture endpoint index out of range".into()),
            None => Err("no active WASAPI capture endpoint found".into()),
        }
    }

    fn parse_mix_format(mix_fmt: *const WAVEFORMATEX) -> Result<(u32, u16, SampleKind), String> {
        if mix_fmt.is_null() {
            return Err("GetMixFormat returned null".into());
        }
        unsafe {
            let tag = read_unaligned(addr_of!((*mix_fmt).wFormatTag)) as u32;
            let channels = read_unaligned(addr_of!((*mix_fmt).nChannels));
            let sample_rate = read_unaligned(addr_of!((*mix_fmt).nSamplesPerSec));
            let bits = read_unaligned(addr_of!((*mix_fmt).wBitsPerSample));
            let cb_size = read_unaligned(addr_of!((*mix_fmt).cbSize));

            if channels == 0 || sample_rate == 0 {
                return Err("invalid WASAPI mix format (zero rate or channels)".into());
            }

            let kind = match tag {
                WAVE_FORMAT_IEEE_FLOAT_TAG if bits == 32 => SampleKind::F32,
                WAVE_FORMAT_PCM_TAG if bits == 16 => SampleKind::I16,
                WAVE_FORMAT_EXTENSIBLE if cb_size >= 22 => {
                    let ext = mix_fmt as *const WAVEFORMATEXTENSIBLE;
                    let sub_format = read_unaligned(addr_of!((*ext).SubFormat));
                    if sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID && bits == 32 {
                        SampleKind::F32
                    } else if sub_format == KSDATAFORMAT_SUBTYPE_PCM && bits == 16 {
                        SampleKind::I16
                    } else {
                        return Err(format!(
                            "unsupported WAVEFORMATEXTENSIBLE subformat ({bits}-bit)"
                        ));
                    }
                }
                other => {
                    return Err(format!(
                        "unsupported WASAPI format tag={other} bits={bits}"
                    ));
                }
            };

            Ok((sample_rate, channels, kind))
        }
    }

    pub fn try_open_and_run(
        preferred: Option<&str>,
        processor: Arc<Mutex<CaptureProcessor>>,
        active_device_name: Arc<Mutex<Option<String>>>,
        active_backend_name: Arc<Mutex<Option<String>>>,
        ready_tx: &mpsc::Sender<Result<(), VoiceError>>,
        ready_sent: &mut bool,
        stop_flag: Arc<AtomicBool>,
    ) -> Result<(), String> {
        let _com = ComMtaGuard::enter();
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .map_err(|e| format!("MMDeviceEnumerator init failed: {e}"))?;

        let (device, dev_name) = select_wasapi_capture_device(&enumerator, preferred)?;

        let audio_client: IAudioClient2 =
            unsafe { device.Activate(CLSCTX_ALL, None) }
                .map_err(|e| format!("Activate(IAudioClient2) failed: {e}"))?;

        // Enable Windows Voice Communications APO (hardware AEC + AI noise suppression when
        // provided by Realtek / Intel SST drivers).
        let props = AudioClientProperties {
            cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
            bIsOffload: false.into(),
            eCategory: AudioCategory_Communications,
            Options: AUDCLNT_STREAMOPTIONS_NONE,
        };
        unsafe { audio_client.SetClientProperties(&props) }
            .map_err(|e| format!("SetClientProperties(AudioCategory_Communications) failed: {e}"))?;

        let mix_fmt = unsafe { audio_client.GetMixFormat() }
            .map_err(|e| format!("GetMixFormat failed: {e}"))?;
        let _fmt_guard = CoTaskMemGuard(mix_fmt as *mut c_void);

        let (in_rate, in_channels, sample_kind) = parse_mix_format(mix_fmt)?;

        unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                0,
                0,
                mix_fmt,
                None,
            )
        }
        .map_err(|e| format!("IAudioClient2::Initialize(SHARED|EVENTCALLBACK) failed: {e}"))?;

        let raw_event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| format!("CreateEventW failed: {e}"))?;
        let event = EventHandleGuard(raw_event);

        unsafe { audio_client.SetEventHandle(event.0) }
            .map_err(|e| format!("SetEventHandle failed: {e}"))?;

        let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }
            .map_err(|e| format!("GetService(IAudioCaptureClient) failed: {e}"))?;

        unsafe { audio_client.Start() }.map_err(|e| format!("IAudioClient2::Start failed: {e}"))?;

        info!(
            device = %dev_name,
            sample_rate = in_rate,
            channels = in_channels,
            format = ?sample_kind,
            backend = "wasapi-communications",
            "Starting Windows WASAPI AudioCategory_Communications capture"
        );

        if let Ok(mut name_guard) = active_device_name.lock() {
            *name_guard = Some(dev_name);
        }
        if let Ok(mut backend_guard) = active_backend_name.lock() {
            *backend_guard = Some("wasapi-communications".into());
        }

        if !*ready_sent {
            let _ = ready_tx.send(Ok(()));
            *ready_sent = true;
        }

        let mut resampler =
            LinearResampler::new(in_rate, in_channels, TARGET_CAPTURE_SAMPLE_RATE);
        let mut f32_scratch: Vec<f32> = Vec::with_capacity(2048);
        let mut i16_scratch: Vec<i16> = Vec::with_capacity(2048);
        let mut runtime_error: Option<String> = None;
        let mut consecutive_get_buf_errors: u32 = 0;

        while !stop_flag.load(Ordering::Acquire) && runtime_error.is_none() {
            // Wake immediately on every WASAPI audio buffer event, or check stop_flag every 20ms.
            unsafe {
                let _ = WaitForSingleObject(event.0, 20);
            }
            if stop_flag.load(Ordering::Acquire) {
                break;
            }

            loop {
                let packet_frames = match unsafe { capture_client.GetNextPacketSize() } {
                    Ok(n) => n,
                    Err(e) => {
                        warn!("WASAPI GetNextPacketSize error (falling back to cpal): {e}");
                        runtime_error = Some(format!("WASAPI GetNextPacketSize failed: {e}"));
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
                    capture_client.GetBuffer(
                        &mut data_ptr,
                        &mut num_frames,
                        &mut flags,
                        None,
                        None,
                    )
                } {
                    consecutive_get_buf_errors += 1;
                    warn!(
                        consecutive_get_buf_errors,
                        "WASAPI GetBuffer error: {e}"
                    );
                    if consecutive_get_buf_errors >= 5 {
                        runtime_error = Some(format!("WASAPI GetBuffer failed repeatedly: {e}"));
                    }
                    break;
                }
                consecutive_get_buf_errors = 0;

                let total_samples = (num_frames as usize).saturating_mul(in_channels as usize);
                let is_silent =
                    (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null();

                let pcm_16k = if total_samples == 0 {
                    Vec::new()
                } else {
                    match sample_kind {
                        SampleKind::F32 => {
                            f32_scratch.clear();
                            if is_silent {
                                f32_scratch.resize(total_samples, 0.0);
                            } else {
                                let byte_len = total_samples * 4;
                                let bytes = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                                f32_scratch.reserve(total_samples);
                                for &chunk in bytes.as_chunks::<4>().0 {
                                    f32_scratch.push(f32::from_ne_bytes(chunk));
                                }
                            }
                            resampler.process_interleaved_f32(&f32_scratch)
                        }
                        SampleKind::I16 => {
                            i16_scratch.clear();
                            if is_silent {
                                i16_scratch.resize(total_samples, 0);
                            } else {
                                let byte_len = total_samples * 2;
                                let bytes = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                                i16_scratch.reserve(total_samples);
                                for &chunk in bytes.as_chunks::<2>().0 {
                                    i16_scratch.push(i16::from_ne_bytes(chunk));
                                }
                            }
                            resampler.process_interleaved_i16(&i16_scratch)
                        }
                    }
                };

                let _ = unsafe { capture_client.ReleaseBuffer(num_frames) };

                if !pcm_16k.is_empty() {
                    if let Ok(mut guard) = processor.lock() {
                        guard.push_pcm_16k(&pcm_16k);
                    }
                }
            }
        }

        let _ = unsafe { audio_client.Stop() };
        debug!("Stopped Windows WASAPI AudioCategory_Communications capture");
        if let Some(err) = runtime_error {
            Err(err)
        } else {
            Ok(())
        }
    }
}

/// Helper building an `Arc<dyn Fn() + Send + Sync>` barge-in hook for `CaptureProcessor`.
pub(crate) fn make_barge_in_callback(player: Arc<AudioPlayer>) -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(move || {
        let _ = player.stop_immediately();
    })
}

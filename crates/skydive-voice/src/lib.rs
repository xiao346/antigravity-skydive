//! `skydive-voice`: Echo-safe Windows microphone capture, 50Hz real-time Siri GlassOrb
//! amplitude stream, adaptive pure-Rust VAD with WASAPI loopback NLMS AEC, low-latency 24kHz
//! PCM & zero-key WinRT neural/OneCore speech synthesis with <5ms barge-in cutoff, local
//! `SenseVoice-Small int8` bilingual offline ASR via `sherpa-onnx` v2.0.4, one-click temporary
//! mic mute, and optional `"sky"` wake-word + continuous follow-up conversation window.

pub mod aec;
pub mod capture;
pub mod dsp;
pub mod ducking;
pub mod extension;
pub mod playback;
pub mod sensevoice;
pub mod sherpa_ffi;
pub mod stt;
pub mod tts;
pub mod vad;
pub mod wake;

pub use playback::AudioCue;
pub use sensevoice::{
    asr_storage_root, current_provision_status, ensure_sensevoice_ready_async,
    postprocess_sensevoice_output, provision_sensevoice_blocking, ProvisionStatus,
    SenseVoiceAsrHook, SenseVoicePaths, ASR_STATUS_DOWNLOADING, ASR_STATUS_UNAVAILABLE,
    SENSEVOICE_ENGINE_NAME, SENSEVOICE_MODEL_BYTES, SENSEVOICE_TOKENS_BYTES,
};
pub use stt::{
    is_local_asr_ready, match_fast_command_phrase, sanitize_stt_transcript, FastSttWorker,
    SttTranscription, DEFAULT_FAST_STT_TIMEOUT_MS, FAST_COMMAND_PHRASES,
};
pub use wake::{
    is_dismissal_phrase, match_and_strip_wake_word, WakeConversationTracker, WakeDecision,
    WakeMatch, WakeState,
};

use aec::{LoopbackReferenceBuffer, WasapiLoopbackCapture};
use capture::{make_barge_in_callback, CaptureConfig, CaptureProcessor, CaptureWorker};
use dsp::{
    decode_wav_pcm16, LinearResampler, PLAYBACK_PCM_SAMPLE_RATE, TARGET_CAPTURE_SAMPLE_RATE,
};
use ducking::SystemAudioDucker;
use extension::SpeechExtensionHooks;
use playback::{AudioPlayer, PlaybackTelemetry};
use skydive_protocol::VoiceTriggerMode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use thiserror::Error;
use tokio::sync::broadcast;
use tracing::{debug, warn};
use tts::{split_for_streaming_tts, NativeTtsSession, TtsConfig};
use vad::EchoContext;

/// Errors returned by `skydive-voice` operations.
#[derive(Debug, Error)]
pub enum VoiceError {
    #[error("audio device unavailable: {0}")]
    DeviceUnavailable(String),
    #[error("audio capture failed: {0}")]
    CaptureFailed(String),
    #[error("audio playback failed: {0}")]
    PlaybackFailed(String),
    #[error("speech synthesis failed: {0}")]
    TtsFailed(String),
    #[error("invalid audio format: {0}")]
    AudioFormat(String),
}

/// Snapshot of the voice engine runtime state.
#[derive(Debug, Clone)]
pub struct VoiceStatus {
    pub trigger_mode: VoiceTriggerMode,
    pub mic_active: bool,
    pub speaking: bool,
}

/// Live events emitted by [`VoiceEngine`] over a multi-subscriber `tokio::sync::broadcast` bus.
#[derive(Debug, Clone)]
pub enum VoiceEvent {
    /// Normalized `0.0..=1.0` smoothed RMS level emitted ~50Hz while capturing,
    /// driving the frontend Apple Siri GlassOrb petal expansion in real time.
    Amplitude(f32),
    /// Live 16kHz mono 16-bit PCM chunk (typically 320 samples / 20ms) for realtime WS brains
    /// such as Qwen-Omni-Realtime or Google Gemini Live.
    PcmChunk16k(Vec<i16>),
    /// Complete silence-trimmed 16kHz mono RIFF/WAV bytes produced on Right Alt PTT release
    /// or Hands-Free VAD end-of-utterance (ready to send inline to `agy acp`).
    UtteranceWav(Vec<u8>),
    /// Push-to-Talk recording contained no audible signal (dead/muted/unplugged microphone),
    /// so blank audio was suppressed instead of emitting `UtteranceWav`.
    SilentCapture { duration_ms: u32, peak_rms: f32 },
    /// User started speaking (Right Alt pressed or VAD detected speech onset).
    SpeechStarted,
    /// User finished speaking (Right Alt released or VAD detected end of utterance).
    SpeechEnded,
    /// User interrupted active AI speech playback (instant <5ms TTS cutoff triggered).
    BargeInDetected,
    /// Tracks whether AI TTS / PCM playback is currently outputting audio (`true` = speaking).
    PlaybackState(bool),
}

/// Returns `true` if a RIFF/WAVE PCM buffer contains any audible signal.
///
/// Decodes WAV PCM16 and checks if any 20ms frame has RMS >= `0.0015` OR peak `|sample| >= 48`
/// — ultra-conservative so soft/far-field human voices (`0.005..0.008` RMS) always pass while
/// muted/unplugged/wrong-jack mics producing digital zero or tiny floor `< 0.0015` are caught.
pub fn wav_has_audible_signal(wav_bytes: &[u8]) -> bool {
    let Ok(decoded) = decode_wav_pcm16(wav_bytes) else {
        return false;
    };
    dsp::pcm16_has_audible_signal(&decoded.samples, decoded.sample_rate, decoded.channels)
}

fn normalize_preferred_input_device(preferred: Option<String>) -> Option<String> {
    preferred
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Top-level configuration for [`VoiceEngine`].
#[derive(Debug, Clone)]
pub struct VoiceConfig {
    pub trigger_mode: VoiceTriggerMode,
    pub capture: CaptureConfig,
    pub tts: TtsConfig,
    /// Broadcast channel capacity for [`VoiceEvent`] subscribers (default 256).
    pub event_channel_capacity: usize,
    /// When `true`, skips opening OS hardware input/output devices and returns
    /// `VoiceError::DeviceUnavailable` cleanly (ideal for headless tests).
    pub disable_hardware_audio: bool,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            trigger_mode: VoiceTriggerMode::PushToTalkRightAlt,
            capture: CaptureConfig::default(),
            tts: TtsConfig::default(),
            event_channel_capacity: 1024,
            disable_hardware_audio: false,
        }
    }
}

enum TtsJob {
    Prewarm,
    Speak { text: String, generation: u64 },
    Shutdown,
}

struct TtsWorker {
    tx: mpsc::Sender<TtsJob>,
    thread: Option<JoinHandle<()>>,
}

impl TtsWorker {
    fn spawn(
        tts_cfg: TtsConfig,
        player: Arc<AudioPlayer>,
        telemetry: Arc<PlaybackTelemetry>,
        extensions: Arc<Mutex<SpeechExtensionHooks>>,
        events: broadcast::Sender<VoiceEvent>,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<TtsJob>();
        let thread = std::thread::Builder::new()
            .name("skydive-voice-tts".into())
            .spawn(move || {
                let mut session = NativeTtsSession::new();
                while let Ok(job) = rx.recv() {
                    match job {
                        TtsJob::Shutdown => break,
                        TtsJob::Prewarm => {
                            session.prewarm(&tts_cfg);
                        }
                        TtsJob::Speak { text, generation } => {
                            struct PendingTtsGuard {
                                telemetry: Arc<PlaybackTelemetry>,
                                events: broadcast::Sender<VoiceEvent>,
                                generation: u64,
                            }
                            impl Drop for PendingTtsGuard {
                                fn drop(&mut self) {
                                    // Release in-flight marker only if we still own the active generation.
                                    let _ = self.telemetry.tts_in_flight_gen.compare_exchange(
                                        self.generation,
                                        0,
                                        Ordering::AcqRel,
                                        Ordering::Relaxed,
                                    );
                                    let prev =
                                        self.telemetry.pending_tts_jobs.fetch_sub(1, Ordering::AcqRel);
                                    let remaining = prev.saturating_sub(1);
                                    // Guarantee callers waiting on PlaybackState(false) (e.g. wake
                                    // tracker busy-pause) are always released even when chunks were
                                    // empty, synthesis failed, or playback hardware was unavailable.
                                    if remaining == 0
                                        && self.telemetry.current_generation() == self.generation
                                        && !self.telemetry.is_playing.load(Ordering::Acquire)
                                        && self.telemetry.pending_play_cmds.load(Ordering::Acquire)
                                            == 0
                                    {
                                        let _ = self.events.send(VoiceEvent::PlaybackState(false));
                                    }
                                }
                            }
                            let _pending = PendingTtsGuard {
                                telemetry: Arc::clone(&telemetry),
                                events: events.clone(),
                                generation,
                            };

                            if telemetry.current_generation() != generation {
                                continue;
                            }

                            let chunks = split_for_streaming_tts(&text, tts_cfg.max_chunk_chars);
                            if chunks.is_empty() {
                                continue;
                            }

                            telemetry
                                .tts_in_flight_gen
                                .store(generation, Ordering::Release);

                            let hook = extensions.lock().ok().and_then(|g| g.tts.clone());
                            for clause in chunks {
                                if telemetry.current_generation() != generation {
                                    debug!("TTS generation cancelled before clause synthesis");
                                    break;
                                }
                                match session.synthesize_clause(&clause, &tts_cfg, hook.as_ref()) {
                                    Ok(audio) => {
                                        if telemetry.current_generation() != generation {
                                            debug!("TTS generation cancelled right after synthesis");
                                            break;
                                        }
                                        if !audio.samples.is_empty() {
                                            if let Err(e) = player.play_pcm_for_gen(
                                                audio.samples,
                                                audio.sample_rate,
                                                audio.channels,
                                                generation,
                                                false,
                                            ) {
                                                warn!("TTS audio playback failed: {e}");
                                                break;
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        warn!("TTS synthesis clause failed: {e}");
                                    }
                                }
                            }
                        }
                    }
                }
            })
            .ok();

        Self { tx, thread }
    }
}

impl Drop for TtsWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(TtsJob::Shutdown);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

struct VoiceEngineInner {
    config: VoiceConfig,
    trigger_mode: Mutex<VoiceTriggerMode>,
    events: broadcast::Sender<VoiceEvent>,
    telemetry: Arc<PlaybackTelemetry>,
    ducker: Arc<SystemAudioDucker>,
    player: Arc<AudioPlayer>,
    tts_worker: TtsWorker,
    stt_worker: FastSttWorker,
    extensions: Arc<Mutex<SpeechExtensionHooks>>,
    processor: Arc<Mutex<CaptureProcessor>>,
    capture_worker: Mutex<Option<CaptureWorker>>,
    loopback_buffer: Arc<LoopbackReferenceBuffer>,
    loopback_worker: Mutex<Option<WasapiLoopbackCapture>>,
    capturing: Arc<AtomicBool>,
    ptt_active_flag: Arc<AtomicBool>,
    mic_muted: Arc<AtomicBool>,
    preferred_input_device: Arc<Mutex<Option<String>>>,
    device_change_gen: Arc<AtomicU64>,
    active_input_device: Arc<Mutex<Option<String>>>,
    active_capture_backend: Arc<Mutex<Option<String>>>,
}

impl Drop for VoiceEngineInner {
    fn drop(&mut self) {
        self.ducker.set_peak_monitoring(false);
        if let Ok(mut lb) = self.loopback_worker.lock() {
            let _ = lb.take();
        }
        self.loopback_buffer.clear();
        if let Ok(mut guard) = self.capture_worker.lock() {
            let _ = guard.take();
        }
        self.capturing.store(false, Ordering::Release);
        self.ptt_active_flag.store(false, Ordering::Release);
        if let Ok(mut dev) = self.active_input_device.lock() {
            *dev = None;
        }
        if let Ok(mut backend) = self.active_capture_backend.lock() {
            *backend = None;
        }
        // CRITICAL RAII SAFETY: synchronously restore any ducked external audio sessions
        // before VoiceEngineInner finishes dropping so user apps are never left quiet!
        self.ducker.restore_immediate();
        let _ = self.player.stop_immediately();
    }
}

/// Echo-safe voice & live amplitude pipeline controller.
///
/// Cheaply `Clone`able and `Send + Sync` so it can be stored directly inside Tauri's `AppState`
/// and shared across the Win32 Alt/F2 hook, UI mic button, GlassOrb amplitude emitter, and AI brains.
#[derive(Clone)]
pub struct VoiceEngine {
    inner: Arc<VoiceEngineInner>,
}

impl VoiceEngine {
    /// Creates a new `VoiceEngine`. Never panics even when no audio device is connected.
    pub fn new(config: VoiceConfig) -> Self {
        let cap = config.event_channel_capacity.max(32);
        let (events, _) = broadcast::channel(cap);
        let telemetry = Arc::new(PlaybackTelemetry::new(config.disable_hardware_audio));
        let ducker = Arc::new(SystemAudioDucker::with_peak_sink(
            !config.disable_hardware_audio,
            Arc::clone(&telemetry.system_playback_rms_bits),
        ));
        let player = Arc::new(AudioPlayer::spawn(Arc::clone(&telemetry), events.clone()));
        let extensions = Arc::new(Mutex::new(SpeechExtensionHooks::default()));
        let tts_worker = TtsWorker::spawn(
            config.tts.clone(),
            Arc::clone(&player),
            Arc::clone(&telemetry),
            Arc::clone(&extensions),
            events.clone(),
        );
        let stt_worker =
            FastSttWorker::with_extensions(config.disable_hardware_audio, Arc::clone(&extensions));
        let ptt_active_flag = Arc::new(AtomicBool::new(false));
        let mic_muted = Arc::new(AtomicBool::new(false));
        let loopback_buffer = Arc::new(LoopbackReferenceBuffer::new());
        let on_barge_in = make_barge_in_callback(Arc::clone(&player));
        let processor = Arc::new(Mutex::new(CaptureProcessor::new(
            config.capture.clone(),
            config.trigger_mode,
            events.clone(),
            Arc::clone(&telemetry),
            Arc::clone(&extensions),
            Arc::clone(&ptt_active_flag),
            Arc::clone(&mic_muted),
            Arc::clone(&ducker),
            Arc::clone(&loopback_buffer),
            on_barge_in,
        )));

        let initial_preferred =
            normalize_preferred_input_device(config.capture.preferred_input_device.clone());
        Self {
            inner: Arc::new(VoiceEngineInner {
                trigger_mode: Mutex::new(config.trigger_mode),
                config,
                events,
                telemetry,
                ducker,
                player,
                tts_worker,
                stt_worker,
                extensions,
                processor,
                capture_worker: Mutex::new(None),
                loopback_buffer,
                loopback_worker: Mutex::new(None),
                capturing: Arc::new(AtomicBool::new(false)),
                ptt_active_flag,
                mic_muted,
                preferred_input_device: Arc::new(Mutex::new(initial_preferred)),
                device_change_gen: Arc::new(AtomicU64::new(0)),
                active_input_device: Arc::new(Mutex::new(None)),
                active_capture_backend: Arc::new(Mutex::new(None)),
            }),
        }
    }

    /// Creates a `VoiceEngine` with default Push-to-Talk (Right Alt) configuration.
    pub fn with_default_config() -> Self {
        Self::new(VoiceConfig::default())
    }

    /// Subscribes to the live [`VoiceEvent`] broadcast stream.
    pub fn subscribe(&self) -> broadcast::Receiver<VoiceEvent> {
        self.inner.events.subscribe()
    }

    /// Starts real Windows microphone capture via `cpal`.
    ///
    /// Idempotent if already capturing. Returns `Err(VoiceError::DeviceUnavailable)` cleanly
    /// if no audio input device exists (or hardware audio is disabled).
    pub fn start_capture(&self) -> Result<(), VoiceError> {
        if self.inner.config.disable_hardware_audio {
            return Err(VoiceError::DeviceUnavailable(
                "hardware audio capture disabled".into(),
            ));
        }

        let mut guard = self
            .inner
            .capture_worker
            .lock()
            .map_err(|_| VoiceError::CaptureFailed("capture state mutex poisoned".into()))?;
        if guard.is_some() && self.inner.capturing.load(Ordering::Acquire) {
            return Ok(());
        }

        let worker = CaptureWorker::spawn(
            Arc::clone(&self.inner.preferred_input_device),
            Arc::clone(&self.inner.device_change_gen),
            Arc::clone(&self.inner.processor),
            Arc::clone(&self.inner.capturing),
            Arc::clone(&self.inner.active_input_device),
            Arc::clone(&self.inner.active_capture_backend),
        )?;
        self.inner.capturing.store(true, Ordering::Release);
        *guard = Some(worker);
        drop(guard);
        self.sync_peak_monitoring();
        Ok(())
    }

    fn sync_peak_monitoring(&self) {
        let mode = self
            .inner
            .trigger_mode
            .lock()
            .map(|g| *g)
            .unwrap_or(self.inner.config.trigger_mode);
        let should_monitor =
            self.is_capturing() && mode == VoiceTriggerMode::HandsFreeVad;
        self.inner.ducker.set_peak_monitoring(should_monitor);

        // Passive WASAPI loopback reference capture ONLY runs while capturing in Hands-Free VAD
        // mode -> exact 0% CPU overhead in Push-to-Talk (Alt) mode!
        if let Ok(mut lb_guard) = self.inner.loopback_worker.lock() {
            if should_monitor && !self.inner.config.disable_hardware_audio {
                let already_running = lb_guard.as_ref().is_some_and(|w| w.is_running());
                if !already_running {
                    let _ = lb_guard.take();
                    self.inner.loopback_buffer.clear();
                    match WasapiLoopbackCapture::spawn(Arc::clone(&self.inner.loopback_buffer)) {
                        Ok(worker) => {
                            *lb_guard = Some(worker);
                        }
                        Err(e) => {
                            warn!("WASAPI loopback AEC reference unavailable (continuing capture): {e}");
                        }
                    }
                }
            } else {
                let _ = lb_guard.take();
                self.inner.loopback_buffer.clear();
            }
        }
    }

    /// Returns `true` if passive WASAPI loopback reference capture for Hands-Free AEC is running.
    pub fn is_loopback_active(&self) -> bool {
        self.inner
            .loopback_worker
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|w| w.is_running()))
            .unwrap_or(false)
    }

    /// Returns the currently configured preferred input device override (`None` = auto-follow
    /// Windows system default microphone).
    pub fn preferred_input_device(&self) -> Option<String> {
        self.inner
            .preferred_input_device
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Updates the preferred microphone input device at runtime without restarting the engine.
    ///
    /// Empty or whitespace-only strings are normalized to `None` (auto-follow Windows system
    /// default). When currently capturing, wakes the capture worker non-blockingly so it
    /// re-evaluates and reconnects ONLY if the resolved target device actually changed.
    pub fn set_preferred_input_device(&self, preferred: Option<String>) -> Result<(), VoiceError> {
        let normalized = normalize_preferred_input_device(preferred);
        {
            let mut guard = self
                .inner
                .preferred_input_device
                .lock()
                .map_err(|_| {
                    VoiceError::CaptureFailed("preferred_input_device mutex poisoned".into())
                })?;
            *guard = normalized;
        }
        self.inner.device_change_gen.fetch_add(1, Ordering::AcqRel);
        if self.is_capturing() {
            if let Ok(worker_guard) = self.inner.capture_worker.lock() {
                if let Some(ref worker) = *worker_guard {
                    worker.notify_device_change();
                }
            }
        }
        Ok(())
    }

    /// Returns the exact OS input microphone device name currently opened by `start_capture()`.
    pub fn active_input_device_name(&self) -> Option<String> {
        self.inner
            .active_input_device
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Returns the active microphone capture backend name (e.g., `"cpal"`).
    pub fn active_capture_backend(&self) -> Option<String> {
        self.inner
            .active_capture_backend
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Returns `true` if one or more external system audio sessions are currently ducked.
    pub fn is_system_audio_ducked(&self) -> bool {
        self.inner.ducker.is_ducked()
    }

    /// Stops microphone capture and releases the OS audio input stream cleanly.
    pub fn stop_capture(&self) {
        self.inner.ducker.set_peak_monitoring(false);
        if let Ok(mut lb) = self.inner.loopback_worker.lock() {
            let _ = lb.take();
        }
        self.inner.loopback_buffer.clear();
        if let Ok(mut guard) = self.inner.capture_worker.lock() {
            let _ = guard.take();
        }
        self.inner.capturing.store(false, Ordering::Release);
        if let Ok(mut dev) = self.inner.active_input_device.lock() {
            *dev = None;
        }
        if let Ok(mut backend) = self.inner.active_capture_backend.lock() {
            *backend = None;
        }
        if let Ok(mut proc) = self.inner.processor.lock() {
            proc.set_ptt_active(false);
            proc.reset_aec();
        }
        self.inner.ducker.restore_immediate();
        let _ = self.inner.events.send(VoiceEvent::Amplitude(0.0));
    }

    /// Switches live between `VoiceTriggerMode::PushToTalkRightAlt` and `VoiceTriggerMode::HandsFreeVad`.
    ///
    /// Automatically clears temporary mic mute when switching to Push-to-Talk so PTT is never
    /// silently muted.
    pub fn set_trigger_mode(&self, mode: VoiceTriggerMode) {
        if mode == VoiceTriggerMode::PushToTalkRightAlt {
            self.inner.mic_muted.store(false, Ordering::Release);
        }
        if let Ok(mut m) = self.inner.trigger_mode.lock() {
            *m = mode;
        }
        if let Ok(mut proc) = self.inner.processor.lock() {
            proc.set_trigger_mode(mode);
        }
        self.sync_peak_monitoring();
    }

    /// Sets one-click temporary microphone mute ("临时闭麦") for Hands-Free mode while keeping
    /// the underlying `cpal` stream open and warm for instantaneous 0ms unmuting.
    ///
    /// Returns the new muted state.
    pub fn set_muted(&self, muted: bool) -> bool {
        if let Ok(mut proc) = self.inner.processor.lock() {
            proc.set_muted(muted)
        } else {
            self.inner.mic_muted.store(muted, Ordering::Release);
            muted
        }
    }

    /// Toggles one-click temporary microphone mute ("临时闭麦") and returns the new muted state.
    pub fn toggle_mute(&self) -> bool {
        if let Ok(mut proc) = self.inner.processor.lock() {
            let next = !self.inner.mic_muted.load(Ordering::Acquire);
            proc.set_muted(next)
        } else {
            let prev = self.inner.mic_muted.fetch_xor(true, Ordering::AcqRel);
            !prev
        }
    }

    /// Returns `true` when temporary microphone mute ("临时闭麦") is currently active.
    pub fn is_muted(&self) -> bool {
        self.inner.mic_muted.load(Ordering::Acquire)
    }

    /// Returns the current local ASR engine status string (`"sensevoice-small-int8"`,
    /// `"downloading"`, `"unavailable"`, or custom `OfflineAsrHook::name`).
    pub fn asr_engine_status(&self) -> String {
        self.inner.stt_worker.engine_status()
    }

    /// Returns `true` once the local ASR recognizer is loaded and warm in RAM.
    pub fn is_asr_loaded(&self) -> bool {
        self.inner.stt_worker.is_loaded()
    }

    /// Attaches a lock-free hardware keyboard/mouse activity timestamp probe (`now_ms()`)
    /// so Hands-Free VAD suppresses accidental keyboard typing and mouse-click false triggers.
    pub fn set_input_activity_probe(&self, probe: Arc<dyn Fn() -> u64 + Send + Sync>) {
        if let Ok(mut proc) = self.inner.processor.lock() {
            proc.set_input_activity_probe(probe);
        }
    }

    /// Records a physical keyboard/mouse click timestamp (`now_ms()`) directly into the capture
    /// processor (primarily for deterministic anti-keystroke tests).
    pub fn notify_physical_input_activity_ms(&self, ts_ms: u64) {
        if let Ok(proc) = self.inner.processor.lock() {
            proc.notify_physical_input_activity_ms(ts_ms);
        }
    }

    /// Sets Push-to-Talk hold state (wire directly to `HookSignal::PushToTalkChanged`).
    ///
    /// If `active == true` and microphone capture has not been started yet, lazily attempts to
    /// open the microphone so PTT works even without an explicit earlier `start_capture()` call.
    pub fn set_ptt_active(&self, active: bool) {
        if active && !self.is_capturing() && !self.inner.config.disable_hardware_audio {
            if let Err(e) = self.start_capture() {
                warn!("Lazy PTT start_capture failed: {e}");
            }
        }
        if let Ok(mut proc) = self.inner.processor.lock() {
            proc.set_ptt_active(active);
        }
    }

    /// Returns `true` if a Push-to-Talk or click-to-talk listening session is currently active.
    pub fn is_ptt_active(&self) -> bool {
        self.inner.ptt_active_flag.load(Ordering::Acquire)
    }

    /// Convenience toggle for UI microphone buttons:
    /// - Click once -> starts listening immediately (seeding the 280ms pre-roll buffer, ducking
    ///   loud system audio) with adaptive automatic submission after ~1.4s of trailing pause once
    ///   speech is detected.
    /// - Click again -> finishes immediately and emits normalized `VoiceEvent::UtteranceWav`.
    ///
    /// Returns `true` if listening is now active, `false` if stopped.
    pub fn toggle_ptt(&self) -> bool {
        if !self.is_ptt_active()
            && !self.is_capturing()
            && !self.inner.config.disable_hardware_audio
        {
            if let Err(e) = self.start_capture() {
                warn!("Lazy toggle_ptt start_capture failed: {e}");
            }
        }
        if let Ok(mut proc) = self.inner.processor.lock() {
            proc.toggle_ptt()
        } else {
            false
        }
    }

    /// Warms up WinRT `SpeechSynthesizer`, voice selection, WASAPI output stream, and local
    /// `SenseVoice-Small int8` offline ASR in background threads at app startup (100% non-blocking).
    pub fn prewarm_tts(&self) {
        if !self.inner.config.disable_hardware_audio {
            let _ = self.inner.tts_worker.tx.send(TtsJob::Prewarm);
            self.inner.player.prewarm();
            self.inner.stt_worker.prewarm();
        }
    }

    /// Warms up (and auto-provisions if uncached) the local `SenseVoice-Small int8` offline ASR
    /// recognizer in the background (100% non-blocking).
    pub fn prewarm_stt(&self) {
        if !self.inner.config.disable_hardware_audio {
            self.inner.stt_worker.prewarm();
        }
    }

    /// Speaks natural Chinese/English text using zero-key Windows native WinRT SpeechSynthesis
    /// (or mounted `OfflineTtsHook`), interrupting any previous speech cleanly.
    ///
    /// Strictly non-blocking fire-and-forget onto `TtsWorker` so captions and desktop actions
    /// execute 100% concurrently with the spoken acknowledgment.
    pub fn speak_text(&self, text: impl Into<String>) -> Result<(), VoiceError> {
        let text = text.into();
        if text.trim().is_empty() {
            return Ok(());
        }
        let generation = self.inner.player.stop_immediately();
        self.inner
            .telemetry
            .pending_tts_jobs
            .fetch_add(1, Ordering::AcqRel);
        if self
            .inner
            .tts_worker
            .tx
            .send(TtsJob::Speak { text, generation })
            .is_err()
        {
            self.inner
                .telemetry
                .pending_tts_jobs
                .fetch_sub(1, Ordering::AcqRel);
            return Err(VoiceError::TtsFailed(
                "TTS worker thread unavailable".into(),
            ));
        }
        Ok(())
    }

    /// Enqueues an additional text clause onto the current active speech stream without
    /// cutting off currently playing sentences (strictly non-blocking, ideal for streaming LLM
    /// `SpeakClause` events).
    pub fn enqueue_speech_text(&self, text: impl Into<String>) -> Result<(), VoiceError> {
        let text = text.into();
        if text.trim().is_empty() {
            return Ok(());
        }
        let generation = self.inner.telemetry.current_generation();
        self.inner
            .telemetry
            .pending_tts_jobs
            .fetch_add(1, Ordering::AcqRel);
        if self
            .inner
            .tts_worker
            .tx
            .send(TtsJob::Speak { text, generation })
            .is_err()
        {
            self.inner
                .telemetry
                .pending_tts_jobs
                .fetch_sub(1, Ordering::AcqRel);
            return Err(VoiceError::TtsFailed(
                "TTS worker thread unavailable".into(),
            ));
        }
        Ok(())
    }

    /// Plays a live 24kHz mono `i16` PCM chunk via `rodio` (for Gemini Live / Qwen-Omni audio).
    pub fn play_pcm_24k(&self, samples: &[i16]) -> Result<(), VoiceError> {
        self.play_pcm(samples, PLAYBACK_PCM_SAMPLE_RATE, 1)
    }

    /// Plays arbitrary sample-rate/channel `i16` PCM samples via `rodio` (strictly non-blocking
    /// fire-and-forget enqueue so realtime audio never stalls the Tokio event loop).
    pub fn play_pcm(
        &self,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
    ) -> Result<(), VoiceError> {
        if samples.is_empty() {
            return Ok(());
        }
        if self.inner.config.disable_hardware_audio {
            return Err(VoiceError::DeviceUnavailable(
                "hardware audio output disabled".into(),
            ));
        }
        let generation = self.inner.telemetry.current_generation();
        self.inner
            .player
            .play_pcm_for_gen(samples.to_vec(), sample_rate, channels, generation, false)
    }

    /// Plays a delicate, silky 45ms crystalline audio chime (`ListenStart` / `ListenEnd`),
    /// strictly non-blocking and silently skipped when `disable_hardware_audio` is `true`.
    pub fn play_cue(&self, cue: AudioCue) {
        if !self.inner.config.disable_hardware_audio {
            self.inner.player.play_cue(cue);
        }
    }

    /// Instant <5ms speech cutoff: atomically invalidates active audio sources in the `rodio`
    /// mixer callback, clears queued audio, aborts in-flight TTS clauses, and emits
    /// `VoiceEvent::PlaybackState(false)`.
    pub fn stop_speaking(&self) {
        let _ = self.inner.player.stop_immediately();
    }

    /// Adjusts output playback volume (`0.0..=2.0`, default `1.0`).
    pub fn set_volume(&self, volume: f32) {
        self.inner.player.set_volume(volume);
    }

    /// Installs optional offline speech pack hooks (e.g., `sherpa-onnx` ASR/TTS/VAD).
    pub fn set_extension_hooks(&self, hooks: SpeechExtensionHooks) {
        if let Ok(mut guard) = self.inner.extensions.lock() {
            *guard = hooks;
        }
    }

    /// Transcribes a 16kHz mono PCM buffer if an [`extension::OfflineAsrHook`] is installed.
    pub fn transcribe_offline_16k(&self, pcm_16k: &[i16]) -> Result<Option<String>, VoiceError> {
        let hook = self
            .inner
            .extensions
            .lock()
            .ok()
            .and_then(|g| g.asr.clone());
        match hook {
            Some(asr) => asr.transcribe_16k(pcm_16k).map(Some),
            None => Ok(None),
        }
    }

    /// Runs local `SenseVoice-Small int8` (or mounted [`extension::OfflineAsrHook`]) ONCE on
    /// clean 16kHz mono PCM and returns BOTH the clean bilingual open transcript AND any matched
    /// canonical local fast command.
    pub fn transcribe_and_match_fast_pcm_16k(&self, pcm_16k: &[i16]) -> SttTranscription {
        self.inner.stt_worker.transcribe_and_match_fast(
            pcm_16k,
            Duration::from_millis(DEFAULT_FAST_STT_TIMEOUT_MS),
        )
    }

    /// Runs local `SenseVoice-Small int8` (or mounted [`extension::OfflineAsrHook`]) ONCE on
    /// RIFF/WAVE bytes (auto-resampling to 16kHz mono if needed) and returns BOTH the clean open
    /// transcript AND any matched canonical local fast command.
    pub fn transcribe_and_match_fast_wav(&self, wav_bytes: &[u8]) -> SttTranscription {
        let Ok(decoded) = decode_wav_pcm16(wav_bytes) else {
            return SttTranscription {
                text: String::new(),
                fast_command: None,
                latency_ms: 0,
                engine: self.asr_engine_status(),
            };
        };
        if decoded.samples.is_empty() {
            return SttTranscription {
                text: String::new(),
                fast_command: None,
                latency_ms: 0,
                engine: self.asr_engine_status(),
            };
        }
        let pcm_16k =
            if decoded.sample_rate == TARGET_CAPTURE_SAMPLE_RATE && decoded.channels == 1 {
                decoded.samples
            } else {
                let mut resampler = LinearResampler::new(
                    decoded.sample_rate,
                    decoded.channels,
                    TARGET_CAPTURE_SAMPLE_RATE,
                );
                resampler.process_interleaved_i16(&decoded.samples)
            };
        self.transcribe_and_match_fast_pcm_16k(&pcm_16k)
    }

    /// Open high-accuracy bilingual ZH+EN offline transcription with punctuation & ITN for
    /// 16kHz mono PCM.
    pub fn transcribe_pcm_16k(&self, pcm_16k: &[i16]) -> Option<String> {
        let res = self.transcribe_and_match_fast_pcm_16k(pcm_16k);
        if res.text.is_empty() {
            None
        } else {
            Some(res.text)
        }
    }

    /// Open high-accuracy bilingual ZH+EN offline transcription with punctuation & ITN for
    /// RIFF/WAVE bytes (auto-resamples to 16kHz mono if needed).
    pub fn transcribe_wav(&self, wav_bytes: &[u8]) -> Option<String> {
        let res = self.transcribe_and_match_fast_wav(wav_bytes);
        if res.text.is_empty() {
            None
        } else {
            Some(res.text)
        }
    }

    /// Fast bounded local command STT for clean 16kHz mono PCM (ZERO re-filtering).
    ///
    /// Runs `SenseVoice-Small int8` (or mounted [`extension::OfflineAsrHook`]) and returns the
    /// matched canonical local fast command if the utterance is a short desktop/media/caption/
    /// session command, or `None` cleanly for open / natural speech.
    pub fn transcribe_pcm_16k_fast(&self, pcm_16k: &[i16]) -> Option<String> {
        self.transcribe_and_match_fast_pcm_16k(pcm_16k).fast_command
    }

    /// Fast bounded local command STT for RIFF/WAVE bytes (auto-resamples to 16kHz mono if needed).
    pub fn transcribe_fast_command_wav(&self, wav_bytes: &[u8]) -> Option<String> {
        self.transcribe_and_match_fast_wav(wav_bytes).fast_command
    }

    /// Backward-compatible alias delegating directly to [`VoiceEngine::transcribe_fast_command_wav`].
    pub fn transcribe_wav_fast(&self, wav_bytes: &[u8]) -> Option<String> {
        self.transcribe_fast_command_wav(wav_bytes)
    }

    /// Returns `true` if AI TTS or 24kHz PCM audio is currently playing, synthesizing,
    /// or queued to play (prevents premature wake-window unpause races).
    pub fn is_speaking(&self) -> bool {
        let t = &self.inner.telemetry;
        if t.is_playing.load(Ordering::Acquire)
            || t.pending_tts_jobs.load(Ordering::Acquire) > 0
            || t.pending_play_cmds.load(Ordering::Acquire) > 0
        {
            return true;
        }
        let in_flight = t.tts_in_flight_gen.load(Ordering::Acquire);
        in_flight != 0 && in_flight == t.current_generation()
    }

    /// Returns `true` if the microphone capture stream is currently active.
    pub fn is_capturing(&self) -> bool {
        self.inner.capturing.load(Ordering::Acquire)
    }

    /// Returns current [`VoiceStatus`] snapshot.
    pub fn status(&self) -> VoiceStatus {
        let trigger_mode = self
            .inner
            .trigger_mode
            .lock()
            .map(|g| *g)
            .unwrap_or(self.inner.config.trigger_mode);
        VoiceStatus {
            trigger_mode,
            mic_active: self.is_capturing(),
            speaking: self.is_speaking(),
        }
    }

    /// Lists available OS microphone input device names.
    pub fn list_input_devices() -> Vec<String> {
        capture::list_input_devices()
    }

    /// Lists available OS speaker output device names.
    pub fn list_output_devices() -> Vec<String> {
        capture::list_output_devices()
    }

    /// Lists installed native OS TTS voice names.
    pub fn list_native_voices() -> Vec<String> {
        tts::list_native_voices()
    }

    /// Injects synthetic 16kHz mono PCM samples directly into the live capture/VAD/amplitude
    /// pipeline (for deterministic integration testing without requiring a physical mic).
    pub fn feed_pcm_16k(&self, samples: &[i16]) {
        if let Ok(mut proc) = self.inner.processor.lock() {
            proc.push_pcm_16k(samples);
        }
    }

    /// Injects synthetic 16kHz mono PCM samples with a custom [`EchoContext`] (for tests).
    pub fn feed_pcm_16k_with_echo(&self, samples: &[i16], echo: EchoContext) {
        if let Ok(mut proc) = self.inner.processor.lock() {
            proc.push_pcm_16k_with_echo(samples, echo);
        }
    }

    /// Injects aligned synthetic 16kHz mono microphone and loopback speaker reference PCM
    /// samples directly into the live Hands-Free AEC + VAD pipeline (for deterministic tests).
    pub fn feed_pcm_16k_with_loopback(&self, mic_samples: &[i16], loopback_samples: &[i16]) {
        if let Ok(mut proc) = self.inner.processor.lock() {
            proc.push_pcm_16k_with_loopback(mic_samples, loopback_samples);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aec::{
        AecConfig, AcousticEchoCanceller, LoopbackReferenceBuffer, WasapiLoopbackCapture,
    };
    use crate::capture::{
        choose_input_device, is_loopback_device_name, is_physical_mic_name,
        select_best_input_device_name, InputDeviceChoice,
    };
    use crate::dsp::{
        compute_rms_i16, compute_voice_band_ratio_16k, decode_wav_pcm16, encode_wav_pcm16,
        normalize_speech_pcm16, trim_silence_pcm16, AmplitudeMeter, BiquadHighPass,
        LinearResampler, VoiceCleaner, FRAME_SAMPLES_16K_20MS, TARGET_CAPTURE_SAMPLE_RATE,
    };
    use crate::ducking::{compute_duck_target, SystemAudioDucker};
    use crate::extension::{OfflineAsrHook, OfflineTtsHook, SynthesizedAudio};
    use crate::playback::{synthesize_audio_cue, AudioCue};
    use crate::sensevoice::{
        postprocess_sensevoice_output, SenseVoiceAsrHook, SenseVoicePaths,
        SENSEVOICE_ENGINE_NAME, SENSEVOICE_MODEL_BYTES, SENSEVOICE_TOKENS_BYTES,
    };
    use crate::stt::{
        match_fast_command_phrase, sanitize_stt_transcript, FastSttWorker, FAST_COMMAND_PHRASES,
    };
    use crate::wake::{
        is_dismissal_phrase, match_and_strip_wake_word, WakeConversationTracker, WakeDecision,
        WakeMatch, WakeState,
    };
    use crate::tts::{contains_cjk, split_for_streaming_tts, synthesize_clause};
    use crate::vad::{AdaptiveVad, EchoContext, VadConfig, VadDecision};
    use std::f32::consts::TAU;

    fn sine_wave_i16(sample_rate: u32, freq_hz: f32, amp: f32, num_samples: usize) -> Vec<i16> {
        (0..num_samples)
            .map(|i| {
                let t = i as f32 / sample_rate as f32;
                let s = (TAU * freq_hz * t).sin() * amp;
                (s.clamp(-1.0, 1.0) * 32767.0).round() as i16
            })
            .collect()
    }

    fn sine_wave_stereo_f32(
        sample_rate: u32,
        freq_hz: f32,
        amp: f32,
        num_frames: usize,
    ) -> Vec<f32> {
        let mut out = Vec::with_capacity(num_frames * 2);
        for i in 0..num_frames {
            let t = i as f32 / sample_rate as f32;
            let s = (TAU * freq_hz * t).sin() * amp;
            out.push(s);
            out.push(s);
        }
        out
    }

    #[test]
    fn resamples_48k_stereo_and_44k1_to_16k_mono_accurately() {
        // 1) 48kHz stereo -> 16kHz mono (exact 3:1 ratio, 0.5 second = 24_000 frames -> ~8_000 out)
        let in_48k = sine_wave_stereo_f32(48_000, 440.0, 0.6, 24_000);
        let mut r_single = LinearResampler::new(48_000, 2, TARGET_CAPTURE_SAMPLE_RATE);
        let out_single = r_single.process_interleaved_f32(&in_48k);
        assert!(
            (out_single.len() as isize - 8_000).abs() <= 4,
            "expected ~8000 samples, got {}",
            out_single.len()
        );
        // RMS of 0.6 sine wave is ~0.424; verify energy preserved cleanly.
        let rms = compute_rms_i16(&out_single[100..]);
        assert!(
            (rms - 0.424).abs() < 0.05,
            "unexpected resampled RMS: {rms}"
        );

        // Verify chunked streaming matches single-shot length & energy seamlessly.
        let mut r_chunked = LinearResampler::new(48_000, 2, TARGET_CAPTURE_SAMPLE_RATE);
        let mut out_chunked = Vec::new();
        for chunk in in_48k.chunks(960 * 2) {
            out_chunked.extend(r_chunked.process_interleaved_f32(chunk));
        }
        assert_eq!(out_single.len(), out_chunked.len());
        let max_diff = out_single
            .iter()
            .zip(&out_chunked)
            .map(|(&a, &b)| (a as i32 - b as i32).abs())
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 1,
            "streaming resampler drifted across chunk boundary: max_diff={max_diff}"
        );

        // 2) 44.1kHz mono -> 16kHz mono (fractional ratio, 1.0 second = 44_100 -> ~16_000)
        let in_44k: Vec<f32> = (0..44_100)
            .map(|i| (TAU * 500.0 * i as f32 / 44_100.0).sin() * 0.5)
            .collect();
        let mut r_44k = LinearResampler::new(44_100, 1, TARGET_CAPTURE_SAMPLE_RATE);
        let out_44k = r_44k.process_mono_f32(&in_44k);
        assert!(
            (out_44k.len() as isize - 16_000).abs() <= 4,
            "expected ~16000 samples, got {}",
            out_44k.len()
        );
    }

    #[test]
    fn encodes_and_decodes_canonical_wav_header() {
        let pcm = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 320.0, 0.5, 1600);
        let wav = encode_wav_pcm16(&pcm, TARGET_CAPTURE_SAMPLE_RATE, 1);

        // Verify exact RIFF/WAVE 44-byte canonical header fields.
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(wav[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 1); // PCM
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1); // mono
        assert_eq!(
            u32::from_le_bytes(wav[24..28].try_into().unwrap()),
            TARGET_CAPTURE_SAMPLE_RATE
        );
        assert_eq!(
            u32::from_le_bytes(wav[28..32].try_into().unwrap()),
            TARGET_CAPTURE_SAMPLE_RATE * 2
        );
        assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 2); // block align
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16); // bits/sample
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize,
            pcm.len() * 2
        );
        assert_eq!(wav.len(), 44 + pcm.len() * 2);

        let decoded = decode_wav_pcm16(&wav).expect("WAV should decode cleanly");
        assert_eq!(decoded.sample_rate, TARGET_CAPTURE_SAMPLE_RATE);
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.samples, pcm);
    }

    #[test]
    fn smoothed_amplitude_meter_tracks_attack_release_in_unit_range() {
        let mut meter = AmplitudeMeter::new();
        let silence = vec![0i16; FRAME_SAMPLES_16K_20MS];
        assert_eq!(meter.update_pcm16(&silence), 0.0);

        let loud = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 440.0, 0.45, FRAME_SAMPLES_16K_20MS);
        let a1 = meter.update_pcm16(&loud);
        let a2 = meter.update_pcm16(&loud);
        let a3 = meter.update_pcm16(&loud);
        assert!(a1 > 0.1 && a1 <= 1.0, "first attack value out of range: {a1}");
        assert!(a2 > a1 && a3 >= a2 && a3 <= 1.0, "attack should rise monotonically");

        let r1 = meter.update_pcm16(&silence);
        let r2 = meter.update_pcm16(&silence);
        assert!(r1 < a3 && r2 < r1 && r2 >= 0.0, "release should decay smoothly");
    }

    #[test]
    fn adaptive_vad_detects_speech_and_suppresses_speaker_echo_until_barge_in() {
        let cfg = VadConfig {
            speech_start_frames: 3,
            speech_end_silence_frames: 4,
            pre_roll_frames: 3,
            echo_barge_in_frames: 4,
            ..VadConfig::default()
        };
        let mut vad = AdaptiveVad::new(cfg);
        let silence = vec![0i16; FRAME_SAMPLES_16K_20MS];
        // Normal speech: 440Hz (ZCR ~0.055, well inside 0.012..0.45 human voice band).
        let normal_speech =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 440.0, 0.10, FRAME_SAMPLES_16K_20MS);
        // Speaker echo bleed during TTS playback: moderate 0.06 amplitude.
        let speaker_bleed =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 440.0, 0.06, FRAME_SAMPLES_16K_20MS);
        // Loud user barge-in right near mic while TTS plays: 0.45 amplitude.
        let loud_barge_in =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 440.0, 0.45, FRAME_SAMPLES_16K_20MS);

        let quiet_ctx = EchoContext {
            tts_playing: false,
            playback_rms: 0.0,
            ms_since_playback_end: 5000,
            system_playback_rms: 0.0,
            echo_dominated: false,
        };

        // 1) Quiet room: silence stays silent.
        for _ in 0..5 {
            assert_eq!(vad.process_frame(&silence, quiet_ctx), VadDecision::Silence);
        }

        // 2) Normal speech starts cleanly with pre-roll and finishes after silence frames.
        let mut started = false;
        for _ in 0..3 {
            if let VadDecision::SpeechStarted { pre_roll, barge_in } =
                vad.process_frame(&normal_speech, quiet_ctx)
            {
                started = true;
                assert!(!barge_in);
                assert!(!pre_roll.is_empty(), "pre-roll should preserve speech onset");
            }
        }
        assert!(started, "VAD should trigger SpeechStarted on normal speech");
        assert_eq!(
            vad.process_frame(&normal_speech, quiet_ctx),
            VadDecision::SpeechContinue
        );

        let mut ended = false;
        for _ in 0..5 {
            if vad.process_frame(&silence, quiet_ctx) == VadDecision::SpeechEnded {
                ended = true;
                break;
            }
        }
        assert!(ended, "VAD should trigger SpeechEnded after trailing silence");

        // 3) While AI TTS is playing, speaker bleed must NEVER trigger false self-recording!
        let tts_ctx = EchoContext {
            tts_playing: true,
            playback_rms: 0.22,
            ms_since_playback_end: 0,
            system_playback_rms: 0.0,
            echo_dominated: false,
        };
        for _ in 0..15 {
            assert_eq!(
                vad.process_frame(&speaker_bleed, tts_ctx),
                VadDecision::Silence,
                "echo gate must suppress speaker bleed while TTS is playing"
            );
        }

        // 4) Strong human barge-in over active TTS must trigger barge_in = true cleanly!
        let mut barged = false;
        for _ in 0..5 {
            if let VadDecision::SpeechStarted { barge_in, .. } =
                vad.process_frame(&loud_barge_in, tts_ctx)
            {
                barged = barge_in;
                break;
            }
        }
        assert!(barged, "loud user speech during TTS must trigger barge-in");
    }

    #[test]
    fn ptt_and_no_device_handling_work_gracefully() {
        let cfg = VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::PushToTalkRightAlt,
            ..Default::default()
        };

        let engine = VoiceEngine::new(cfg);
        let mut rx = engine.subscribe();

        // No-device graceful errors (never panics!).
        assert!(matches!(
            engine.start_capture(),
            Err(VoiceError::DeviceUnavailable(_))
        ));
        assert!(matches!(
            engine.play_pcm_24k(&[0i16; 480]),
            Err(VoiceError::DeviceUnavailable(_))
        ));
        assert!(!engine.is_capturing());
        assert!(!engine.is_speaking());

        // Push-to-Talk flow via deterministic PCM injection:
        // While Right Alt is NOT held, mic audio produces zero events.
        let speech = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 440.0, 0.25, 3200);
        engine.feed_pcm_16k(&speech);
        assert!(rx.try_recv().is_err(), "PTT idle must emit zero events");

        // Hold Right Alt -> stream Amplitude + PcmChunk16k -> release -> UtteranceWav!
        engine.set_ptt_active(true);
        engine.feed_pcm_16k(&speech);
        engine.set_ptt_active(false);

        let mut saw_start = false;
        let mut saw_amp = false;
        let mut saw_pcm = false;
        let mut saw_end = false;
        let mut wav_bytes: Option<Vec<u8>> = None;

        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::SpeechStarted => saw_start = true,
                VoiceEvent::Amplitude(v) if v > 0.0 => saw_amp = true,
                VoiceEvent::PcmChunk16k(c) if !c.is_empty() => saw_pcm = true,
                VoiceEvent::SpeechEnded => saw_end = true,
                VoiceEvent::UtteranceWav(w) => wav_bytes = Some(w),
                _ => {}
            }
        }

        assert!(saw_start, "expected SpeechStarted");
        assert!(saw_amp, "expected positive Amplitude for GlassOrb");
        assert!(saw_pcm, "expected live PcmChunk16k");
        assert!(saw_end, "expected SpeechEnded");
        let wav = wav_bytes.expect("expected finalized UtteranceWav on PTT release");
        let decoded = decode_wav_pcm16(&wav).expect("UtteranceWav must be valid 16kHz WAV");
        assert_eq!(decoded.sample_rate, TARGET_CAPTURE_SAMPLE_RATE);
        assert_eq!(decoded.channels, 1);
        assert!(!decoded.samples.is_empty());
    }

    #[test]
    fn silence_trimming_and_tts_clause_splitting_and_extension_hooks() {
        // Silence trimming removes outer zeros while preserving inner speech + pad.
        let mut buf = vec![0i16; 3200];
        buf.extend(sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 440.0, 0.3, 1600));
        buf.extend(vec![0i16; 3200]);
        let trimmed = trim_silence_pcm16(&buf, TARGET_CAPTURE_SAMPLE_RATE, 0.02, 50);
        assert!(trimmed.len() < buf.len());
        assert!(trimmed.len() >= 1600);

        // Markdown sanitization & low-latency Chinese/English clause splitting.
        let chunks = split_for_streaming_tts(
            "**已完成！** 我已经帮你打开了设置面板。接下来点`确认`即可。",
            40,
        );
        assert!(chunks.len() >= 2, "expected multiple clauses, got {chunks:?}");
        assert!(!chunks[0].contains('*'));
        assert!(contains_cjk(&chunks[0]));

        // Verify optional OfflineTtsHook (e.g., sherpa-onnx) integrates cleanly.
        struct DummyOfflineTts;
        impl OfflineTtsHook for DummyOfflineTts {
            fn name(&self) -> &str {
                "dummy-sherpa-onnx"
            }
            fn synthesize(&self, _text: &str) -> Result<SynthesizedAudio, VoiceError> {
                Ok(SynthesizedAudio {
                    samples: vec![1234i16; 480],
                    sample_rate: 24_000,
                    channels: 1,
                })
            }
        }

        let hook: Arc<dyn OfflineTtsHook> = Arc::new(DummyOfflineTts);
        let synth = synthesize_clause("测试离线语音包", &TtsConfig::default(), Some(&hook))
            .expect("offline TTS hook should succeed");
        assert_eq!(synth.sample_rate, 24_000);
        assert_eq!(synth.samples.len(), 480);
    }

    #[test]
    fn hands_free_vad_pipeline_triggers_barge_in_and_emits_trimmed_wav() {
        let mut cfg = VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::HandsFreeVad,
            ..Default::default()
        };
        cfg.capture.vad.speech_start_frames = 3;
        cfg.capture.vad.speech_end_silence_frames = 4;
        cfg.capture.vad.echo_barge_in_frames = 4;

        let engine = VoiceEngine::new(cfg);
        let mut rx = engine.subscribe();

        let tts_playing_echo = EchoContext {
            tts_playing: true,
            playback_rms: 0.25,
            ms_since_playback_end: 0,
            system_playback_rms: 0.0,
            echo_dominated: false,
        };
        let quiet_echo = EchoContext {
            tts_playing: false,
            playback_rms: 0.0,
            ms_since_playback_end: 5000,
            system_playback_rms: 0.0,
            echo_dominated: false,
        };

        // 1) Speaker echo bleed while TTS plays -> suppressed (amplitude stays 0, no speech).
        let speaker_bleed =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 440.0, 0.06, FRAME_SAMPLES_16K_20MS * 8);
        engine.feed_pcm_16k_with_echo(&speaker_bleed, tts_playing_echo);

        let mut saw_barge_in = false;
        let mut saw_speech_start = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::BargeInDetected => saw_barge_in = true,
                VoiceEvent::SpeechStarted => saw_speech_start = true,
                VoiceEvent::Amplitude(a) => assert_eq!(a, 0.0, "echo bleed should not pulse orb"),
                _ => {}
            }
        }
        assert!(!saw_barge_in && !saw_speech_start);

        // 2) Loud user interruption -> BargeInDetected + SpeechStarted + non-zero Amplitude!
        let loud_interrupt =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 440.0, 0.45, FRAME_SAMPLES_16K_20MS * 6);
        engine.feed_pcm_16k_with_echo(&loud_interrupt, tts_playing_echo);

        // 3) User finishes talking -> silence ends utterance and emits trimmed 16kHz WAV.
        let trailing_silence = vec![0i16; FRAME_SAMPLES_16K_20MS * 6];
        engine.feed_pcm_16k_with_echo(&trailing_silence, quiet_echo);

        let mut saw_amp = false;
        let mut saw_end = false;
        let mut wav_out: Option<Vec<u8>> = None;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::BargeInDetected => saw_barge_in = true,
                VoiceEvent::SpeechStarted => saw_speech_start = true,
                VoiceEvent::Amplitude(a) if a > 0.0 => saw_amp = true,
                VoiceEvent::SpeechEnded => saw_end = true,
                VoiceEvent::UtteranceWav(w) => wav_out = Some(w),
                _ => {}
            }
        }

        assert!(saw_barge_in, "expected BargeInDetected on user voice over TTS");
        assert!(saw_speech_start, "expected SpeechStarted");
        assert!(saw_amp, "expected positive Amplitude during barge-in");
        assert!(saw_end, "expected SpeechEnded");
        let wav = wav_out.expect("expected UtteranceWav after Hands-Free VAD utterance");
        let decoded = decode_wav_pcm16(&wav).expect("valid WAV");
        assert_eq!(decoded.sample_rate, TARGET_CAPTURE_SAMPLE_RATE);
        assert_eq!(decoded.channels, 1);
        assert!(!decoded.samples.is_empty());
    }

    #[test]
    fn stop_speaking_cancels_under_5ms_and_flips_playback_state() {
        let cfg = VoiceConfig {
            disable_hardware_audio: true,
            ..Default::default()
        };
        let engine = VoiceEngine::new(cfg);
        let mut rx = engine.subscribe();

        // Simulate active playback state and measure instant cutoff latency.
        engine.inner.telemetry.is_playing.store(true, Ordering::SeqCst);
        let gen_before = engine.inner.telemetry.current_generation();
        let t0 = std::time::Instant::now();
        engine.stop_speaking();
        let elapsed = t0.elapsed();

        assert!(
            elapsed < std::time::Duration::from_millis(5),
            "stop_speaking took {:?}, exceeding 5ms budget",
            elapsed
        );
        assert_ne!(engine.inner.telemetry.current_generation(), gen_before);
        assert!(!engine.is_speaking());

        let mut saw_stopped = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, VoiceEvent::PlaybackState(false)) {
                saw_stopped = true;
            }
        }
        assert!(saw_stopped, "stop_speaking should emit PlaybackState(false)");
    }

    #[cfg(windows)]
    #[test]
    fn windows_native_winrt_tts_synthesizes_chinese_and_english_in_memory() {
        let zh = synthesize_clause("你好，已为你准备好。", &TtsConfig::default(), None)
            .expect("Windows 11 WinRT SpeechSynthesizer should synthesize Chinese PCM16");
        assert!(zh.sample_rate >= 8_000);
        assert!(zh.channels >= 1);
        assert!(
            zh.samples.len() > 1000,
            "expected non-empty Chinese speech, got {} samples",
            zh.samples.len()
        );

        let en = synthesize_clause("Ready to help.", &TtsConfig::default(), None)
            .expect("Windows 11 WinRT SpeechSynthesizer should synthesize English PCM16");
        assert!(en.sample_rate >= 8_000);
        assert!(en.samples.len() > 1000);
    }

    #[test]
    fn smart_physical_mic_selection_escapes_loopback_traps() {
        assert!(is_loopback_device_name("立体声混音 (Realtek(R) Audio)"));
        assert!(is_loopback_device_name("Stereo Mix (Realtek High Definition Audio)"));
        assert!(is_loopback_device_name("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(is_loopback_device_name("What U Hear (Sound Blaster)"));
        assert!(is_loopback_device_name("Loopback Virtual Audio"));

        assert!(!is_loopback_device_name("麦克风 (Realtek(R) Audio)"));
        assert!(is_physical_mic_name("麦克风 (Realtek(R) Audio)"));
        assert!(is_physical_mic_name("Microphone Array (Intel Smart Sound)"));
        assert!(is_physical_mic_name("USB Audio Device"));
        assert!(is_physical_mic_name("Headset (WH-1000XM5 Hands-Free)"));
        assert!(is_physical_mic_name("Realtek Mic In"));
        assert!(!is_physical_mic_name("Dynamic Line In"));

        // Exact Windows 11 laptop trap: OS default is 立体声混音, physical 麦克风 is second!
        let candidates = vec![
            "立体声混音 (Realtek(R) Audio)".to_string(),
            "麦克风 (Realtek(R) Audio)".to_string(),
        ];
        assert_eq!(
            choose_input_device(Some("立体声混音 (Realtek(R) Audio)"), &candidates, None),
            Some(InputDeviceChoice::UseCandidate(1)),
            "must skip 立体声混音 default and pick physical 麦克风"
        );

        // When default is already a real physical mic, keep OS default.
        assert_eq!(
            choose_input_device(Some("麦克风 (Realtek(R) Audio)"), &candidates, None),
            Some(InputDeviceChoice::UseDefault)
        );

        // Explicit user preference overrides everything.
        assert_eq!(
            choose_input_device(
                Some("麦克风 (Realtek(R) Audio)"),
                &candidates,
                Some("立体声混音")
            ),
            Some(InputDeviceChoice::UseCandidate(0))
        );

        // When default is Stereo Mix and multiple devices exist, prefer physical mic keyword over unknown.
        let mixed = vec![
            "Stereo Mix (Realtek Audio)".to_string(),
            "Line In (Realtek Audio)".to_string(),
            "Microphone Array (Intel SST)".to_string(),
        ];
        assert_eq!(
            choose_input_device(Some("Stereo Mix (Realtek Audio)"), &mixed, None),
            Some(InputDeviceChoice::UseCandidate(2))
        );
    }

    #[test]
    fn amplitude_meter_maps_conversational_laptop_voice_into_expressive_range() {
        let meter = AmplitudeMeter::new();
        // Quiet ambient fan should stay flat zero.
        assert_eq!(meter.map_rms_to_level(0.002), 0.0);

        // Conversational laptop mic voice RMS 0.015..0.12 maps smoothly into 0.25..0.95!
        let soft = meter.map_rms_to_level(0.015);
        let mid = meter.map_rms_to_level(0.045);
        let loud = meter.map_rms_to_level(0.12);
        assert!(
            (0.25..=0.95).contains(&soft),
            "soft conversational RMS 0.015 mapped to {soft}, expected 0.25..=0.95"
        );
        assert!(
            (0.25..=0.95).contains(&mid) && mid > soft,
            "mid conversational RMS 0.045 mapped to {mid}"
        );
        assert!(
            (0.25..=0.95).contains(&loud) && loud > mid,
            "loud conversational RMS 0.12 mapped to {loud}, expected 0.25..=0.95"
        );
    }

    #[test]
    fn ptt_always_warm_280ms_pre_roll_preserves_first_syllable_and_suppresses_idle() {
        let cfg = VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::PushToTalkRightAlt,
            ..Default::default()
        };
        let engine = VoiceEngine::new(cfg);
        let mut rx = engine.subscribe();

        // Speak 280ms (4480 samples = 14 frames) BEFORE Alt press completes (simulating Alt hold delay).
        let pre_speech = sine_wave_i16(
            TARGET_CAPTURE_SAMPLE_RATE,
            440.0,
            0.22,
            FRAME_SAMPLES_16K_20MS * 14,
        );
        engine.feed_pcm_16k(&pre_speech);

        // While PTT is idle, ZERO live PCM chunks or positive amplitude events may fire!
        assert!(
            rx.try_recv().is_err(),
            "PTT idle pre-roll must not emit live PCM or amplitude pulses"
        );

        // Now Alt activates PTT and user speaks the remaining 120ms (6 frames).
        engine.set_ptt_active(true);
        assert!(engine.is_ptt_active());
        let live_tail = sine_wave_i16(
            TARGET_CAPTURE_SAMPLE_RATE,
            520.0,
            0.22,
            FRAME_SAMPLES_16K_20MS * 6,
        );
        engine.feed_pcm_16k(&live_tail);
        engine.set_ptt_active(false);
        assert!(!engine.is_ptt_active());

        let mut total_pcm_emitted = 0usize;
        let mut wav_out: Option<Vec<u8>> = None;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::PcmChunk16k(c) => total_pcm_emitted += c.len(),
                VoiceEvent::UtteranceWav(w) => wav_out = Some(w),
                _ => {}
            }
        }

        // Pre-roll (14 frames = 4480) + live tail (6 frames = 1920) = 6400 samples!
        assert_eq!(
            total_pcm_emitted,
            FRAME_SAMPLES_16K_20MS * 20,
            "expected full 280ms pre-roll + live speech in PcmChunk16k stream"
        );
        let wav = wav_out.expect("expected UtteranceWav containing pre-roll + live speech");
        let decoded = decode_wav_pcm16(&wav).expect("valid WAV");
        assert!(
            decoded.samples.len() >= FRAME_SAMPLES_16K_20MS * 18,
            "expected first-syllable 280ms pre-roll preserved in WAV, got {} samples",
            decoded.samples.len()
        );
    }

    #[test]
    fn toggle_ptt_supports_manual_stop_and_1400ms_trailing_silence_auto_stop() {
        let cfg = VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::PushToTalkRightAlt,
            ..Default::default()
        };
        let engine = VoiceEngine::new(cfg);
        let mut rx = engine.subscribe();

        // 1) Click once to start, speak, wait 1.4s (70 frames) of trailing silence -> auto-stop!
        assert!(!engine.is_ptt_active());
        assert!(engine.toggle_ptt());
        assert!(engine.is_ptt_active());

        let speech = sine_wave_i16(
            TARGET_CAPTURE_SAMPLE_RATE,
            440.0,
            0.20,
            FRAME_SAMPLES_16K_20MS * 10,
        );
        engine.feed_pcm_16k(&speech);
        assert!(engine.is_ptt_active(), "must stay active while speaking");

        // Feed 1.3s (65 frames) of silence -> still listening!
        let short_pause = vec![0i16; FRAME_SAMPLES_16K_20MS * 65];
        engine.feed_pcm_16k(&short_pause);
        assert!(
            engine.is_ptt_active(),
            "must not auto-stop before 1.4s trailing silence"
        );

        // Feed another 140ms (7 frames) -> crosses 1.4s -> auto-stops and emits UtteranceWav!
        let finish_pause = vec![0i16; FRAME_SAMPLES_16K_20MS * 7];
        engine.feed_pcm_16k(&finish_pause);
        assert!(
            !engine.is_ptt_active(),
            "toggle_ptt should auto-stop after 1.4s trailing silence"
        );

        let mut auto_wav: Option<Vec<u8>> = None;
        while let Ok(ev) = rx.try_recv() {
            if let VoiceEvent::UtteranceWav(w) = ev {
                auto_wav = Some(w);
            }
        }
        assert!(auto_wav.is_some(), "expected UtteranceWav from auto-stop");

        // 2) Manual 2-click toggle: click once to start, speak, click again to stop immediately.
        assert!(engine.toggle_ptt());
        assert!(engine.is_ptt_active());
        engine.feed_pcm_16k(&speech);
        assert!(!engine.toggle_ptt());
        assert!(!engine.is_ptt_active());

        let mut manual_wav: Option<Vec<u8>> = None;
        while let Ok(ev) = rx.try_recv() {
            if let VoiceEvent::UtteranceWav(w) = ev {
                manual_wav = Some(w);
            }
        }
        assert!(manual_wav.is_some(), "expected UtteranceWav from 2nd click");
    }

    #[test]
    fn transcribe_wav_fast_prefers_offline_asr_hook_and_resamples_cleanly() {
        struct MockAsr;
        impl OfflineAsrHook for MockAsr {
            fn name(&self) -> &str {
                "mock-asr"
            }
            fn transcribe_16k(&self, pcm_16k: &[i16]) -> Result<String, VoiceError> {
                assert!(pcm_16k.len() >= 1500, "expected resampled 16kHz audio");
                Ok("打开浏览器".into())
            }
        }

        let cfg = VoiceConfig {
            disable_hardware_audio: true,
            ..Default::default()
        };
        let engine = VoiceEngine::new(cfg);
        assert_eq!(engine.transcribe_pcm_16k_fast(&[]), None);

        engine.set_extension_hooks(SpeechExtensionHooks {
            asr: Some(Arc::new(MockAsr)),
            ..Default::default()
        });

        // Encode a 24kHz WAV to verify auto-resampling to 16kHz mono before ASR.
        let pcm_24k = sine_wave_i16(24_000, 440.0, 0.25, 3600);
        let wav_24k = encode_wav_pcm16(&pcm_24k, 24_000, 1);
        assert_eq!(
            engine.transcribe_wav_fast(&wav_24k).as_deref(),
            Some("打开浏览器")
        );
    }

    #[test]
    fn speak_text_and_enqueue_speech_text_are_non_blocking_fire_and_forget() {
        let cfg = VoiceConfig {
            disable_hardware_audio: true,
            ..Default::default()
        };
        let engine = VoiceEngine::new(cfg);

        let t0 = std::time::Instant::now();
        engine.prewarm_tts();
        engine
            .speak_text("好的，已经为您打开浏览器了")
            .expect("speak_text enqueue should succeed");
        engine
            .enqueue_speech_text("正在为您加载主页。")
            .expect("enqueue_speech_text should succeed");
        let elapsed = t0.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(10),
            "speak_text / enqueue_speech_text blocked caller for {:?}",
            elapsed
        );
        engine.stop_speaking();
    }

    #[cfg(windows)]
    #[test]
    fn windows_live_device_selection_picks_real_physical_mic_over_stereo_mix() {
        let all_inputs = VoiceEngine::list_input_devices();
        let best = select_best_input_device_name(None);
        println!("[live-mic-smoke] available input devices: {all_inputs:?}");
        println!("[live-mic-smoke] selected input device:   {best:?}");

        let has_real_mic = all_inputs.iter().any(|n| is_physical_mic_name(n));
        if has_real_mic {
            let chosen = best.expect("should select a physical microphone");
            assert!(
                !is_loopback_device_name(&chosen),
                "MUST NOT select loopback/stereo-mix trap when a real mic exists; chose: {chosen}"
            );
            assert!(
                is_physical_mic_name(&chosen),
                "expected physical microphone, chose: {chosen}"
            );

            // Actually open capture stream and verify active_input_device_name() reports the real mic!
            let engine = VoiceEngine::with_default_config();
            engine
                .start_capture()
                .expect("start_capture should open real Windows physical microphone");
            let active = engine.active_input_device_name();
            println!("[live-mic-smoke] active_input_device_name(): {active:?}");
            assert_eq!(active.as_deref(), Some(chosen.as_str()));
            engine.stop_capture();
            assert_eq!(engine.active_input_device_name(), None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_prewarmed_tts_and_live_sensevoice_v204_zh_en_sky() {
        // 1) Measure pre-warmed WinRT TTS synthesis latency on an ack phrase (v2.2 win preserved!).
        let mut session = NativeTtsSession::new();
        let tts_cfg = TtsConfig::default();
        assert!((tts_cfg.speaking_rate - 1.04).abs() < 1e-6);
        session.prewarm(&tts_cfg);

        let t0 = std::time::Instant::now();
        let ack_audio = session
            .synthesize_clause("好的，已打开浏览器。", &tts_cfg, None)
            .expect("pre-warmed WinRT TTS should synthesize ack");
        let warm_tts_ms = t0.elapsed().as_millis();
        println!(
            "[live-tts-smoke] pre-warmed WinRT TTS synthesized ack in {}ms ({} samples @ {}Hz)",
            warm_tts_ms,
            ack_audio.samples.len(),
            ack_audio.sample_rate
        );
        assert!(ack_audio.samples.len() > 1000);

        // 2) Verify SenseVoice-Small int8 + sherpa-onnx v2.0.4 cache under %LOCALAPPDATA%
        let paths = SenseVoicePaths::default_paths();
        assert!(
            paths.is_all_ready(),
            "expected verified sherpa-onnx v2.0.4 DLLs and SenseVoice model cached under {}",
            paths.root_dir.display()
        );
        assert_eq!(
            std::fs::metadata(&paths.model_onnx).unwrap().len(),
            SENSEVOICE_MODEL_BYTES
        );
        assert_eq!(
            std::fs::metadata(&paths.tokens_txt).unwrap().len(),
            SENSEVOICE_TOKENS_BYTES
        );

        let synth_wav = |sess: &mut NativeTtsSession, phrase: &str| -> Vec<u8> {
            let audio = sess
                .synthesize_clause(phrase, &tts_cfg, None)
                .unwrap_or_else(|e| panic!("WinRT TTS failed for {phrase:?}: {e}"));
            encode_wav_pcm16(&audio.samples, audio.sample_rate, audio.channels)
        };

        let wav_open_browser = synth_wav(&mut session, "打开浏览器");
        let wav_volume_up = synth_wav(&mut session, "声音大一点");
        let wav_open_mixed = synth_wav(&mut session, "打开网易云播放周杰伦");
        let wav_en_cmd = synth_wav(&mut session, "Open browser.");
        let wav_en_vscode = synth_wav(&mut session, "Please open VS Code.");
        let wav_sky_cmd = synth_wav(&mut session, "sky，打开浏览器");
        let wav_sky_bare = synth_wav(&mut session, "sky");

        let engine = VoiceEngine::with_default_config();
        let expected_engine = SENSEVOICE_ENGINE_NAME;
        let latency_cap_ms: u64 = 250;
        assert_eq!(engine.asr_engine_status(), expected_engine);
        let t_prewarm = std::time::Instant::now();
        engine.prewarm_stt();
        // Wait for non-blocking background ASR cold load + warmup arena prime to complete.
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        while !engine.is_asr_loaded() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            engine.is_asr_loaded(),
            "ASR background prewarm failed to load within 12s"
        );
        println!(
            "[live-asr] engine={} cold prewarm + arena prime completed in {}ms",
            engine.asr_engine_status(),
            t_prewarm.elapsed().as_millis(),
        );
        assert_eq!(engine.asr_engine_status(), expected_engine);

        // Verify exact fast command (single ASR pass returns BOTH text + fast_command!)
        let res_browser = engine.transcribe_and_match_fast_wav(&wav_open_browser);
        println!("[live-asr] '打开浏览器' -> {res_browser:?}");
        assert_eq!(res_browser.engine, expected_engine);
        assert!(
            res_browser.text.contains("打开浏览器"),
            "expected accurate ZH transcript, got {:?}",
            res_browser.text
        );
        assert_eq!(res_browser.fast_command.as_deref(), Some("打开浏览器"));
        assert!(
            res_browser.latency_ms < latency_cap_ms,
            "ASR hot inference exceeded {latency_cap_ms}ms: took {}ms",
            res_browser.latency_ms
        );

        let res_vol = engine.transcribe_and_match_fast_wav(&wav_volume_up);
        println!("[live-asr] '声音大一点' -> {res_vol:?}");
        assert_eq!(res_vol.fast_command.as_deref(), Some("声音大一点"));
        assert!(res_vol.latency_ms < latency_cap_ms);

        // Open natural ZH sentence: accurate transcript preserved, fast_command MUST be None!
        let res_mixed = engine.transcribe_and_match_fast_wav(&wav_open_mixed);
        println!("[live-asr] '打开网易云播放周杰伦' -> {res_mixed:?}");
        assert!(
            res_mixed.text.contains("网易云") && res_mixed.text.contains("周杰伦"),
            "expected open ZH transcript, got {:?}",
            res_mixed.text
        );
        assert_eq!(res_mixed.fast_command, None);
        assert!(res_mixed.latency_ms < latency_cap_ms);

        // English command & open sentence: accurate EN transcripts + alias fast_command!
        let res_en = engine.transcribe_and_match_fast_wav(&wav_en_cmd);
        println!("[live-asr] 'Open browser.' -> {res_en:?}");
        assert!(
            res_en.text.to_lowercase().contains("browser"),
            "expected accurate EN transcript, got {:?}",
            res_en.text
        );
        assert_eq!(res_en.fast_command.as_deref(), Some("打开浏览器"));
        assert!(res_en.latency_ms < latency_cap_ms);

        let res_en_vscode = engine.transcribe_and_match_fast_wav(&wav_en_vscode);
        println!("[live-asr] 'Please open VS Code.' -> {res_en_vscode:?}");
        assert!(
            res_en_vscode.text.to_lowercase().contains("code"),
            "expected accurate EN tech transcript, got {:?}",
            res_en_vscode.text
        );
        assert_eq!(res_en_vscode.fast_command, None);
        assert!(res_en_vscode.latency_ms < latency_cap_ms);

        // Wake word + command in one breath ("sky，打开浏览器")
        let res_sky_cmd = engine.transcribe_and_match_fast_wav(&wav_sky_cmd);
        println!("[live-asr] 'sky，打开浏览器' -> {res_sky_cmd:?}");
        assert!(res_sky_cmd.latency_ms < latency_cap_ms);
        match match_and_strip_wake_word(&res_sky_cmd.text, "sky") {
            WakeMatch::WakeWithCommand(cmd) => {
                assert!(
                    cmd.contains("打开浏览器"),
                    "expected stripped command '打开浏览器', got {cmd:?}"
                );
                assert_eq!(match_fast_command_phrase(&cmd).as_deref(), Some("打开浏览器"));
            }
            other => panic!(
                "expected WakeWithCommand from {:?}, got {other:?}",
                res_sky_cmd.text
            ),
        }

        // Bare "sky" wake word (handles English "Sky." AND Chinese-accent "スカイ。" / "使カい。")
        let res_sky_bare = engine.transcribe_and_match_fast_wav(&wav_sky_bare);
        println!("[live-sensevoice] bare 'sky' -> {res_sky_bare:?}");
        assert!(res_sky_bare.latency_ms < 250);
        assert_eq!(
            match_and_strip_wake_word(&res_sky_bare.text, "sky"),
            WakeMatch::BareWake,
            "bare 'sky' output {:?} MUST match WakeMatch::BareWake",
            res_sky_bare.text
        );

        // Pure silence & low white noise must produce empty text (ZERO hallucinations!)
        let silence_pcm = vec![0i16; TARGET_CAPTURE_SAMPLE_RATE as usize];
        let res_silence = engine.transcribe_and_match_fast_pcm_16k(&silence_pcm);
        assert!(res_silence.text.is_empty());
        assert_eq!(res_silence.fast_command, None);

        let low_noise = pseudo_noise_i16(0x1234_5678, 0.002, TARGET_CAPTURE_SAMPLE_RATE as usize);
        let res_noise = engine.transcribe_and_match_fast_pcm_16k(&low_noise);
        assert!(
            res_noise.text.is_empty(),
            "low noise must yield empty text, got {:?}",
            res_noise.text
        );

        // Release the engine's ONNX session before testing a fresh cold-loaded SenseVoiceAsrHook.
        drop(engine);

        // Direct SenseVoiceAsrHook OfflineAsrHook trait cold-load + warm smoke check.
        let hook = SenseVoiceAsrHook::new();
        assert_eq!(hook.name(), SENSEVOICE_ENGINE_NAME);
        assert!(hook.is_available());
        let decoded_browser = decode_wav_pcm16(&wav_open_browser).unwrap();
        let mut rs = LinearResampler::new(
            decoded_browser.sample_rate,
            decoded_browser.channels,
            TARGET_CAPTURE_SAMPLE_RATE,
        );
        let pcm_16k = rs.process_interleaved_i16(&decoded_browser.samples);
        let direct_text = hook
            .transcribe_16k(&pcm_16k)
            .expect("SenseVoiceAsrHook::transcribe_16k should cold-load and succeed cleanly");
        assert!(hook.is_loaded());
        assert!(
            direct_text.contains("打开浏览器"),
            "direct hook expected '打开浏览器', got {direct_text:?}"
        );
    }

    #[test]
    fn sensevoice_recommended_threads_is_two_and_play_pcm_is_non_blocking() {
        assert_eq!(crate::sensevoice::recommended_num_threads(), 2);

        let engine = VoiceEngine::new(VoiceConfig {
            disable_hardware_audio: true,
            ..Default::default()
        });
        let t0 = std::time::Instant::now();
        assert!(matches!(
            engine.play_pcm_24k(&[0i16; 480]),
            Err(VoiceError::DeviceUnavailable(_))
        ));
        assert!(
            t0.elapsed() < Duration::from_millis(5),
            "play_pcm_24k must never block caller"
        );
    }

    fn pseudo_noise_i16(seed: u32, amp: f32, num_samples: usize) -> Vec<i16> {
        let mut x = seed.max(1);
        let mut out = Vec::with_capacity(num_samples);
        for _ in 0..num_samples {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let u = (x as f32 / u32::MAX as f32) * 2.0 - 1.0;
            out.push((u * amp * 32767.0).clamp(-32768.0, 32767.0).round() as i16);
        }
        out
    }

    fn mix_pcm16(a: &[i16], b: &[i16]) -> Vec<i16> {
        a.iter()
            .zip(b.iter())
            .map(|(&x, &y)| (x as i32 + y as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16)
            .collect()
    }

    #[test]
    fn biquad_high_pass_80hz_attenuates_rumble_and_preserves_speech() {
        let n = 3200; // 200ms @ 16kHz (measure steady-state second half)
        let rumble_30 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 30.0, 0.5, n);
        let hum_50 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 50.0, 0.5, n);
        let voice_220 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 220.0, 0.5, n);
        let voice_440 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 440.0, 0.5, n);
        let voice_1000 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 1000.0, 0.5, n);

        let mut hp = BiquadHighPass::voice_80hz();
        let out_30 = hp.process_i16(&rumble_30);
        let ratio_30 = compute_rms_i16(&out_30[1600..]) / compute_rms_i16(&rumble_30[1600..]);
        assert!(
            ratio_30 < 0.22,
            "30Hz sub-bass rumble should be attenuated >13dB, ratio={ratio_30}"
        );

        hp.reset();
        let out_50 = hp.process_i16(&hum_50);
        let ratio_50 = compute_rms_i16(&out_50[1600..]) / compute_rms_i16(&hum_50[1600..]);
        assert!(
            ratio_50 < 0.42,
            "50Hz AC hum should be strongly attenuated, ratio={ratio_50}"
        );

        hp.reset();
        let out_220 = hp.process_i16(&voice_220);
        let ratio_220 = compute_rms_i16(&out_220[1600..]) / compute_rms_i16(&voice_220[1600..]);
        assert!(
            ratio_220 > 0.96,
            "220Hz warm human voice fundamental must pass near unity, ratio={ratio_220}"
        );

        hp.reset();
        let out_440 = hp.process_i16(&voice_440);
        let ratio_440 = compute_rms_i16(&out_440[1600..]) / compute_rms_i16(&voice_440[1600..]);
        assert!(
            ratio_440 > 0.98,
            "440Hz speech fundamental must pass transparently, ratio={ratio_440}"
        );

        hp.reset();
        let out_1000 = hp.process_i16(&voice_1000);
        let ratio_1000 = compute_rms_i16(&out_1000[1600..]) / compute_rms_i16(&voice_1000[1600..]);
        assert!(
            ratio_1000 > 0.99,
            "1000Hz speech formant must pass transparently, ratio={ratio_1000}"
        );
    }

    #[test]
    fn voice_cleaner_suppresses_stationary_noise_while_preserving_speech_and_consonants() {
        let mut cleaner = VoiceCleaner::new(TARGET_CAPTURE_SAMPLE_RATE);

        // 1) Feed 30 frames (600ms) of steady stationary broadband ambient noise (~0.025 RMS).
        let noise_stream = pseudo_noise_i16(0x1234_5678, 0.044, FRAME_SAMPLES_16K_20MS * 30);
        let raw_noise_rms = compute_rms_i16(&noise_stream[FRAME_SAMPLES_16K_20MS * 20..]);
        let mut cleaned_noise_tail = Vec::new();
        for (idx, chunk) in noise_stream
            .as_chunks::<FRAME_SAMPLES_16K_20MS>()
            .0
            .iter()
            .enumerate()
        {
            let out = cleaner.process_frame_i16(chunk);
            if idx >= 20 {
                cleaned_noise_tail.extend_from_slice(&out);
            }
        }
        let clean_noise_rms = compute_rms_i16(&cleaned_noise_tail);
        assert!(
            clean_noise_rms < raw_noise_rms * 0.42,
            "stationary noise should be suppressed strongly: raw={raw_noise_rms:.4}, clean={clean_noise_rms:.4}"
        );

        // 2) Speech arrives immediately on top of noise -> passes with minimal attenuation!
        let speech_tone = sine_wave_i16(
            TARGET_CAPTURE_SAMPLE_RATE,
            600.0,
            0.22,
            FRAME_SAMPLES_16K_20MS * 6,
        );
        let noisy_speech = mix_pcm16(
            &speech_tone,
            &noise_stream[..FRAME_SAMPLES_16K_20MS * 6],
        );
        let mut cleaned_speech = Vec::new();
        for chunk in noisy_speech.as_chunks::<FRAME_SAMPLES_16K_20MS>().0 {
            cleaned_speech.extend_from_slice(&cleaner.process_frame_i16(chunk));
        }
        let speech_in_rms = compute_rms_i16(&speech_tone[FRAME_SAMPLES_16K_20MS..]);
        let speech_out_rms = compute_rms_i16(&cleaned_speech[FRAME_SAMPLES_16K_20MS..]);
        assert!(
            speech_out_rms >= speech_in_rms * 0.85,
            "speech must not be crushed by cleaner: in={speech_in_rms:.4}, out={speech_out_rms:.4}"
        );

        // 3) Trailing high-frequency consonant ("s"/"t" @ 4200Hz) right after vowel -> preserved!
        let consonant = sine_wave_i16(
            TARGET_CAPTURE_SAMPLE_RATE,
            4200.0,
            0.08,
            FRAME_SAMPLES_16K_20MS * 2,
        );
        let mut cleaned_cons = Vec::new();
        for chunk in consonant.as_chunks::<FRAME_SAMPLES_16K_20MS>().0 {
            cleaned_cons.extend_from_slice(&cleaner.process_frame_i16(chunk));
        }
        let cons_in_rms = compute_rms_i16(&consonant);
        let cons_out_rms = compute_rms_i16(&cleaned_cons);
        assert!(
            cons_out_rms >= cons_in_rms * 0.65,
            "trailing speech consonants must be protected during hangover: in={cons_in_rms:.4}, out={cons_out_rms:.4}"
        );
    }

    #[test]
    fn normalize_speech_pcm16_hits_target_rms_with_gentle_max_gain_and_soft_peak_limit() {
        // 1) Moderate soft speech (RMS ~0.035) -> gently boosted cleanly to ~0.10 RMS.
        let soft = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 500.0, 0.05, 3200);
        let norm_soft = normalize_speech_pcm16(&soft);
        let s_rms = compute_rms_i16(&norm_soft);
        assert!(
            (0.088..=0.112).contains(&s_rms),
            "soft speech normalized RMS should be ~0.10, got {s_rms}"
        );

        // 2) Very quiet signal (RMS ~0.010) -> gain MUST be capped at MAX_GAIN = 3.5 (NEVER +20dB!).
        let very_quiet = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 500.0, 0.014, 3200);
        let in_q_rms = compute_rms_i16(&very_quiet);
        let norm_very_quiet = normalize_speech_pcm16(&very_quiet);
        let out_q_rms = compute_rms_i16(&norm_very_quiet);
        let applied_gain = out_q_rms / in_q_rms;
        assert!(
            applied_gain <= 3.55,
            "MAX_GAIN must stay <= 3.5 so quiet noise is never over-boosted; got {applied_gain:.2}x"
        );

        // 3) Loud speech (RMS ~0.50) -> attenuated cleanly to ~0.10 RMS.
        let loud = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 500.0, 0.70, 3200);
        let norm_loud = normalize_speech_pcm16(&loud);
        let l_rms = compute_rms_i16(&norm_loud);
        assert!(
            (0.088..=0.112).contains(&l_rms),
            "loud speech normalized RMS should be ~0.10, got {l_rms}"
        );

        // 4) Speech with sharp transient spike -> soft peak limited strictly <= 0.94 full scale!
        let mut spiky = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 500.0, 0.05, 3200);
        spiky[800] = i16::MAX;
        spiky[801] = i16::MIN;
        let norm_spiky = normalize_speech_pcm16(&spiky);
        let max_peak = norm_spiky
            .iter()
            .map(|&s| (s as f32 / 32768.0).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_peak <= 0.941,
            "soft peak limiter must keep peaks <= 0.94 full scale, got {max_peak}"
        );

        // 5) Pure silence stays silent (never amplifies zero/hiss).
        let silent = vec![0i16; 1600];
        assert_eq!(normalize_speech_pcm16(&silent), silent);
    }

    #[test]
    fn toggle_ptt_auto_stops_cleanly_in_ambient_noise() {
        let cfg = VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::PushToTalkRightAlt,
            ..Default::default()
        };
        let engine = VoiceEngine::new(cfg);
        let mut rx = engine.subscribe();

        // Ambient room noise (broadband + 220Hz fan hum, RMS ~0.028 >> old hardcoded 0.012 bug!)
        let make_ambient = |seed: u32, frames: usize| -> Vec<i16> {
            let n = FRAME_SAMPLES_16K_20MS * frames;
            let bb = pseudo_noise_i16(seed, 0.042, n);
            let fan = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 220.0, 0.020, n);
            mix_pcm16(&bb, &fan)
        };

        // 1) Pre-session ambient noise warms up rolling room noise floor before clicking mic.
        let pre_noise = make_ambient(0xAA11_2233, 25);
        assert!(
            compute_rms_i16(&pre_noise) > 0.020,
            "test fixture ambient noise must exceed old hardcoded 0.012 bug threshold"
        );
        engine.feed_pcm_16k(&pre_noise);

        // 2) User clicks mic button to start click-to-talk.
        assert!(engine.toggle_ptt());
        assert!(engine.is_ptt_active());

        // 3) User speaks clearly over the ambient noise for 400ms (20 frames).
        let speech_only = sine_wave_i16(
            TARGET_CAPTURE_SAMPLE_RATE,
            520.0,
            0.24,
            FRAME_SAMPLES_16K_20MS * 20,
        );
        let speech_in_noise = mix_pcm16(&speech_only, &make_ambient(0xBB44_5566, 20));
        engine.feed_pcm_16k(&speech_in_noise);
        assert!(engine.is_ptt_active(), "must stay active while speaking");

        // 4) User pauses for 1.6s (80 frames) while ambient noise continues!
        // With the old hardcoded 0.012 threshold, this would record FOREVER; now it auto-stops!
        let post_noise = make_ambient(0xCC77_8899, 80);
        engine.feed_pcm_16k(&post_noise);
        assert!(
            !engine.is_ptt_active(),
            "click-to-talk MUST auto-stop cleanly after ~1.4s pause even with continuous ambient noise"
        );

        let mut wav_out: Option<Vec<u8>> = None;
        while let Ok(ev) = rx.try_recv() {
            if let VoiceEvent::UtteranceWav(w) = ev {
                wav_out = Some(w);
            }
        }
        let wav = wav_out.expect("expected normalized UtteranceWav after adaptive auto-stop");
        let decoded = decode_wav_pcm16(&wav).expect("valid 16kHz WAV");
        assert_eq!(decoded.sample_rate, TARGET_CAPTURE_SAMPLE_RATE);
        assert!(!decoded.samples.is_empty());

        // 5) Also verify cold-start click-to-talk where noise only starts AFTER the user speaks!
        let cold_engine = VoiceEngine::new(VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::PushToTalkRightAlt,
            ..Default::default()
        });
        assert!(cold_engine.toggle_ptt());
        cold_engine.feed_pcm_16k(&speech_only);
        assert!(cold_engine.is_ptt_active());
        cold_engine.feed_pcm_16k(&make_ambient(0xDD99_0011, 85));
        assert!(
            !cold_engine.is_ptt_active(),
            "cold-start click-to-talk must also auto-stop cleanly when ambient noise follows speech"
        );
    }

    #[test]
    fn adaptive_vad_system_speaker_awareness_blocks_bleed_and_triggers_real_laptop_speech() {
        let mut vad = AdaptiveVad::new(VadConfig::default());

        let quiet_ctx = EchoContext {
            tts_playing: false,
            playback_rms: 0.0,
            ms_since_playback_end: 5000,
            system_playback_rms: 0.0,
            echo_dominated: false,
        };
        let music_ctx = EchoContext {
            tts_playing: false,
            playback_rms: 0.0,
            ms_since_playback_end: 5000,
            system_playback_rms: 0.65,
            echo_dominated: false,
        };
        let max_music_ctx = EchoContext {
            tts_playing: false,
            playback_rms: 0.0,
            ms_since_playback_end: 5000,
            system_playback_rms: 1.0,
            echo_dominated: false,
        };

        // Threshold must rise realistically with laptop speaker coupling while NEVER exceeding 0.075.
        let t_quiet = vad.effective_threshold(quiet_ctx);
        let t_music = vad.effective_threshold(music_ctx);
        let t_max = vad.effective_threshold(max_music_ctx);
        assert!(
            (t_quiet - 0.0075).abs() < 1e-4,
            "quiet threshold should be 0.0075, got {t_quiet}"
        );
        assert!(
            t_music > 0.036 && t_music < 0.055,
            "realistic laptop music threshold at 0.65 peak should be ~0.044, got {t_music}"
        );
        assert!(
            t_max <= 0.0751,
            "system playback threshold must stay capped <= 0.075, got {t_max}"
        );

        // 1) Normal quiet-room laptop speech (0.025 RMS -> amp ~0.0354) triggers cleanly!
        let quiet_speech =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 440.0, 0.0354, FRAME_SAMPLES_16K_20MS);
        let q_rms = compute_rms_i16(&quiet_speech);
        assert!((q_rms - 0.025).abs() < 0.002);
        let mut quiet_started = false;
        for _ in 0..4 {
            if matches!(
                vad.process_frame(&quiet_speech, quiet_ctx),
                VadDecision::SpeechStarted { barge_in: false, .. }
            ) {
                quiet_started = true;
            }
        }
        assert!(
            quiet_started,
            "Hands-Free VAD must trigger effortlessly on 0.025 RMS speech in quiet room"
        );
        vad.reset_utterance();

        // 2) Low laptop speaker bleed during music (~0.020 RMS -> amp 0.0283) is rejected!
        let speaker_bleed =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 440.0, 0.0283, FRAME_SAMPLES_16K_20MS);
        assert!((compute_rms_i16(&speaker_bleed) - 0.020).abs() < 0.002);
        for _ in 0..12 {
            assert_eq!(
                vad.process_frame(&speaker_bleed, music_ctx),
                VadDecision::Silence,
                "0.020 RMS speaker bleed must not falsely trigger Hands-Free VAD"
            );
        }

        // 3) Loud bass drum (120Hz) fails voice-band quality check -> suppressed!
        let bass_drum =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 120.0, 0.20, FRAME_SAMPLES_16K_20MS);
        assert!(
            compute_voice_band_ratio_16k(&bass_drum) < 0.34,
            "120Hz bass drum should score low on 300-3000Hz voice-band ratio"
        );
        for _ in 0..12 {
            assert_eq!(
                vad.process_frame(&bass_drum, music_ctx),
                VadDecision::Silence,
                "bass drum during music must not trigger Hands-Free VAD"
            );
        }

        // 4) Loud cymbal / hiss (5500Hz) fails ZCR + voice-band check -> suppressed!
        let cymbal =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 5500.0, 0.20, FRAME_SAMPLES_16K_20MS);
        for _ in 0..12 {
            assert_eq!(
                vad.process_frame(&cymbal, music_ctx),
                VadDecision::Silence,
                "cymbal/hiss during music must not trigger Hands-Free VAD"
            );
        }

        // 5) Normal human speech (0.055 RMS -> amp 0.078) with system_playback_rms = 0.65
        //    triggers cleanly in 4 frames (80ms) AND continues cleanly without dropping!
        let normal_speech_over_music =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 520.0, 0.078, FRAME_SAMPLES_16K_20MS);
        assert!((compute_rms_i16(&normal_speech_over_music) - 0.055).abs() < 0.003);
        let mut started = false;
        for _ in 0..4 {
            if let VadDecision::SpeechStarted { barge_in, .. } =
                vad.process_frame(&normal_speech_over_music, music_ctx)
            {
                assert!(!barge_in, "music playback is not Skydive TTS barge-in");
                started = true;
                break;
            }
        }
        assert!(
            started,
            "normal 0.055 RMS human speech must trigger Hands-Free VAD even at system_playback_rms=0.65"
        );
        assert_eq!(
            vad.process_frame(&normal_speech_over_music, music_ctx),
            VadDecision::SpeechContinue,
            "ongoing 0.055 RMS speech over music must continue cleanly without false end"
        );
    }

    #[test]
    fn hands_free_vad_orb_amplitude_responds_naturally_to_live_voice_over_music() {
        let cfg = VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::HandsFreeVad,
            ..Default::default()
        };
        let engine = VoiceEngine::new(cfg);
        let mut rx = engine.subscribe();

        let music_ctx = EchoContext {
            tts_playing: false,
            playback_rms: 0.0,
            ms_since_playback_end: 5000,
            system_playback_rms: 0.65,
            echo_dominated: false,
        };

        // Live voice energy (0.055 RMS) over music must NOT be clamped to 0.0 on the orb!
        let voice_frame =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 520.0, 0.078, FRAME_SAMPLES_16K_20MS * 5);
        engine.feed_pcm_16k_with_echo(&voice_frame, music_ctx);

        let mut positive_amps = 0usize;
        let mut saw_start = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::Amplitude(a) if a > 0.0 => positive_amps += 1,
                VoiceEvent::SpeechStarted => saw_start = true,
                _ => {}
            }
        }
        assert!(
            positive_amps >= 4,
            "GlassOrb Amplitude must respond naturally on live voice over music, got {positive_amps} positive frames"
        );
        assert!(saw_start, "Hands-Free VAD should start on 0.055 RMS voice over music");
    }

    #[test]
    fn fast_command_matching_and_sensevoice_postprocess_reject_gibberish() {
        assert!(!FAST_COMMAND_PHRASES.is_empty());

        // Exact & punctuation/whitespace-insensitive ZH fast commands
        assert_eq!(
            match_fast_command_phrase("打开浏览器").as_deref(),
            Some("打开浏览器")
        );
        assert_eq!(
            match_fast_command_phrase("打开 QQ 音乐。").as_deref(),
            Some("打开QQ音乐")
        );
        assert_eq!(
            match_fast_command_phrase("打开 B 站").as_deref(),
            Some("打开B站")
        );
        assert_eq!(
            match_fast_command_phrase("下一首。").as_deref(),
            Some("下一首")
        );

        // Natural ZH & EN fast command variants
        assert_eq!(
            match_fast_command_phrase("Open Chrome.").as_deref(),
            Some("打开谷歌浏览器")
        );
        assert_eq!(
            match_fast_command_phrase("Volume up!").as_deref(),
            Some("声音大一点")
        );
        assert_eq!(
            match_fast_command_phrase("Pause music").as_deref(),
            Some("暂停播放")
        );
        assert_eq!(
            match_fast_command_phrase("调大音量。").as_deref(),
            Some("声音大一点")
        );

        // Open / multi-clause utterances MUST return None so full transcript flows to LLM!
        assert_eq!(match_fast_command_phrase("打开网易云播放周杰伦。"), None);
        assert_eq!(match_fast_command_phrase("把画板里画个五角星。"), None);
        assert_eq!(match_fast_command_phrase("爆发后这种"), None);
        assert_eq!(
            match_fast_command_phrase("今天天气真不错帮我画一只小猫"),
            None
        );

        // SenseVoice event & low-energy 1-char hallucination filter
        assert_eq!(
            postprocess_sensevoice_output("打开浏览器。", "<|Speech|>", 0.08).as_deref(),
            Some("打开浏览器。")
        );
        assert_eq!(
            postprocess_sensevoice_output("打开浏览器。", "", 0.08).as_deref(),
            Some("打开浏览器。")
        );
        assert_eq!(
            postprocess_sensevoice_output("哈哈", "<|Laughter|>", 0.08),
            None
        );
        // Single-char noise hallucinations (e.g. from keystrokes/desk taps even after AGC boost) MUST be rejected!
        for single_noise in ["嗯", "啊", "哒", "咔", "一", "그."] {
            assert_eq!(
                postprocess_sensevoice_output(single_noise, "<|Speech|>", 0.14),
                None,
                "expected single-char noise hallucination {single_noise:?} to be filtered"
            );
        }
        assert_eq!(
            postprocess_sensevoice_output("bgm", "<|BGM|>", 0.08),
            None
        );
        assert_eq!(
            postprocess_sensevoice_output("그.", "<|Speech|>", 0.006),
            None
        );
        assert_eq!(
            postprocess_sensevoice_output("嗯。", "<|Speech|>", 0.010),
            None
        );
        assert_eq!(
            postprocess_sensevoice_output("。。。", "<|Speech|>", 0.08),
            None
        );

        // FastSttWorker disabled status check
        let worker = FastSttWorker::spawn(true);
        assert!(!worker.is_available());
        assert_eq!(worker.engine_status(), "unavailable");
        assert_eq!(
            worker.recognize_pcm_16k(&[0i16; 3200], Duration::from_millis(50)),
            None
        );
    }

    #[test]
    fn wake_word_matching_and_conversation_tracker_full_lifecycle() {
        // 1) Bare wake variants (including SenseVoice Chinese-accent empirical outputs)
        for bare in [
            "sky",
            "Sky.",
            "sky。",
            "SKY!",
            "skye",
            "skydive",
            "hey sky",
            "Hi Sky!",
            "ok sky.",
            "嗨 sky",
            "嘿 sky",
            "嗨sky",
            "嘿sky。",
            "斯凯",
            "思凯。",
            "スカイ。",
            "使カい。",
            "skype",
            "Skype.",
        ] {
            assert_eq!(
                match_and_strip_wake_word(bare, "sky"),
                WakeMatch::BareWake,
                "expected BareWake for {bare:?}"
            );
        }

        // 2) One-breath wake + command (cleanly strips wake word + leading punctuation/space)
        assert_eq!(
            match_and_strip_wake_word("sky，打开浏览器", "sky"),
            WakeMatch::WakeWithCommand("打开浏览器".into())
        );
        assert_eq!(
            match_and_strip_wake_word("sky帮我放首歌", "sky"),
            WakeMatch::WakeWithCommand("帮我放首歌".into())
        );
        assert_eq!(
            match_and_strip_wake_word("hey sky open chrome", "sky"),
            WakeMatch::WakeWithCommand("open chrome".into())
        );
        assert_eq!(
            match_and_strip_wake_word("嘿sky，帮我调大音量。", "sky"),
            WakeMatch::WakeWithCommand("帮我调大音量。".into())
        );
        assert_eq!(
            match_and_strip_wake_word("スカイ、打开浏览器", "sky"),
            WakeMatch::WakeWithCommand("打开浏览器".into())
        );
        assert_eq!(
            match_and_strip_wake_word("skype，打开设置", "sky"),
            WakeMatch::WakeWithCommand("打开设置".into())
        );

        // 3) Mid-sentence mentions & partial ASCII words MUST NOT falsely wake!
        for non_wake in [
            "下载 skype",
            "帮我下载skype",
            "打开 skype",
            "用 skype 打个电话",
            "skyline 很好看",
            "skyblue 颜色",
            "今天天气真不错",
            "帮我打开浏览器",
            "我在看 sky 的直播",
        ] {
            assert_eq!(
                match_and_strip_wake_word(non_wake, "sky"),
                WakeMatch::NotMatched,
                "MUST NOT falsely wake on {non_wake:?}"
            );
        }

        // 4) Custom wake word support
        assert_eq!(
            match_and_strip_wake_word("hey jarvis, open terminal", "jarvis"),
            WakeMatch::WakeWithCommand("open terminal".into())
        );
        assert_eq!(
            match_and_strip_wake_word("Jarvis!", "jarvis"),
            WakeMatch::BareWake
        );
        assert_eq!(
            match_and_strip_wake_word("sky，打开浏览器", "jarvis"),
            WakeMatch::NotMatched
        );

        // 5) Dismissal phrases (only brief <= 8 normalized chars)
        for bye in [
            "好了",
            "好了。",
            "没事了",
            "退下",
            "先退下",
            "不用了",
            "没别的事了",
            "就这样",
            "辛苦了没事",
            "sleep",
            "Dismiss!",
        ] {
            assert!(
                is_dismissal_phrase(bye),
                "expected dismissal phrase true for {bye:?}"
            );
        }
        for keep_going in [
            "帮我看看这个好了没有",
            "好了打开浏览器",
            "这件事已经没事了帮我查一下",
            "打开设置",
        ] {
            assert!(
                !is_dismissal_phrase(keep_going),
                "MUST NOT treat normal command {keep_going:?} as dismissal"
            );
        }

        // 6) WakeConversationTracker multi-turn follow-up, busy-pause, dismissal & expiry
        let mut tracker = WakeConversationTracker::new(true, "sky", 15);
        let t0 = std::time::Instant::now();

        // When Hands-Free is off -> WakeState::Off & PassThrough
        assert_eq!(tracker.current_state(false, t0), (WakeState::Off, 0));
        assert_eq!(
            tracker.evaluate_utterance("打开浏览器", false, t0),
            WakeDecision::PassThrough("打开浏览器".into())
        );

        // In Hands-Free Standby -> background chatter ignored cleanly
        assert_eq!(tracker.current_state(true, t0), (WakeState::Standby, 0));
        assert_eq!(
            tracker.evaluate_utterance("旁边聊天内容", true, t0),
            WakeDecision::IgnoredStandby
        );

        // One-breath wake + command activates 15s window immediately
        assert_eq!(
            tracker.evaluate_utterance("sky，打开浏览器", true, t0),
            WakeDecision::AwakenedWithCommand("打开浏览器".into())
        );
        assert_eq!(tracker.current_state(true, t0), (WakeState::Active, 15));

        // Busy-pause while Skydive thinks/executes/speaks for 40s MUST NOT expire window!
        let t1 = t0 + Duration::from_secs(2);
        assert!(!tracker.is_busy());
        tracker.set_busy_at(true, t1);
        assert!(tracker.is_busy());
        let t_long_busy = t1 + Duration::from_secs(40);
        let (busy_state, busy_rem) = tracker.current_state(true, t_long_busy);
        assert_eq!(busy_state, WakeState::Active);
        assert_eq!(busy_rem, 13);

        // Assistant reply finished -> resets FULL fresh 15s follow-up window!
        tracker.on_assistant_reply_finished_at(t_long_busy);
        assert!(!tracker.is_busy());
        assert_eq!(
            tracker.current_state(true, t_long_busy),
            (WakeState::Active, 15)
        );

        // Empty / punctuation-only cough while Active MUST NOT refresh the 15s window!
        let t_cough = t_long_busy + Duration::from_secs(7);
        assert_eq!(tracker.current_state(true, t_cough), (WakeState::Active, 8));
        assert_eq!(
            tracker.evaluate_utterance("", true, t_cough),
            WakeDecision::PassThrough(String::new())
        );
        assert_eq!(
            tracker.evaluate_utterance("...", true, t_cough),
            WakeDecision::PassThrough(String::new())
        );
        assert_eq!(
            tracker.current_state(true, t_cough),
            (WakeState::Active, 8),
            "empty or punctuation-only noise while Active MUST NOT refresh countdown"
        );

        // Multi-turn follow-up 10s later WITHOUT repeating "sky" passes straight through & refreshes!
        let t_turn2 = t_long_busy + Duration::from_secs(10);
        assert_eq!(tracker.current_state(true, t_turn2), (WakeState::Active, 5));
        assert_eq!(
            tracker.evaluate_utterance("再把声音调大一点", true, t_turn2),
            WakeDecision::PassThrough("再把声音调大一点".into())
        );
        assert_eq!(
            tracker.current_state(true, t_turn2),
            (WakeState::Active, 15)
        );

        // Another turn 12s later still works without saying "sky"!
        let t_turn3 = t_turn2 + Duration::from_secs(12);
        assert_eq!(
            tracker.evaluate_utterance("下一首", true, t_turn3),
            WakeDecision::PassThrough("下一首".into())
        );

        // Dismissal phrase immediately returns to Standby!
        let t_dismiss = t_turn3 + Duration::from_secs(2);
        assert_eq!(
            tracker.evaluate_utterance("好了。", true, t_dismiss),
            WakeDecision::Dismissed
        );
        assert_eq!(
            tracker.current_state(true, t_dismiss),
            (WakeState::Standby, 0)
        );

        // Bare wake activates window, then natural 15s expiry returns to Standby
        let t_bare = t_dismiss + Duration::from_secs(1);
        assert_eq!(
            tracker.evaluate_utterance("スカイ。", true, t_bare),
            WakeDecision::AwakenedBare
        );
        assert_eq!(tracker.current_state(true, t_bare), (WakeState::Active, 15));

        let t_expired = t_bare + Duration::from_secs(16);
        assert_eq!(
            tracker.current_state(true, t_expired),
            (WakeState::Standby, 0)
        );
        assert_eq!(
            tracker.evaluate_utterance("随便说句话", true, t_expired),
            WakeDecision::IgnoredStandby
        );

        // Disabling wake word via update_config turns state Off cleanly
        tracker.update_config(false, "sky", 15);
        assert_eq!(tracker.current_state(true, t_expired), (WakeState::Off, 0));
        assert_eq!(
            tracker.evaluate_utterance("随便说句话", true, t_expired),
            WakeDecision::PassThrough("随便说句话".into())
        );
    }

    #[test]
    fn voice_engine_mute_toggle_discards_mid_capture_and_auto_clears_on_ptt() {
        let mut cfg = VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::HandsFreeVad,
            ..Default::default()
        };
        cfg.capture.vad.speech_start_frames = 3;
        cfg.capture.vad.speech_end_silence_frames = 4;

        let engine = VoiceEngine::new(cfg);
        let mut rx = engine.subscribe();

        assert!(!engine.is_muted());
        assert!(engine.toggle_mute());
        assert!(engine.is_muted());

        // 1) While muted in Hands-Free mode, loud speech must emit ZERO SpeechStarted/Ended/Wav
        //    and keep Amplitude strictly 0.0!
        let loud_speech = sine_wave_i16(
            TARGET_CAPTURE_SAMPLE_RATE,
            440.0,
            0.35,
            FRAME_SAMPLES_16K_20MS * 10,
        );
        let silence = vec![0i16; FRAME_SAMPLES_16K_20MS * 8];
        engine.feed_pcm_16k(&loud_speech);
        engine.feed_pcm_16k(&silence);

        let mut saw_zero_amp = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::Amplitude(a) => {
                    assert_eq!(a, 0.0, "muted Hands-Free orb amplitude MUST stay 0.0");
                    saw_zero_amp = true;
                }
                VoiceEvent::SpeechStarted
                | VoiceEvent::SpeechEnded
                | VoiceEvent::UtteranceWav(_)
                | VoiceEvent::PcmChunk16k(_) => {
                    panic!("muted Hands-Free mode MUST NOT emit {ev:?}");
                }
                _ => {}
            }
        }
        assert!(saw_zero_amp, "expected calm Amplitude(0.0) while muted");

        // 2) Unmute -> start real speech mid-capture -> click Mute mid-utterance!
        //    MUST abort/discard cleanly WITHOUT emitting SpeechEnded or UtteranceWav!
        assert!(!engine.toggle_mute());
        assert!(!engine.is_muted());

        engine.feed_pcm_16k(&loud_speech);
        let mut saw_start = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, VoiceEvent::SpeechStarted) {
                saw_start = true;
            }
        }
        assert!(saw_start, "unmuted Hands-Free VAD must immediately resume");

        // Now mute RIGHT in the middle of active speech capture!
        assert!(engine.set_muted(true));
        assert!(engine.is_muted());
        engine.feed_pcm_16k(&silence);
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::Amplitude(a) => assert_eq!(a, 0.0),
                VoiceEvent::SpeechEnded | VoiceEvent::UtteranceWav(_) => {
                    panic!("muting mid-utterance MUST discard without emitting {ev:?}");
                }
                _ => {}
            }
        }

        // 3) Click-to-talk (ptt_recording) active in Hands-Free mode + click Mute ->
        //    MUST abort ptt_recording cleanly without emitting SpeechEnded or UtteranceWav!
        assert!(!engine.set_muted(false));
        assert!(engine.toggle_ptt());
        assert!(engine.is_ptt_active());
        engine.feed_pcm_16k(&loud_speech);
        while rx.try_recv().is_ok() {}
        assert!(engine.set_muted(true));
        assert!(engine.is_muted());
        assert!(
            !engine.is_ptt_active(),
            "set_muted(true) MUST abort an active ptt_recording session cleanly"
        );
        engine.feed_pcm_16k(&silence);
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::Amplitude(a) => assert_eq!(a, 0.0),
                VoiceEvent::SpeechEnded | VoiceEvent::UtteranceWav(_) => {
                    panic!("muting active click-to-talk MUST discard without emitting {ev:?}");
                }
                _ => {}
            }
        }

        // 4) Switching to Push-to-Talk MUST automatically reset mic_muted to false!
        engine.set_trigger_mode(VoiceTriggerMode::PushToTalkRightAlt);
        assert!(
            !engine.is_muted(),
            "switching to Push-to-Talk MUST auto-clear temporary mute"
        );
    }

    #[test]
    fn silent_or_hardware_disabled_tts_always_emits_playback_state_false() {
        struct FailingOfflineTts;
        impl OfflineTtsHook for FailingOfflineTts {
            fn name(&self) -> &str {
                "failing-tts"
            }
            fn synthesize(&self, _text: &str) -> Result<SynthesizedAudio, VoiceError> {
                Err(VoiceError::TtsFailed("synthetic synthesis failure".into()))
            }
        }

        struct SilentOfflineTts;
        impl OfflineTtsHook for SilentOfflineTts {
            fn name(&self) -> &str {
                "dummy-audio-tts"
            }
            fn synthesize(&self, _text: &str) -> Result<SynthesizedAudio, VoiceError> {
                Ok(SynthesizedAudio {
                    samples: vec![1200i16; 480],
                    sample_rate: 24_000,
                    channels: 1,
                })
            }
        }

        let wait_playback_false = |rx: &mut broadcast::Receiver<VoiceEvent>| -> bool {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                match rx.try_recv() {
                    Ok(VoiceEvent::PlaybackState(false)) => return true,
                    Ok(_) => continue,
                    Err(broadcast::error::TryRecvError::Empty) => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return false,
                }
            }
            false
        };

        let engine = VoiceEngine::new(VoiceConfig {
            disable_hardware_audio: true,
            ..Default::default()
        });
        let mut rx = engine.subscribe();

        // 1) Markdown-only / URL-only text yields 0 chunks -> MUST still emit PlaybackState(false)!
        engine
            .speak_text("```rust\nlet x = 1;\n```")
            .expect("speak_text should enqueue");
        assert!(
            wait_playback_false(&mut rx),
            "empty-chunk TTS must emit PlaybackState(false) so wake_tracker never stays stuck busy"
        );

        // 2) Failing TTS synthesis -> MUST still emit PlaybackState(false)!
        engine.set_extension_hooks(SpeechExtensionHooks {
            tts: Some(Arc::new(FailingOfflineTts)),
            ..Default::default()
        });
        engine
            .speak_text("我在。")
            .expect("speak_text should enqueue");
        assert!(
            wait_playback_false(&mut rx),
            "failed TTS synthesis must emit PlaybackState(false)"
        );

        // 3) Synthesis succeeds, but hardware audio output is disabled -> AudioPlayer rejects PlayPcm
        //    and MUST emit PlaybackState(false)!
        engine.set_extension_hooks(SpeechExtensionHooks {
            tts: Some(Arc::new(SilentOfflineTts)),
            ..Default::default()
        });
        engine
            .speak_text("我在。")
            .expect("speak_text should enqueue");
        assert!(
            wait_playback_false(&mut rx),
            "hardware-disabled TTS playback must emit PlaybackState(false)"
        );
    }

    #[test]
    fn audio_cue_synthesis_and_non_blocking_play_cue_behave_cleanly() {
        for cue in [AudioCue::ListenStart, AudioCue::ListenEnd] {
            let pcm = synthesize_audio_cue(cue);
            // 45ms @ 24kHz = 1080 samples
            assert_eq!(pcm.len(), 1080, "expected 45ms cue at 24kHz");
            let peak = pcm
                .iter()
                .map(|&s| (s as f32 / 32768.0).abs())
                .fold(0.0f32, f32::max);
            assert!(
                (0.075..=0.095).contains(&peak),
                "cue {cue:?} peak should be gentle ~0.09, got {peak}"
            );
            assert!(
                pcm[0].abs() <= 4 && pcm[pcm.len() - 1].abs() <= 4,
                "cue {cue:?} must start and end smoothly at zero (no click)"
            );
        }

        let engine = VoiceEngine::new(VoiceConfig {
            disable_hardware_audio: true,
            ..Default::default()
        });
        let mut rx = engine.subscribe();
        let t0 = std::time::Instant::now();
        engine.play_cue(AudioCue::ListenStart);
        engine.play_cue(AudioCue::ListenEnd);
        assert!(t0.elapsed() < std::time::Duration::from_millis(5));
        assert!(!engine.is_speaking());
        assert!(
            rx.try_recv().is_err(),
            "play_cue must not emit bogus PlaybackState events"
        );
    }

    #[test]
    fn stt_hallucination_filter_rejects_single_char_and_filler_noise_keeps_real_commands() {
        for garbage in [
            "",
            "   ",
            "。",
            "...",
            "?",
            "a",
            "I",
            "1",
            "嗯",
            "啊",
            "的",
            "一",
            "嗯。",
            "嗯嗯",
            "啊啊",
            "uh",
            "um",
            "hmm",
        ] {
            assert_eq!(
                sanitize_stt_transcript(garbage),
                None,
                "expected garbage/hallucination {garbage:?} to be filtered"
            );
        }

        for valid in [
            "打开浏览器",
            "暂停",
            "下一首",
            "帮我画一个太阳",
            "stop",
            "play music",
        ] {
            assert_eq!(
                sanitize_stt_transcript(valid).as_deref(),
                Some(valid),
                "expected valid command {valid:?} to pass"
            );
        }
    }

    #[test]
    fn duck_target_math_and_disabled_ducker_are_panic_free() {
        assert_eq!(compute_duck_target(0.0), 0.0);
        assert_eq!(compute_duck_target(0.01), 0.01);
        assert_eq!(compute_duck_target(0.03), 0.03);
        assert!((compute_duck_target(0.10) - 0.03).abs() < 1e-6);
        assert!((compute_duck_target(0.50) - 0.075).abs() < 1e-6);
        assert!((compute_duck_target(1.00) - 0.15).abs() < 1e-6);
        assert_eq!(compute_duck_target(f32::NAN), 0.0);

        let ducker = SystemAudioDucker::new(false);
        assert!(!ducker.is_enabled());
        ducker.duck();
        assert!(!ducker.is_ducked());
        ducker.restore();
        ducker.duck_async();
        ducker.restore_async();
        ducker.restore_immediate();
        ducker.set_peak_monitoring(true);
        assert_eq!(ducker.latest_system_peak(), 0.0);
        ducker.set_peak_monitoring(false);
    }

    #[cfg(windows)]
    #[test]
    fn windows_live_ducker_roundtrip_raii_drop_and_speaker_peak_telemetry() {
        // 1) Verify real Windows WASAPI IAudioMeterInformation::GetPeakValue() telemetry.
        let peak = SystemAudioDucker::read_system_render_peak();
        println!("[live-ducking-smoke] default render peak via IAudioMeterInformation: {peak:?}");
        if let Some(p) = peak {
            assert!(
                (0.0..=1.0).contains(&p) && p.is_finite(),
                "render peak must be finite in 0.0..=1.0, got {p}"
            );
        }

        // 2) Live duck -> verify lowered -> smooth restore -> verify EXACT original volume restored!
        let before = SystemAudioDucker::snapshot_external_active_session_volumes();
        println!(
            "[live-ducking-smoke] external active sessions before duck: {}",
            before.len()
        );
        {
            let ducker = SystemAudioDucker::new(true);
            assert!(ducker.is_enabled());
            ducker.duck();
            let ducked_cnt = ducker.ducked_session_count();
            println!("[live-ducking-smoke] ducked session count: {ducked_cnt}");

            let during = SystemAudioDucker::snapshot_external_active_session_volumes();
            for (key, orig_vol) in &before {
                if let Some((_, cur_vol)) = during.iter().find(|(k, _)| k == key) {
                    let expected = compute_duck_target(*orig_vol);
                    assert!(
                        (*cur_vol - expected).abs() < 0.015,
                        "session {key} should be ducked from {orig_vol} to {expected}, got {cur_vol}"
                    );
                }
            }

            let t_restore = std::time::Instant::now();
            ducker.restore();
            let restore_ms = t_restore.elapsed().as_millis();
            println!("[live-ducking-smoke] smooth restore completed in {restore_ms}ms");
            assert!(!ducker.is_ducked());

            let after = SystemAudioDucker::snapshot_external_active_session_volumes();
            for (key, orig_vol) in &before {
                if let Some((_, cur_vol)) = after.iter().find(|(k, _)| k == key) {
                    assert!(
                        (*cur_vol - *orig_vol).abs() < 0.005,
                        "session {key} MUST restore to exact original volume {orig_vol}, got {cur_vol}"
                    );
                }
            }
        }

        // 3) CRITICAL RAII DROP SAFETY: duck() WITHOUT calling restore(), then drop!
        {
            let ducker = SystemAudioDucker::new(true);
            ducker.duck();
            // Intentionally drop without calling restore()!
        }
        let after_drop = SystemAudioDucker::snapshot_external_active_session_volumes();
        for (key, orig_vol) in &before {
            if let Some((_, cur_vol)) = after_drop.iter().find(|(k, _)| k == key) {
                assert!(
                    (*cur_vol - *orig_vol).abs() < 0.005,
                    "RAII Drop MUST synchronously restore session {key} to {orig_vol}, got {cur_vol}"
                );
            }
        }

        // 4) Live VoiceEngine capture check (default cpal physical mic + HandsFree peak poll + real 50Hz packet flow).
        let engine = VoiceEngine::new(VoiceConfig {
            trigger_mode: VoiceTriggerMode::HandsFreeVad,
            ..Default::default()
        });
        let mut rx = engine.subscribe();
        if engine.start_capture().is_ok() {
            std::thread::sleep(std::time::Duration::from_millis(180));
            let mut amp_frames = 0usize;
            while let Ok(ev) = rx.try_recv() {
                if matches!(ev, VoiceEvent::Amplitude(_)) {
                    amp_frames += 1;
                }
            }
            println!(
                "[live-capture-smoke] device={:?} | backend={:?} | 50Hz frames in 180ms={}",
                engine.active_input_device_name(),
                engine.active_capture_backend(),
                amp_frames
            );
            assert_eq!(
                engine.active_capture_backend().as_deref(),
                Some("cpal"),
                "default capture backend MUST be rock-solid cpal (not wasapi-communications)"
            );
            assert!(
                amp_frames >= 3,
                "live cpal capture backend must actively stream 20ms 50Hz frames, got {amp_frames}"
            );
            engine.stop_capture();
            assert_eq!(engine.active_capture_backend(), None);
        }
    }

    /// Generates a realistic non-stationary voice-band signal (300–3000 Hz modulated formants +
    /// speech-band filtered consonant energy + syllable envelope) simulating Douyin/YouTube speech.
    fn synthetic_voice_band_stream(
        seed: u32,
        num_samples: usize,
        base_f0: f32,
        rms_scale: f32,
    ) -> Vec<i16> {
        let noise = pseudo_noise_i16(seed, 0.35, num_samples);
        let mut hp = BiquadHighPass::new(300.0, TARGET_CAPTURE_SAMPLE_RATE);
        let mut lp_state = 0.0f32;
        let lp_alpha = 0.45f32;
        let sr = TARGET_CAPTURE_SAMPLE_RATE as f32;

        let mut raw = Vec::with_capacity(num_samples);
        for (i, &ns) in noise.iter().enumerate() {
            let t = i as f32 / sr;
            // Speech-like syllable cadence (3.5–5 Hz envelope) + slow pitch modulation.
            let env = 0.55 + 0.45 * (TAU * (3.7 + (seed % 5) as f32 * 0.4) * t).sin();
            let f0 = base_f0 * (1.0 + 0.14 * (TAU * 2.3 * t).sin());
            let f1 = f0 * 2.6 + 180.0 * (TAU * 1.7 * t).cos();
            let f2 = f0 * 5.1 + 320.0 * (TAU * 2.9 * t).sin();
            let voiced = 0.45 * (TAU * f0 * t).sin()
                + 0.35 * (TAU * f1 * t).sin()
                + 0.22 * (TAU * f2 * t).sin();

            // Band-limited noise component gives broadband speech/consonant richness.
            let n_hp = hp.process_sample_f32(ns as f32 / 32768.0);
            lp_state += lp_alpha * (n_hp - lp_state);
            let sample = (voiced * 0.55 + lp_state * 0.85) * env;
            raw.push(sample);
        }

        let cur_rms = {
            let sq: f64 = raw.iter().map(|&v| (v as f64) * (v as f64)).sum();
            (sq / raw.len().max(1) as f64).sqrt() as f32
        };
        let gain = if cur_rms > 1e-6 {
            rms_scale / cur_rms
        } else {
            0.0
        };
        raw.into_iter()
            .map(|v| (v * gain).clamp(-0.98, 0.98))
            .map(|v| (v * 32767.0).round() as i16)
            .collect()
    }

    /// Simulates a realistic delayed laptop speaker-to-mic acoustic echo path with multi-tap reverb.
    fn apply_delayed_room_echo(speaker: &[i16], delay_samples: usize, taps: &[(usize, f32)]) -> Vec<i16> {
        let mut mic = vec![0i16; speaker.len()];
        for (i, dst) in mic.iter_mut().enumerate() {
            let mut acc = 0.0f32;
            for &(offset, gain) in taps {
                let lag = delay_samples + offset;
                if i >= lag {
                    acc += (speaker[i - lag] as f32 / 32768.0) * gain;
                }
            }
            *dst = (acc.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        }
        mic
    }

    fn normalized_corr_i16(a: &[i16], b: &[i16]) -> f32 {
        let len = a.len().min(b.len());
        if len == 0 {
            return 0.0;
        }
        let mut dot = 0.0f64;
        let mut ea = 0.0f64;
        let mut eb = 0.0f64;
        for i in 0..len {
            let x = a[i] as f64 / 32768.0;
            let y = b[i] as f64 / 32768.0;
            dot += x * y;
            ea += x * x;
            eb += y * y;
        }
        if ea <= 1e-12 || eb <= 1e-12 {
            0.0
        } else {
            (dot / (ea * eb).sqrt()) as f32
        }
    }

    #[test]
    fn aec_pure_speaker_playback_converges_over_10db_and_zero_hands_free_false_triggers() {
        let num_frames = 120; // 2.4 seconds @ 16 kHz
        let total_samples = num_frames * FRAME_SAMPLES_16K_20MS;
        let speaker = synthetic_voice_band_stream(0x1357_2468, total_samples, 185.0, 0.28);

        // Realistic laptop acoustic echo: 45 ms delay (720 samples) + 4 multi-path room reverb taps.
        let delay_samples = 720;
        let room_taps = [(0usize, 0.46f32), (18, 0.17), (46, -0.10), (82, 0.05)];
        let mic_echo = apply_delayed_room_echo(&speaker, delay_samples, &room_taps);

        // 1) Direct AcousticEchoCanceller convergence, delay tracking & ERLE >= 10 dB verification.
        let mut aec = AcousticEchoCanceller::with_default_config();
        let mut raw_tail = Vec::new();
        let mut clean_tail = Vec::new();
        let mut echo_dom_tail = 0usize;

        let t0 = std::time::Instant::now();
        for f in 0..num_frames {
            let lo = f * FRAME_SAMPLES_16K_20MS;
            let hi = lo + FRAME_SAMPLES_16K_20MS;
            let res = aec.process_frame(&mic_echo[lo..hi], &speaker[lo..hi]);
            if f >= 40 {
                raw_tail.extend_from_slice(&mic_echo[lo..hi]);
                clean_tail.extend_from_slice(&res.cleaned_pcm);
                if res.echo_dominated {
                    echo_dom_tail += 1;
                }
            }
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let raw_rms = compute_rms_i16(&raw_tail);
        let clean_rms = compute_rms_i16(&clean_tail);
        let erle_db = 20.0 * (raw_rms / clean_rms.max(1e-6)).log10();

        println!(
            "[aec-pure-speaker] delay_est={} (true={}) | raw_rms={:.4} -> clean_rms={:.4} | ERLE={:.2} dB | echo_dom={}/80 | {:.3} ms/frame",
            aec.estimated_delay_samples(),
            delay_samples,
            raw_rms,
            clean_rms,
            erle_db,
            echo_dom_tail,
            elapsed_ms / num_frames as f64
        );

        assert!(aec.is_delay_locked(), "AEC must lock onto 45ms acoustic delay");
        assert!(
            aec.estimated_delay_samples().abs_diff(delay_samples) <= 12,
            "estimated delay {} drifted too far from true delay {}",
            aec.estimated_delay_samples(),
            delay_samples
        );
        assert!(
            erle_db >= 10.0,
            "NLMS must reduce delayed voice-band reverb echo by >= 10 dB, got {erle_db:.2} dB"
        );
        assert!(
            echo_dom_tail >= 75,
            "pure speaker playback should be classified echo_dominated, got {echo_dom_tail}/80"
        );

        // 2) Also verify automatic delay tracking near the upper end (115 ms = 1840 samples).
        let long_delay = 1840;
        let mic_long = apply_delayed_room_echo(&speaker, long_delay, &[(0, 0.42), (24, 0.14)]);
        let mut aec_long = AcousticEchoCanceller::with_default_config();
        let mut raw_long = Vec::new();
        let mut clean_long = Vec::new();
        for f in 0..num_frames {
            let lo = f * FRAME_SAMPLES_16K_20MS;
            let hi = lo + FRAME_SAMPLES_16K_20MS;
            let res = aec_long.process_frame(&mic_long[lo..hi], &speaker[lo..hi]);
            if f >= 50 {
                raw_long.extend_from_slice(&mic_long[lo..hi]);
                clean_long.extend_from_slice(&res.cleaned_pcm);
            }
        }
        let erle_long_db =
            20.0 * (compute_rms_i16(&raw_long) / compute_rms_i16(&clean_long).max(1e-6)).log10();
        assert!(
            aec_long.estimated_delay_samples().abs_diff(long_delay) <= 12,
            "AEC must track 115ms delay cleanly; est={}",
            aec_long.estimated_delay_samples()
        );
        assert!(
            erle_long_db >= 10.0,
            "AEC must achieve >= 10 dB ERLE at 115ms delay, got {erle_long_db:.2} dB"
        );

        // 3) Full VoiceEngine HandsFreeVad pipeline: loud speaker speech must emit ZERO SpeechStarted!
        let engine = VoiceEngine::new(VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::HandsFreeVad,
            ..Default::default()
        });
        let mut rx = engine.subscribe();
        engine.feed_pcm_16k_with_loopback(&mic_echo, &speaker);

        let mut speech_starts = 0usize;
        let mut utterances = 0usize;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::SpeechStarted => speech_starts += 1,
                VoiceEvent::UtteranceWav(_) => utterances += 1,
                _ => {}
            }
        }
        assert_eq!(
            speech_starts, 0,
            "HandsFreeVad MUST emit ZERO SpeechStarted during pure loud speaker playback"
        );
        assert_eq!(
            utterances, 0,
            "HandsFreeVad MUST emit ZERO UtteranceWav during pure loud speaker playback"
        );

        // 4) AdaptiveVad echo_dominated protection: noise floor must remain uncorrupted!
        let mut vad = AdaptiveVad::new(VadConfig::default());
        let initial_nf = vad.noise_floor_rms();
        let echo_dom_ctx = EchoContext {
            system_playback_rms: 0.45,
            echo_dominated: true,
            ..Default::default()
        };
        let loud_frame =
            sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 500.0, 0.30, FRAME_SAMPLES_16K_20MS);
        for _ in 0..20 {
            assert_eq!(
                vad.process_frame(&loud_frame, echo_dom_ctx),
                VadDecision::Silence
            );
        }
        assert!(
            (vad.noise_floor_rms() - initial_nf).abs() < 1e-6,
            "echo_dominated frames must NEVER corrupt AdaptiveVad noise_floor_rms"
        );
    }

    #[test]
    fn aec_nonlinear_laptop_speaker_and_late_reverb_blocks_false_triggers_and_preserves_speech() {
        let num_frames = 100; // 2.0s pure nonlinear distorted + late-reverb speaker playback
        let talk_frames = 40; // 0.8s user speaks over it
        let post_frames = 40; // 0.8s speaker continues after user finishes
        let total_frames = num_frames + talk_frames + post_frames;
        let total_samples = total_frames * FRAME_SAMPLES_16K_20MS;

        let speaker = synthetic_voice_band_stream(0x55AA_1122, total_samples, 195.0, 0.30);
        let delay = 560; // 35 ms
        // Direct + early taps inside 128-tap window PLUS late 14ms & 22ms wall reflections outside it!
        let mut mic = vec![0i16; total_samples];
        for (i, dst) in mic.iter_mut().enumerate() {
            let mut acc = 0.0f32;
            let taps = [
                (0usize, 0.42f32),
                (22, 0.14),
                (55, -0.07),
                (224, 0.065), // 14ms late wall bounce (beyond 8ms FIR span)
                (352, -0.045), // 22ms late wall bounce
            ];
            for (off, g) in taps {
                let lag = delay + off;
                if i >= lag {
                    let s = speaker[i - lag] as f32 / 32768.0;
                    // Mild cheap laptop speaker nonlinear soft saturation (adds harmonics)
                    let nonlin = (s * 1.45).tanh() / 1.45;
                    acc += nonlin * g;
                }
            }
            *dst = (acc.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        }

        // Overlay near-end human speech during frames 100..140
        let talk_start = num_frames * FRAME_SAMPLES_16K_20MS;
        let user_voice = synthetic_voice_band_stream(
            0x77BB_3344,
            talk_frames * FRAME_SAMPLES_16K_20MS,
            260.0,
            0.12,
        );
        for (i, &u) in user_voice.iter().enumerate() {
            let m = (mic[talk_start + i] as i32 + u as i32).clamp(i16::MIN as i32, i16::MAX as i32);
            mic[talk_start + i] = m as i16;
        }

        let mut cfg = VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::HandsFreeVad,
            ..Default::default()
        };
        cfg.capture.vad.speech_end_silence_frames = 18;
        let engine = VoiceEngine::new(cfg);
        let mut rx = engine.subscribe();

        // Phase 1: 2.0s of loud nonlinear distorted + late-reverb speakers -> ZERO SpeechStarted!
        engine.feed_pcm_16k_with_loopback(&mic[..talk_start], &speaker[..talk_start]);
        while let Ok(ev) = rx.try_recv() {
            assert!(
                !matches!(ev, VoiceEvent::SpeechStarted | VoiceEvent::UtteranceWav(_)),
                "nonlinear laptop speaker + late reverb must NOT falsely trigger HandsFreeVad, saw {ev:?}"
            );
        }

        // Phase 2+3: User speaks over distorted speakers, then pauses -> clean SpeechStarted + UtteranceWav!
        engine.feed_pcm_16k_with_loopback(&mic[talk_start..], &speaker[talk_start..]);
        let mut saw_start = false;
        let mut saw_end = false;
        let mut saw_wav = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::SpeechStarted => saw_start = true,
                VoiceEvent::SpeechEnded => saw_end = true,
                VoiceEvent::UtteranceWav(w) if !w.is_empty() => saw_wav = true,
                _ => {}
            }
        }
        assert!(
            saw_start && saw_end && saw_wav,
            "user speech over distorted/reverberant laptop speakers must still trigger & finish cleanly (start={saw_start}, end={saw_end}, wav={saw_wav})"
        );
    }

    #[test]
    fn aec_double_talk_preserves_near_end_speech_and_triggers_clean_hands_free_utterance() {
        let pre_frames = 45; // 900 ms pure loud speaker playback (NLMS converges)
        let talk_frames = 45; // 900 ms user speaks while speakers KEEP playing loudly
        let post_frames = 60; // 1200 ms user finishes while speakers KEEP playing loudly
        let total_frames = pre_frames + talk_frames + post_frames;
        let total_samples = total_frames * FRAME_SAMPLES_16K_20MS;

        // Continuous loud speaker audio (e.g. Douyin speech / song) throughout the entire 3.0s.
        let speaker = synthetic_voice_band_stream(0x2468_ACE1, total_samples, 165.0, 0.26);
        let delay_samples = 640; // 40 ms
        let room_taps = [(0usize, 0.44f32), (20, 0.14), (52, -0.08)];
        let mic_echo_only = apply_delayed_room_echo(&speaker, delay_samples, &room_taps);

        // Uncorrelated near-end human speech during frames 45..90 (distinct seed, pitch & formants).
        let user_voice_segment = synthetic_voice_band_stream(
            0x9876_5432,
            talk_frames * FRAME_SAMPLES_16K_20MS,
            245.0,
            0.10,
        );
        let mut mic_combined = mic_echo_only.clone();
        let talk_start = pre_frames * FRAME_SAMPLES_16K_20MS;
        let talk_end = talk_start + user_voice_segment.len();
        for i in 0..user_voice_segment.len() {
            let mixed = (mic_combined[talk_start + i] as i32 + user_voice_segment[i] as i32)
                .clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            mic_combined[talk_start + i] = mixed;
        }

        // 1) Direct AcousticEchoCanceller verification of DTD + speech preservation + post-talk stability.
        let mut aec = AcousticEchoCanceller::with_default_config();
        let mut dtd_hits = 0usize;
        let mut cleaned_talk = Vec::with_capacity(user_voice_segment.len());
        let mut post_raw = Vec::new();
        let mut post_clean = Vec::new();

        for f in 0..total_frames {
            let lo = f * FRAME_SAMPLES_16K_20MS;
            let hi = lo + FRAME_SAMPLES_16K_20MS;
            let res = aec.process_frame(&mic_combined[lo..hi], &speaker[lo..hi]);
            if (pre_frames..pre_frames + talk_frames).contains(&f) {
                if aec.is_double_talk() {
                    dtd_hits += 1;
                }
                cleaned_talk.extend_from_slice(&res.cleaned_pcm);
            } else if f >= pre_frames + talk_frames + 8 {
                post_raw.extend_from_slice(&mic_combined[lo..hi]);
                post_clean.extend_from_slice(&res.cleaned_pcm);
            }
        }

        let user_rms = compute_rms_i16(&user_voice_segment);
        let cleaned_talk_rms = compute_rms_i16(&cleaned_talk);
        let raw_mix_corr = normalized_corr_i16(&mic_combined[talk_start..talk_end], &user_voice_segment);
        let clean_voice_corr = normalized_corr_i16(&cleaned_talk, &user_voice_segment);
        let post_erle_db =
            20.0 * (compute_rms_i16(&post_raw) / compute_rms_i16(&post_clean).max(1e-6)).log10();

        println!(
            "[aec-double-talk] dtd_hits={}/{} | user_rms={:.4}, clean_rms={:.4} | corr raw={:.3} -> clean={:.3} | post_ERLE={:.2} dB",
            dtd_hits,
            talk_frames,
            user_rms,
            cleaned_talk_rms,
            raw_mix_corr,
            clean_voice_corr,
            post_erle_db
        );

        assert!(
            dtd_hits >= talk_frames * 2 / 3,
            "DTD must engage consistently during double-talk, got {dtd_hits}/{talk_frames}"
        );
        assert!(
            clean_voice_corr >= 0.85 && clean_voice_corr > raw_mix_corr + 0.15,
            "AEC + DTD must strip speaker echo and preserve near-end voice cleanly: raw_corr={raw_mix_corr:.3}, clean_corr={clean_voice_corr:.3}"
        );
        assert!(
            (cleaned_talk_rms / user_rms) >= 0.78 && (cleaned_talk_rms / user_rms) <= 1.25,
            "near-end voice energy must remain intact: user={user_rms:.4}, cleaned={cleaned_talk_rms:.4}"
        );
        assert!(
            post_erle_db >= 10.0,
            "filter weights frozen by DTD must stay converged immediately after user stops speaking: post_ERLE={post_erle_db:.2} dB"
        );

        // 2) Full VoiceEngine HandsFreeVad integration:
        //    - Pre-talk pure speaker playback -> ZERO SpeechStarted
        //    - Double-talk -> triggers SpeechStarted & streams clean speech
        //    - Post-talk pure speaker playback -> finishes cleanly & emits valid UtteranceWav!
        let mut cfg = VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::HandsFreeVad,
            ..Default::default()
        };
        cfg.capture.vad.speech_end_silence_frames = 20; // 400 ms trailing pause
        let engine = VoiceEngine::new(cfg);
        let mut rx = engine.subscribe();

        // Phase 1: pure speaker playback -> zero false starts
        engine.feed_pcm_16k_with_loopback(&mic_combined[..talk_start], &speaker[..talk_start]);
        while let Ok(ev) = rx.try_recv() {
            assert!(
                !matches!(ev, VoiceEvent::SpeechStarted | VoiceEvent::UtteranceWav(_)),
                "must not false-trigger during pre-talk pure speaker playback, saw {ev:?}"
            );
        }

        // Phase 2 + 3: user speaks over loud speakers, then stops while speakers continue
        engine.feed_pcm_16k_with_loopback(&mic_combined[talk_start..], &speaker[talk_start..]);

        let mut saw_start = false;
        let mut saw_end = false;
        let mut wav_out: Option<Vec<u8>> = None;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::SpeechStarted => saw_start = true,
                VoiceEvent::SpeechEnded => saw_end = true,
                VoiceEvent::UtteranceWav(w) => wav_out = Some(w),
                _ => {}
            }
        }

        assert!(
            saw_start,
            "HandsFreeVad MUST trigger SpeechStarted when user speaks over loud speaker playback"
        );
        assert!(
            saw_end,
            "HandsFreeVad MUST emit SpeechEnded cleanly when user stops speaking even while speakers continue"
        );
        let wav = wav_out.expect("expected clean echo-cancelled UtteranceWav from double-talk");
        let decoded = decode_wav_pcm16(&wav).expect("valid 16kHz mono WAV");
        assert_eq!(decoded.sample_rate, TARGET_CAPTURE_SAMPLE_RATE);
        assert_eq!(decoded.channels, 1);
        assert!(
            decoded.samples.len() >= FRAME_SAMPLES_16K_20MS * 15,
            "emitted double-talk utterance should contain the user's speech, got {} samples",
            decoded.samples.len()
        );
    }

    #[test]
    fn aec_silent_speakers_is_exact_bit_identical_pass_through() {
        let mut aec = AcousticEchoCanceller::new(AecConfig::default());
        let user_speech = synthetic_voice_band_stream(
            0xCAFE_BABE,
            FRAME_SAMPLES_16K_20MS * 20,
            210.0,
            0.12,
        );
        let zero_loopback = vec![0i16; FRAME_SAMPLES_16K_20MS];
        let ultra_quiet_loopback = sine_wave_i16(
            TARGET_CAPTURE_SAMPLE_RATE,
            400.0,
            0.002, // RMS ~0.0014 < 0.004 bypass threshold
            FRAME_SAMPLES_16K_20MS,
        );

        for f in 0..20 {
            let lo = f * FRAME_SAMPLES_16K_20MS;
            let hi = lo + FRAME_SAMPLES_16K_20MS;
            let lb = if f < 10 {
                &zero_loopback
            } else {
                &ultra_quiet_loopback
            };
            let res = aec.process_frame(&user_speech[lo..hi], lb);
            assert_eq!(
                res.cleaned_pcm,
                &user_speech[lo..hi],
                "frame {f}: silent speakers MUST yield exact bit-identical pass-through!"
            );
            assert_eq!(res.echo_cancelled_ratio, 0.0);
            assert!(!res.echo_dominated);
        }

        // Verify LoopbackReferenceBuffer bounded ring behavior & jitter-free idle zero output.
        let ring = LoopbackReferenceBuffer::new();
        assert_eq!(
            ring.pop_frame_16k(FRAME_SAMPLES_16K_20MS),
            vec![0i16; FRAME_SAMPLES_16K_20MS]
        );
        ring.push_16k(&vec![42i16; FRAME_SAMPLES_16K_20MS * 10]);
        assert!(
            ring.buffered_samples() <= FRAME_SAMPLES_16K_20MS * 3,
            "ring buffer must cap unread backlog to avoid clock-drift lag"
        );
        ring.clear();
        assert_eq!(ring.buffered_samples(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn windows_live_wasapi_loopback_smoke_and_zero_overhead_in_alt_mode() {
        // 1) Direct WASAPI Loopback endpoint open & clean close smoke test on this Windows PC.
        let buf = Arc::new(LoopbackReferenceBuffer::new());
        let lb = WasapiLoopbackCapture::spawn(Arc::clone(&buf))
            .expect("Windows default eRender/eConsole WASAPI loopback MUST open cleanly");
        assert!(lb.is_running(), "WASAPI loopback thread should be running");
        let ep_name = lb.endpoint_name();
        println!("[live-loopback-smoke] opened default render loopback endpoint: {ep_name:?}");
        assert!(
            ep_name.as_deref().is_some_and(|s| !s.is_empty()),
            "expected non-empty default render endpoint friendly name"
        );
        std::thread::sleep(std::time::Duration::from_millis(120));
        assert!(lb.is_running());

        let t_drop = std::time::Instant::now();
        drop(lb);
        let drop_ms = t_drop.elapsed().as_millis();
        println!("[live-loopback-smoke] closed loopback cleanly in {drop_ms}ms");
        assert!(
            drop_ms < 500,
            "WASAPI loopback drop should terminate promptly (<500ms), took {drop_ms}ms"
        );

        // 2) Verify VoiceEngine lifecycle:
        //    - PushToTalkRightAlt (Alt mode) => 0% CPU, loopback NEVER runs!
        //    - HandsFreeVad while capturing  => loopback automatically starts!
        //    - Switching back to Alt / stop  => loopback immediately stops!
        let engine = VoiceEngine::new(VoiceConfig {
            trigger_mode: VoiceTriggerMode::PushToTalkRightAlt,
            ..Default::default()
        });
        assert!(!engine.is_loopback_active());

        if engine.start_capture().is_ok() {
            assert!(
                !engine.is_loopback_active(),
                "Alt/PTT mode MUST NOT start WASAPI loopback capture (0% CPU penalty!)"
            );

            engine.set_trigger_mode(VoiceTriggerMode::HandsFreeVad);
            assert!(
                engine.is_loopback_active(),
                "HandsFreeVad while capturing MUST activate passive WASAPI loopback AEC reference"
            );

            engine.set_trigger_mode(VoiceTriggerMode::PushToTalkRightAlt);
            assert!(
                !engine.is_loopback_active(),
                "Switching back to Alt/PTT mode MUST stop WASAPI loopback capture immediately"
            );

            engine.set_trigger_mode(VoiceTriggerMode::HandsFreeVad);
            assert!(engine.is_loopback_active());
            engine.stop_capture();
            assert!(!engine.is_loopback_active());
        }
    }

    #[test]
    fn cascaded_hpf_130hz_crushes_laptop_fan_rumble_and_far_field_vad_hears_soft_voice() {
        use crate::dsp::{prepare_utterance_for_asr, CascadedHighPass};

        // 1) Verify 4th-order 130Hz Butterworth HPF crushes 60/80Hz laptop fan hum while passing 220-1000Hz voice.
        let n = 3200;
        let hum_80 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 80.0, 0.036, n);
        let voice_240 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 240.0, 0.05, n);
        let mut hpf = CascadedHighPass::voice_130hz();
        let out_80 = hpf.process_i16(&hum_80);
        let ratio_80 = compute_rms_i16(&out_80[1600..]) / compute_rms_i16(&hum_80[1600..]);
        assert!(
            ratio_80 < 0.18,
            "4th-order 130Hz HPF must crush 80Hz laptop fan resonance >15dB, ratio={ratio_80:.3}"
        );
        hpf.reset();
        let out_240 = hpf.process_i16(&voice_240);
        let ratio_240 = compute_rms_i16(&out_240[1600..]) / compute_rms_i16(&voice_240[1600..]);
        assert!(
            ratio_240 > 0.96,
            "240Hz human voice must pass >96% flat through 130Hz 4th-order HPF, ratio={ratio_240:.3}"
        );

        // 2) Full HandsFreeVad pipeline: 0.025 RMS 60+80+100Hz laptop fan hum -> ZERO false triggers & calm orb!
        let make_fan_hum = |frames: usize| -> Vec<i16> {
            let total = FRAME_SAMPLES_16K_20MS * frames;
            let h60 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 60.0, 0.020, total);
            let h80 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 80.0, 0.026, total);
            let h100 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 100.0, 0.012, total);
            mix_pcm16(&mix_pcm16(&h60, &h80), &h100)
        };

        let engine = VoiceEngine::new(VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::HandsFreeVad,
            ..Default::default()
        });
        let mut rx = engine.subscribe();

        let idle_fan = make_fan_hum(45); // 900ms steady laptop fan rumble (~0.025 RMS!)
        assert!(compute_rms_i16(&idle_fan) > 0.022);
        engine.feed_pcm_16k(&idle_fan);
        let mut max_idle_amp_tail = 0.0f32;
        let mut amp_idx = 0usize;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::Amplitude(a) => {
                    amp_idx += 1;
                    if amp_idx > 15 {
                        max_idle_amp_tail = max_idle_amp_tail.max(a);
                    }
                }
                VoiceEvent::SpeechStarted | VoiceEvent::UtteranceWav(_) => {
                    panic!("80Hz laptop fan rumble must NOT falsely trigger HandsFreeVad: {ev:?}");
                }
                _ => {}
            }
        }
        assert!(
            max_idle_amp_tail < 0.08,
            "orb amplitude must stay calm during steady laptop fan rumble, got {max_idle_amp_tail:.3}"
        );

        // 3) Far-field soft human speech (only 0.008 RMS!) over the EXACT same 0.025 RMS fan rumble
        //    MUST trigger effortlessly and produce a normalized ~0.10-0.16 RMS UtteranceWav!
        let soft_voice = synthetic_voice_band_stream(
            0x3141_5926,
            FRAME_SAMPLES_16K_20MS * 18,
            230.0,
            0.009,
        );
        let voice_rms = compute_rms_i16(&soft_voice);
        assert!(
            voice_rms < 0.011 && voice_rms > 0.005,
            "far-field voice fixture should be ~0.008 RMS, got {voice_rms:.4}"
        );
        let fan_during = make_fan_hum(18);
        let fan_after = make_fan_hum(30); // 600ms trailing pause
        engine.feed_pcm_16k(&mix_pcm16(&soft_voice, &fan_during));
        engine.feed_pcm_16k(&fan_after);

        let mut saw_start = false;
        let mut wav_out: Option<Vec<u8>> = None;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::SpeechStarted => saw_start = true,
                VoiceEvent::UtteranceWav(w) => wav_out = Some(w),
                _ => {}
            }
        }
        assert!(
            saw_start,
            "far-field 0.008 RMS speech over 0.025 RMS laptop fan rumble MUST trigger HandsFreeVad"
        );
        let wav = wav_out.expect("expected clean far-field UtteranceWav");
        let decoded = decode_wav_pcm16(&wav).unwrap();
        let out_rms = compute_rms_i16(&decoded.samples);
        assert!(
            out_rms >= 0.045,
            "SNR-aware far-field normalization must lift 0.008 RMS voice cleanly for SenseVoice, got {out_rms:.4}"
        );

        // 4) Direct check of SNR-aware ASR conditioning on quiet far-field voice (0.007 RMS, quiet floor 0.001).
        let quiet_speech = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 500.0, 0.010, 4800);
        let conditioned = prepare_utterance_for_asr(&quiet_speech, 0.001);
        let cond_rms = compute_rms_i16(&conditioned);
        assert!(
            (0.075..=0.16).contains(&cond_rms),
            "quiet-room far-field voice should boost cleanly up to 12x toward ~0.14 RMS, got {cond_rms:.4}"
        );
    }

    #[test]
    fn sensevoice_postprocess_preserves_speech_over_bgm_and_expanded_sky_aliases() {
        // Real speech over light BGM or Event_UNK MUST be preserved, while generic BGM/laughter stays filtered.
        assert_eq!(
            postprocess_sensevoice_output("sky", "<|BGM|>", 0.05).as_deref(),
            Some("sky")
        );
        assert_eq!(
            postprocess_sensevoice_output("打开浏览器。", "<|BGM|>", 0.06).as_deref(),
            Some("打开浏览器。")
        );
        assert_eq!(
            postprocess_sensevoice_output("sky，打开浏览器", "<|Event_UNK|>", 0.05).as_deref(),
            Some("sky，打开浏览器")
        );
        assert_eq!(postprocess_sensevoice_output("bgm", "<|BGM|>", 0.08), None);
        assert_eq!(postprocess_sensevoice_output("音乐", "<|BGM|>", 0.08), None);
        assert_eq!(
            postprocess_sensevoice_output("哈哈", "<|Laughter|>", 0.08),
            None
        );
        // Single-char noise hallucinations (e.g. from keystrokes/desk taps even after AGC boost) MUST be rejected!
        for single_noise in ["嗯", "啊", "哒", "咔", "一", "그."] {
            assert_eq!(
                postprocess_sensevoice_output(single_noise, "<|Speech|>", 0.14),
                None,
                "expected single-char noise hallucination {single_noise:?} to be filtered"
            );
        }

        // Expanded multilingual SenseVoice "sky" outputs match cleanly without mid-word false triggers.
        for bare in ["스카이", "スカーイ。", "丝凯", "小sky", "死开。", "四开！", "s guy."] {
            assert_eq!(
                match_and_strip_wake_word(bare, "sky"),
                WakeMatch::BareWake,
                "expected {bare:?} to match BareWake"
            );
        }
        assert_eq!(
            match_and_strip_wake_word("小sky，打开浏览器", "sky"),
            WakeMatch::WakeWithCommand("打开浏览器".into())
        );
        assert_eq!(
            match_and_strip_wake_word("스카이，下一首", "sky"),
            WakeMatch::WakeWithCommand("下一首".into())
        );
        // Must NEVER falsely wake on ordinary words or mid-sentence mentions!
        for non_wake in ["四开本画纸", "下载 skype", "今天天气不错", "开始吧"] {
            assert_eq!(
                match_and_strip_wake_word(non_wake, "sky"),
                WakeMatch::NotMatched,
                "expected {non_wake:?} NOT to wake"
            );
        }
    }

    #[test]
    fn hands_free_vad_rejects_keyboard_typing_mouse_clicks_and_desk_taps_and_endpoints_fast() {
        use crate::dsp::{compute_crest_factor_i16, compute_pitch_periodicity_16k};

        // Helper generating a realistic sharp impulsive keystroke / mouse click / desk tap:
        // rapid attack + exponential decay (~25ms) filled with broadband aperiodic click energy.
        let make_keystroke_burst = |seed: u32, peak_amp: f32, total_len: usize| -> Vec<i16> {
            let raw_noise = pseudo_noise_i16(seed, 1.0, total_len);
            let mut out = vec![0i16; total_len];
            for (i, &n) in raw_noise.iter().enumerate() {
                // Sharp 1ms strike + fast exponential decay (~7ms tau) -> high crest factor & aperiodic.
                let env = if i < 16 {
                    i as f32 / 16.0
                } else {
                    (-((i - 16) as f32) / 110.0).exp()
                };
                let v = (n as f32 / 32768.0) * peak_amp * env;
                out[i] = (v.clamp(-0.98, 0.98) * 32767.0).round() as i16;
            }
            out
        };

        // Verify acoustic discriminators cleanly separate impulsive keystrokes from human vowels.
        let single_key = make_keystroke_burst(0xABCD_0001, 0.35, FRAME_SAMPLES_16K_20MS);
        let key_crest = compute_crest_factor_i16(&single_key);
        let key_periodicity = compute_pitch_periodicity_16k(&single_key);
        assert!(
            key_crest > 4.5 || key_periodicity < 0.38,
            "keystroke must look impulsive or aperiodic: crest={key_crest:.2}, periodicity={key_periodicity:.2}"
        );

        let vowel_frame = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 210.0, 0.03, FRAME_SAMPLES_16K_20MS);
        let vowel_crest = compute_crest_factor_i16(&vowel_frame);
        let vowel_periodicity = compute_pitch_periodicity_16k(&vowel_frame);
        assert!(
            vowel_crest < 2.0 && vowel_periodicity > 0.90,
            "human vowel must have low crest & high periodicity: crest={vowel_crest:.2}, periodicity={vowel_periodicity:.2}"
        );

        let engine = VoiceEngine::new(VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::HandsFreeVad,
            ..Default::default()
        });
        let mut rx = engine.subscribe();

        // 1) Simulate rapid keyboard typing (10 keys over 1.2s, some loud!) WITHOUT hardware hook:
        //    Pure acoustic anti-impulse + periodicity + 4-frame onset MUST produce ZERO triggers!
        let silence_gap = vec![0i16; FRAME_SAMPLES_16K_20MS * 4]; // 80ms between keys
        engine.feed_pcm_16k(&vec![0i16; FRAME_SAMPLES_16K_20MS * 10]);
        for k in 0..10u32 {
            let burst = make_keystroke_burst(0x1000 + k, 0.28 + (k % 3) as f32 * 0.12, FRAME_SAMPLES_16K_20MS * 2);
            engine.feed_pcm_16k(&burst);
            engine.feed_pcm_16k(&silence_gap);
        }
        // 2) Simulate louder typing WITH hardware physical input activity timestamp active!
        for k in 0..6u32 {
            engine.notify_physical_input_activity_ms(skydive_protocol::now_ms());
            let burst = make_keystroke_burst(0x2000 + k, 0.55, FRAME_SAMPLES_16K_20MS * 2);
            engine.feed_pcm_16k(&burst);
            engine.feed_pcm_16k(&vec![0i16; FRAME_SAMPLES_16K_20MS * 2]);
        }
        // 3) Simulate sustained broadband rustle / fan hiss (0.04 RMS white noise for 400ms):
        let rustle = pseudo_noise_i16(0x9999_1111, 0.04, FRAME_SAMPLES_16K_20MS * 20);
        engine.feed_pcm_16k(&rustle);
        engine.feed_pcm_16k(&vec![0i16; FRAME_SAMPLES_16K_20MS * 25]);

        while let Ok(ev) = rx.try_recv() {
            assert!(
                !matches!(ev, VoiceEvent::SpeechStarted | VoiceEvent::UtteranceWav(_)),
                "keyboard typing, clicks, and broadband rustle MUST NOT trigger HandsFreeVad: {ev:?}"
            );
        }

        // 4) Clear hardware guard and test snappy adaptive short-utterance endpointing:
        //    A crisp 320ms voice command MUST finish in <= 15 silence frames (300ms), NOT 440ms!
        let mut vad = AdaptiveVad::new(VadConfig::default());
        let quiet = EchoContext::default();
        let speech_frame = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 260.0, 0.04, FRAME_SAMPLES_16K_20MS);
        let zero_frame = vec![0i16; FRAME_SAMPLES_16K_20MS];

        let mut started = false;
        for _ in 0..16 {
            if matches!(
                vad.process_frame(&speech_frame, quiet),
                VadDecision::SpeechStarted { .. }
            ) {
                started = true;
            }
        }
        assert!(started, "short 320ms command must trigger SpeechStarted");

        let mut ended_at_frame = None;
        for i in 1..=20 {
            if vad.process_frame(&zero_frame, quiet) == VadDecision::SpeechEnded {
                ended_at_frame = Some(i);
                break;
            }
        }
        assert_eq!(
            ended_at_frame,
            Some(13),
            "short utterance should endpoint in exactly 13 silence frames (260ms) for snappy latency"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_far_field_sky_over_80hz_fan_rumble_recognized_by_sensevoice() {
        let paths = SenseVoicePaths::default_paths();
        if !paths.is_all_ready() {
            return;
        }
        let mut tts = NativeTtsSession::new();
        let tts_cfg = TtsConfig::default();
        let Ok(synth) = tts.synthesize_clause("sky，打开浏览器", &tts_cfg, None) else {
            return;
        };
        let mut rs = LinearResampler::new(
            synth.sample_rate,
            synth.channels,
            TARGET_CAPTURE_SAMPLE_RATE,
        );
        let speech_16k = rs.process_interleaved_i16(&synth.samples);
        let src_rms = compute_rms_i16(&speech_16k).max(1e-4);

        // Attenuate speech down to realistic far-field 1.5m laptop distance (0.008 RMS)
        // and mix with 0.025 RMS 60/80/100Hz laptop fan rumble!
        let scale = 0.008 / src_rms;
        let far_speech: Vec<i16> = speech_16k
            .iter()
            .map(|&s| ((s as f32) * scale).round().clamp(-32768.0, 32767.0) as i16)
            .collect();

        let make_fan = |len: usize| -> Vec<i16> {
            let h60 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 60.0, 0.020, len);
            let h80 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 80.0, 0.026, len);
            let h100 = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 100.0, 0.012, len);
            mix_pcm16(&mix_pcm16(&h60, &h80), &h100)
        };

        let engine = VoiceEngine::new(VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::HandsFreeVad,
            ..Default::default()
        });
        let mut rx = engine.subscribe();

        // Feed 0.7s fan rumble -> far-field "sky，打开浏览器" + fan -> 0.7s fan pause.
        let lead = make_fan(FRAME_SAMPLES_16K_20MS * 35);
        let during = mix_pcm16(&far_speech, &make_fan(far_speech.len()));
        let tail = make_fan(FRAME_SAMPLES_16K_20MS * 35);
        engine.feed_pcm_16k(&lead);
        engine.feed_pcm_16k(&during);
        engine.feed_pcm_16k(&tail);

        let mut wav_out: Option<Vec<u8>> = None;
        while let Ok(ev) = rx.try_recv() {
            if let VoiceEvent::UtteranceWav(w) = ev {
                wav_out = Some(w);
            }
        }
        let wav = wav_out.expect("far-field 0.008 RMS 'sky，打开浏览器' over 80Hz fan rumble MUST produce UtteranceWav");
        let hook = SenseVoiceAsrHook::new();
        let decoded = decode_wav_pcm16(&wav).unwrap();
        let text = hook
            .transcribe_16k(&decoded.samples)
            .expect("SenseVoice far-field decode failed");
        println!("[far-field-live-e2e] 0.008 RMS over 0.025 RMS 80Hz fan -> {text:?}");
        match match_and_strip_wake_word(&text, "sky") {
            WakeMatch::WakeWithCommand(cmd) => {
                assert!(
                    cmd.contains("浏览器") || cmd.contains("打开"),
                    "expected far-field command to recognize '打开浏览器', got {cmd:?} (raw={text:?})"
                );
            }
            other => panic!("expected WakeWithCommand from far-field {text:?}, got {other:?}"),
        }
    }

    #[test]
    fn fresh_profile_sensevoice_paths_and_system_tools_behave_cleanly() {
        let fresh_root = std::env::temp_dir().join(format!(
            "skydive-fresh-asr-profile-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&fresh_root);
        let paths = SenseVoicePaths::from_root(fresh_root.clone());
        assert!(!paths.is_runtime_ready());
        assert!(!paths.is_model_ready());
        assert!(!paths.is_all_ready());

        // Creating a hook with auto_provision=false on an empty profile must never panic
        // and must gracefully report "unavailable" (without touching real user files).
        let hook = SenseVoiceAsrHook::with_paths(paths, false);
        assert!(!hook.is_loaded());
        assert!(!hook.is_available());
        assert_eq!(hook.engine_status(), ASR_STATUS_UNAVAILABLE);

        #[cfg(windows)]
        {
            let curl = crate::sensevoice::windows_system32_tool("curl.exe");
            let tar = crate::sensevoice::windows_system32_tool("tar.exe");
            assert!(
                curl.to_string_lossy().to_ascii_lowercase().ends_with("curl.exe"),
                "expected curl.exe path, got {}",
                curl.display()
            );
            assert!(
                tar.to_string_lossy().to_ascii_lowercase().ends_with("tar.exe"),
                "expected tar.exe path, got {}",
                tar.display()
            );
        }

        let _ = std::fs::remove_dir_all(&fresh_root);
    }

    #[test]
    fn virtual_headset_and_ai_mics_are_trusted_while_loopback_traps_and_line_in_are_handled() {
        // 1) Modern virtual-processed headsets and AI mics MUST NOT be blacklisted as loopback
        //    AND MUST be recognized as valid real mics (`is_physical_mic_name`).
        for real_mic in [
            "HyperX Virtual Surround Sound",
            "NVIDIA Broadcast (Virtual Microphone)",
            "NVIDIA Broadcast Virtual Microphone",
            "SteelSeries Sonar - Microphone (Virtual)",
            "Krisp Microphone",
            "RTX Voice (Virtual Audio Device)",
            "Wave Link MicrophoneFX",
            "Microphone (VB-Audio Virtual Cable)",
            "麦克风 (Virtual Audio Cable)",
            "Headset (WH-1000XM5 Hands-Free)",
            "话筒 (USB Audio Device)",
            "耳麦 (HyperX Cloud II)",
        ] {
            assert!(
                !is_loopback_device_name(real_mic),
                "real mic/headset MUST NOT be classified as loopback: {real_mic}"
            );
            assert!(
                is_physical_mic_name(real_mic),
                "real mic/headset MUST be recognized by is_physical_mic_name: {real_mic}"
            );
        }

        // Generic virtual gaming/headset drivers without mic keywords are ALSO not loopback traps.
        for generic_valid in [
            "Logitech G HUB / Blue VO!CE Virtual",
            "Razer THX",
        ] {
            assert!(
                !is_loopback_device_name(generic_valid),
                "generic non-loopback virtual device MUST NOT be treated as loopback: {generic_valid}"
            );
        }

        // 2) Explicit system loopback / stereo-mix traps MUST still be caught cleanly.
        for loopback in [
            "立体声混音 (Realtek(R) Audio)",
            "Stereo Mix (Realtek High Definition Audio)",
            "StereoMix (Conexant Audio)",
            "What U Hear (Sound Blaster)",
            "您听到的声音 (Sound Blaster)",
            "Wave Out Mix",
            "Mixage stéréo (Realtek)",
            "Loopback Virtual Audio",
            "CABLE Output (VB-Audio Virtual Cable)",
            "VoiceMeeter Output (VB-Audio VoiceMeeter VAIO)",
            "VoiceMeeter Aux Output (VB-Audio VoiceMeeter AUX VAIO)",
            "Line 1 (Virtual Audio Cable)",
            "VB-Audio Virtual Cable",
        ] {
            assert!(
                is_loopback_device_name(loopback),
                "explicit loopback trap MUST be caught: {loopback}"
            );
            assert!(
                !is_physical_mic_name(loopback),
                "explicit loopback trap MUST NOT be considered a physical mic: {loopback}"
            );
        }

        // 3) Trust Windows OS default input whenever it is NOT an explicit loopback trap.
        let desktop_devs = vec![
            "麦克风 (Realtek(R) Audio)".to_string(),
            "HyperX Virtual Surround Sound".to_string(),
            "NVIDIA Broadcast (Virtual Microphone)".to_string(),
            "SteelSeries Sonar - Microphone (Virtual)".to_string(),
            "Logitech G HUB / Blue VO!CE Virtual".to_string(),
            "Razer THX".to_string(),
            "Line In (Realtek(R) Audio)".to_string(),
        ];
        for default_dev in &desktop_devs {
            assert_eq!(
                choose_input_device(Some(default_dev), &desktop_devs, None),
                Some(InputDeviceChoice::UseDefault),
                "must trust non-loopback OS default: {default_dev}"
            );
        }

        // 4) When escaping an explicit loopback default, real mics beat Line In / S/PDIF / aux ports.
        let with_virtual_headset = vec![
            "立体声混音 (Realtek(R) Audio)".to_string(),
            "Line In (Realtek(R) Audio)".to_string(),
            "S/PDIF Interface (Realtek)".to_string(),
            "HyperX Virtual Surround Sound".to_string(),
        ];
        assert_eq!(
            choose_input_device(
                Some("立体声混音 (Realtek(R) Audio)"),
                &with_virtual_headset,
                None,
            ),
            Some(InputDeviceChoice::UseCandidate(3)),
            "escaping 立体声混音 must pick HyperX Virtual Surround Sound over Line In & S/PDIF"
        );

        let with_krisp = vec![
            "CABLE Output (VB-Audio Virtual Cable)".to_string(),
            "线路输入 (Realtek(R) Audio)".to_string(),
            "Digital Audio (S/PDIF)".to_string(),
            "Krisp Microphone".to_string(),
        ];
        assert_eq!(
            choose_input_device(
                Some("CABLE Output (VB-Audio Virtual Cable)"),
                &with_krisp,
                None,
            ),
            Some(InputDeviceChoice::UseCandidate(3))
        );

        // 5) Generic non-loopback non-aux devices beat passive/often-unplugged ports.
        let generic_vs_passive = vec![
            "Stereo Mix (Realtek High Definition Audio)".to_string(),
            "Line In (Realtek(R) Audio)".to_string(),
            "线路输入 (Realtek(R) Audio)".to_string(),
            "SPDIF In".to_string(),
            "Digital Audio Interface".to_string(),
            "Aux In (Sound Card)".to_string(),
            "CD Audio".to_string(),
            "MIDI Input".to_string(),
            "Razer THX".to_string(),
        ];
        assert_eq!(
            choose_input_device(
                Some("Stereo Mix (Realtek High Definition Audio)"),
                &generic_vs_passive,
                None,
            ),
            Some(InputDeviceChoice::UseCandidate(8)),
            "generic non-loopback non-aux device must beat passive Line In/S/PDIF/Aux/CD/MIDI ports"
        );

        // 6) Passive ports (Line In) are still usable as last-resort fallback when nothing else exists.
        let only_loopback_and_line_in = vec![
            "立体声混音 (Realtek(R) Audio)".to_string(),
            "Line In (Realtek(R) Audio)".to_string(),
        ];
        assert_eq!(
            choose_input_device(
                Some("立体声混音 (Realtek(R) Audio)"),
                &only_loopback_and_line_in,
                None,
            ),
            Some(InputDeviceChoice::UseCandidate(1)),
            "Line In must still be usable if no real mic or generic non-aux input exists"
        );
    }

    #[test]
    fn wav_has_audible_signal_catches_dead_mic_and_passes_soft_voice() {
        // Invalid / empty WAV buffers -> false.
        assert!(!wav_has_audible_signal(&[]));
        assert!(!wav_has_audible_signal(b"not a wav"));
        let empty_wav = encode_wav_pcm16(&[], TARGET_CAPTURE_SAMPLE_RATE, 1);
        assert!(!wav_has_audible_signal(&empty_wav));

        // Pure digital zero (dead/muted/unplugged mic) -> false.
        let zero_pcm = vec![0i16; TARGET_CAPTURE_SAMPLE_RATE as usize];
        let zero_wav = encode_wav_pcm16(&zero_pcm, TARGET_CAPTURE_SAMPLE_RATE, 1);
        assert!(
            !wav_has_audible_signal(&zero_wav),
            "pure digital silence must be flagged as non-audible"
        );

        // Tiny sub-floor electrical noise (< 0.0015 RMS and peak < 48) -> false.
        let tiny_floor_pcm = vec![30i16; FRAME_SAMPLES_16K_20MS * 20];
        let tiny_floor_wav = encode_wav_pcm16(&tiny_floor_pcm, TARGET_CAPTURE_SAMPLE_RATE, 1);
        assert!(
            !wav_has_audible_signal(&tiny_floor_wav),
            "tiny floor (<0.0015 RMS, <48 peak) must be flagged as non-audible"
        );

        // Exact boundary just under both thresholds (47 / 32768 = 0.001434 < 0.0015, peak 47 < 48).
        let below_thresh_wav =
            encode_wav_pcm16(&vec![47i16; FRAME_SAMPLES_16K_20MS * 4], TARGET_CAPTURE_SAMPLE_RATE, 1);
        assert!(!wav_has_audible_signal(&below_thresh_wav));

        // Peak sample >= 48 (including i16::MIN without overflow) -> true.
        let peak_48_wav = encode_wav_pcm16(&[0, 0, 48, 0], TARGET_CAPTURE_SAMPLE_RATE, 1);
        assert!(wav_has_audible_signal(&peak_48_wav));
        let min_i16_wav = encode_wav_pcm16(&[0, i16::MIN, 0], TARGET_CAPTURE_SAMPLE_RATE, 1);
        assert!(wav_has_audible_signal(&min_i16_wav));

        // Soft / far-field human voices (0.005 and 0.008 RMS) MUST ALWAYS pass!
        let soft_005 = sine_wave_i16(
            TARGET_CAPTURE_SAMPLE_RATE,
            440.0,
            0.0071, // RMS ~0.005
            FRAME_SAMPLES_16K_20MS * 25,
        );
        let soft_005_rms = compute_rms_i16(&soft_005);
        assert!(
            (0.0045..=0.0055).contains(&soft_005_rms),
            "expected ~0.005 RMS fixture, got {soft_005_rms}"
        );
        let soft_005_wav = encode_wav_pcm16(&soft_005, TARGET_CAPTURE_SAMPLE_RATE, 1);
        assert!(
            wav_has_audible_signal(&soft_005_wav),
            "soft 0.005 RMS voice MUST pass wav_has_audible_signal"
        );

        let soft_008 = sine_wave_i16(
            TARGET_CAPTURE_SAMPLE_RATE,
            440.0,
            0.0113, // RMS ~0.008
            FRAME_SAMPLES_16K_20MS * 25,
        );
        let soft_008_rms = compute_rms_i16(&soft_008);
        assert!(
            (0.0075..=0.0085).contains(&soft_008_rms),
            "expected ~0.008 RMS fixture, got {soft_008_rms}"
        );
        let soft_008_wav = encode_wav_pcm16(&soft_008, TARGET_CAPTURE_SAMPLE_RATE, 1);
        assert!(
            wav_has_audible_signal(&soft_008_wav),
            "soft 0.008 RMS voice MUST pass wav_has_audible_signal"
        );

        // A single 20ms soft syllable inside 2 seconds of silence MUST still pass!
        let mut sparse = vec![0i16; TARGET_CAPTURE_SAMPLE_RATE as usize * 2];
        let syllable = sine_wave_i16(TARGET_CAPTURE_SAMPLE_RATE, 500.0, 0.0085, FRAME_SAMPLES_16K_20MS);
        sparse[16_000..16_000 + FRAME_SAMPLES_16K_20MS].copy_from_slice(&syllable);
        let sparse_wav = encode_wav_pcm16(&sparse, TARGET_CAPTURE_SAMPLE_RATE, 1);
        assert!(
            wav_has_audible_signal(&sparse_wav),
            "20ms soft syllable inside long silence MUST pass wav_has_audible_signal"
        );
    }

    #[test]
    fn ptt_finish_emits_silent_capture_on_dead_mic_and_utterance_wav_on_soft_speech() {
        let engine = VoiceEngine::new(VoiceConfig {
            disable_hardware_audio: true,
            trigger_mode: VoiceTriggerMode::PushToTalkRightAlt,
            ..Default::default()
        });
        let mut rx = engine.subscribe();

        // 1) Pure digital zero during PTT (500ms) -> SilentCapture, ZERO UtteranceWav!
        engine.set_ptt_active(true);
        let dead_mic = vec![0i16; FRAME_SAMPLES_16K_20MS * 25]; // 500ms
        engine.feed_pcm_16k(&dead_mic);
        engine.set_ptt_active(false);

        let mut silent_ev: Option<(u32, f32)> = None;
        let mut saw_wav = false;
        let mut saw_end = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::SpeechEnded => saw_end = true,
                VoiceEvent::SilentCapture {
                    duration_ms,
                    peak_rms,
                } => silent_ev = Some((duration_ms, peak_rms)),
                VoiceEvent::UtteranceWav(_) => saw_wav = true,
                _ => {}
            }
        }
        assert!(saw_end, "expected SpeechEnded even on silent capture");
        assert!(
            !saw_wav,
            "pure digital zero PTT capture MUST NOT emit UtteranceWav"
        );
        let (dur_ms, peak_rms) = silent_ev.expect("expected SilentCapture on dead/zero PTT audio");
        assert_eq!(dur_ms, 500);
        assert_eq!(peak_rms, 0.0);

        // 2) Tiny sub-threshold electrical hum floor (amplitude 0.0006 -> peak ~20, RMS ~0.0004)
        //    during PTT (400ms) -> SilentCapture, ZERO UtteranceWav!
        let tiny_floor = pseudo_noise_i16(0xDEAD_BEEF, 0.0006, FRAME_SAMPLES_16K_20MS * 20);
        engine.set_ptt_active(true);
        engine.feed_pcm_16k(&tiny_floor);
        engine.set_ptt_active(false);

        let mut tiny_silent: Option<(u32, f32)> = None;
        let mut tiny_wav = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::SilentCapture {
                    duration_ms,
                    peak_rms,
                } => tiny_silent = Some((duration_ms, peak_rms)),
                VoiceEvent::UtteranceWav(_) => tiny_wav = true,
                _ => {}
            }
        }
        assert!(!tiny_wav, "sub-floor noise PTT MUST NOT emit UtteranceWav");
        let (tiny_dur, tiny_rms) =
            tiny_silent.expect("expected SilentCapture on sub-floor dead-mic PTT audio");
        assert_eq!(tiny_dur, 400);
        assert!(tiny_rms < 0.0015, "expected peak_rms < 0.0015, got {tiny_rms}");

        // 3) Soft human speech (0.006 RMS) during PTT -> MUST emit UtteranceWav, NO SilentCapture!
        let soft_speech = sine_wave_i16(
            TARGET_CAPTURE_SAMPLE_RATE,
            440.0,
            0.0085, // RMS ~0.006
            FRAME_SAMPLES_16K_20MS * 20,
        );
        let soft_rms = compute_rms_i16(&soft_speech);
        assert!(
            (0.005..=0.007).contains(&soft_rms),
            "expected ~0.006 RMS soft speech fixture, got {soft_rms}"
        );
        engine.set_ptt_active(true);
        engine.feed_pcm_16k(&soft_speech);
        engine.set_ptt_active(false);

        let mut soft_silent = false;
        let mut soft_wav: Option<Vec<u8>> = None;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                VoiceEvent::SilentCapture { .. } => soft_silent = true,
                VoiceEvent::UtteranceWav(w) => soft_wav = Some(w),
                _ => {}
            }
        }
        assert!(
            !soft_silent,
            "soft 0.006 RMS human speech MUST NOT trigger SilentCapture"
        );
        let wav = soft_wav.expect("soft 0.006 RMS human speech MUST emit UtteranceWav");
        assert!(
            wav_has_audible_signal(&wav),
            "emitted soft-speech WAV must pass wav_has_audible_signal"
        );
    }

    #[test]
    fn set_preferred_input_device_normalizes_and_tracks_generation() {
        let mut cfg = VoiceConfig {
            disable_hardware_audio: true,
            ..Default::default()
        };
        cfg.capture.preferred_input_device = Some("   ".into());

        let engine = VoiceEngine::new(cfg);
        assert_eq!(
            engine.preferred_input_device(),
            None,
            "whitespace-only initial preferred_input_device must normalize to None"
        );
        assert_eq!(engine.inner.device_change_gen.load(Ordering::Acquire), 0);

        let t0 = std::time::Instant::now();
        engine
            .set_preferred_input_device(Some("  HyperX Virtual Surround Sound  ".into()))
            .expect("set_preferred_input_device should succeed");
        assert!(
            t0.elapsed() < Duration::from_millis(5),
            "set_preferred_input_device must be non-blocking/fast"
        );
        assert_eq!(
            engine.preferred_input_device().as_deref(),
            Some("HyperX Virtual Surround Sound")
        );
        assert_eq!(engine.inner.device_change_gen.load(Ordering::Acquire), 1);

        // Empty and whitespace strings normalize cleanly back to None (Auto-follow system default).
        engine
            .set_preferred_input_device(Some("".into()))
            .expect("empty preferred should normalize to None");
        assert_eq!(engine.preferred_input_device(), None);
        assert_eq!(engine.inner.device_change_gen.load(Ordering::Acquire), 2);

        engine
            .set_preferred_input_device(Some(" \t\r\n ".into()))
            .expect("whitespace preferred should normalize to None");
        assert_eq!(engine.preferred_input_device(), None);
        assert_eq!(engine.inner.device_change_gen.load(Ordering::Acquire), 3);

        engine
            .set_preferred_input_device(Some("NVIDIA Broadcast (Virtual Microphone)".into()))
            .expect("should accept virtual mic name");
        assert_eq!(
            engine.preferred_input_device().as_deref(),
            Some("NVIDIA Broadcast (Virtual Microphone)")
        );
        assert_eq!(engine.inner.device_change_gen.load(Ordering::Acquire), 4);

        engine
            .set_preferred_input_device(None)
            .expect("None should reset to auto");
        assert_eq!(engine.preferred_input_device(), None);
        assert_eq!(engine.inner.device_change_gen.load(Ordering::Acquire), 5);
    }
}

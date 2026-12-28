//! Low-latency audio playback worker built on `rodio` with sub-5ms atomic barge-in cutoff,
//! subtle Apple Siri-style tactile audio chimes, and live outgoing speaker RMS metering for
//! the echo-suppression gate.

use crate::dsp::{f32_to_i16, i16_to_f32, PLAYBACK_PCM_SAMPLE_RATE};
use crate::vad::EchoContext;
use crate::{VoiceError, VoiceEvent};
use rodio::buffer::SamplesBuffer;
use rodio::{OutputStream, OutputStreamHandle, Sink, Source};
use skydive_protocol::now_ms;
use std::f32::consts::{PI, TAU};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use tracing::{debug, warn};

/// Subtle Apple Siri-style tactile audio cue synthesized cleanly in memory (zero external files).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCue {
    /// Delicate rising C6 -> G6 crystalline harmonic ping when listening begins.
    ListenStart,
    /// Soft descending G6 -> D6 harmonic drop when listening completes.
    ListenEnd,
}

/// Synthesizes a silky 45ms crystalline harmonic cue at 24 kHz mono (`i16`), shaped with a
/// smooth Hann envelope and capped gently at peak `0.09` so it feels tactile without startling.
pub fn synthesize_audio_cue(cue: AudioCue) -> Vec<i16> {
    const DURATION_MS: usize = 45;
    const PEAK_AMP: f32 = 0.09;
    const NOTE_C6_HZ: f32 = 1046.50;
    const NOTE_D6_HZ: f32 = 1174.66;
    const NOTE_G6_HZ: f32 = 1567.98;

    let sr = PLAYBACK_PCM_SAMPLE_RATE as f32;
    let total_samples = (PLAYBACK_PCM_SAMPLE_RATE as usize * DURATION_MS) / 1000;
    if total_samples < 4 {
        return Vec::new();
    }

    let (f_first, f_second) = match cue {
        AudioCue::ListenStart => (NOTE_C6_HZ, NOTE_G6_HZ),
        AudioCue::ListenEnd => (NOTE_G6_HZ, NOTE_D6_HZ),
    };

    // Two overlapping silky Hann-windowed crystalline notes (fundamental + delicate 2nd harmonic)
    // across the 45ms window so the transition glides cleanly with zero click at start or end.
    let split_first_end = (total_samples as f32 * 0.62).max(1.0);
    let split_second_start = (total_samples as f32 * 0.30).max(0.0);
    let second_len = (total_samples as f32 - split_second_start).max(1.0);

    let mut raw = Vec::with_capacity(total_samples);
    let mut max_abs = 0.0f32;

    for i in 0..total_samples {
        let fi = i as f32;
        let t = fi / sr;
        let mut sample = 0.0f32;

        // First note envelope (smooth Hann window over first ~62% of cue).
        if fi <= split_first_end {
            let u = (fi / split_first_end).clamp(0.0, 1.0);
            let env = 0.5 * (1.0 - (TAU * u).cos());
            let tone = (TAU * f_first * t).sin() + 0.16 * (TAU * f_first * 2.0 * t).sin();
            sample += tone * env * 0.85;
        }

        // Second note envelope (smooth Hann window over trailing ~70% of cue).
        if fi >= split_second_start {
            let u = ((fi - split_second_start) / second_len).clamp(0.0, 1.0);
            let env = 0.5 * (1.0 - (TAU * u).cos());
            let tone = (TAU * f_second * t).sin() + 0.14 * (TAU * f_second * 2.0 * t).sin();
            sample += tone * env;
        }

        // Global outer Hann taper guarantees exact zero crossings at boundaries (zero pop/click).
        let global_u = fi / (total_samples - 1) as f32;
        let global_env = (PI * global_u).sin().powf(0.35);
        sample *= global_env;

        max_abs = max_abs.max(sample.abs());
        raw.push(sample);
    }

    let scale = if max_abs > 1e-6 {
        PEAK_AMP / max_abs
    } else {
        0.0
    };
    raw.into_iter().map(|s| f32_to_i16(s * scale)).collect()
}

enum PlaybackCmd {
    Prewarm,
    PlayCue(AudioCue),
    PlayPcm {
        samples: Vec<i16>,
        sample_rate: u32,
        channels: u16,
        generation: u64,
        ack: Option<mpsc::Sender<Result<(), VoiceError>>>,
    },
    StopNow,
    SetVolume(f32),
    Shutdown,
}

/// Shared atomic telemetry read by both the audio mixer callback and the capture VAD thread.
#[derive(Debug)]
pub(crate) struct PlaybackTelemetry {
    /// Incremented atomically on every `stop_speaking()` for <1ms mixer cutoff.
    pub generation: AtomicU64,
    /// Set to the active generation while streaming TTS synthesis clauses are still in-flight
    /// so `PlaybackState` does not flicker `false` between consecutive sentences.
    pub tts_in_flight_gen: AtomicU64,
    /// Number of queued `TtsJob::Speak` jobs still pending/synthesizing on the TTS worker.
    pub pending_tts_jobs: AtomicUsize,
    /// Number of queued `PlayPcm` commands not yet appended to the `rodio::Sink`.
    pub pending_play_cmds: AtomicUsize,
    /// True while audio is actively playing or queued.
    pub is_playing: AtomicBool,
    /// Live outgoing playback RMS stored as `f32::to_bits()`.
    pub playback_rms_bits: AtomicU32,
    /// Live OS default render speaker output peak/RMS (`0.0..=1.0`) stored as `f32::to_bits()`,
    /// updated by WASAPI `IAudioMeterInformation::GetPeakValue()` while capturing in Hands-Free mode.
    pub system_playback_rms_bits: Arc<AtomicU32>,
    /// Epoch ms when playback most recently stopped (for acoustic reverb tail gate).
    pub last_playback_end_ms: AtomicU64,
    /// Volume scalar stored as `f32::to_bits()`.
    pub volume_bits: AtomicU32,
    /// Disable opening real hardware output devices (used by deterministic headless tests).
    pub disable_hardware: bool,
}

impl PlaybackTelemetry {
    pub fn new(disable_hardware: bool) -> Self {
        Self {
            generation: AtomicU64::new(1),
            tts_in_flight_gen: AtomicU64::new(0),
            pending_tts_jobs: AtomicUsize::new(0),
            pending_play_cmds: AtomicUsize::new(0),
            is_playing: AtomicBool::new(false),
            playback_rms_bits: AtomicU32::new(0.0f32.to_bits()),
            system_playback_rms_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            last_playback_end_ms: AtomicU64::new(0),
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            disable_hardware,
        }
    }

    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn current_rms(&self) -> f32 {
        f32::from_bits(self.playback_rms_bits.load(Ordering::Relaxed))
    }

    pub fn set_rms(&self, rms: f32) {
        self.playback_rms_bits
            .store(rms.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn current_system_rms(&self) -> f32 {
        f32::from_bits(self.system_playback_rms_bits.load(Ordering::Relaxed))
    }

    pub fn echo_context(&self) -> EchoContext {
        let playing = self.is_playing.load(Ordering::Acquire);
        let rms = if playing { self.current_rms() } else { 0.0 };
        let sys_rms = self.current_system_rms();
        let last_end = self.last_playback_end_ms.load(Ordering::Relaxed);
        let ms_since_end = if playing {
            0
        } else if last_end == 0 {
            u32::MAX
        } else {
            now_ms().saturating_sub(last_end).min(u32::MAX as u64) as u32
        };

        EchoContext {
            tts_playing: playing,
            playback_rms: rms,
            ms_since_playback_end: ms_since_end,
            system_playback_rms: sys_rms,
            echo_dominated: false,
        }
    }
}

/// Wraps a `rodio::Source` to enforce sub-millisecond atomic generation cancellation directly
/// inside the OS audio callback thread AND publish live speaker RMS for echo gating.
struct MonitoredSource<S> {
    inner: S,
    generation: u64,
    telemetry: Arc<PlaybackTelemetry>,
    accum_sq: f64,
    accum_count: usize,
    window_samples: usize,
}

impl<S> MonitoredSource<S>
where
    S: Source<Item = i16>,
{
    fn new(inner: S, generation: u64, telemetry: Arc<PlaybackTelemetry>) -> Self {
        let sr = inner.sample_rate().max(1) as usize;
        let ch = inner.channels().max(1) as usize;
        let window_samples = ((sr * ch) / 50).max(64); // ~20ms RMS update cadence
        Self {
            inner,
            generation,
            telemetry,
            accum_sq: 0.0,
            accum_count: 0,
            window_samples,
        }
    }
}

impl<S> Iterator for MonitoredSource<S>
where
    S: Source<Item = i16>,
{
    type Item = i16;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        // Sub-millisecond hardware cutoff: immediately end stream if generation advanced!
        if self.telemetry.generation.load(Ordering::Relaxed) != self.generation {
            self.telemetry.set_rms(0.0);
            return None;
        }

        match self.inner.next() {
            Some(sample) => {
                let norm = sample as f64 / 32768.0;
                self.accum_sq += norm * norm;
                self.accum_count += 1;
                if self.accum_count >= self.window_samples {
                    let rms = (self.accum_sq / self.accum_count as f64).sqrt() as f32;
                    self.telemetry.set_rms(rms);
                    self.accum_sq = 0.0;
                    self.accum_count = 0;
                }
                Some(sample)
            }
            None => {
                self.telemetry.set_rms(0.0);
                None
            }
        }
    }
}

impl<S> Source for MonitoredSource<S>
where
    S: Source<Item = i16>,
{
    fn current_frame_len(&self) -> Option<usize> {
        self.inner.current_frame_len()
    }

    fn channels(&self) -> u16 {
        self.inner.channels()
    }

    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
}

/// Thread-safe handle controlling the dedicated `rodio` playback thread.
pub(crate) struct AudioPlayer {
    tx: mpsc::Sender<PlaybackCmd>,
    telemetry: Arc<PlaybackTelemetry>,
    events: broadcast::Sender<VoiceEvent>,
    thread: Option<JoinHandle<()>>,
}

impl AudioPlayer {
    pub fn spawn(
        telemetry: Arc<PlaybackTelemetry>,
        events: broadcast::Sender<VoiceEvent>,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<PlaybackCmd>();
        let tel_bg = Arc::clone(&telemetry);
        let ev_bg = events.clone();

        let thread = std::thread::Builder::new()
            .name("skydive-voice-playback".into())
            .spawn(move || playback_loop(rx, tel_bg, ev_bg))
            .ok();

        Self {
            tx,
            telemetry,
            events,
            thread,
        }
    }

    /// Pre-opens the default Windows audio output stream asynchronously so the very first
    /// spoken acknowledgment starts playing without cold WASAPI initialization latency.
    pub fn prewarm(&self) {
        if !self.telemetry.disable_hardware {
            let _ = self.tx.send(PlaybackCmd::Prewarm);
        }
    }

    /// Plays a subtle non-blocking tactile audio cue directly through the shared output mixer
    /// without altering TTS generation, `PlaybackState`, or echo-tail timers.
    pub fn play_cue(&self, cue: AudioCue) {
        if !self.telemetry.disable_hardware {
            let _ = self.tx.send(PlaybackCmd::PlayCue(cue));
        }
    }

    /// Appends PCM samples for the given generation into the live `rodio` sink.
    pub fn play_pcm_for_gen(
        &self,
        samples: Vec<i16>,
        sample_rate: u32,
        channels: u16,
        generation: u64,
        wait_ack: bool,
    ) -> Result<(), VoiceError> {
        if samples.is_empty() {
            return Ok(());
        }
        if self.telemetry.current_generation() != generation {
            return Ok(());
        }

        let (ack_tx, ack_rx) = if wait_ack {
            let (s, r) = mpsc::channel();
            (Some(s), Some(r))
        } else {
            (None, None)
        };

        self.telemetry.pending_play_cmds.fetch_add(1, Ordering::AcqRel);
        if self
            .tx
            .send(PlaybackCmd::PlayPcm {
                samples,
                sample_rate: sample_rate.max(1),
                channels: channels.max(1),
                generation,
                ack: ack_tx,
            })
            .is_err()
        {
            self.telemetry.pending_play_cmds.fetch_sub(1, Ordering::AcqRel);
            return Err(VoiceError::PlaybackFailed(
                "playback worker thread stopped".into(),
            ));
        }

        if let Some(rx) = ack_rx {
            rx.recv_timeout(Duration::from_secs(2))
                .map_err(|_| VoiceError::PlaybackFailed("playback ack timed out".into()))??;
        }
        Ok(())
    }

    /// Immediately cuts off all playing & queued audio (<1ms mixer cutoff).
    /// Returns the new monotonic generation number.
    pub fn stop_immediately(&self) -> u64 {
        let new_gen = self.telemetry.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.telemetry.tts_in_flight_gen.store(0, Ordering::Release);
        self.telemetry.set_rms(0.0);

        let was_playing = self.telemetry.is_playing.swap(false, Ordering::SeqCst);
        if was_playing {
            self.telemetry
                .last_playback_end_ms
                .store(now_ms(), Ordering::Relaxed);
            let _ = self.events.send(VoiceEvent::PlaybackState(false));
        }

        let _ = self.tx.send(PlaybackCmd::StopNow);
        new_gen
    }

    pub fn set_volume(&self, volume: f32) {
        let clamped = volume.clamp(0.0, 2.0);
        self.telemetry
            .volume_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
        let _ = self.tx.send(PlaybackCmd::SetVolume(clamped));
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        let _ = self.stop_immediately();
        let _ = self.tx.send(PlaybackCmd::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct OutputSlot {
    _stream: OutputStream,
    handle: OutputStreamHandle,
    sink: Sink,
}

impl OutputSlot {
    fn open(volume: f32) -> Result<Self, VoiceError> {
        let (stream, handle) = OutputStream::try_default()
            .map_err(|e| VoiceError::DeviceUnavailable(format!("no audio output device: {e}")))?;
        let sink = Sink::try_new(&handle)
            .map_err(|e| VoiceError::PlaybackFailed(format!("rodio Sink::try_new failed: {e}")))?;
        sink.set_volume(volume);
        Ok(Self {
            _stream: stream,
            handle,
            sink,
        })
    }

    fn reset_sink(&mut self, volume: f32) {
        self.sink.stop();
        if let Ok(fresh) = Sink::try_new(&self.handle) {
            fresh.set_volume(volume);
            self.sink = fresh;
        }
    }
}

fn playback_loop(
    rx: mpsc::Receiver<PlaybackCmd>,
    telemetry: Arc<PlaybackTelemetry>,
    events: broadcast::Sender<VoiceEvent>,
) {
    let mut output: Option<OutputSlot> = None;
    // Tracks expected wall-clock end of queued PCM so a stalled Windows WASAPI/Bluetooth
    // audio device (where `rodio::Sink::empty()` never becomes true after unplug/sleep)
    // is automatically recovered instead of freezing `is_playing` and the 15s wake countdown!
    let mut expected_finish_at: Option<Instant> = None;

    loop {
        let poll_timeout = if telemetry.is_playing.load(Ordering::Relaxed) {
            Duration::from_millis(12)
        } else {
            Duration::from_millis(100)
        };

        match rx.recv_timeout(poll_timeout) {
            Ok(PlaybackCmd::Prewarm) => {
                if !telemetry.disable_hardware && output.is_none() {
                    let vol = f32::from_bits(telemetry.volume_bits.load(Ordering::Relaxed));
                    match OutputSlot::open(vol) {
                        Ok(slot) => {
                            debug!("Pre-warmed Windows audio output stream via rodio");
                            output = Some(slot);
                        }
                        Err(err) => {
                            debug!("Audio output pre-warm skipped: {err}");
                        }
                    }
                }
            }
            Ok(PlaybackCmd::PlayCue(cue)) => {
                if telemetry.disable_hardware {
                    continue;
                }
                let vol = f32::from_bits(telemetry.volume_bits.load(Ordering::Relaxed));
                if vol <= 0.001 {
                    continue;
                }
                if output.is_none() {
                    match OutputSlot::open(vol) {
                        Ok(slot) => {
                            debug!("Opened Windows audio output stream for audio cue via rodio");
                            output = Some(slot);
                        }
                        Err(err) => {
                            debug!("Audio cue skipped (no output device): {err}");
                            continue;
                        }
                    }
                }
                if let Some(slot) = output.as_ref() {
                    let cue_gain = vol.clamp(0.0, 1.5);
                    let pcm_f32: Vec<f32> = synthesize_audio_cue(cue)
                        .into_iter()
                        .map(|s| (i16_to_f32(s) * cue_gain).clamp(-1.0, 1.0))
                        .collect();
                    if !pcm_f32.is_empty() {
                        let buf = SamplesBuffer::new(1, PLAYBACK_PCM_SAMPLE_RATE, pcm_f32);
                        if let Err(err) = slot.handle.play_raw(buf) {
                            debug!("Audio cue playback failed: {err}");
                        }
                    }
                }
            }
            Ok(PlaybackCmd::PlayPcm {
                samples,
                sample_rate,
                channels,
                generation,
                ack,
            }) => {
                struct PendingGuard(Arc<PlaybackTelemetry>);
                impl Drop for PendingGuard {
                    fn drop(&mut self) {
                        self.0.pending_play_cmds.fetch_sub(1, Ordering::AcqRel);
                    }
                }
                let _pending_guard = PendingGuard(Arc::clone(&telemetry));

                if telemetry.current_generation() != generation {
                    if let Some(a) = ack {
                        let _ = a.send(Ok(()));
                    }
                    continue;
                }

                if telemetry.disable_hardware {
                    drop(_pending_guard);
                    if let Some(a) = ack {
                        let _ = a.send(Err(VoiceError::DeviceUnavailable(
                            "hardware audio output disabled".into(),
                        )));
                    } else if telemetry.current_generation() == generation
                        && !telemetry.is_playing.load(Ordering::Acquire)
                        && telemetry.tts_in_flight_gen.load(Ordering::Acquire) != generation
                        && telemetry.pending_tts_jobs.load(Ordering::Acquire) == 0
                        && telemetry.pending_play_cmds.load(Ordering::Acquire) == 0
                    {
                        let _ = events.send(VoiceEvent::PlaybackState(false));
                    }
                    continue;
                }

                let vol = f32::from_bits(telemetry.volume_bits.load(Ordering::Relaxed));
                if output.is_none() {
                    match OutputSlot::open(vol) {
                        Ok(slot) => {
                            debug!("Opened Windows audio output stream via rodio");
                            output = Some(slot);
                        }
                        Err(err) => {
                            warn!("{err}");
                            drop(_pending_guard);
                            if let Some(a) = ack {
                                let _ = a.send(Err(err));
                            } else if telemetry.current_generation() == generation
                                && !telemetry.is_playing.load(Ordering::Acquire)
                                && telemetry.tts_in_flight_gen.load(Ordering::Acquire) != generation
                                && telemetry.pending_tts_jobs.load(Ordering::Acquire) == 0
                                && telemetry.pending_play_cmds.load(Ordering::Acquire) == 0
                            {
                                let _ = events.send(VoiceEvent::PlaybackState(false));
                            }
                            continue;
                        }
                    }
                }

                if let Some(slot) = output.as_mut() {
                    let denom = (sample_rate.max(1) as u64) * (channels.max(1) as u64);
                    let clip_ms = ((samples.len() as u64) * 1000).div_ceil(denom).max(20);
                    let now = Instant::now();
                    let base = expected_finish_at.filter(|&t| t > now).unwrap_or(now);
                    expected_finish_at = Some(base + Duration::from_millis(clip_ms));

                    let buf = SamplesBuffer::new(channels, sample_rate, samples);
                    let monitored = MonitoredSource::new(buf, generation, Arc::clone(&telemetry));
                    slot.sink.set_volume(vol);
                    slot.sink.append(monitored);
                    slot.sink.play();

                    if !telemetry.is_playing.swap(true, Ordering::SeqCst) {
                        let _ = events.send(VoiceEvent::PlaybackState(true));
                    }
                }

                if let Some(a) = ack {
                    let _ = a.send(Ok(()));
                }
            }
            Ok(PlaybackCmd::StopNow) => {
                expected_finish_at = None;
                let vol = f32::from_bits(telemetry.volume_bits.load(Ordering::Relaxed));
                if let Some(slot) = output.as_mut() {
                    slot.reset_sink(vol);
                }
            }
            Ok(PlaybackCmd::SetVolume(vol)) => {
                if let Some(slot) = output.as_mut() {
                    slot.sink.set_volume(vol);
                }
            }
            Ok(PlaybackCmd::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(slot) = output.take() {
                    slot.sink.stop();
                }
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        // Detect natural end of audio playback once sink empties and no TTS clauses remain in-flight,
        // OR auto-recover if the Windows WASAPI/Bluetooth output device stalled past `expected_finish_at + 1.2s`.
        if telemetry.is_playing.load(Ordering::Acquire) {
            let current_gen = telemetry.current_generation();
            let tts_still_synthesizing =
                telemetry.tts_in_flight_gen.load(Ordering::Acquire) == current_gen
                    || telemetry.pending_tts_jobs.load(Ordering::Acquire) > 0;
            let has_pending_cmds = telemetry.pending_play_cmds.load(Ordering::Acquire) > 0;
            let sink_empty = output.as_ref().map(|s| s.sink.empty()).unwrap_or(true);
            let sink_stalled = !sink_empty
                && expected_finish_at
                    .is_some_and(|t| Instant::now() > t + Duration::from_millis(1200));

            if (sink_empty || sink_stalled) && !tts_still_synthesizing && !has_pending_cmds {
                if sink_stalled {
                    warn!("Audio output sink stalled >1.2s past clip end; resetting Windows output stream");
                    if let Some(old) = output.take() {
                        old.sink.stop();
                    }
                }
                expected_finish_at = None;
                telemetry.set_rms(0.0);
                if telemetry.is_playing.swap(false, Ordering::SeqCst) {
                    telemetry
                        .last_playback_end_ms
                        .store(now_ms(), Ordering::Relaxed);
                    let _ = events.send(VoiceEvent::PlaybackState(false));
                }
            }
        }
    }
}

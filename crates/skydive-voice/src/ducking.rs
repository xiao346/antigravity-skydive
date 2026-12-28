//! Automatic Windows WASAPI system audio ducking (`IAudioSessionManager2` + `ISimpleAudioVolume`)
//! and lightweight real-time speaker output peak telemetry (`IAudioMeterInformation::GetPeakValue`).
//!
//! Safety guarantees:
//! - Runs all WASAPI COM interfaces on a single dedicated MTA worker thread so STA/MTA callers
//!   (Tauri UI, Win32 keyboard hook, cpal/WASAPI audio callback, Tokio tasks) never encounter
//!   cross-apartment COM errors and audio callbacks never block during the smooth 100ms restore ramp.
//! - Skips our own process ID (`GetCurrentProcessId`) and muted/system-sound sessions.
//! - Preserves each ducked session's exact pre-duck volume even across rapid repeated PTT presses
//!   (interrupting an in-progress restore ramp never overwrites the original volume!).
//! - RAII `Drop` synchronously restores EVERY ducked session to its exact original volume before
//!   returning so user music/video apps are NEVER left permanently quiet.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;
use tracing::debug;

/// Attenuation factor applied to active external audio sessions while the user speaks.
pub const DEFAULT_DUCK_FACTOR: f32 = 0.15;

/// Minimum non-zero target volume when ducking loud apps (prevents silent-looking mixer glitch).
pub const DEFAULT_DUCK_FLOOR: f32 = 0.03;

/// Computes the ducked target volume safely without panicking when `orig < 0.03`.
#[inline]
pub fn compute_duck_target(orig: f32) -> f32 {
    if !orig.is_finite() {
        return 0.0;
    }
    let orig = orig.clamp(0.0, 1.0);
    if orig <= DEFAULT_DUCK_FLOOR {
        orig
    } else {
        (orig * DEFAULT_DUCK_FACTOR).clamp(DEFAULT_DUCK_FLOOR, orig)
    }
}

/// Computes linear interpolation step for smooth volume restoration (`step` in `1..=total_steps`).
#[inline]
pub(crate) fn compute_restore_ramp_volume(
    ducked: f32,
    original: f32,
    step: usize,
    total_steps: usize,
) -> f32 {
    if total_steps == 0 || step >= total_steps {
        return original.clamp(0.0, 1.0);
    }
    let t = (step as f32 / total_steps as f32).clamp(0.0, 1.0);
    // Ease-out curve feels more natural perceptually than a harsh linear jump.
    let eased = 1.0 - (1.0 - t) * (1.0 - t);
    (ducked + (original - ducked) * eased).clamp(0.0, 1.0)
}

enum DuckerCmd {
    Duck {
        ack: Option<mpsc::Sender<usize>>,
    },
    Restore {
        smooth: bool,
        ack: Option<mpsc::Sender<()>>,
    },
    SetPeakMonitoring(bool),
    ShutdownAndRestore,
}

/// Thread-safe RAII controller for automatic Windows system audio ducking and real-time
/// render endpoint peak metering.
pub struct SystemAudioDucker {
    enabled: bool,
    tx: Option<mpsc::Sender<DuckerCmd>>,
    ducked_count: Arc<AtomicUsize>,
    monitoring_peak: Arc<AtomicBool>,
    system_rms_bits: Arc<AtomicU32>,
    thread: Option<JoinHandle<()>>,
}

impl SystemAudioDucker {
    /// Creates a standalone `SystemAudioDucker` (pass `enabled = !disable_hardware_audio`).
    pub fn new(enabled: bool) -> Self {
        Self::with_peak_sink(enabled, Arc::new(AtomicU32::new(0.0f32.to_bits())))
    }

    /// Creates a `SystemAudioDucker` connected to a shared atomic `f32` peak sink
    /// (read by [`crate::playback::PlaybackTelemetry::echo_context`]).
    pub(crate) fn with_peak_sink(enabled: bool, system_rms_bits: Arc<AtomicU32>) -> Self {
        let ducked_count = Arc::new(AtomicUsize::new(0));
        let monitoring_peak = Arc::new(AtomicBool::new(false));

        if !enabled {
            return Self {
                enabled: false,
                tx: None,
                ducked_count,
                monitoring_peak,
                system_rms_bits,
                thread: None,
            };
        }

        let (tx, rx) = mpsc::channel::<DuckerCmd>();
        let count_bg = Arc::clone(&ducked_count);
        let mon_bg = Arc::clone(&monitoring_peak);
        let rms_bg = Arc::clone(&system_rms_bits);

        let thread = std::thread::Builder::new()
            .name("skydive-voice-ducker".into())
            .spawn(move || {
                platform::worker_loop(rx, count_bg, mon_bg, rms_bg);
            })
            .ok();

        let tx_opt = if thread.is_some() { Some(tx) } else { None };
        Self {
            enabled: tx_opt.is_some(),
            tx: tx_opt,
            ducked_count,
            monitoring_peak,
            system_rms_bits,
            thread,
        }
    }

    /// Returns `true` if hardware ducking is active/enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Returns the number of external audio sessions currently held in ducked state.
    pub fn ducked_session_count(&self) -> usize {
        self.ducked_count.load(Ordering::Acquire)
    }

    /// Returns `true` if one or more external audio sessions are currently ducked.
    pub fn is_ducked(&self) -> bool {
        self.ducked_session_count() > 0
    }

    /// Synchronously ducks all active non-muted external audio sessions on the default
    /// Windows render endpoints (`eConsole` and `eMultimedia`).
    pub fn duck(&self) {
        let Some(ref tx) = self.tx else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::channel();
        if tx.send(DuckerCmd::Duck { ack: Some(ack_tx) }).is_ok() {
            let _ = ack_rx.recv_timeout(Duration::from_secs(2));
        }
    }

    /// Non-blocking duck trigger ideal for `start_ptt()` so hotkey/UI latency stays <0.1ms.
    pub fn duck_async(&self) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(DuckerCmd::Duck { ack: None });
        }
    }

    /// Smoothly ramps every ducked session back to its exact original volume over ~100ms
    /// and waits for restoration to complete.
    pub fn restore(&self) {
        let Some(ref tx) = self.tx else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::channel();
        if tx
            .send(DuckerCmd::Restore {
                smooth: true,
                ack: Some(ack_tx),
            })
            .is_ok()
        {
            let _ = ack_rx.recv_timeout(Duration::from_secs(2));
        }
    }

    /// Non-blocking smooth ~100ms restore ideal for `finish_ptt_utterance()` and mode switches
    /// (prevents blocking the real-time capture audio callback).
    pub fn restore_async(&self) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(DuckerCmd::Restore {
                smooth: true,
                ack: None,
            });
        }
    }

    /// Synchronously restores every ducked session immediately to its exact original volume
    /// (used by `stop_capture()` and RAII `Drop`).
    pub fn restore_immediate(&self) {
        let Some(ref tx) = self.tx else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::channel();
        if tx
            .send(DuckerCmd::Restore {
                smooth: false,
                ack: Some(ack_tx),
            })
            .is_ok()
        {
            let _ = ack_rx.recv_timeout(Duration::from_secs(2));
        }
    }

    /// Enables or disables lightweight ~25ms polling of Windows default render speaker peak
    /// (`IAudioMeterInformation::GetPeakValue()`). Automatically resets published peak to `0.0`
    /// when disabled.
    pub fn set_peak_monitoring(&self, active: bool) {
        self.monitoring_peak.store(active, Ordering::Release);
        if !active {
            self.system_rms_bits
                .store(0.0f32.to_bits(), Ordering::Relaxed);
        }
        if let Some(ref tx) = self.tx {
            let _ = tx.send(DuckerCmd::SetPeakMonitoring(active));
        }
    }

    /// Reads the latest smoothed system speaker output level (`0.0..=1.0`) published by
    /// background peak monitoring.
    pub fn latest_system_peak(&self) -> f32 {
        f32::from_bits(self.system_rms_bits.load(Ordering::Relaxed))
    }

    /// Performs a one-shot query of the default Windows render endpoint peak (`0.0..=1.0`)
    /// via `IAudioMeterInformation::GetPeakValue()`.
    pub fn read_system_render_peak() -> Option<f32> {
        platform::read_system_render_peak_once()
    }

    /// Snapshots `(session_key, master_volume)` for all currently active, non-muted external
    /// audio sessions on the default render endpoints (useful for deterministic live tests).
    #[cfg(windows)]
    pub fn snapshot_external_active_session_volumes() -> Vec<(String, f32)> {
        platform::snapshot_external_active_session_volumes()
    }
}

impl Drop for SystemAudioDucker {
    fn drop(&mut self) {
        self.monitoring_peak.store(false, Ordering::Release);
        self.system_rms_bits
            .store(0.0f32.to_bits(), Ordering::Relaxed);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(DuckerCmd::ShutdownAndRestore);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        debug!("SystemAudioDucker dropped cleanly with all ducked sessions restored");
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;
    use tracing::warn;
    use windows::core::{GUID, Interface, PWSTR};
    use windows::Win32::Foundation::S_OK;
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{
        eConsole, eMultimedia, eRender, AudioSessionStateActive, ERole, IAudioSessionControl2,
        IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume,
        MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Threading::GetCurrentProcessId;

    /// Custom GUID tagging Skydive's volume changes so WASAPI observers can identify them cleanly.
    const SKYDIVE_DUCK_EVENT_CONTEXT: GUID =
        GUID::from_u128(0x5b6c8e40_7d12_4b89_a3ef_202612270001);

    /// Smooth restore duration (~100ms = 5 steps * 20ms).
    const RESTORE_STEPS: usize = 5;
    const RESTORE_STEP_DURATION: Duration = Duration::from_millis(20);

    /// Lightweight peak telemetry cadence while capturing in Hands-Free VAD mode.
    const PEAK_POLL_INTERVAL: Duration = Duration::from_millis(60);

    /// Periodically refresh cached `IAudioMeterInformation` (~10s) to track default output changes.
    const METER_REFRESH_POLLS: u32 = 160;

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

    fn default_render_endpoints(enumerator: &IMMDeviceEnumerator) -> Vec<(String, IMMDevice)> {
        let mut seen_ids = HashSet::new();
        let mut endpoints = Vec::with_capacity(2);
        let roles: [ERole; 2] = [eConsole, eMultimedia];
        for role in roles {
            let Ok(dev) = (unsafe { enumerator.GetDefaultAudioEndpoint(eRender, role) }) else {
                continue;
            };
            let id = unsafe { dev.GetId().ok() }
                .and_then(pwstr_to_string_and_free)
                .unwrap_or_else(|| format!("role-{}", role.0));
            if seen_ids.insert(id.clone()) {
                endpoints.push((id, dev));
            }
        }
        endpoints
    }

    struct DuckedSession {
        volume: ISimpleAudioVolume,
        original_volume: f32,
        ducked_volume: f32,
    }

    struct RestoreRampState {
        step: usize,
        pending_acks: Vec<mpsc::Sender<()>>,
    }

    fn duck_active_sessions(
        enumerator: &IMMDeviceEnumerator,
        ducked: &mut HashMap<String, DuckedSession>,
        current_pid: u32,
    ) {
        // First, if we already have tracked sessions (e.g. duck() called again mid-ramp),
        // re-apply their ducked targets while preserving their TRUE pre-duck original_volume!
        for entry in ducked.values() {
            let _ = unsafe {
                entry
                    .volume
                    .SetMasterVolume(entry.ducked_volume, &SKYDIVE_DUCK_EVENT_CONTEXT)
            };
        }

        let endpoints = default_render_endpoints(enumerator);
        for (endpoint_id, device) in endpoints {
            let Ok(manager) =
                (unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) })
            else {
                continue;
            };
            let Ok(session_enum) = (unsafe { manager.GetSessionEnumerator() }) else {
                continue;
            };
            let Ok(count) = (unsafe { session_enum.GetCount() }) else {
                continue;
            };

            for i in 0..count {
                let Ok(ctrl) = (unsafe { session_enum.GetSession(i) }) else {
                    continue;
                };
                let Ok(state) = (unsafe { ctrl.GetState() }) else {
                    continue;
                };
                if state != AudioSessionStateActive {
                    continue;
                }

                let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                // Skip Windows System Sounds session.
                if unsafe { ctrl2.IsSystemSoundsSession() } == S_OK {
                    continue;
                }
                let Ok(pid) = (unsafe { ctrl2.GetProcessId() }) else {
                    continue;
                };
                if pid == 0 || pid == current_pid {
                    continue;
                }

                let instance_id = unsafe { ctrl2.GetSessionInstanceIdentifier().ok() }
                    .and_then(pwstr_to_string_and_free)
                    .unwrap_or_else(|| format!("pid-{pid}-idx-{i}"));
                let key = format!("{endpoint_id}|{instance_id}");
                if ducked.contains_key(&key) {
                    continue;
                }

                let Ok(simple_vol) = ctrl.cast::<ISimpleAudioVolume>() else {
                    continue;
                };
                let muted = unsafe { simple_vol.GetMute() }
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                if muted {
                    continue;
                }

                let Ok(orig) = (unsafe { simple_vol.GetMasterVolume() }) else {
                    continue;
                };
                let target = compute_duck_target(orig);
                if (orig - target).abs() < 1e-4 {
                    continue;
                }

                if unsafe { simple_vol.SetMasterVolume(target, &SKYDIVE_DUCK_EVENT_CONTEXT) }
                    .is_ok()
                {
                    debug!(
                        pid,
                        original_volume = orig,
                        ducked_volume = target,
                        "Ducked external Windows audio session"
                    );
                    ducked.insert(
                        key,
                        DuckedSession {
                            volume: simple_vol,
                            original_volume: orig,
                            ducked_volume: target,
                        },
                    );
                }
            }
        }
    }

    fn restore_all_immediate(ducked: &mut HashMap<String, DuckedSession>) {
        for (_, entry) in ducked.drain() {
            let _ = unsafe {
                entry
                    .volume
                    .SetMasterVolume(entry.original_volume, &SKYDIVE_DUCK_EVENT_CONTEXT)
            };
        }
    }

    fn apply_ramp_step(ducked: &HashMap<String, DuckedSession>, step: usize) {
        for entry in ducked.values() {
            let vol = compute_restore_ramp_volume(
                entry.ducked_volume,
                entry.original_volume,
                step,
                RESTORE_STEPS,
            );
            let _ = unsafe {
                entry
                    .volume
                    .SetMasterVolume(vol, &SKYDIVE_DUCK_EVENT_CONTEXT)
            };
        }
    }

    fn acquire_render_meters(enumerator: &IMMDeviceEnumerator) -> Vec<IAudioMeterInformation> {
        let mut meters = Vec::with_capacity(2);
        for (_, device) in default_render_endpoints(enumerator) {
            if let Ok(meter) =
                unsafe { device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None) }
            {
                meters.push(meter);
            }
        }
        meters
    }

    fn sample_meters(meters: &[IAudioMeterInformation]) -> Result<f32, ()> {
        if meters.is_empty() {
            return Err(());
        }
        let mut max_peak = 0.0f32;
        let mut any_ok = false;
        for meter in meters {
            if let Ok(p) = unsafe { meter.GetPeakValue() } {
                if p.is_finite() {
                    max_peak = max_peak.max(p.clamp(0.0, 1.0));
                    any_ok = true;
                }
            }
        }
        if any_ok {
            Ok(max_peak)
        } else {
            Err(())
        }
    }

    pub fn read_system_render_peak_once() -> Option<f32> {
        let _com = ComMtaGuard::enter();
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
        let meters = acquire_render_meters(&enumerator);
        sample_meters(&meters).ok()
    }

    pub fn snapshot_external_active_session_volumes() -> Vec<(String, f32)> {
        let _com = ComMtaGuard::enter();
        let Ok(enumerator) =
            (unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) })
        else {
            return Vec::new();
        };
        let current_pid = unsafe { GetCurrentProcessId() };
        let mut out = Vec::new();
        let mut seen = HashSet::new();

        for (endpoint_id, device) in default_render_endpoints(&enumerator) {
            let Ok(manager) =
                (unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) })
            else {
                continue;
            };
            let Ok(session_enum) = (unsafe { manager.GetSessionEnumerator() }) else {
                continue;
            };
            let Ok(count) = (unsafe { session_enum.GetCount() }) else {
                continue;
            };

            for i in 0..count {
                let Ok(ctrl) = (unsafe { session_enum.GetSession(i) }) else {
                    continue;
                };
                if unsafe { ctrl.GetState() }.ok() != Some(AudioSessionStateActive) {
                    continue;
                }
                let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                if unsafe { ctrl2.IsSystemSoundsSession() } == S_OK {
                    continue;
                }
                let Ok(pid) = (unsafe { ctrl2.GetProcessId() }) else {
                    continue;
                };
                if pid == 0 || pid == current_pid {
                    continue;
                }
                let instance_id = unsafe { ctrl2.GetSessionInstanceIdentifier().ok() }
                    .and_then(pwstr_to_string_and_free)
                    .unwrap_or_else(|| format!("pid-{pid}-idx-{i}"));
                let key = format!("{endpoint_id}|{instance_id}");
                if !seen.insert(key.clone()) {
                    continue;
                }
                let Ok(simple_vol) = ctrl.cast::<ISimpleAudioVolume>() else {
                    continue;
                };
                let muted = unsafe { simple_vol.GetMute() }
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                if muted {
                    continue;
                }
                if let Ok(vol) = unsafe { simple_vol.GetMasterVolume() } {
                    out.push((key, vol));
                }
            }
        }
        out
    }

    pub fn worker_loop(
        rx: mpsc::Receiver<DuckerCmd>,
        ducked_count: Arc<AtomicUsize>,
        monitoring_peak: Arc<AtomicBool>,
        system_rms_bits: Arc<AtomicU32>,
    ) {
        let _com = ComMtaGuard::enter();
        let current_pid = unsafe { GetCurrentProcessId() };

        let enumerator: Option<IMMDeviceEnumerator> =
            match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                Ok(e) => Some(e),
                Err(err) => {
                    warn!("WASAPI MMDeviceEnumerator init failed: {err}");
                    None
                }
            };

        let mut ducked: HashMap<String, DuckedSession> = HashMap::new();
        let mut ramp: Option<RestoreRampState> = None;
        let mut meters: Vec<IAudioMeterInformation> = Vec::new();
        let mut smoothed_peak: f32 = 0.0;
        let mut poll_counter: u32 = 0;

        loop {
            let peak_active = monitoring_peak.load(Ordering::Acquire);
            let wait_timeout = if ramp.is_some() {
                Some(RESTORE_STEP_DURATION)
            } else if peak_active {
                Some(PEAK_POLL_INTERVAL)
            } else {
                None
            };

            let cmd_opt = match wait_timeout {
                Some(dur) => match rx.recv_timeout(dur) {
                    Ok(cmd) => Some(cmd),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        Some(DuckerCmd::ShutdownAndRestore)
                    }
                },
                None => match rx.recv() {
                    Ok(cmd) => Some(cmd),
                    Err(_) => Some(DuckerCmd::ShutdownAndRestore),
                },
            };

            if let Some(cmd) = cmd_opt {
                match cmd {
                    DuckerCmd::Duck { ack } => {
                        // Cancel any in-flight restore ramp while keeping original_volume intact!
                        if let Some(mut r) = ramp.take() {
                            for waiter in r.pending_acks.drain(..) {
                                let _ = waiter.send(());
                            }
                        }
                        if let Some(ref en) = enumerator {
                            duck_active_sessions(en, &mut ducked, current_pid);
                        }
                        ducked_count.store(ducked.len(), Ordering::Release);
                        if let Some(tx) = ack {
                            let _ = tx.send(ducked.len());
                        }
                    }
                    DuckerCmd::Restore { smooth, ack } => {
                        if ducked.is_empty() {
                            if let Some(mut r) = ramp.take() {
                                for waiter in r.pending_acks.drain(..) {
                                    let _ = waiter.send(());
                                }
                            }
                            ducked_count.store(0, Ordering::Release);
                            if let Some(tx) = ack {
                                let _ = tx.send(());
                            }
                        } else if !smooth {
                            if let Some(mut r) = ramp.take() {
                                for waiter in r.pending_acks.drain(..) {
                                    let _ = waiter.send(());
                                }
                            }
                            restore_all_immediate(&mut ducked);
                            ducked_count.store(0, Ordering::Release);
                            if let Some(tx) = ack {
                                let _ = tx.send(());
                            }
                        } else {
                            let r = ramp.get_or_insert_with(|| RestoreRampState {
                                step: 0,
                                pending_acks: Vec::new(),
                            });
                            if let Some(tx) = ack {
                                r.pending_acks.push(tx);
                            }
                        }
                    }
                    DuckerCmd::SetPeakMonitoring(active) => {
                        if !active {
                            meters.clear();
                            smoothed_peak = 0.0;
                            poll_counter = 0;
                            system_rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                        }
                    }
                    DuckerCmd::ShutdownAndRestore => {
                        if let Some(mut r) = ramp.take() {
                            for waiter in r.pending_acks.drain(..) {
                                let _ = waiter.send(());
                            }
                        }
                        restore_all_immediate(&mut ducked);
                        ducked_count.store(0, Ordering::Release);
                        system_rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                        break;
                    }
                }
            }

            // Advance smooth restore ramp one step (~20ms per step -> ~100ms total).
            if let Some(ref mut r) = ramp {
                r.step += 1;
                if r.step >= RESTORE_STEPS {
                    restore_all_immediate(&mut ducked);
                    ducked_count.store(0, Ordering::Release);
                    let finished = ramp.take();
                    if let Some(mut f) = finished {
                        for waiter in f.pending_acks.drain(..) {
                            let _ = waiter.send(());
                        }
                    }
                } else {
                    apply_ramp_step(&ducked, r.step);
                }
            }

            // Poll default render speaker peak (~25ms while Hands-Free VAD is capturing).
            if monitoring_peak.load(Ordering::Acquire) {
                if let Some(ref en) = enumerator {
                    poll_counter = poll_counter.wrapping_add(1);
                    if meters.is_empty() || poll_counter.is_multiple_of(METER_REFRESH_POLLS) {
                        meters = acquire_render_meters(en);
                    }
                    match sample_meters(&meters) {
                        Ok(raw_peak) => {
                            // Fast attack / smooth release so drum beats & pauses in music hold
                            // a realistic speaker energy envelope (~100ms tail) for VAD gating.
                            let alpha = if raw_peak >= smoothed_peak { 0.72 } else { 0.25 };
                            smoothed_peak += alpha * (raw_peak - smoothed_peak);
                            if smoothed_peak < 0.002 && raw_peak < 0.002 {
                                smoothed_peak = 0.0;
                            }
                            system_rms_bits
                                .store(smoothed_peak.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                        }
                        Err(()) => {
                            // Endpoint invalidated (e.g. headset unplugged); re-acquire next tick.
                            meters.clear();
                            smoothed_peak *= 0.5;
                            system_rms_bits
                                .store(smoothed_peak.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub fn read_system_render_peak_once() -> Option<f32> {
        None
    }

    pub fn worker_loop(
        rx: mpsc::Receiver<DuckerCmd>,
        ducked_count: Arc<AtomicUsize>,
        _monitoring_peak: Arc<AtomicBool>,
        system_rms_bits: Arc<AtomicU32>,
    ) {
        while let Ok(cmd) = rx.recv() {
            match cmd {
                DuckerCmd::Duck { ack } => {
                    ducked_count.store(0, Ordering::Release);
                    if let Some(tx) = ack {
                        let _ = tx.send(0);
                    }
                }
                DuckerCmd::Restore { ack, .. } => {
                    ducked_count.store(0, Ordering::Release);
                    if let Some(tx) = ack {
                        let _ = tx.send(());
                    }
                }
                DuckerCmd::SetPeakMonitoring(_) => {}
                DuckerCmd::ShutdownAndRestore => {
                    system_rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                    break;
                }
            }
        }
    }
}

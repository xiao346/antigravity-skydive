#![windows_subsystem = "windows"]

mod action_log;
mod config_store;
mod engine;
mod ipc;
mod win_overlay;

use action_log::{summarize_actions, ActionLogEntry, ActionLogEvent};
use engine::{
    action_is_stream_verifiable, batch_contains_submit_typing, batch_needs_click_through,
    build_continuation_prompt,
    build_verification_retry_prompt, caption_scale_reply, caption_scale_str,
    capture_lightweight_checkpoint_for_point, capture_lightweight_checkpoint_or_cached,
    capture_screen_smart, capture_screen_smart_with_options, evaluate_post_action_verification,
    execute_approved_batch, extract_click_or_drag_point, extract_primary_pointer_point,
    extract_target_rect, is_loading_or_placeholder_window_title, is_unrequested_auto_refresh,
    merge_or_replace_active_goal, prepare_safety_for_approval, reconcile_approved_target_window,
    resolve_continuation_goal, should_preserve_agent_state_on_brain_status,
    should_run_post_action_verification, should_show_completion_fallback_caption,
    should_suppress_unnecessary_continuation, sleep_abortable_ms, take_pending_approval,
    CaptionDeltaPayload, ContinuationWaitMode, PendingApprovalEntry, PostActionCheckpoint,
    VerificationOutcome, APPROVAL_FOCUS_SETTLE_MS, APPROVAL_UI_SETTLE_MS,
    CONTINUATION_RENDER_DELAY_MS, CONTINUATION_WEB_LOAD_MAX_MS, CONTINUATION_WEB_LOAD_MIN_MS,
    CONTINUATION_WEB_LOAD_POLL_MS, MAX_CONTINUATION_STEPS, MAX_VERIFY_RETRIES,
    POST_ACTION_SETTLE_MS,
};
use skydive_brain::{
    detect_memory_command, generate_instant_ack, is_pure_caption_scale_request, BrainError,
    BrainEvent, BrainManager, CaptionScaleDirective, MemoryCommand,
};
use skydive_input::{
    foreground_elevation, inspect_foreground_protection, make_stop_event, GlobalHookHandle,
    HookSignal, InputError, SafetyController,
};
use skydive_protocol::{
    now_ms, ActionBatch, AgentState, BrainProvider, DangerConfirmationDecision,
    DangerConfirmationRequest, DesktopAction, ForegroundProtectionKind, ForegroundProtectionNotice,
    LocalIpcRequest, LocalIpcResponse, OverlayCommand, OverlayTone, PttHotkeySpec, RiskLevel,
    RuntimeSnapshot, ScreenPoint, ScreenRect, SkydiveConfig, StopReason, VoiceTriggerMode,
    WakeState,
};
use skydive_vision::{UiTreeSnapshot, VisionBackend, WindowsVisionBackend};
use skydive_voice::capture::CaptureConfig;
use skydive_voice::{
    match_fast_command_phrase, AudioCue, VoiceConfig, VoiceEngine, VoiceEvent,
    WakeConversationTracker, WakeDecision,
};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State};
use tracing::{debug, info, warn};

const TRAY_ICON_ID: &str = "skydive-tray";

const EVT_OVERLAY_CMD: &str = "skydive://overlay-cmd";
const EVT_STATE_UPDATED: &str = "skydive://state-updated";
const EVT_EMERGENCY_STOP: &str = "skydive://emergency-stop";
const EVT_OPEN_SETTINGS: &str = "skydive://open-settings";
const EVT_VOICE_LEVEL: &str = "skydive://voice-level";
const EVT_CAPTION_DELTA: &str = "skydive://caption-delta";
const EVT_CAPTION_SCALE: &str = "skydive://caption-scale";
const EVT_SPEAKING_STATE: &str = "skydive://speaking-state";

const INITIAL_W: f64 = 112.0;
const INITIAL_H: f64 = 100.0;
const AI_CURSOR_MIN_INTERVAL: Duration = Duration::from_millis(16);

const SILENT_MIC_HINT: &str = "没有检测到声音，请检查麦克风是否静音";
const NO_MIC_DEVICE_HINT: &str = "未检测到可用麦克风，请检查系统声音设置";
const DEEPSEEK_ASR_WARMING_HINT: &str = "本地语音模型正在准备中，请稍候片刻，或先点光球打字对话。";
const UNCLEAR_SPEECH_HINT: &str = "没听清，再说一遍？";
const SILENT_CAPTURE_MIN_HINT_MS: u32 = 220;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SilentCaptureOutcome {
    /// Deliberate press (`duration_ms >= 220`) produced no audible signal: show mic hint.
    ShowHint(&'static str),
    /// Accidental brief key tap (`duration_ms < 220`): quietly clear transient captions.
    ClearTransient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmptyTranscriptDecision {
    /// Forward raw audible WAV to Antigravity ACP ONLY while local SenseVoice ASR is not loaded yet.
    ForwardAudibleWavToBrain,
    /// Do NOT call the brain: settle to Idle and display a clear Chinese user hint.
    ShowHint(&'static str),
    /// Do NOT call the brain: settle to Idle and quietly clear transient `"…"` / `"正在聆听..."`.
    ClearTransientSilently,
}

fn silent_mic_hint_for_device(has_active_input_device: bool) -> &'static str {
    if has_active_input_device {
        SILENT_MIC_HINT
    } else {
        NO_MIC_DEVICE_HINT
    }
}

fn decide_silent_capture_outcome(
    duration_ms: u32,
    has_active_input_device: bool,
) -> SilentCaptureOutcome {
    if duration_ms >= SILENT_CAPTURE_MIN_HINT_MS {
        SilentCaptureOutcome::ShowHint(silent_mic_hint_for_device(has_active_input_device))
    } else {
        SilentCaptureOutcome::ClearTransient
    }
}

/// Applies a `VoiceEvent::SilentCapture` outcome to `agent_state` and `subtitle`.
/// Returns `Some(caption)` when a caption delta should be emitted to the capsule UI.
fn apply_silent_capture_state(
    agent_state: &mut AgentState,
    subtitle: &mut String,
    outcome: SilentCaptureOutcome,
) -> Option<String> {
    if matches!(*agent_state, AgentState::Listening | AgentState::Thinking) {
        *agent_state = AgentState::Idle;
    }
    if *agent_state != AgentState::Idle {
        return None;
    }
    match outcome {
        SilentCaptureOutcome::ShowHint(hint) => {
            *subtitle = hint.to_string();
            Some(hint.to_string())
        }
        SilentCaptureOutcome::ClearTransient => {
            if matches!(subtitle.as_str(), "正在聆听..." | "…") {
                subtitle.clear();
                Some(String::new())
            } else {
                None
            }
        }
    }
}

/// Strict guard deciding whether an empty SenseVoice transcript may fall back to sending raw WAV
/// bytes to the brain.
///
/// Forwarding raw WAV is ONLY permitted when:
/// `provider == BrainProvider::AntigravityAcp && !asr_loaded && has_audible`.
/// Silent recordings and post-ASR empty transcripts NEVER trigger a brain/screenshot call.
fn decide_empty_transcript_fallback(
    provider: BrainProvider,
    asr_loaded: bool,
    hands_free_active: bool,
    has_audible: bool,
    has_active_input_device: bool,
) -> EmptyTranscriptDecision {
    if provider == BrainProvider::AntigravityAcp && !asr_loaded && has_audible {
        return EmptyTranscriptDecision::ForwardAudibleWavToBrain;
    }

    if !has_audible && !hands_free_active {
        EmptyTranscriptDecision::ShowHint(silent_mic_hint_for_device(has_active_input_device))
    } else if provider == BrainProvider::DeepSeek && !asr_loaded {
        EmptyTranscriptDecision::ShowHint(DEEPSEEK_ASR_WARMING_HINT)
    } else if !hands_free_active && asr_loaded {
        EmptyTranscriptDecision::ShowHint(UNCLEAR_SPEECH_HINT)
    } else {
        EmptyTranscriptDecision::ClearTransientSilently
    }
}

/// Throttles high-frequency `OverlayCommand::AiCursor` glide/draw updates to ~60Hz (`>= 16ms`)
/// while always emitting clicking/visibility state transitions (`clicking` edge or `visible == false`)
/// immediately so click ripples and cursor hide never lag.
struct AiCursorThrottler {
    last_emit: Option<Instant>,
    last_clicking: bool,
    last_visible: bool,
}

impl AiCursorThrottler {
    fn new() -> Self {
        Self {
            last_emit: None,
            last_clicking: false,
            last_visible: false,
        }
    }

    fn should_emit_at(&mut self, visible: bool, clicking: bool, now: Instant) -> bool {
        let state_transition =
            !visible || clicking != self.last_clicking || visible != self.last_visible;
        let interval_elapsed = self
            .last_emit
            .is_none_or(|prev| now.saturating_duration_since(prev) >= AI_CURSOR_MIN_INTERVAL);
        if state_transition || interval_elapsed {
            self.last_emit = Some(now);
            self.last_clicking = clicking;
            self.last_visible = visible;
            true
        } else {
            false
        }
    }

    fn should_emit(&mut self, visible: bool, clicking: bool) -> bool {
        self.should_emit_at(visible, clicking, Instant::now())
    }
}

/// Returns `true` when `schedule_continuation_turn` can safely skip the 140ms render settle
/// delay (e.g. post-action verification already settled, `LaunchApp` focused an already-running
/// window in ~5ms, or a `FocusWindow`-only batch ran without cold-launching a new app/URL).
fn should_skip_continuation_delay(
    batch: &ActionBatch,
    post_verified_settled: bool,
    last_launch_already_running: bool,
) -> bool {
    let has_launch_app = batch
        .actions
        .iter()
        .any(|a| matches!(a, DesktopAction::LaunchApp { .. }));
    let has_open_url = batch
        .actions
        .iter()
        .any(|a| matches!(a, DesktopAction::OpenUrl { .. }));
    let launch_already_running = has_launch_app && last_launch_already_running;
    let launched_new_app = (has_launch_app && !launch_already_running) || has_open_url;
    let focus_window_only = batch
        .actions
        .iter()
        .any(|a| matches!(a, DesktopAction::FocusWindow { .. }))
        && batch.actions.iter().all(|a| {
            matches!(
                a,
                DesktopAction::FocusWindow { .. }
                    | DesktopAction::Annotate { .. }
                    | DesktopAction::Wait { .. }
            )
        });
    !launched_new_app && (post_verified_settled || launch_already_running || focus_window_only)
}

/// Classifies how long `schedule_continuation_turn` should wait before taking the next screenshot:
/// - `WebOrColdLaunch` after `OpenUrl` or cold `LaunchApp` (smart title-poll up to 1600ms),
/// - `AlreadySettled` when verification already settled or window focus was instant,
/// - `Standard` (140ms) for normal in-app steps.
fn classify_continuation_wait(
    batch: &ActionBatch,
    post_verified_settled: bool,
    last_launch_already_running: bool,
) -> ContinuationWaitMode {
    let has_launch_app = batch
        .actions
        .iter()
        .any(|a| matches!(a, DesktopAction::LaunchApp { .. }));
    let has_open_url = batch
        .actions
        .iter()
        .any(|a| matches!(a, DesktopAction::OpenUrl { .. }));
    let cold_launch_or_url = (has_launch_app && !last_launch_already_running) || has_open_url;
    if cold_launch_or_url {
        ContinuationWaitMode::WebOrColdLaunch
    } else if should_skip_continuation_delay(
        batch,
        post_verified_settled,
        last_launch_already_running,
    ) {
        ContinuationWaitMode::AlreadySettled
    } else {
        ContinuationWaitMode::Standard
    }
}

enum StreamStep {
    Action {
        batch: ActionBatch,
    },
    End {
        intent: String,
        continue_after: bool,
    },
}

struct ActiveStreamQueue {
    batch_id: String,
    turn_gen: u64,
    tx: Option<std::sync::mpsc::Sender<StreamStep>>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Copy)]
struct BatchRunOpts {
    already_approved: bool,
    preserve_subtitle: bool,
    skip_verify: bool,
    turn_gen: u64,
    step_count: u8,
}

struct AppState {
    config: Mutex<SkydiveConfig>,
    agent_state: Mutex<AgentState>,
    subtitle: Mutex<String>,
    pending_approval: Mutex<Option<PendingApprovalEntry>>,
    active_stream: Mutex<Option<ActiveStreamQueue>>,
    active_goal: Mutex<Option<String>>,
    active_goal_updated_ms: AtomicU64,
    last_model_reply: Mutex<Option<String>>,
    turn_generation: AtomicU64,
    active_brain_turn_gen: AtomicU64,
    speech_session_id: AtomicU64,
    continuation_step: AtomicU8,
    verify_retry_count: AtomicU8,
    ipc_port: Mutex<u16>,
    hook_active: Mutex<bool>,
    safety: SafetyController,
    vision: Arc<WindowsVisionBackend>,
    voice: VoiceEngine,
    brain: BrainManager,
    hook_guard: Mutex<Option<GlobalHookHandle>>,
    wake_tracker: Arc<Mutex<WakeConversationTracker>>,
    asr_engine: Mutex<String>,
    foreground_protection: Mutex<Option<ForegroundProtectionNotice>>,
    dismissed_protection: Mutex<Option<(ForegroundProtectionKind, String)>>,
    tray_mute_item: Mutex<Option<MenuItem<tauri::Wry>>>,
}

impl AppState {
    fn snapshot(&self) -> RuntimeSnapshot {
        let cfg = self.config.lock().unwrap().clone();
        let state = *self.agent_state.lock().unwrap();
        let subtitle = self.subtitle.lock().unwrap().clone();
        let pending_confirmation = self
            .pending_approval
            .lock()
            .unwrap()
            .as_ref()
            .map(|entry| entry.request.clone());
        let ipc_port = *self.ipc_port.lock().unwrap();
        let hook_active = *self.hook_active.lock().unwrap();
        let elevation = foreground_elevation();
        let hands_free_active = cfg.voice_trigger == VoiceTriggerMode::HandsFreeVad;
        let mic_muted = hands_free_active && self.voice.is_muted();
        let (wake_state, wake_window_remaining_secs) = self
            .wake_tracker
            .lock()
            .unwrap()
            .current_state(hands_free_active, Instant::now());
        let foreground_protection = self.foreground_protection.lock().unwrap().clone();
        let asr_engine = self.asr_engine.lock().unwrap().clone();
        let active_input_device = self.voice.active_input_device_name();

        RuntimeSnapshot {
            state,
            mode: cfg.mode,
            brain_provider: cfg.brain_provider,
            subtitle,
            capture_protected: cfg.capture_protected,
            emergency_armed: self.safety.is_armed(),
            hook_active,
            elevation,
            pending_confirmation,
            ipc_port,
            mic_muted,
            wake_state,
            wake_window_remaining_secs,
            foreground_protection,
            asr_engine,
            active_input_device,
        }
    }
}

fn current_active_brain_turn(state: &AppState) -> Option<u64> {
    if state.safety.is_aborted() {
        return None;
    }
    let active = state.active_brain_turn_gen.load(Ordering::Acquire);
    let latest = state.turn_generation.load(Ordering::Acquire);
    if active != 0 && active == latest {
        Some(active)
    } else {
        None
    }
}

/// Immediately invalidates and closes any in-flight incremental streaming action queue.
/// Returns `true` if a live streaming queue was active and cancelled.
fn cancel_active_stream(state: &AppState) -> bool {
    if let Some(mut q) = state.active_stream.lock().unwrap().take() {
        q.cancelled.store(true, Ordering::SeqCst);
        drop(q.tx.take());
        true
    } else {
        false
    }
}

/// Immediately invalidates any previous in-flight brain turn or multi-step continuation so a
/// late `Status(Idle)` / `FinalReply` from an earlier turn can NEVER clobber `AgentState::Listening`.
fn invalidate_active_turn_for_listening(state: &Arc<AppState>) {
    state.speech_session_id.fetch_add(1, Ordering::AcqRel);
    state.turn_generation.fetch_add(1, Ordering::AcqRel);
    state.active_brain_turn_gen.store(0, Ordering::Release);
    state.continuation_step.store(0, Ordering::Release);
    state.verify_retry_count.store(0, Ordering::Release);
    cancel_active_stream(state);
    state.brain.cancel_now();
    state.safety.reset_abort();
    state.voice.stop_speaking();
}

fn sync_asr_engine_status(app: &AppHandle, state: &AppState) -> String {
    let status = state.voice.asr_engine_status();
    let changed = {
        let mut guard = state.asr_engine.lock().unwrap();
        if *guard != status {
            *guard = status.clone();
            true
        } else {
            false
        }
    };
    if changed {
        emit_state(app, state);
    }
    status
}

fn sync_tray_for_config(app: &AppHandle, state: &AppState, cfg: &SkydiveConfig) {
    let hands_free = cfg.voice_trigger == VoiceTriggerMode::HandsFreeVad;
    let muted = hands_free && state.voice.is_muted();

    if let Some(item) = state.tray_mute_item.lock().unwrap().as_ref() {
        let label = if muted { "恢复收声" } else { "临时闭麦" };
        let _ = item.set_text(label);
        let _ = item.set_enabled(hands_free);
    }

    if let Some(tray) = app.tray_by_id(TRAY_ICON_ID) {
        let tooltip = if hands_free {
            if muted {
                "Skye 凌空 · 已临时闭麦".to_string()
            } else if cfg.wake_word_enabled {
                format!(
                    "Skye 凌空 · 喊「{}」唤醒",
                    cfg.effective_wake_word()
                )
            } else {
                "Skye 凌空 · 自由开口".to_string()
            }
        } else {
            format!(
                "Skye 凌空 · 按住 {} 说话",
                cfg.ptt_hotkey.canonical_label()
            )
        };
        let _ = tray.set_tooltip(Some(tooltip.as_str()));
    }
}

fn clear_listening_on_mute(app: &AppHandle, state: &AppState) {
    emit_voice_level(app, 0.0);
    let mut cur = state.agent_state.lock().unwrap();
    if *cur == AgentState::Listening {
        *cur = AgentState::Idle;
        let mut sub = state.subtitle.lock().unwrap();
        let cleared = if sub.as_str() == "正在聆听..." {
            sub.clear();
            true
        } else {
            false
        };
        drop(sub);
        drop(cur);
        if cleared {
            emit_caption_delta(app, "", true, true);
        }
    } else {
        drop(cur);
    }
    unpause_wake_without_reset(app, state);
}

#[inline]
fn should_finish_wake_on_status(st: AgentState) -> bool {
    matches!(
        st,
        AgentState::Idle | AgentState::Guiding | AgentState::Stopped
    )
}

/// Applies temporary mic mute commands ONLY when `trigger_mode == VoiceTriggerMode::HandsFreeVad`.
/// Outside Hands-Free mode, forces `mic_muted = false` so PTT can never accumulate hidden mute state.
fn apply_mic_mute_command(
    voice: &VoiceEngine,
    trigger_mode: VoiceTriggerMode,
    desired: Option<bool>,
) -> bool {
    if trigger_mode != VoiceTriggerMode::HandsFreeVad {
        voice.set_muted(false);
        return false;
    }
    match desired {
        Some(m) => voice.set_muted(m),
        None => voice.toggle_mute(),
    }
}

/// When the user explicitly initiates voice input (orb mic click or Push-to-Talk hotkey hold)
/// while in Hands-Free mode, automatically unmute if temp-muted and activate the wake window
/// so the explicit utterance is never silently discarded as `IgnoredStandby`.
fn prepare_explicit_listening_trigger(app: &AppHandle, state: &Arc<AppState>) {
    let cfg = state.config.lock().unwrap().clone();
    if cfg.voice_trigger == VoiceTriggerMode::HandsFreeVad {
        if state.voice.is_muted() {
            state.voice.set_muted(false);
            sync_tray_for_config(app, state, &cfg);
        }
        let mut tracker = state.wake_tracker.lock().unwrap();
        if tracker.is_enabled() {
            tracker.activate(Instant::now());
        }
    }
}

/// Unpauses busy mode WITHOUT resetting the remaining follow-up countdown (used when an empty
/// cough/noise or cancelled silent listening session settles back to Idle).
fn unpause_wake_without_reset(app: &AppHandle, state: &AppState) {
    let cur_state = *state.agent_state.lock().unwrap();
    let still_working = matches!(
        cur_state,
        AgentState::Thinking | AgentState::Acting | AgentState::AwaitingConfirm
    );
    if !still_working && !state.voice.is_speaking() {
        let hands_free =
            state.config.lock().unwrap().voice_trigger == VoiceTriggerMode::HandsFreeVad;
        let changed = {
            let mut tracker = state.wake_tracker.lock().unwrap();
            if tracker.is_busy() {
                let before = tracker.current_state(hands_free, Instant::now());
                tracker.set_busy(false);
                let after = tracker.current_state(hands_free, Instant::now());
                before != after
            } else {
                false
            }
        };
        if changed {
            emit_state(app, state);
        }
    }
}

/// Self-heals a stuck wake-window busy pause (e.g. if a TTS `PlaybackState(false)` event was
/// dropped/lagged or raced with `AgentState::Idle`) so `连续对话中 · 15s` NEVER freezes!
fn self_heal_stuck_wake_busy(
    tracker: &mut WakeConversationTracker,
    agent_state: AgentState,
    voice_speaking: bool,
) -> bool {
    let still_working = matches!(
        agent_state,
        AgentState::Thinking
            | AgentState::Acting
            | AgentState::Listening
            | AgentState::AwaitingConfirm
    );
    if !still_working && !voice_speaking && tracker.is_busy() {
        tracker.on_assistant_reply_finished();
        true
    } else {
        false
    }
}

/// Unpauses the continuous follow-up conversation window and starts a fresh full countdown
/// ONLY once Skydive is neither working (`Thinking`/`Acting`/`AwaitingConfirm`) nor speaking.
fn maybe_finish_wake_turn(app: &AppHandle, state: &AppState) {
    let cur_state = *state.agent_state.lock().unwrap();
    let still_working = matches!(
        cur_state,
        AgentState::Thinking | AgentState::Acting | AgentState::AwaitingConfirm
    );
    if !still_working && !state.voice.is_speaking() {
        let hands_free =
            state.config.lock().unwrap().voice_trigger == VoiceTriggerMode::HandsFreeVad;
        let should_emit = {
            let mut tracker = state.wake_tracker.lock().unwrap();
            let before = tracker.current_state(hands_free, Instant::now());
            tracker.on_assistant_reply_finished();
            let after = tracker.current_state(hands_free, Instant::now());
            before != after || after.0 == WakeState::Active
        };
        if should_emit {
            emit_state(app, state);
        }
    }
}

fn surface_blocked_protection_notice(
    app: &AppHandle,
    state: &AppState,
    notice: ForegroundProtectionNotice,
) {
    *state.dismissed_protection.lock().unwrap() = None;
    *state.foreground_protection.lock().unwrap() = Some(notice.clone());
    *state.agent_state.lock().unwrap() = AgentState::Idle;
    *state.subtitle.lock().unwrap() = notice.message.clone();
    emit_caption_delta(app, notice.message.clone(), true, true);
    emit_state(app, state);

    state.wake_tracker.lock().unwrap().set_busy(true);
    if let Err(e) = state.voice.speak_text(&notice.message) {
        debug!("Protected-input notice TTS skipped: {e}");
        maybe_finish_wake_turn(app, state);
    }
}

fn initial_welcome_subtitle(cfg: &SkydiveConfig) -> String {
    if cfg.voice_trigger == VoiceTriggerMode::HandsFreeVad {
        if cfg.wake_word_enabled {
            format!(
                "喊「{}」唤醒或点光球说话 · 滚轮可调字号",
                cfg.effective_wake_word()
            )
        } else {
            "直接开口或点光球说话 · 滚轮可调字号".to_string()
        }
    } else {
        format!(
            "按住 {} 或点光球说话 · 滚轮可调字号",
            cfg.ptt_hotkey.canonical_label()
        )
    }
}

fn emit_state(app: &AppHandle, state: &AppState) {
    let _ = app.emit(EVT_STATE_UPDATED, state.snapshot());
}

fn emit_overlay(app: &AppHandle, cmd: OverlayCommand) {
    let _ = app.emit_to("overlay", EVT_OVERLAY_CMD, cmd);
}

fn emit_voice_level(app: &AppHandle, level: f32) {
    let clamped = if level.is_finite() {
        level.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let _ = app.emit_to("capsule", EVT_VOICE_LEVEL, clamped);
}

fn emit_caption_delta(app: &AppHandle, text: impl Into<String>, reset: bool, done: bool) {
    let payload = CaptionDeltaPayload {
        text: text.into(),
        reset,
        done,
    };
    let _ = app.emit_to("capsule", EVT_CAPTION_DELTA, payload);
}

fn emit_caption_scale(app: &AppHandle, directive: CaptionScaleDirective) {
    let _ = app.emit_to("capsule", EVT_CAPTION_SCALE, caption_scale_str(directive));
}

fn emit_speaking_state(app: &AppHandle, playing: bool) {
    let _ = app.emit_to("capsule", EVT_SPEAKING_STATE, playing);
}

fn apply_capture_protection(app: &AppHandle, _enabled: bool) {
    // Always keep Skye's orb, captions, and guidance overlay visible to screen recorders
    // (WDA_NONE) so recording and normal screen capture work cleanly with zero interference.
    if let Some(w) = app.get_webview_window("overlay") {
        let _ = w.set_content_protected(false);
    }
    if let Some(w) = app.get_webview_window("capsule") {
        let _ = w.set_content_protected(false);
    }
}

fn stage_danger_confirmation(
    app: &AppHandle,
    state: &Arc<AppState>,
    batch: ActionBatch,
    matched_rule: String,
    opts: BatchRunOpts,
) {
    let target_rect = extract_target_rect(&batch);
    let captured_external = win_overlay::capture_external_foreground_window();
    let (target_hwnd, target_title) = match captured_external {
        Some((hwnd, title)) => (
            Some(hwnd),
            (!title.trim().is_empty()).then_some(title),
        ),
        None => (None, None),
    };
    let req = DangerConfirmationRequest {
        request_id: uuid::Uuid::new_v4().to_string(),
        summary: batch.intent.clone(),
        matched_rule,
        target_rect,
        timestamp_ms: now_ms(),
    };

    state.safety.set_ai_acting(false);
    state.safety.set_awaiting_confirm(true);
    *state.pending_approval.lock().unwrap() = Some(PendingApprovalEntry {
        request: req,
        batch,
        target_hwnd,
        target_title,
        turn_gen: opts.turn_gen,
        step_count: opts.step_count,
    });
    *state.agent_state.lock().unwrap() = AgentState::AwaitingConfirm;
    *state.subtitle.lock().unwrap() = "检测到敏感操作，请确认后继续".into();
    emit_caption_delta(app, "检测到敏感操作，请确认后继续", true, true);

    if let Some(rect) = target_rect {
        emit_overlay(
            app,
            OverlayCommand::HighlightBox {
                id: "danger-confirm-box".into(),
                rect,
                label: Some("待确认".into()),
                tone: OverlayTone::Danger,
                duration_ms: None,
            },
        );
    }
    emit_state(app, state);
}

fn set_active_goal(state: &AppState, goal: String) {
    *state.active_goal.lock().unwrap() = Some(goal);
    state
        .active_goal_updated_ms
        .store(now_ms(), Ordering::Release);
}

fn clear_active_goal(state: &AppState) {
    *state.active_goal.lock().unwrap() = None;
    state.active_goal_updated_ms.store(0, Ordering::Release);
}

fn update_active_goal_for_user_turn(state: &AppState, new_text: &str) -> String {
    let now = now_ms();
    let prev_updated = state.active_goal_updated_ms.load(Ordering::Acquire);
    let mut guard = state.active_goal.lock().unwrap();
    let merged = merge_or_replace_active_goal(guard.as_deref(), prev_updated, now, new_text);
    *guard = (!merged.is_empty()).then_some(merged.clone());
    state.active_goal_updated_ms.store(now, Ordering::Release);
    merged
}

fn format_verify_outcome_for_log(outcome: &VerificationOutcome) -> String {
    match outcome {
        VerificationOutcome::Succeeded => "succeeded".to_string(),
        VerificationOutcome::NoVisibleChange => "no_visible_change".to_string(),
        VerificationOutcome::ObstructedByPopup { popup_title } => {
            format!("obstructed_by_popup:{popup_title}")
        }
    }
}

fn schedule_continuation_turn(
    app: AppHandle,
    state: Arc<AppState>,
    fallback_intent: String,
    turn_gen: u64,
    next_step: u8,
    wait_mode: ContinuationWaitMode,
) {
    state.continuation_step.store(next_step, Ordering::Release);
    state.wake_tracker.lock().unwrap().set_busy(true);
    *state.agent_state.lock().unwrap() = AgentState::Thinking;
    emit_state(&app, &state);

    tauri::async_runtime::spawn(async move {
        let wait_started = Instant::now();
        match wait_mode {
            ContinuationWaitMode::AlreadySettled => {}
            ContinuationWaitMode::Standard => {
                let slices = (CONTINUATION_RENDER_DELAY_MS / 15).max(1);
                for _ in 0..slices {
                    if state.safety.is_aborted()
                        || state.turn_generation.load(Ordering::Acquire) != turn_gen
                    {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            }
            ContinuationWaitMode::WebOrColdLaunch => {
                // Minimum settle before polling so Edge/Chrome starts navigating past blank tab.
                let min_slices = CONTINUATION_WEB_LOAD_MIN_MS.div_ceil(15).max(1);
                for _ in 0..min_slices {
                    if state.safety.is_aborted()
                        || state.turn_generation.load(Ordering::Acquire) != turn_gen
                    {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }

                // Poll foreground window title every 60ms until page title is ready or 1600ms cap.
                let poll_slices = CONTINUATION_WEB_LOAD_POLL_MS.div_ceil(15).max(1);
                while wait_started.elapsed() < Duration::from_millis(CONTINUATION_WEB_LOAD_MAX_MS) {
                    if state.safety.is_aborted()
                        || state.turn_generation.load(Ordering::Acquire) != turn_gen
                    {
                        return;
                    }
                    let fg_title = skydive_vision::display::foreground_window_meta().title;
                    if !is_loading_or_placeholder_window_title(&fg_title) {
                        break;
                    }
                    for _ in 0..poll_slices {
                        if state.safety.is_aborted()
                            || state.turn_generation.load(Ordering::Acquire) != turn_gen
                            || wait_started.elapsed()
                                >= Duration::from_millis(CONTINUATION_WEB_LOAD_MAX_MS)
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(15)).await;
                    }
                }
            }
        }
        let waited_ms = wait_started.elapsed().as_millis() as u64;

        if state.safety.is_aborted() || state.turn_generation.load(Ordering::Acquire) != turn_gen {
            return;
        }

        // Always capture a fresh SoM snapshot (with image) so the brain clearly sees the new window.
        let vision = Arc::clone(&state.vision);
        let screen_opt = tokio::task::spawn_blocking(move || match vision.capture_snapshot(true) {
            Ok(frame) => Some(frame),
            Err(e) => {
                warn!("Continuation SoM capture failed ({e}); falling back to UIA-only snapshot");
                vision.capture_snapshot(false).ok()
            }
        })
        .await
        .ok()
        .flatten();

        if state.safety.is_aborted() || state.turn_generation.load(Ordering::Acquire) != turn_gen {
            return;
        }

        let saved_goal = state.active_goal.lock().unwrap().clone();
        let latest_reply = state.last_model_reply.lock().unwrap().clone();
        let goal = resolve_continuation_goal(
            saved_goal.as_deref(),
            &fallback_intent,
            latest_reply.as_deref(),
        );
        // Retain the resolved concrete goal across subsequent continuation steps.
        set_active_goal(&state, goal.clone());
        let follow_up = build_continuation_prompt(&goal);
        info!(
            step = next_step,
            max_steps = MAX_CONTINUATION_STEPS,
            wait_mode = ?wait_mode,
            waited_ms,
            goal = %goal,
            "Dispatching multi-step autonomous continuation turn"
        );

        let mut log_entry = ActionLogEntry::new(ActionLogEvent::Continuation)
            .with_turn_gen(turn_gen)
            .with_action_summary(goal.clone())
            .with_outcome(format!("step={next_step}, wait={wait_mode:?}({waited_ms}ms)"));
        if let Some(ref frame) = screen_opt {
            log_entry = log_entry
                .with_foreground_title(frame.foreground_title.clone())
                .with_uia_count(frame.elements.len())
                .with_image_attached(frame.image_base64.is_some());
        } else {
            log_entry = log_entry
                .with_foreground_title(foreground_elevation().foreground_title)
                .with_image_attached(false);
        }
        action_log::record(log_entry);

        state
            .active_brain_turn_gen
            .store(turn_gen, Ordering::Release);
        if let Err(e) = state.brain.submit_text(follow_up, screen_opt).await {
            if !state.safety.is_aborted()
                && state.turn_generation.load(Ordering::Acquire) == turn_gen
            {
                let msg = e.friendly_zh_message();
                warn!("Continuation turn failed ({e}): {msg}");
                *state.agent_state.lock().unwrap() = AgentState::Idle;
                *state.subtitle.lock().unwrap() = msg.clone();
                emit_caption_delta(&app, msg, true, true);
                emit_state(&app, &state);
                maybe_finish_wake_turn(&app, &state);
            }
        }
    });
}

fn schedule_verification_retry_turn(
    app: AppHandle,
    state: Arc<AppState>,
    batch_intent: String,
    outcome: VerificationOutcome,
    continue_after: bool,
    turn_gen: u64,
    step_count: u8,
) {
    let next_step = if continue_after {
        step_count.saturating_add(1)
    } else {
        step_count
    };
    state.continuation_step.store(next_step, Ordering::Release);
    state.wake_tracker.lock().unwrap().set_busy(true);
    *state.agent_state.lock().unwrap() = AgentState::Thinking;
    emit_state(&app, &state);

    tauri::async_runtime::spawn(async move {
        if state.safety.is_aborted() || state.turn_generation.load(Ordering::Acquire) != turn_gen {
            return;
        }

        let (provider, allow_image_capture) = {
            let cfg = state.config.lock().unwrap();
            let allow_img = cfg.brain_provider != BrainProvider::DeepSeek
                || skydive_brain::should_attempt_deepseek_vision(
                    &cfg.deepseek_model,
                    cfg.deepseek_vision_mode,
                    false,
                );
            (cfg.brain_provider, allow_img)
        };
        let vision = Arc::clone(&state.vision);
        // Pass `prompt_hint = None` so vision-capable brains get a fresh SoM screenshot,
        // while text-only DeepSeek models skip JPEG capture cleanly.
        let screen_opt = tokio::task::spawn_blocking(move || {
            capture_screen_smart_with_options(&vision, None, provider, None, allow_image_capture)
        })
        .await
        .ok()
        .flatten();

        if state.safety.is_aborted() || state.turn_generation.load(Ordering::Acquire) != turn_gen {
            return;
        }

        let saved_goal = state.active_goal.lock().unwrap().clone();
        let latest_reply = state.last_model_reply.lock().unwrap().clone();
        let goal = resolve_continuation_goal(
            saved_goal.as_deref(),
            &batch_intent,
            latest_reply.as_deref(),
        );
        set_active_goal(&state, goal.clone());

        let retry_prompt =
            build_verification_retry_prompt(&goal, &batch_intent, &outcome, continue_after);
        let retry_num = state.verify_retry_count.load(Ordering::Acquire);
        info!(
            retry = retry_num,
            max_retries = MAX_VERIFY_RETRIES,
            continue_after,
            outcome = ?outcome,
            goal = %goal,
            "Dispatching bounded post-action visual verification retry turn"
        );

        state
            .active_brain_turn_gen
            .store(turn_gen, Ordering::Release);
        if let Err(e) = state.brain.submit_text(retry_prompt, screen_opt).await {
            if !state.safety.is_aborted()
                && state.turn_generation.load(Ordering::Acquire) == turn_gen
            {
                let msg = e.friendly_zh_message();
                warn!("Verification retry turn failed ({e}): {msg}");
                *state.agent_state.lock().unwrap() = AgentState::Idle;
                *state.subtitle.lock().unwrap() = msg.clone();
                emit_caption_delta(&app, msg, true, true);
                emit_state(&app, &state);
                maybe_finish_wake_turn(&app, &state);
            }
        }
    });
}

fn handle_batch_input_error(
    app: &AppHandle,
    state: &Arc<AppState>,
    batch: ActionBatch,
    err: InputError,
    opts: BatchRunOpts,
) -> String {
    let fg_title = foreground_elevation().foreground_title;
    let err_summary = summarize_actions(&batch.actions);
    action_log::record(
        ActionLogEntry::new(ActionLogEvent::ActionError)
            .with_turn_gen(opts.turn_gen)
            .with_batch_id(batch.batch_id.clone())
            .with_foreground_title(fg_title)
            .with_action_summary(if err_summary.is_empty() {
                batch.intent.clone()
            } else {
                err_summary
            })
            .with_outcome(err.to_string()),
    );
    match err {
        InputError::Aborted(msg) => {
            *state.agent_state.lock().unwrap() = AgentState::Stopped;
            *state.subtitle.lock().unwrap() = "已 1ms 急停并交还控制权".into();
            emit_caption_delta(app, "已 1ms 急停并交还控制权", true, true);
            emit_state(app, state);
            maybe_finish_wake_turn(app, state);
            msg
        }
        InputError::NeedsConfirmation(reason) => {
            stage_danger_confirmation(app, state, batch, "tier1:needs_confirmation".into(), opts);
            reason
        }
        InputError::ProtectedInput(reason) => {
            // Item #6 Short-Circuit: NEVER retry protected security/bank/game input!
            let clean_reason = reason
                .trim_start_matches("[PROTECTED_INPUT]")
                .trim()
                .to_string();
            let notice = match inspect_foreground_protection() {
                Some(mut detected) => {
                    detected.blocked_action = true;
                    if detected.message.trim().is_empty() && !clean_reason.is_empty() {
                        detected.message = clean_reason;
                    }
                    detected
                }
                None => ForegroundProtectionNotice {
                    kind: ForegroundProtectionKind::ProtectedSecurityControl,
                    window_title: foreground_elevation().foreground_title,
                    message: if clean_reason.is_empty() {
                        "当前窗口受系统安全限制，无法自动操作，请手动完成".to_string()
                    } else {
                        clean_reason
                    },
                    blocked_action: true,
                },
            };
            surface_blocked_protection_notice(app, state, notice);
            reason
        }
        InputError::ElevationRequired(title) => {
            let notice = ForegroundProtectionNotice {
                kind: ForegroundProtectionKind::ElevatedWindow,
                window_title: title.clone(),
                message: format!(
                    "当前窗口「{title}」为管理员或系统保护权限，普通模式无法代点，请点提权重启或手动操作"
                ),
                blocked_action: true,
            };
            surface_blocked_protection_notice(app, state, notice);
            format!("foreground window '{title}' requires elevation")
        }
        InputError::FocusChanged { expected, actual } => {
            *state.agent_state.lock().unwrap() = AgentState::Stopped;
            let msg = format!("窗口焦点已切换到「{actual}」，已自动停手保护");
            *state.subtitle.lock().unwrap() = msg.clone();
            emit_caption_delta(app, msg, true, true);
            emit_state(app, state);
            maybe_finish_wake_turn(app, state);
            format!("focus changed from '{expected}' to '{actual}'")
        }
        other => {
            *state.agent_state.lock().unwrap() = AgentState::Idle;
            let msg = format!("操作中断：{other}");
            *state.subtitle.lock().unwrap() = msg.clone();
            emit_caption_delta(app, msg, true, true);
            emit_state(app, state);
            maybe_finish_wake_turn(app, state);
            other.to_string()
        }
    }
}

/// Spawns a dedicated FIFO background worker thread for incremental streaming actions
/// (`BrainEvent::StreamedAction` + `BrainEvent::StreamedBatchEnd`), preserving sequential
/// execution, 1ms emergency-stop checks, recording-safe capsule click-through, 60Hz throttled
/// `AiCursor`, post-action visual verification, and smart continuation waits.
fn spawn_stream_action_worker(
    app: AppHandle,
    state: Arc<AppState>,
    batch_id: String,
    turn_gen: u64,
    step_count: u8,
    cancelled: Arc<AtomicBool>,
    rx: std::sync::mpsc::Receiver<StreamStep>,
) {
    std::thread::spawn(move || {
        let mut cursor_throttler = AiCursorThrottler::new();
        let mut cleared_target_title = false;
        let mut had_cold_launch_or_url = false;
        let mut had_launch_already_running = false;
        let mut had_focus_window = false;
        let mut had_other_ui_action = false;
        let mut finished_or_errored = false;

        // Recording-safe click-through guard: activated lazily on the first pointer/keyboard
        // action and guaranteed to restore clickability on Drop (End, error, abort, or panic).
        let mut click_through_guard: Option<win_overlay::CapsuleClickThroughGuard> = None;

        // Lightweight pre/post visual verification state across streamed multi-action batches.
        let mut pre_checkpoint: Option<PostActionCheckpoint> = None;
        let mut verify_point: Option<ScreenPoint> = None;
        let mut ran_interactive_action = false;
        let mut collected_actions: Vec<DesktopAction> = Vec::new();
        let mut first_target_window_title: Option<String> = None;

        while let Ok(step) = rx.recv() {
            if cancelled.load(Ordering::Acquire)
                || state.safety.is_aborted()
                || state.turn_generation.load(Ordering::Acquire) != turn_gen
            {
                break;
            }

            match step {
                StreamStep::Action { mut batch } => {
                    if first_target_window_title.is_none() {
                        first_target_window_title = batch.target_window_title.clone();
                    }
                    if cleared_target_title {
                        batch.target_window_title = None;
                    }
                    let is_launch_app = batch
                        .actions
                        .iter()
                        .any(|a| matches!(a, DesktopAction::LaunchApp { .. }));
                    let is_open_url = batch
                        .actions
                        .iter()
                        .any(|a| matches!(a, DesktopAction::OpenUrl { .. }));
                    let is_focus_window = batch
                        .actions
                        .iter()
                        .any(|a| matches!(a, DesktopAction::FocusWindow { .. }));
                    let is_other_ui = batch.actions.iter().any(|a| {
                        !matches!(
                            a,
                            DesktopAction::LaunchApp { .. }
                                | DesktopAction::OpenUrl { .. }
                                | DesktopAction::FocusWindow { .. }
                                | DesktopAction::Annotate { .. }
                                | DesktopAction::Wait { .. }
                        )
                    });
                    let is_verifiable_action =
                        batch.actions.iter().any(action_is_stream_verifiable);
                    if verify_point.is_none() {
                        verify_point = extract_click_or_drag_point(&batch);
                    }
                    if pre_checkpoint.is_none() && is_verifiable_action && turn_gen > 0 {
                        pre_checkpoint = capture_lightweight_checkpoint_or_cached(
                            &state.vision,
                            1200,
                            verify_point,
                        );
                    }

                    if click_through_guard.is_none() && batch_needs_click_through(&batch) {
                        click_through_guard =
                            Some(win_overlay::CapsuleClickThroughGuard::for_app(&app));
                    }

                    let action_summary = summarize_actions(&batch.actions);
                    let app_cursor = app.clone();
                    let app_overlay = app.clone();
                    let res = skydive_input::execute_batch(
                        &batch,
                        &state.safety,
                        |x, y, clicking| {
                            if cursor_throttler.should_emit(true, clicking) {
                                emit_overlay(
                                    &app_cursor,
                                    OverlayCommand::AiCursor {
                                        x,
                                        y,
                                        visible: true,
                                        clicking,
                                        label: None,
                                    },
                                );
                            }
                        },
                        |cmd| emit_overlay(&app_overlay, cmd),
                    );

                    match res {
                        Ok(()) => {
                            action_log::record(
                                ActionLogEntry::new(ActionLogEvent::ActionExec)
                                    .with_turn_gen(turn_gen)
                                    .with_batch_id(batch.batch_id.clone())
                                    .with_foreground_title(foreground_elevation().foreground_title)
                                    .with_action_summary(action_summary)
                                    .with_outcome("ok"),
                            );
                            if is_verifiable_action {
                                ran_interactive_action = true;
                            }
                            collected_actions.extend(batch.actions);

                            if is_launch_app {
                                cleared_target_title = true;
                                if skydive_input::last_launch_was_already_running() {
                                    had_launch_already_running = true;
                                } else {
                                    had_cold_launch_or_url = true;
                                }
                            } else if is_open_url {
                                cleared_target_title = true;
                                had_cold_launch_or_url = true;
                            } else if is_focus_window {
                                cleared_target_title = true;
                                had_focus_window = true;
                            } else if is_other_ui {
                                had_other_ui_action = true;
                            }
                        }
                        Err(err) => {
                            drop(click_through_guard.take());
                            finished_or_errored = true;
                            emit_overlay(
                                &app,
                                OverlayCommand::AiCursor {
                                    x: 0.0,
                                    y: 0.0,
                                    visible: false,
                                    clicking: false,
                                    label: None,
                                },
                            );
                            if !cancelled.load(Ordering::Acquire)
                                && state.turn_generation.load(Ordering::Acquire) == turn_gen
                            {
                                cancelled.store(true, Ordering::SeqCst);
                                let _ = handle_batch_input_error(
                                    &app,
                                    &state,
                                    batch,
                                    err,
                                    BatchRunOpts {
                                        already_approved: false,
                                        preserve_subtitle: true,
                                        skip_verify: true,
                                        turn_gen,
                                        step_count,
                                    },
                                );
                            }
                            break;
                        }
                    }
                }
                StreamStep::End {
                    intent,
                    continue_after,
                } => {
                    drop(click_through_guard.take());
                    let has_pending_confirm = state.pending_approval.lock().unwrap().is_some();
                    if has_pending_confirm
                        || cancelled.load(Ordering::Acquire)
                        || state.safety.is_aborted()
                        || state.turn_generation.load(Ordering::Acquire) != turn_gen
                    {
                        break;
                    }
                    emit_overlay(
                        &app,
                        OverlayCommand::AiCursor {
                            x: 0.0,
                            y: 0.0,
                            visible: false,
                            clicking: false,
                            label: None,
                        },
                    );

                    // Post-action visual verification for streamed multi-action batches when
                    // `!continue_after`, at least one interactive Click/Drag/TypeText/Hotkey ran,
                    // and the batch did NOT already submit text via Enter (avoids double-pasting
                    // `is:unread is:unread` or double-sending chat messages on slow web responses!).
                    if !continue_after
                        && ran_interactive_action
                        && !batch_contains_submit_typing(&collected_actions)
                        && turn_gen > 0
                        && !cancelled.load(Ordering::Acquire)
                        && !state.safety.is_aborted()
                        && state.turn_generation.load(Ordering::Acquire) == turn_gen
                    {
                        if let Some(pre) = pre_checkpoint.take() {
                            let slices = (POST_ACTION_SETTLE_MS / 15).max(1);
                            let mut interrupted = false;
                            for _ in 0..slices {
                                if cancelled.load(Ordering::Acquire)
                                    || state.safety.is_aborted()
                                    || state.turn_generation.load(Ordering::Acquire) != turn_gen
                                {
                                    interrupted = true;
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(15));
                            }

                            if !interrupted
                                && !cancelled.load(Ordering::Acquire)
                                && !state.safety.is_aborted()
                                && state.turn_generation.load(Ordering::Acquire) == turn_gen
                                && state.pending_approval.lock().unwrap().is_none()
                            {
                                if let Some(post) = capture_lightweight_checkpoint_for_point(
                                    &state.vision,
                                    verify_point,
                                ) {
                                    let summary_batch = ActionBatch {
                                        batch_id: batch_id.clone(),
                                        intent: intent.clone(),
                                        target_window_title: first_target_window_title.clone(),
                                        actions: std::mem::take(&mut collected_actions),
                                        risk_hint: RiskLevel::Safe,
                                        continue_after: false,
                                    };
                                    let outcome = evaluate_post_action_verification(
                                        &pre,
                                        &post,
                                        &summary_batch,
                                    );
                                    action_log::record(
                                        ActionLogEntry::new(ActionLogEvent::VerifyResult)
                                            .with_turn_gen(turn_gen)
                                            .with_batch_id(batch_id.clone())
                                            .with_foreground_title(post.foreground_title.clone())
                                            .with_action_summary(intent.clone())
                                            .with_outcome(format_verify_outcome_for_log(&outcome)),
                                    );
                                    match outcome {
                                        VerificationOutcome::Succeeded => {}
                                        VerificationOutcome::NoVisibleChange
                                        | VerificationOutcome::ObstructedByPopup { .. } => {
                                            let retries =
                                                state.verify_retry_count.load(Ordering::Acquire);
                                            if retries < MAX_VERIFY_RETRIES
                                                && !cancelled.load(Ordering::Acquire)
                                                && !state.safety.is_aborted()
                                                && state.turn_generation.load(Ordering::Acquire)
                                                    == turn_gen
                                            {
                                                state
                                                    .verify_retry_count
                                                    .store(retries + 1, Ordering::Release);
                                                schedule_verification_retry_turn(
                                                    app.clone(),
                                                    Arc::clone(&state),
                                                    intent,
                                                    outcome,
                                                    false,
                                                    turn_gen,
                                                    step_count,
                                                );
                                                finished_or_errored = true;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    let active_goal_snap = state.active_goal.lock().unwrap().clone();
                    let suppress_continue = should_suppress_unnecessary_continuation(
                        &collected_actions,
                        active_goal_snap.as_deref(),
                    );
                    let can_continue = continue_after
                        && !suppress_continue
                        && step_count < MAX_CONTINUATION_STEPS
                        && !state.safety.is_aborted()
                        && turn_gen > 0
                        && state.turn_generation.load(Ordering::Acquire) == turn_gen;
                    if can_continue {
                        let wait_mode = if had_cold_launch_or_url {
                            ContinuationWaitMode::WebOrColdLaunch
                        } else if had_launch_already_running
                            || (had_focus_window && !had_other_ui_action)
                        {
                            ContinuationWaitMode::AlreadySettled
                        } else {
                            ContinuationWaitMode::Standard
                        };
                        schedule_continuation_turn(
                            app.clone(),
                            Arc::clone(&state),
                            intent,
                            turn_gen,
                            step_count + 1,
                            wait_mode,
                        );
                    } else {
                        let still_no_pending = state.pending_approval.lock().unwrap().is_none();
                        if still_no_pending
                            && !cancelled.load(Ordering::Acquire)
                            && !state.safety.is_aborted()
                            && state.turn_generation.load(Ordering::Acquire) == turn_gen
                        {
                            let last_reply = state.last_model_reply.lock().unwrap().clone();
                            let fallback_caption = {
                                let sub = state.subtitle.lock().unwrap();
                                should_show_completion_fallback_caption(
                                    last_reply.as_deref(),
                                    &sub,
                                    &intent,
                                )
                            };
                            if let Some(done_msg) = fallback_caption {
                                *state.subtitle.lock().unwrap() = done_msg.clone();
                                emit_caption_delta(&app, done_msg, true, true);
                            }

                            let mut cur = state.agent_state.lock().unwrap();
                            if *cur == AgentState::Acting {
                                *cur = AgentState::Idle;
                                drop(cur);
                                emit_state(&app, &state);
                                maybe_finish_wake_turn(&app, &state);
                            }
                        }
                    }
                    finished_or_errored = true;
                    break;
                }
            }
        }

        // Guarantee capsule click-through is restored on any exit path.
        drop(click_through_guard.take());

        // Always hide AiCursor on worker exit (idempotent).
        emit_overlay(
            &app,
            OverlayCommand::AiCursor {
                x: 0.0,
                y: 0.0,
                visible: false,
                clicking: false,
                label: None,
            },
        );

        // Clean up our slot in `active_stream` if it still belongs to this worker.
        {
            let mut slot = state.active_stream.lock().unwrap();
            if slot
                .as_ref()
                .is_some_and(|q| q.batch_id == batch_id && q.turn_gen == turn_gen)
            {
                *slot = None;
            }
        }

        // Defense-in-depth: if the stream channel closed without `End` and wasn't externally
        // cancelled/superseded, ensure the orb never stays stuck in `Acting`.
        if !finished_or_errored
            && state.pending_approval.lock().unwrap().is_none()
            && !cancelled.load(Ordering::Acquire)
            && !state.safety.is_aborted()
            && state.turn_generation.load(Ordering::Acquire) == turn_gen
        {
            let mut cur = state.agent_state.lock().unwrap();
            if *cur == AgentState::Acting {
                *cur = AgentState::Idle;
                drop(cur);
                emit_state(&app, &state);
                maybe_finish_wake_turn(&app, &state);
            }
        }
    });
}

fn execute_batch_sync(
    app: &AppHandle,
    state: &Arc<AppState>,
    batch: ActionBatch,
    opts: BatchRunOpts,
) -> Result<(), String> {
    if !opts.already_approved {
        let active_goal_snap = state.active_goal.lock().unwrap().clone();
        if is_unrequested_auto_refresh(
            &batch.intent,
            &batch.actions,
            active_goal_snap.as_deref(),
            opts.step_count,
        ) {
            info!(
                intent = %batch.intent,
                step = opts.step_count,
                "Blocked unrequested auto-refresh action while page is loading"
            );
            action_log::record(
                ActionLogEntry::new(ActionLogEvent::ActionError)
                    .with_turn_gen(opts.turn_gen)
                    .with_batch_id(batch.batch_id.clone())
                    .with_foreground_title(foreground_elevation().foreground_title)
                    .with_action_summary(summarize_actions(&batch.actions))
                    .with_outcome("blocked_unrequested_refresh"),
            );
            state.voice.stop_speaking();
            *state.agent_state.lock().unwrap() = AgentState::Idle;
            let msg = "页面正在加载，稍等片刻即可。".to_string();
            *state.subtitle.lock().unwrap() = msg.clone();
            emit_caption_delta(app, msg, true, true);
            emit_state(app, state);
            maybe_finish_wake_turn(app, state);
            return Ok(());
        }
    }

    if !opts.already_approved {
        let elev = foreground_elevation();
        let check = skydive_input::safety::evaluate_batch_risk(&batch, &elev.foreground_title);
        if check.level == RiskLevel::HighRisk {
            let reason = check.reason.clone();
            stage_danger_confirmation(app, state, batch, check.matched_rule, opts);
            return Err(reason);
        }
    }

    state.safety.reset_abort();
    state.wake_tracker.lock().unwrap().set_busy(true);
    *state.agent_state.lock().unwrap() = AgentState::Acting;
    {
        let mut sub = state.subtitle.lock().unwrap();
        if !opts.preserve_subtitle || sub.trim().is_empty() {
            *sub = format!("正在执行：{}", batch.intent);
        }
    }
    emit_state(app, state);

    // Item #2: Zero-perf-cost lightweight checkpoint ONLY for non-high-risk, non-Tier-1-approved
    // interactive GUI batches. User-approved high-risk batches (`already_approved == true`) MUST
    // NEVER auto-retry; pure MediaControl / Wait / Annotate / MoveMouse / LaunchApp-only /
    // OpenUrl-only pay 0ms!
    let needs_verify = !opts.skip_verify
        && should_run_post_action_verification(&batch, opts.already_approved, opts.turn_gen);
    let verify_point = if needs_verify {
        extract_primary_pointer_point(&batch)
    } else {
        None
    };
    let pre_checkpoint = if needs_verify {
        capture_lightweight_checkpoint_or_cached(&state.vision, 1200, verify_point)
    } else {
        None
    };

    let batch_summary = summarize_actions(&batch.actions);
    action_log::record(
        ActionLogEntry::new(ActionLogEvent::ActionBatchStart)
            .with_turn_gen(opts.turn_gen)
            .with_batch_id(batch.batch_id.clone())
            .with_foreground_title(foreground_elevation().foreground_title)
            .with_action_summary(if batch_summary.is_empty() {
                batch.intent.clone()
            } else {
                batch_summary.clone()
            })
            .with_outcome("started"),
    );

    let app_cursor = app.clone();
    let app_overlay = app.clone();
    let mut cursor_throttler = AiCursorThrottler::new();
    let res = {
        let _click_through_guard = batch_needs_click_through(&batch)
            .then(|| win_overlay::CapsuleClickThroughGuard::for_app(app));
        if opts.already_approved {
            execute_approved_batch(
                &batch,
                &state.safety,
                move |x, y, clicking| {
                    if cursor_throttler.should_emit(true, clicking) {
                        emit_overlay(
                            &app_cursor,
                            OverlayCommand::AiCursor {
                                x,
                                y,
                                visible: true,
                                clicking,
                                label: None,
                            },
                        );
                    }
                },
                move |cmd| emit_overlay(&app_overlay, cmd),
            )
        } else {
            skydive_input::execute_batch(
                &batch,
                &state.safety,
                move |x, y, clicking| {
                    if cursor_throttler.should_emit(true, clicking) {
                        emit_overlay(
                            &app_cursor,
                            OverlayCommand::AiCursor {
                                x,
                                y,
                                visible: true,
                                clicking,
                                label: None,
                            },
                        );
                    }
                },
                move |cmd| emit_overlay(&app_overlay, cmd),
            )
        }
    };

    emit_overlay(
        app,
        OverlayCommand::AiCursor {
            x: 0.0,
            y: 0.0,
            visible: false,
            clicking: false,
            label: None,
        },
    );

    match res {
        Ok(()) => {
            action_log::record(
                ActionLogEntry::new(ActionLogEvent::ActionExec)
                    .with_turn_gen(opts.turn_gen)
                    .with_batch_id(batch.batch_id.clone())
                    .with_foreground_title(foreground_elevation().foreground_title)
                    .with_action_summary(if batch_summary.is_empty() {
                        batch.intent.clone()
                    } else {
                        batch_summary
                    })
                    .with_outcome("ok"),
            );
            let mut post_verified_settled = false;
            // Item #2: Lightweight post-action visual verification (~15-20ms, zero UIA, zero JPEG).
            if needs_verify
                && !state.safety.is_aborted()
                && state.turn_generation.load(Ordering::Acquire) == opts.turn_gen
            {
                if let Some(pre) = pre_checkpoint {
                    let slices = (POST_ACTION_SETTLE_MS / 15).max(1);
                    let mut interrupted = false;
                    for _ in 0..slices {
                        if state.safety.is_aborted()
                            || state.turn_generation.load(Ordering::Acquire) != opts.turn_gen
                        {
                            interrupted = true;
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }

                    if !interrupted
                        && !state.safety.is_aborted()
                        && state.turn_generation.load(Ordering::Acquire) == opts.turn_gen
                    {
                        if let Some(post) =
                            capture_lightweight_checkpoint_for_point(&state.vision, verify_point)
                        {
                            let outcome =
                                evaluate_post_action_verification(&pre, &post, &batch);
                            action_log::record(
                                ActionLogEntry::new(ActionLogEvent::VerifyResult)
                                    .with_turn_gen(opts.turn_gen)
                                    .with_batch_id(batch.batch_id.clone())
                                    .with_foreground_title(post.foreground_title.clone())
                                    .with_action_summary(batch.intent.clone())
                                    .with_outcome(format_verify_outcome_for_log(&outcome)),
                            );
                            match outcome {
                                VerificationOutcome::Succeeded => {
                                    // ZERO extra LLM call, ZERO duplicate continuation delay!
                                    post_verified_settled = true;
                                }
                                VerificationOutcome::NoVisibleChange
                                | VerificationOutcome::ObstructedByPopup { .. } => {
                                    let retries =
                                        state.verify_retry_count.load(Ordering::Acquire);
                                    if retries < MAX_VERIFY_RETRIES
                                        && !state.safety.is_aborted()
                                        && state.turn_generation.load(Ordering::Acquire)
                                            == opts.turn_gen
                                    {
                                        state
                                            .verify_retry_count
                                            .store(retries + 1, Ordering::Release);
                                        schedule_verification_retry_turn(
                                            app.clone(),
                                            Arc::clone(state),
                                            batch.intent.clone(),
                                            outcome,
                                            batch.continue_after,
                                            opts.turn_gen,
                                            opts.step_count,
                                        );
                                        return Ok(());
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let active_goal_snap = state.active_goal.lock().unwrap().clone();
            let suppress_continue = should_suppress_unnecessary_continuation(
                &batch.actions,
                active_goal_snap.as_deref(),
            );
            let can_continue = batch.continue_after
                && !suppress_continue
                && opts.step_count < MAX_CONTINUATION_STEPS
                && !state.safety.is_aborted()
                && opts.turn_gen > 0
                && state.turn_generation.load(Ordering::Acquire) == opts.turn_gen;

            if can_continue {
                let wait_mode = classify_continuation_wait(
                    &batch,
                    post_verified_settled,
                    skydive_input::last_launch_was_already_running(),
                );
                schedule_continuation_turn(
                    app.clone(),
                    Arc::clone(state),
                    batch.intent.clone(),
                    opts.turn_gen,
                    opts.step_count + 1,
                    wait_mode,
                );
            } else {
                *state.agent_state.lock().unwrap() = AgentState::Idle;
                if !opts.preserve_subtitle {
                    let done_msg = format!("已完成：{}", batch.intent);
                    *state.subtitle.lock().unwrap() = done_msg.clone();
                    emit_caption_delta(app, done_msg, true, true);
                } else {
                    let last_reply = state.last_model_reply.lock().unwrap().clone();
                    let fallback_caption = {
                        let sub = state.subtitle.lock().unwrap();
                        should_show_completion_fallback_caption(
                            last_reply.as_deref(),
                            &sub,
                            &batch.intent,
                        )
                    };
                    if let Some(done_msg) = fallback_caption {
                        *state.subtitle.lock().unwrap() = done_msg.clone();
                        emit_caption_delta(app, done_msg, true, true);
                    }
                }
                emit_state(app, state);
                maybe_finish_wake_turn(app, state);
            }
            Ok(())
        }
        Err(err) => Err(handle_batch_input_error(app, state, batch, err, opts)),
    }
}

fn spawn_action_batch_managed(
    app: &AppHandle,
    state: &Arc<AppState>,
    batch: ActionBatch,
    opts: BatchRunOpts,
) {
    let app_cloned = app.clone();
    let st = Arc::clone(state);
    std::thread::spawn(move || {
        let _ = execute_batch_sync(&app_cloned, &st, batch, opts);
    });
}

fn spawn_action_batch(app: &AppHandle, state: &Arc<AppState>, batch: ActionBatch, approved: bool) {
    spawn_action_batch_managed(
        app,
        state,
        batch,
        BatchRunOpts {
            already_approved: approved,
            preserve_subtitle: false,
            skip_verify: false,
            turn_gen: 0,
            step_count: 0,
        },
    );
}

fn restore_target_focus_for_approved_batch(
    batch: &ActionBatch,
    saved_hwnd: Option<isize>,
    saved_title: Option<&str>,
) -> Option<String> {
    if let Some(expected_title) = batch
        .target_window_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(focused) = skydive_input::focus_window_by_title(expected_title) {
            return Some(focused);
        }
    }
    if let Some(hwnd) = saved_hwnd {
        if let Some(restored) = win_overlay::restore_foreground_window(hwnd) {
            return Some(restored);
        }
    }
    if let Some(title) = saved_title.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(focused) = skydive_input::focus_window_by_title(title) {
            return Some(focused);
        }
    }
    if win_overlay::is_foreground_own_process() {
        return win_overlay::focus_top_external_window();
    }
    None
}

fn approve_pending_confirmation(
    app: &AppHandle,
    state: &Arc<AppState>,
    expected_request_id: Option<&str>,
) {
    let Some(plan) = take_pending_approval(&state.pending_approval, expected_request_id) else {
        return;
    };

    // 1. Immediately disarm confirmation shortcuts, clear any stale emergency-stop flag from
    //    mouse movement prior to clicking `允许一次`, and keep `ai_acting = false` during the
    //    brief card-collapse & focus-restore settle window.
    prepare_safety_for_approval(&state.safety);
    emit_overlay(
        app,
        OverlayCommand::Clear {
            id: Some("danger-confirm-box".into()),
        },
    );

    if plan.batch.actions.is_empty() {
        *state.agent_state.lock().unwrap() = AgentState::Idle;
        *state.subtitle.lock().unwrap() = "已放行该操作".into();
        emit_caption_delta(app, "已放行该操作", true, true);
        emit_state(app, state);
        maybe_finish_wake_turn(app, state);
        return;
    }

    // 2. Immediately clear the confirmation card & transition UI to `Acting` BEFORE releasing
    //    control back to the Tauri IPC handler so WebView2 collapses the card right away.
    let exec_sub = format!("正在执行：{}", plan.batch.intent);
    state.wake_tracker.lock().unwrap().set_busy(true);
    *state.agent_state.lock().unwrap() = AgentState::Acting;
    *state.subtitle.lock().unwrap() = exec_sub.clone();
    emit_caption_delta(app, exec_sub, true, false);
    emit_state(app, state);

    // 3. Execute asynchronously off the Tauri UI thread (`spawn_blocking`) so the button click
    //    returns immediately and NEVER freezes WebView2.
    let app_cloned = app.clone();
    let st = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        // Brief settle (~110ms) in 15ms abort-checked slices so the confirmation card finishes
        // collapsing off target pixels and post-click mouse drift is absorbed while idle.
        let slices = APPROVAL_UI_SETTLE_MS.div_ceil(15).max(1);
        for _ in 0..slices {
            if st.safety.is_aborted() {
                let mut cur = st.agent_state.lock().unwrap();
                if *cur == AgentState::Acting || *cur == AgentState::AwaitingConfirm {
                    *cur = AgentState::Stopped;
                    drop(cur);
                    emit_state(&app_cloned, &st);
                    maybe_finish_wake_turn(&app_cloned, &st);
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        let app_exec = app_cloned.clone();
        let st_exec = Arc::clone(&st);
        let join_res = tokio::task::spawn_blocking(move || {
            let mut batch = plan.batch;
            let restored = restore_target_focus_for_approved_batch(
                &batch,
                plan.target_hwnd,
                plan.target_title.as_deref(),
            );
            if restored.is_some()
                && !sleep_abortable_ms(APPROVAL_FOCUS_SETTLE_MS, &st_exec.safety)
            {
                let mut cur = st_exec.agent_state.lock().unwrap();
                if *cur == AgentState::Acting || *cur == AgentState::AwaitingConfirm {
                    *cur = AgentState::Stopped;
                    drop(cur);
                    emit_state(&app_exec, &st_exec);
                    maybe_finish_wake_turn(&app_exec, &st_exec);
                }
                return;
            }

            if st_exec.safety.is_aborted() {
                let mut cur = st_exec.agent_state.lock().unwrap();
                if *cur == AgentState::Acting || *cur == AgentState::AwaitingConfirm {
                    *cur = AgentState::Stopped;
                    drop(cur);
                    emit_state(&app_exec, &st_exec);
                    maybe_finish_wake_turn(&app_exec, &st_exec);
                }
                return;
            }

            let live_elev = foreground_elevation();
            let live_is_own = win_overlay::is_foreground_own_process();
            reconcile_approved_target_window(
                &mut batch,
                &live_elev.foreground_title,
                live_is_own,
                restored.as_deref(),
            );

            let _ = execute_batch_sync(
                &app_exec,
                &st_exec,
                batch,
                BatchRunOpts {
                    already_approved: true,
                    preserve_subtitle: false,
                    skip_verify: true,
                    turn_gen: plan.turn_gen,
                    step_count: plan.step_count,
                },
            );
        })
        .await;

        if let Err(e) = join_res {
            warn!("Approved high-risk batch task failed unexpectedly: {e}");
            st.safety.set_ai_acting(false);
            *st.agent_state.lock().unwrap() = AgentState::Idle;
            let msg = format!("执行放行操作异常：{e}");
            *st.subtitle.lock().unwrap() = msg.clone();
            emit_caption_delta(&app_cloned, msg, true, true);
            emit_state(&app_cloned, &st);
            maybe_finish_wake_turn(&app_cloned, &st);
        } else {
            // Defense-in-depth invariant: never leave UI stuck in `Acting`/`AwaitingConfirm`
            // if execution finished without scheduling a continuation turn.
            let stuck = {
                let cur = st.agent_state.lock().unwrap();
                matches!(*cur, AgentState::Acting | AgentState::AwaitingConfirm)
            };
            if stuck && !st.safety.is_ai_acting() {
                *st.agent_state.lock().unwrap() = AgentState::Idle;
                emit_state(&app_cloned, &st);
                maybe_finish_wake_turn(&app_cloned, &st);
            }
        }
    });
}

fn reject_pending_confirmation(
    app: &AppHandle,
    state: &Arc<AppState>,
    expected_request_id: Option<&str>,
) {
    if take_pending_approval(&state.pending_approval, expected_request_id).is_none() {
        return;
    }

    state.safety.set_awaiting_confirm(false);
    state.safety.set_ai_acting(false);
    emit_overlay(
        app,
        OverlayCommand::Clear {
            id: Some("danger-confirm-box".into()),
        },
    );
    *state.agent_state.lock().unwrap() = AgentState::Stopped;
    *state.subtitle.lock().unwrap() = "已取消该敏感操作".into();
    emit_caption_delta(app, "已取消该敏感操作", true, true);
    emit_state(app, state);
    maybe_finish_wake_turn(app, state);
}

fn trigger_full_stop(app: &AppHandle, state: &Arc<AppState>, reason: StopReason) {
    state.turn_generation.fetch_add(1, Ordering::AcqRel);
    state.active_brain_turn_gen.store(0, Ordering::Release);
    state.continuation_step.store(0, Ordering::Release);
    state.verify_retry_count.store(0, Ordering::Release);
    cancel_active_stream(state);
    clear_active_goal(state);
    *state.last_model_reply.lock().unwrap() = None;
    state.safety.trigger_abort();
    state.brain.cancel_now();
    state.voice.stop_speaking();
    state.safety.set_awaiting_confirm(false);
    *state.pending_approval.lock().unwrap() = None;
    *state.agent_state.lock().unwrap() = AgentState::Stopped;
    let ev = make_stop_event(reason);
    *state.subtitle.lock().unwrap() = ev.message.clone();
    emit_caption_delta(app, ev.message.clone(), true, true);
    emit_voice_level(app, 0.0);
    emit_speaking_state(app, false);
    emit_overlay(
        app,
        OverlayCommand::EmergencyFlash {
            reason: ev.message.clone(),
        },
    );
    let _ = app.emit(EVT_EMERGENCY_STOP, ev);
    emit_state(app, state);
    maybe_finish_wake_turn(app, state);
}

fn shutdown_and_exit(app: &AppHandle, state: &Arc<AppState>) {
    let _ = state.hook_guard.lock().unwrap().take();
    state.voice.stop_capture();
    state.voice.stop_speaking();
    state.brain.cancel_now();
    let brain = state.brain.clone();
    tauri::async_runtime::block_on(async {
        let _ = tokio::time::timeout(Duration::from_millis(600), brain.shutdown()).await;
    });
    app.exit(0);
}

#[tauri::command]
fn get_runtime_snapshot(state: State<'_, Arc<AppState>>) -> RuntimeSnapshot {
    state.snapshot()
}

#[tauri::command]
fn get_config(state: State<'_, Arc<AppState>>) -> SkydiveConfig {
    state.config.lock().unwrap().clone()
}

#[tauri::command]
async fn list_input_devices() -> Vec<String> {
    tokio::task::spawn_blocking(VoiceEngine::list_input_devices)
        .await
        .unwrap_or_default()
}

#[tauri::command]
fn update_config(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mut config: SkydiveConfig,
) -> Result<RuntimeSnapshot, String> {
    config.ptt_hotkey.validate()?;
    config.ptt_hotkey = config.ptt_hotkey.normalized();
    config.wake_followup_secs = config.clamped_wake_followup_secs();
    config.wake_word = config.effective_wake_word().to_string();
    config.preferred_input_device =
        config_store::normalize_preferred_input_device(config.preferred_input_device);
    config.deepseek_base_url = config.deepseek_base_url.trim().to_string();
    config.deepseek_model = {
        let trimmed = config.deepseek_model.trim();
        if trimmed.is_empty() {
            "deepseek-flash".to_string()
        } else {
            trimmed.to_string()
        }
    };

    let prev_cfg = state.config.lock().unwrap().clone();
    if config.ptt_hotkey != prev_cfg.ptt_hotkey {
        if let Some(hook) = state.hook_guard.lock().unwrap().as_ref() {
            config.ptt_hotkey = hook.update_ptt_hotkey(config.ptt_hotkey.clone())?;
        }
    }

    config.capture_protected = false;
    let trigger = config.voice_trigger;
    let preferred_mic_changed = config.preferred_input_device != prev_cfg.preferred_input_device;
    config_store::save_config(&config)?;
    *state.config.lock().unwrap() = config.clone();
    apply_capture_protection(&app, false);

    // Sync wake-word tracker & ensure temporary mute is cleared when leaving Hands-Free mode.
    state.wake_tracker.lock().unwrap().update_config(
        config.wake_word_enabled,
        config.effective_wake_word(),
        config.clamped_wake_followup_secs(),
    );
    if trigger != VoiceTriggerMode::HandsFreeVad {
        state.voice.set_muted(false);
        state.wake_tracker.lock().unwrap().force_standby();
    }

    // Hot-update preferred microphone input device (log warning on error without blocking save;
    // VoiceEngine only reconnects if the resolved target device actually changed).
    if let Err(e) = state
        .voice
        .set_preferred_input_device(config.preferred_input_device.clone())
    {
        warn!("Voice preferred input device hot-update warning: {e}");
    }

    // Hot-update voice trigger mode while keeping the real physical mic pre-warmed
    // with the 280ms pre-roll ring buffer (zero audio leaks when PTT is idle).
    state.voice.set_trigger_mode(trigger);
    if !state.voice.is_capturing() {
        let voice_for_mic = state.voice.clone();
        let app_for_mic = app.clone();
        let state_for_mic = Arc::clone(&state);
        tauri::async_runtime::spawn(async move {
            match tokio::task::spawn_blocking(move || voice_for_mic.start_capture()).await {
                Ok(Ok(())) => emit_state(&app_for_mic, &state_for_mic),
                Ok(Err(e)) => warn!("Could not keep mic capture warm: {e}"),
                Err(e) => warn!("Mic capture pre-warm task failed: {e}"),
            }
        });
    } else if preferred_mic_changed {
        let app_for_mic = app.clone();
        let state_for_mic = Arc::clone(&state);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(180)).await;
            emit_state(&app_for_mic, &state_for_mic);
        });
    }

    sync_tray_for_config(&app, &state, &config);

    // Hot-swap active brain provider & credentials asynchronously (and pre-warm `agy acp`).
    let brain = state.brain.clone();
    let should_prewarm = config.brain_provider == BrainProvider::AntigravityAcp;
    tauri::async_runtime::spawn(async move {
        if let Err(e) = brain.update_config(config).await {
            warn!("Brain config hot-update warning: {e}");
        } else if should_prewarm {
            if let Err(e) = brain.prewarm().await {
                warn!("Brain pre-warm after config update warning: {e}");
            }
        }
    });

    let snap = state.snapshot();
    let _ = app.emit(EVT_STATE_UPDATED, snap.clone());
    Ok(snap)
}

#[tauri::command]
fn toggle_mic_mute(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<bool, String> {
    let cfg = state.config.lock().unwrap().clone();
    let muted = apply_mic_mute_command(&state.voice, cfg.voice_trigger, None);
    if muted {
        clear_listening_on_mute(&app, &state);
    }
    sync_tray_for_config(&app, &state, &cfg);
    emit_state(&app, &state);
    Ok(muted)
}

#[tauri::command]
fn set_mic_mute(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    muted: bool,
) -> Result<bool, String> {
    let cfg = state.config.lock().unwrap().clone();
    let actual = apply_mic_mute_command(&state.voice, cfg.voice_trigger, Some(muted));
    if actual {
        clear_listening_on_mute(&app, &state);
    }
    sync_tray_for_config(&app, &state, &cfg);
    emit_state(&app, &state);
    Ok(actual)
}

#[tauri::command]
fn set_hotkey_recording(
    state: State<'_, Arc<AppState>>,
    recording: bool,
) -> Result<(), String> {
    if let Some(hook) = state.hook_guard.lock().unwrap().as_ref() {
        hook.set_recording_hotkey(recording);
    }
    Ok(())
}

#[tauri::command]
fn validate_and_save_ptt_hotkey(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    hotkey: PttHotkeySpec,
) -> Result<PttHotkeySpec, String> {
    hotkey.validate()?;
    let normalized = if let Some(hook) = state.hook_guard.lock().unwrap().as_ref() {
        hook.update_ptt_hotkey(hotkey)?
    } else {
        hotkey.normalized()
    };

    let mut cfg = state.config.lock().unwrap().clone();
    cfg.ptt_hotkey = normalized.clone();
    config_store::save_config(&cfg)?;
    *state.config.lock().unwrap() = cfg.clone();

    sync_tray_for_config(&app, &state, &cfg);
    emit_state(&app, &state);
    Ok(normalized)
}

#[tauri::command]
fn dismiss_protection_notice(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let current = state.foreground_protection.lock().unwrap().take();
    if let Some(notice) = current {
        *state.dismissed_protection.lock().unwrap() = Some((notice.kind, notice.window_title));
    }
    emit_state(&app, &state);
    Ok(())
}

#[tauri::command]
fn relaunch_as_admin(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    skydive_input::relaunch_as_admin().map_err(|e| e.to_string())?;
    shutdown_and_exit(&app, &state);
    Ok(())
}

#[tauri::command]
fn set_widget_bounds(app: AppHandle, width: f64, height: f64) {
    if let Some(win) = app.get_webview_window("capsule") {
        win_overlay::resize_anchored_top_center(&win, width, height);
    }
}

async fn perform_reset_conversation(
    app: AppHandle,
    state: Arc<AppState>,
    caption: String,
    speak: bool,
) {
    state.turn_generation.fetch_add(1, Ordering::AcqRel);
    state.active_brain_turn_gen.store(0, Ordering::Release);
    state.continuation_step.store(0, Ordering::Release);
    state.verify_retry_count.store(0, Ordering::Release);
    cancel_active_stream(&state);
    clear_active_goal(&state);
    *state.last_model_reply.lock().unwrap() = None;
    state.safety.set_awaiting_confirm(false);
    *state.pending_approval.lock().unwrap() = None;
    state.safety.reset_abort();
    state.brain.cancel_now();
    state.voice.stop_speaking();
    emit_speaking_state(&app, false);

    state.brain.reset_conversation().await;

    emit_overlay(&app, OverlayCommand::Clear { id: None });
    *state.agent_state.lock().unwrap() = AgentState::Idle;
    *state.subtitle.lock().unwrap() = caption.clone();
    emit_caption_delta(&app, caption.clone(), true, true);
    emit_state(&app, &state);

    if speak {
        state.wake_tracker.lock().unwrap().set_busy(true);
        if let Err(e) = state.voice.speak_text(&caption) {
            debug!("Reset conversation TTS skipped: {e}");
            maybe_finish_wake_turn(&app, &state);
        }
    } else {
        maybe_finish_wake_turn(&app, &state);
    }
}

/// Unified Skydive "Acknowledge-First + Act-Simultaneously" dispatcher shared by both
/// typed prompts (`submit_prompt`) and SenseVoice-transcribed voice commands (`UtteranceWav`).
fn dispatch_user_text_command(
    app: &AppHandle,
    state: &Arc<AppState>,
    raw_text: &str,
    turn_gen: u64,
) {
    dispatch_user_text_command_with_prefetched_ui(app, state, raw_text, turn_gen, None);
}

fn dispatch_user_text_command_with_prefetched_ui(
    app: &AppHandle,
    state: &Arc<AppState>,
    raw_text: &str,
    turn_gen: u64,
    prefetched_ui_rx: Option<tokio::sync::oneshot::Receiver<Option<UiTreeSnapshot>>>,
) {
    let trimmed = raw_text.trim().to_string();
    if trimmed.is_empty() {
        return;
    }

    // Invalidate any older in-flight brain turn before starting this new turn.
    state.active_brain_turn_gen.store(0, Ordering::Release);
    cancel_active_stream(state);
    state.brain.cancel_now();
    state.safety.reset_abort();
    state.continuation_step.store(0, Ordering::Release);
    state.verify_retry_count.store(0, Ordering::Release);
    state.wake_tracker.lock().unwrap().set_busy(true);
    *state.last_model_reply.lock().unwrap() = None;

    // 0. Natural-language memory commands ("开启新对话" / "记住我...").
    if let Some(mem_cmd) = detect_memory_command(&trimmed) {
        match mem_cmd {
            MemoryCommand::ResetConversation => {
                let app_cloned = app.clone();
                let st = Arc::clone(state);
                tauri::async_runtime::spawn(async move {
                    perform_reset_conversation(
                        app_cloned,
                        st,
                        "好，开启新对话了。".to_string(),
                        true,
                    )
                    .await;
                });
                return;
            }
            MemoryCommand::RememberPreference(pref) => {
                state.brain.remember_preference(pref);
                let reply = "记住了。".to_string();
                clear_active_goal(state);
                *state.agent_state.lock().unwrap() = AgentState::Idle;
                *state.subtitle.lock().unwrap() = reply.clone();
                emit_caption_delta(app, reply.clone(), true, true);
                emit_state(app, state);
                if let Err(e) = state.voice.speak_text(&reply) {
                    debug!("Remember preference TTS skipped: {e}");
                    maybe_finish_wake_turn(app, state);
                }
                return;
            }
        }
    }

    // 1. Sub-millisecond fast path for pure caption resize requests ("字大一点 / 超大").
    if let Some(dir) = is_pure_caption_scale_request(&trimmed) {
        emit_caption_scale(app, dir);
        let reply = caption_scale_reply(dir).to_string();
        state
            .brain
            .record_local_turn(&trimmed, &reply, Some("调整字幕字号"), None);
        *state.agent_state.lock().unwrap() = AgentState::Idle;
        *state.subtitle.lock().unwrap() = reply.clone();
        emit_caption_delta(app, reply.clone(), true, true);
        emit_state(app, state);
        if let Err(e) = state.voice.speak_text(&reply) {
            debug!("Caption scale TTS skipped: {e}");
            maybe_finish_wake_turn(app, state);
        }
        return;
    }

    // 2. Skydive <30ms local fast-path (honoring remembered user preferences):
    //    speak + display instant reply, record into persistent multi-turn memory, AND execute concurrently!
    if let Some(plan) = state.brain.try_fast_local_command(&trimmed) {
        if let Some(dir) = plan.caption_scale {
            emit_caption_scale(app, dir);
        }
        let fg_title = foreground_elevation().foreground_title;
        let fg_opt = (!fg_title.trim().is_empty()).then_some(fg_title.as_str());
        state.brain.record_local_turn(
            &trimmed,
            &plan.instant_reply,
            Some(&plan.batch.intent),
            fg_opt,
        );

        let merged_goal = update_active_goal_for_user_turn(state, &trimmed);
        action_log::record(
            ActionLogEntry::new(ActionLogEvent::UserTurn)
                .with_turn_gen(turn_gen)
                .with_foreground_title(fg_title.clone())
                .with_image_attached(false)
                .with_action_summary(merged_goal)
                .with_outcome("fast_local"),
        );
        *state.subtitle.lock().unwrap() = plan.instant_reply.clone();
        emit_caption_delta(app, plan.instant_reply.clone(), true, true);
        if let Err(e) = state.voice.speak_text(&plan.instant_reply) {
            debug!("Fast-path instant TTS skipped: {e}");
        }
        spawn_action_batch_managed(
            app,
            state,
            plan.batch,
            BatchRunOpts {
                already_approved: false,
                preserve_subtitle: true,
                skip_verify: true,
                turn_gen,
                step_count: 0,
            },
        );
        return;
    }

    // 3. Complex LLM turn: preserve active_goal on short follow-up nudges within 90s,
    //    immediately show the heard command preview (`「...」…`) within <100ms, then stream reply!
    let merged_goal = update_active_goal_for_user_turn(state, &trimmed);
    let ack_opt = generate_instant_ack(Some(&trimmed), false);
    let display_status = ack_opt.clone().unwrap_or_else(|| {
        let mut preview: String = trimmed.chars().take(18).collect();
        if trimmed.chars().count() > 18 {
            preview.push('…');
        }
        format!("「{preview}」…")
    });
    *state.agent_state.lock().unwrap() = AgentState::Thinking;
    *state.subtitle.lock().unwrap() = display_status.clone();
    emit_caption_delta(app, display_status, true, false);
    emit_state(app, state);

    let (provider, allow_image_capture) = {
        let cfg = state.config.lock().unwrap();
        let allow_img = cfg.brain_provider != BrainProvider::DeepSeek
            || skydive_brain::should_attempt_deepseek_vision(
                &cfg.deepseek_model,
                cfg.deepseek_vision_mode,
                false,
            );
        (cfg.brain_provider, allow_img)
    };
    if provider.uses_local_voice_pipeline() {
        if let Some(ack) = ack_opt {
            if let Err(e) = state.voice.speak_text(&ack) {
                debug!("Instant ack TTS skipped: {e}");
            }
        } else {
            state.voice.stop_speaking();
        }
    } else {
        state.voice.stop_speaking();
    }

    let app_cloned = app.clone();
    let st = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        let prefetched_ui = match prefetched_ui_rx {
            Some(rx) => rx.await.ok().flatten(),
            None => None,
        };
        let vision = Arc::clone(&st.vision);
        let prompt_for_vision = trimmed.clone();
        let screen_opt = tokio::task::spawn_blocking(move || {
            capture_screen_smart_with_options(
                &vision,
                Some(&prompt_for_vision),
                provider,
                prefetched_ui,
                allow_image_capture,
            )
        })
        .await
        .ok()
        .flatten();

        if st.safety.is_aborted() || st.turn_generation.load(Ordering::Acquire) != turn_gen {
            return;
        }

        let mut user_turn_log = ActionLogEntry::new(ActionLogEvent::UserTurn)
            .with_turn_gen(turn_gen)
            .with_action_summary(merged_goal)
            .with_outcome("llm_dispatched");
        if let Some(ref frame) = screen_opt {
            user_turn_log = user_turn_log
                .with_foreground_title(frame.foreground_title.clone())
                .with_uia_count(frame.elements.len())
                .with_image_attached(frame.image_base64.is_some());
        } else {
            user_turn_log = user_turn_log
                .with_foreground_title(foreground_elevation().foreground_title)
                .with_image_attached(false);
        }
        action_log::record(user_turn_log);

        st.active_brain_turn_gen.store(turn_gen, Ordering::Release);
        if let Err(e) = st.brain.submit_text(trimmed, screen_opt).await {
            if !st.safety.is_aborted() && st.turn_generation.load(Ordering::Acquire) == turn_gen {
                let msg = e.friendly_zh_message();
                warn!("Text turn brain call failed ({e}): {msg}");
                *st.agent_state.lock().unwrap() = AgentState::Idle;
                *st.subtitle.lock().unwrap() = msg.clone();
                emit_caption_delta(&app_cloned, msg, true, true);
                emit_state(&app_cloned, &st);
                maybe_finish_wake_turn(&app_cloned, &st);
            }
        }
    });
}

#[tauri::command]
fn toggle_voice_listening(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<bool, String> {
    let turning_on = !state.voice.is_ptt_active();
    if turning_on {
        invalidate_active_turn_for_listening(&state);
        prepare_explicit_listening_trigger(&app, &state);
    }
    let now_active = state.voice.toggle_ptt();
    if now_active {
        if !turning_on {
            invalidate_active_turn_for_listening(&state);
            prepare_explicit_listening_trigger(&app, &state);
        }
        state.voice.play_cue(AudioCue::ListenStart);
        *state.agent_state.lock().unwrap() = AgentState::Listening;
        *state.subtitle.lock().unwrap() = "正在聆听...".into();
        emit_caption_delta(&app, "正在聆听...", true, false);
        emit_state(&app, &state);
    } else {
        state.voice.play_cue(AudioCue::ListenEnd);
        emit_voice_level(&app, 0.0);
    }
    Ok(now_active)
}

#[tauri::command]
fn submit_prompt(app: AppHandle, state: State<'_, Arc<AppState>>, prompt: String) {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return;
    }
    let turn_gen = state.turn_generation.fetch_add(1, Ordering::AcqRel) + 1;
    let st: Arc<AppState> = Arc::clone(&state);
    dispatch_user_text_command(&app, &st, trimmed, turn_gen);
}

#[tauri::command]
fn clear_caption(app: AppHandle, state: State<'_, Arc<AppState>>) {
    *state.subtitle.lock().unwrap() = String::new();
    emit_caption_delta(&app, "", true, true);
    emit_state(&app, &state);
}

#[tauri::command]
async fn reset_conversation_memory(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<RuntimeSnapshot, String> {
    let st = Arc::clone(&state);
    perform_reset_conversation(app, Arc::clone(&st), "已开启新对话".to_string(), false).await;
    Ok(st.snapshot())
}

#[tauri::command]
fn clear_overlay(app: AppHandle, state: State<'_, Arc<AppState>>) {
    emit_overlay(&app, OverlayCommand::Clear { id: None });
    *state.agent_state.lock().unwrap() = AgentState::Idle;
    *state.subtitle.lock().unwrap() = String::new();
    emit_caption_delta(&app, "", true, true);
    emit_state(&app, &state);
    unpause_wake_without_reset(&app, &state);
}

#[tauri::command]
fn trigger_emergency_stop(app: AppHandle, state: State<'_, Arc<AppState>>) {
    trigger_full_stop(&app, &state, StopReason::CapsuleStopButton);
}

fn run_demo_overlay(app: &AppHandle, state: &Arc<AppState>) {
    state.safety.reset_abort();
    *state.agent_state.lock().unwrap() = AgentState::Guiding;
    *state.subtitle.lock().unwrap() = "已为你标出目标区域 · 滚轮或点 A+ 可自由调大这行字".into();
    emit_state(app, state);

    emit_overlay(app, OverlayCommand::Clear { id: None });
    emit_overlay(
        app,
        OverlayCommand::HighlightBox {
            id: "demo-box-1".into(),
            rect: ScreenRect {
                x: 280,
                y: 260,
                width: 300,
                height: 88,
            },
            label: Some("这里".into()),
            tone: OverlayTone::Action,
            duration_ms: Some(9000),
        },
    );
    emit_overlay(
        app,
        OverlayCommand::Arrow {
            id: "demo-arrow-1".into(),
            from: ScreenPoint { x: 660, y: 360 },
            to: ScreenPoint { x: 590, y: 306 },
            label: None,
            tone: OverlayTone::Action,
            duration_ms: Some(9000),
        },
    );
}

fn run_demo_flight(app: &AppHandle, state: &Arc<AppState>) {
    let batch = ActionBatch {
        batch_id: uuid::Uuid::new_v4().to_string(),
        intent: "平滑滑行与 1ms 急停自测".into(),
        target_window_title: None,
        risk_hint: RiskLevel::Safe,
        continue_after: false,
        actions: vec![
            DesktopAction::MoveMouse {
                to: ScreenPoint { x: 460, y: 360 },
                duration_ms: 520,
            },
            DesktopAction::MoveMouse {
                to: ScreenPoint { x: 1080, y: 360 },
                duration_ms: 660,
            },
            DesktopAction::MoveMouse {
                to: ScreenPoint { x: 1080, y: 650 },
                duration_ms: 520,
            },
            DesktopAction::MoveMouse {
                to: ScreenPoint { x: 680, y: 520 },
                duration_ms: 580,
            },
        ],
    };
    spawn_action_batch(app, state, batch, false);
}

fn run_demo_danger(app: &AppHandle, state: &Arc<AppState>) {
    let mock_batch = ActionBatch {
        batch_id: uuid::Uuid::new_v4().to_string(),
        intent: "点击「确认支付 ¥99.00」".into(),
        target_window_title: Some("收银台".into()),
        actions: vec![],
        risk_hint: RiskLevel::Safe,
        continue_after: false,
    };
    let check = skydive_input::safety::evaluate_batch_risk(&mock_batch, "收银台");
    let rect = ScreenRect {
        x: 780,
        y: 440,
        width: 240,
        height: 68,
    };
    let req = DangerConfirmationRequest {
        request_id: uuid::Uuid::new_v4().to_string(),
        summary: mock_batch.intent.clone(),
        matched_rule: check.matched_rule,
        target_rect: Some(rect),
        timestamp_ms: now_ms(),
    };

    state.safety.set_ai_acting(false);
    state.safety.set_awaiting_confirm(true);
    *state.pending_approval.lock().unwrap() = Some(PendingApprovalEntry {
        request: req,
        batch: mock_batch,
        target_hwnd: None,
        target_title: Some("收银台".into()),
        turn_gen: 0,
        step_count: 0,
    });
    *state.agent_state.lock().unwrap() = AgentState::AwaitingConfirm;
    *state.subtitle.lock().unwrap() = "检测到敏感操作，请确认后继续".into();

    emit_overlay(
        app,
        OverlayCommand::HighlightBox {
            id: "danger-confirm-box".into(),
            rect,
            label: Some("待确认".into()),
            tone: OverlayTone::Danger,
            duration_ms: None,
        },
    );
    emit_state(app, state);
}

#[tauri::command]
fn resolve_danger_confirmation(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    decision: DangerConfirmationDecision,
) -> RuntimeSnapshot {
    let req_id = decision.request_id.trim();
    let expected = (!req_id.is_empty()).then_some(req_id);
    if decision.approved {
        approve_pending_confirmation(&app, &state, expected);
    } else {
        reject_pending_confirmation(&app, &state, expected);
    }
    state.snapshot()
}

#[tauri::command]
fn quit_app(app: AppHandle, state: State<'_, Arc<AppState>>) {
    shutdown_and_exit(&app, &state);
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter("info,antigravity_skydive_app=debug")
        .init();

    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            get_runtime_snapshot,
            get_config,
            list_input_devices,
            update_config,
            toggle_mic_mute,
            set_mic_mute,
            set_hotkey_recording,
            validate_and_save_ptt_hotkey,
            dismiss_protection_notice,
            relaunch_as_admin,
            set_widget_bounds,
            toggle_voice_listening,
            submit_prompt,
            clear_caption,
            reset_conversation_memory,
            clear_overlay,
            trigger_emergency_stop,
            resolve_danger_confirmation,
            quit_app,
        ])
        .setup(move |app| {
            let handle = app.handle().clone();

            let mut loaded_cfg = config_store::load_config();
            if loaded_cfg.ptt_hotkey.validate().is_err() {
                loaded_cfg.ptt_hotkey = PttHotkeySpec::right_alt();
            } else {
                loaded_cfg.ptt_hotkey = loaded_cfg.ptt_hotkey.normalized();
            }
            loaded_cfg.preferred_input_device =
                config_store::normalize_preferred_input_device(loaded_cfg.preferred_input_device);
            let initial_voice_trigger = loaded_cfg.voice_trigger;
            let initial_hotkey = loaded_cfg.ptt_hotkey.clone();
            let initial_subtitle = initial_welcome_subtitle(&loaded_cfg);

            let safety = SafetyController::new();
            let (hook_tx, hook_rx) = std::sync::mpsc::channel::<HookSignal>();
            let (hook_guard, hook_active) = match GlobalHookHandle::start_with_hotkey(
                safety.clone(),
                hook_tx,
                initial_hotkey.clone(),
            ) {
                Ok(g) => {
                    info!(
                        ptt_hotkey = %initial_hotkey.canonical_label(),
                        "Win32 1ms native emergency-stop & custom PTT hook armed."
                    );
                    (Some(g), true)
                }
                Err(e) => {
                    warn!("Failed to arm Win32 hook: {e}");
                    (None, false)
                }
            };

            let vision = Arc::new(WindowsVisionBackend::new());
            let voice = VoiceEngine::new(VoiceConfig {
                trigger_mode: initial_voice_trigger,
                capture: CaptureConfig {
                    preferred_input_device: loaded_cfg.preferred_input_device.clone(),
                    ..CaptureConfig::default()
                },
                ..VoiceConfig::default()
            });
            // Wire lock-free physical keystroke/mouse-click timestamp into Hands-Free VAD
            // so keyboard typing and mouse clicks never trigger false speech recognition!
            voice.set_input_activity_probe(Arc::new(skydive_input::last_physical_input_ms));
            let initial_asr_engine = voice.asr_engine_status();

            let wake_tracker = Arc::new(Mutex::new(WakeConversationTracker::new(
                loaded_cfg.wake_word_enabled,
                loaded_cfg.effective_wake_word(),
                loaded_cfg.clamped_wake_followup_secs(),
            )));

            // Construct BrainManager inside Tauri's Tokio runtime context.
            let brain_cfg = loaded_cfg.clone();
            let (brain, mut brain_rx) =
                tauri::async_runtime::block_on(async move { BrainManager::new(brain_cfg) });

            let shared_state = Arc::new(AppState {
                config: Mutex::new(loaded_cfg.clone()),
                agent_state: Mutex::new(AgentState::Idle),
                subtitle: Mutex::new(initial_subtitle),
                pending_approval: Mutex::new(None),
                active_stream: Mutex::new(None),
                active_goal: Mutex::new(None),
                active_goal_updated_ms: AtomicU64::new(0),
                last_model_reply: Mutex::new(None),
                turn_generation: AtomicU64::new(0),
                active_brain_turn_gen: AtomicU64::new(0),
                speech_session_id: AtomicU64::new(0),
                continuation_step: AtomicU8::new(0),
                verify_retry_count: AtomicU8::new(0),
                ipc_port: Mutex::new(0),
                hook_active: Mutex::new(hook_active),
                safety,
                vision,
                voice,
                brain,
                hook_guard: Mutex::new(hook_guard),
                wake_tracker,
                asr_engine: Mutex::new(initial_asr_engine),
                foreground_protection: Mutex::new(None),
                dismissed_protection: Mutex::new(None),
                tray_mute_item: Mutex::new(None),
            });

            app.manage(Arc::clone(&shared_state));

            // 0) Non-blocking Parallel Background Pre-Warming (Physical Mic + 280ms Pre-Roll + WinRT TTS + SenseVoice ASR + Brain)
            let prewarm_state = Arc::clone(&shared_state);
            let prewarm_handle = handle.clone();
            tauri::async_runtime::spawn(async move {
                prewarm_state.voice.prewarm_tts();
                prewarm_state.voice.prewarm_stt();
                sync_asr_engine_status(&prewarm_handle, &prewarm_state);

                let voice_for_mic = prewarm_state.voice.clone();
                let mic_fut = tokio::task::spawn_blocking(move || {
                    let res = voice_for_mic.start_capture();
                    let dev = voice_for_mic.active_input_device_name();
                    (res, dev)
                });

                let provider = prewarm_state.config.lock().unwrap().brain_provider;
                let brain_for_prewarm = prewarm_state.brain.clone();
                let brain_fut = async move { brain_for_prewarm.prewarm().await };

                let (mic_res, brain_res) = tokio::join!(mic_fut, brain_fut);
                match mic_res {
                    Ok((Ok(()), dev)) => {
                        info!(
                            device = ?dev,
                            "Pre-warmed physical microphone with 280ms pre-roll ring buffer"
                        );
                        emit_state(&prewarm_handle, &prewarm_state);
                    }
                    Ok((Err(e), _)) => {
                        warn!("Background mic pre-warm unavailable: {e}");
                    }
                    Err(e) => {
                        warn!("Background mic pre-warm task failed: {e}");
                    }
                }

                match brain_res {
                    Ok(()) => {
                        info!(?provider, "Background brain pre-warm complete");
                    }
                    Err(e) => {
                        warn!(?provider, "Background brain pre-warm warning: {e}");
                        if provider == BrainProvider::AntigravityAcp
                            && matches!(e, BrainError::AgyNotFound | BrainError::AgyNotSignedIn(_))
                            && prewarm_state.turn_generation.load(Ordering::Acquire) == 0
                            && *prewarm_state.agent_state.lock().unwrap() == AgentState::Idle
                        {
                            let guide = e.friendly_zh_message();
                            *prewarm_state.subtitle.lock().unwrap() = guide.clone();
                            emit_caption_delta(&prewarm_handle, guide, true, true);
                            emit_state(&prewarm_handle, &prewarm_state);
                        }
                    }
                }
            });

            // 0b) Live SenseVoice ASR Status Sync (refreshes UI/IPC until "sensevoice-small-int8" is warm)
            let asr_handle = handle.clone();
            let asr_state = Arc::clone(&shared_state);
            tauri::async_runtime::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(1));
                for _ in 0..600u32 {
                    ticker.tick().await;
                    let status = sync_asr_engine_status(&asr_handle, &asr_state);
                    if asr_state.voice.is_asr_loaded() || status == "sensevoice-small-int8" {
                        info!(asr_engine = %status, "Offline ASR engine ready");
                        break;
                    }
                }
            });

            // 0c) Lightweight 1s Wake-Window Countdown Ticker with Self-Healing Busy Guard
            //     (ONLY emits while Active or on Active->Standby; automatically unpauses any
            //      stuck `paused_busy` once both agent & TTS are idle so `15s` NEVER freezes!)
            let wake_handle = handle.clone();
            let wake_state_ref = Arc::clone(&shared_state);
            tauri::async_runtime::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(1));
                let mut last_ws = WakeState::Off;
                let mut last_rem: u32 = 0;
                loop {
                    ticker.tick().await;
                    let hands_free = wake_state_ref.config.lock().unwrap().voice_trigger
                        == VoiceTriggerMode::HandsFreeVad;
                    let cur_agent = *wake_state_ref.agent_state.lock().unwrap();
                    let voice_speaking = wake_state_ref.voice.is_speaking();
                    let (healed, ws, rem) = {
                        let mut tracker = wake_state_ref.wake_tracker.lock().unwrap();
                        let healed =
                            self_heal_stuck_wake_busy(&mut tracker, cur_agent, voice_speaking);
                        let (ws, rem) = tracker.current_state(hands_free, Instant::now());
                        (healed, ws, rem)
                    };
                    if healed {
                        // Also resync frontend speaking state so caption auto-hide never stays stuck!
                        emit_speaking_state(&wake_handle, false);
                    }
                    let active_tick =
                        ws == WakeState::Active && (healed || ws != last_ws || rem != last_rem);
                    let exited_active = last_ws == WakeState::Active && ws != WakeState::Active;
                    if active_tick || exited_active {
                        emit_state(&wake_handle, &wake_state_ref);
                    }
                    last_ws = ws;
                    last_rem = rem;
                }
            });

            if let Some(overlay_win) = app.get_webview_window("overlay") {
                win_overlay::harden_overlay_window(&overlay_win);
            }

            // Dock optical glass orb at top-center (official Skydive resting position).
            if let Some(capsule_win) = app.get_webview_window("capsule") {
                win_overlay::position_orb_top_center(&capsule_win, INITIAL_W, INITIAL_H);
            }
            apply_capture_protection(&handle, false);

            // System tray menu
            let settings_i =
                MenuItem::with_id(app, "settings", "设置大脑与隐私...", true, None::<&str>)?;
            let mute_i = MenuItem::with_id(
                app,
                "toggle_mute",
                "临时闭麦",
                initial_voice_trigger == VoiceTriggerMode::HandsFreeVad,
                None::<&str>,
            )?;
            *shared_state.tray_mute_item.lock().unwrap() = Some(mute_i.clone());
            let new_chat_i = MenuItem::with_id(
                app,
                "new_chat",
                "开启新对话（清空记忆）",
                true,
                None::<&str>,
            )?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let demo_ov_i = MenuItem::with_id(
                app,
                "demo_overlay",
                "自测：透明画板 + 字幕缩放",
                true,
                None::<&str>,
            )?;
            let demo_fl_i = MenuItem::with_id(
                app,
                "demo_flight",
                "自测：平滑滑行与 1ms 急停",
                true,
                None::<&str>,
            )?;
            let demo_dg_i = MenuItem::with_id(
                app,
                "demo_danger",
                "自测：高危拦截确认",
                true,
                None::<&str>,
            )?;
            let clear_i = MenuItem::with_id(app, "clear", "清空画板与字幕", true, None::<&str>)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let quit_i = MenuItem::with_id(app, "quit", "退出 Skye", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[
                    &settings_i,
                    &mute_i,
                    &new_chat_i,
                    &sep1,
                    &demo_ov_i,
                    &demo_fl_i,
                    &demo_dg_i,
                    &clear_i,
                    &sep2,
                    &quit_i,
                ],
            )?;

            let tray_state = Arc::clone(&shared_state);
            let _tray = TrayIconBuilder::with_id(TRAY_ICON_ID)
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("Skye 凌空")
                .menu(&menu)
                .on_menu_event(move |app_h, event| match event.id.as_ref() {
                    "settings" => {
                        if let Some(w) = app_h.get_webview_window("capsule") {
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                        let _ = app_h.emit_to("capsule", EVT_OPEN_SETTINGS, true);
                    }
                    "toggle_mute" => {
                        let cfg = tray_state.config.lock().unwrap().clone();
                        if cfg.voice_trigger == VoiceTriggerMode::HandsFreeVad {
                            let muted = tray_state.voice.toggle_mute();
                            if muted {
                                clear_listening_on_mute(app_h, &tray_state);
                            }
                            sync_tray_for_config(app_h, &tray_state, &cfg);
                            emit_state(app_h, &tray_state);
                        }
                    }
                    "new_chat" => {
                        let app_cloned = app_h.clone();
                        let st = Arc::clone(&tray_state);
                        tauri::async_runtime::spawn(async move {
                            perform_reset_conversation(
                                app_cloned,
                                st,
                                "已开启新对话".to_string(),
                                false,
                            )
                            .await;
                        });
                    }
                    "demo_overlay" => run_demo_overlay(app_h, &tray_state),
                    "demo_flight" => run_demo_flight(app_h, &tray_state),
                    "demo_danger" => run_demo_danger(app_h, &tray_state),
                    "clear" => {
                        emit_overlay(app_h, OverlayCommand::Clear { id: None });
                        *tray_state.agent_state.lock().unwrap() = AgentState::Idle;
                        *tray_state.subtitle.lock().unwrap() = String::new();
                        emit_caption_delta(app_h, "", true, true);
                        emit_state(app_h, &tray_state);
                        unpause_wake_without_reset(app_h, &tray_state);
                    }
                    "quit" => shutdown_and_exit(app_h, &tray_state),
                    _ => {}
                })
                .build(app)?;
            sync_tray_for_config(&handle, &shared_state, &loaded_cfg);

            // 1) Native 1ms Win32 Hook Event Bridge (Emergency Stop + Custom PTT + Confirm Shortcuts)
            let hook_handle = handle.clone();
            let hook_state = Arc::clone(&shared_state);
            std::thread::spawn(move || {
                while let Ok(sig) = hook_rx.recv() {
                    match sig {
                        HookSignal::EmergencyStop(ev) => {
                            trigger_full_stop(&hook_handle, &hook_state, ev.reason);
                        }
                        HookSignal::PushToTalkChanged(pressed) => {
                            if pressed {
                                invalidate_active_turn_for_listening(&hook_state);
                                prepare_explicit_listening_trigger(&hook_handle, &hook_state);
                            }
                            hook_state.voice.set_ptt_active(pressed);
                            if pressed {
                                hook_state.voice.play_cue(AudioCue::ListenStart);
                                *hook_state.agent_state.lock().unwrap() = AgentState::Listening;
                                *hook_state.subtitle.lock().unwrap() = "正在聆听...".into();
                                emit_caption_delta(&hook_handle, "正在聆听...", true, false);
                                emit_state(&hook_handle, &hook_state);
                            } else {
                                hook_state.voice.play_cue(AudioCue::ListenEnd);
                                emit_voice_level(&hook_handle, 0.0);
                            }
                        }
                        HookSignal::ConfirmApproveShortcut => {
                            approve_pending_confirmation(&hook_handle, &hook_state, None);
                        }
                        HookSignal::ConfirmRejectShortcut => {
                            reject_pending_confirmation(&hook_handle, &hook_state, None);
                        }
                    }
                }
            });

            // 2) Live Voice Engine Pipeline (50Hz Siri Orb Amplitude + SenseVoice ASR + "sky" Wake Window + Barge-In)
            let voice_handle = handle.clone();
            let voice_state = Arc::clone(&shared_state);
            let mut voice_rx = shared_state.voice.subscribe();
            tauri::async_runtime::spawn(async move {
                let mut last_emitted_amp: f32 = 0.0;
                let mut realtime_audio_sent_this_session = false;
                loop {
                    match voice_rx.recv().await {
                        Ok(VoiceEvent::Amplitude(level)) => {
                            // Silence 50Hz IPC spam completely during Hands-Free Standby (waiting
                            // for "sky") so WebView2 & GlassOrb stay in ultra-low-power 24 FPS idle!
                            let suppress_standby_amp = {
                                let is_listening =
                                    *voice_state.agent_state.lock().unwrap() == AgentState::Listening;
                                if is_listening || voice_state.voice.is_ptt_active() {
                                    false
                                } else {
                                    let hands_free = voice_state.config.lock().unwrap().voice_trigger
                                        == VoiceTriggerMode::HandsFreeVad;
                                    hands_free
                                        && voice_state
                                            .wake_tracker
                                            .lock()
                                            .unwrap()
                                            .current_state(true, Instant::now())
                                            .0
                                            == WakeState::Standby
                                }
                            };
                            let gated_level = if suppress_standby_amp { 0.0 } else { level };
                            if (gated_level - last_emitted_amp).abs() > 0.015
                                || (gated_level <= 0.008 && last_emitted_amp > 0.0)
                            {
                                let out = if gated_level <= 0.008 { 0.0 } else { gated_level };
                                last_emitted_amp = out;
                                emit_voice_level(&voice_handle, out);
                            }
                        }
                        Ok(VoiceEvent::PcmChunk16k(samples)) => {
                            let (provider, hands_free) = {
                                let c = voice_state.config.lock().unwrap();
                                (c.brain_provider, c.voice_trigger == VoiceTriggerMode::HandsFreeVad)
                            };
                            let in_standby_gate = hands_free
                                && !voice_state.voice.is_ptt_active()
                                && voice_state
                                    .wake_tracker
                                    .lock()
                                    .unwrap()
                                    .current_state(true, Instant::now())
                                    .0
                                    == WakeState::Standby;
                            if provider.is_realtime_websocket() && !in_standby_gate {
                                match voice_state.brain.push_audio_pcm16k(&samples).await {
                                    Ok(()) => {
                                        realtime_audio_sent_this_session = true;
                                    }
                                    Err(e) => {
                                        debug!("Realtime PCM forward skipped: {e}");
                                    }
                                }
                            }
                        }
                        Ok(VoiceEvent::SpeechStarted) => {
                            realtime_audio_sent_this_session = false;
                            voice_state.speech_session_id.fetch_add(1, Ordering::AcqRel);
                            let (provider, hands_free) = {
                                let c = voice_state.config.lock().unwrap();
                                (c.brain_provider, c.voice_trigger == VoiceTriggerMode::HandsFreeVad)
                            };
                            let in_standby_gate = hands_free
                                && !voice_state.voice.is_ptt_active()
                                && voice_state
                                    .wake_tracker
                                    .lock()
                                    .unwrap()
                                    .current_state(true, Instant::now())
                                    .0
                                    == WakeState::Standby;

                            if in_standby_gate {
                                // In Hands-Free Standby, stay completely quiet until SenseVoice verifies
                                // the wake word (~50ms) so background chatter causes zero caption flicker.
                                continue;
                            }

                            if provider.uses_local_voice_pipeline() {
                                // Invalidate any stale in-flight turn so Hands-Free mode
                                // is equally immune to late `Status(Idle)` clobbering `Listening`.
                                voice_state.turn_generation.fetch_add(1, Ordering::AcqRel);
                                voice_state
                                    .active_brain_turn_gen
                                    .store(0, Ordering::Release);
                                voice_state.continuation_step.store(0, Ordering::Release);
                                voice_state.verify_retry_count.store(0, Ordering::Release);
                                cancel_active_stream(&voice_state);
                                voice_state.brain.cancel_now();
                            }
                            *voice_state.agent_state.lock().unwrap() = AgentState::Listening;
                            *voice_state.subtitle.lock().unwrap() = "正在聆听...".into();
                            emit_caption_delta(&voice_handle, "正在聆听...", true, false);
                            emit_state(&voice_handle, &voice_state);

                            // Feed a fresh screen frame to realtime WS brains as the user begins speaking,
                            // and arm a fresh active turn generation so realtime replies pass the gen guard.
                            if provider.is_realtime_websocket() {
                                cancel_active_stream(&voice_state);
                                voice_state.safety.reset_abort();
                                let turn_gen = voice_state
                                    .turn_generation
                                    .fetch_add(1, Ordering::AcqRel)
                                    + 1;
                                voice_state
                                    .active_brain_turn_gen
                                    .store(turn_gen, Ordering::Release);
                                voice_state.continuation_step.store(0, Ordering::Release);
                                voice_state.verify_retry_count.store(0, Ordering::Release);
                                voice_state.wake_tracker.lock().unwrap().set_busy(true);
                                clear_active_goal(&voice_state);
                                *voice_state.last_model_reply.lock().unwrap() = None;

                                let vis = Arc::clone(&voice_state.vision);
                                let br = voice_state.brain.clone();
                                tauri::async_runtime::spawn(async move {
                                    if let Ok(Some(frame)) = tokio::task::spawn_blocking(move || {
                                        capture_screen_smart(&vis, None, provider)
                                    })
                                    .await
                                    {
                                        let _ = br.push_screen_frame(frame).await;
                                    }
                                });
                            }
                        }
                        Ok(VoiceEvent::SpeechEnded) => {
                            last_emitted_amp = 0.0;
                            emit_voice_level(&voice_handle, 0.0);
                            let had_realtime_audio = realtime_audio_sent_this_session;
                            realtime_audio_sent_this_session = false;
                            let provider = voice_state.config.lock().unwrap().brain_provider;
                            let ended_session =
                                voice_state.speech_session_id.load(Ordering::Acquire);

                            // For realtime WS providers (Qwen-Omni / GLM-Realtime / Gemini Live),
                            // local VAD stops sending `PcmChunk16k` at `SpeechEnded`. Flush a short 600ms
                            // zero-PCM silence tail so server-side VAD / activity detection commits cleanly
                            // without waiting indefinitely, and transition Listening -> Thinking cleanly!
                            if provider.is_realtime_websocket() && had_realtime_audio {
                                {
                                    let mut cur = voice_state.agent_state.lock().unwrap();
                                    if *cur == AgentState::Listening {
                                        *cur = AgentState::Thinking;
                                        let mut sub = voice_state.subtitle.lock().unwrap();
                                        let show_ellipsis = sub.as_str() == "正在聆听...";
                                        if show_ellipsis {
                                            *sub = "…".into();
                                        }
                                        drop(sub);
                                        drop(cur);
                                        if show_ellipsis {
                                            emit_caption_delta(&voice_handle, "…", true, false);
                                        }
                                        emit_state(&voice_handle, &voice_state);
                                    }
                                }

                                let h_rt = voice_handle.clone();
                                let s_rt = Arc::clone(&voice_state);
                                tauri::async_runtime::spawn(async move {
                                    if s_rt.brain.is_connected().await {
                                        let silence_chunk = vec![0i16; 3200]; // 200ms @ 16kHz
                                        for _ in 0..3 {
                                            if s_rt.speech_session_id.load(Ordering::Acquire)
                                                != ended_session
                                                || s_rt.safety.is_aborted()
                                            {
                                                return;
                                            }
                                            if let Err(e) =
                                                s_rt.brain.push_audio_pcm16k(&silence_chunk).await
                                            {
                                                debug!("Realtime SpeechEnded silence tail skipped: {e}");
                                                break;
                                            }
                                        }
                                    }

                                    // Gentle fallback: if server VAD silently ignored faint noise,
                                    // never leave the orb stuck in `Thinking` with "…".
                                    tokio::time::sleep(Duration::from_secs(6)).await;
                                    if s_rt.speech_session_id.load(Ordering::Acquire)
                                        != ended_session
                                    {
                                        return;
                                    }
                                    let mut cur = s_rt.agent_state.lock().unwrap();
                                    let mut sub = s_rt.subtitle.lock().unwrap();
                                    if *cur == AgentState::Thinking && sub.as_str() == "…" {
                                        *cur = AgentState::Idle;
                                        sub.clear();
                                        drop(sub);
                                        drop(cur);
                                        emit_caption_delta(&h_rt, "", true, true);
                                        emit_state(&h_rt, &s_rt);
                                        unpause_wake_without_reset(&h_rt, &s_rt);
                                    }
                                });
                                continue;
                            }

                            // If no UtteranceWav transitions us to Thinking within 260ms (e.g. silent press),
                            // gently settle back to Idle — ONLY if no newer speech session has started!
                            let h_settle = voice_handle.clone();
                            let s_settle = Arc::clone(&voice_state);
                            tauri::async_runtime::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(260)).await;
                                if s_settle.speech_session_id.load(Ordering::Acquire)
                                    != ended_session
                                {
                                    return;
                                }
                                let mut cur = s_settle.agent_state.lock().unwrap();
                                if *cur == AgentState::Listening {
                                    *cur = AgentState::Idle;
                                    let mut sub = s_settle.subtitle.lock().unwrap();
                                    let cleared = if sub.as_str() == "正在聆听..." {
                                        sub.clear();
                                        true
                                    } else {
                                        false
                                    };
                                    drop(sub);
                                    drop(cur);
                                    if cleared {
                                        emit_caption_delta(&h_settle, "", true, true);
                                    }
                                    emit_state(&h_settle, &s_settle);
                                    unpause_wake_without_reset(&h_settle, &s_settle);
                                }
                            });
                        }
                        Ok(VoiceEvent::SilentCapture {
                            duration_ms,
                            peak_rms,
                        }) => {
                            last_emitted_amp = 0.0;
                            emit_voice_level(&voice_handle, 0.0);
                            realtime_audio_sent_this_session = false;
                            // Bump speech_session_id so the 260ms SpeechEnded settle timer
                            // (and any realtime 6s silence timer) can NEVER overwrite our hint.
                            voice_state.speech_session_id.fetch_add(1, Ordering::AcqRel);

                            let has_active_device =
                                voice_state.voice.active_input_device_name().is_some();
                            let outcome =
                                decide_silent_capture_outcome(duration_ms, has_active_device);
                            debug!(
                                duration_ms,
                                peak_rms,
                                has_active_device,
                                ?outcome,
                                "Handled silent PTT capture without calling brain or screenshot"
                            );

                            let caption_update = {
                                let mut cur = voice_state.agent_state.lock().unwrap();
                                if matches!(*cur, AgentState::Listening | AgentState::Thinking) {
                                    voice_state
                                        .active_brain_turn_gen
                                        .store(0, Ordering::Release);
                                }
                                let mut sub = voice_state.subtitle.lock().unwrap();
                                apply_silent_capture_state(&mut cur, &mut sub, outcome)
                            };
                            if let Some(caption) = caption_update {
                                emit_caption_delta(&voice_handle, caption, true, true);
                            }
                            unpause_wake_without_reset(&voice_handle, &voice_state);
                            emit_state(&voice_handle, &voice_state);
                        }
                        Ok(VoiceEvent::BargeInDetected) => {
                            info!("Voice barge-in detected; halting active speech/action immediately");
                            realtime_audio_sent_this_session = false;
                            voice_state.speech_session_id.fetch_add(1, Ordering::AcqRel);
                            voice_state.turn_generation.fetch_add(1, Ordering::AcqRel);
                            voice_state
                                .active_brain_turn_gen
                                .store(0, Ordering::Release);
                            voice_state.continuation_step.store(0, Ordering::Release);
                            voice_state.verify_retry_count.store(0, Ordering::Release);
                            cancel_active_stream(&voice_state);
                            clear_active_goal(&voice_state);
                            *voice_state.last_model_reply.lock().unwrap() = None;
                            voice_state.safety.trigger_abort();
                            voice_state.safety.set_awaiting_confirm(false);
                            *voice_state.pending_approval.lock().unwrap() = None;
                            emit_overlay(
                                &voice_handle,
                                OverlayCommand::Clear {
                                    id: Some("danger-confirm-box".into()),
                                },
                            );
                            voice_state.brain.cancel_now();
                            voice_state.voice.stop_speaking();
                            emit_speaking_state(&voice_handle, false);
                            let hands_free = voice_state.config.lock().unwrap().voice_trigger
                                == VoiceTriggerMode::HandsFreeVad;
                            if hands_free {
                                let mut tracker = voice_state.wake_tracker.lock().unwrap();
                                if tracker.is_enabled() {
                                    tracker.activate(Instant::now());
                                }
                            }
                            *voice_state.agent_state.lock().unwrap() = AgentState::Listening;
                            *voice_state.subtitle.lock().unwrap() = "正在聆听...".into();
                            emit_caption_delta(&voice_handle, "正在聆听...", true, false);
                            emit_state(&voice_handle, &voice_state);
                        }
                        Ok(VoiceEvent::UtteranceWav(wav_bytes)) => {
                            let (provider, hands_free_active) = {
                                let c = voice_state.config.lock().unwrap();
                                (c.brain_provider, c.voice_trigger == VoiceTriggerMode::HandsFreeVad)
                            };
                            let (wake_enabled, wake_state_now) = {
                                let tracker = voice_state.wake_tracker.lock().unwrap();
                                (
                                    tracker.is_enabled(),
                                    tracker.current_state(hands_free_active, Instant::now()).0,
                                )
                            };
                            let is_standby_gate = hands_free_active
                                && wake_enabled
                                && wake_state_now == WakeState::Standby;

                            if provider.is_realtime_websocket() && !is_standby_gate {
                                continue;
                            }

                            let standby_session =
                                voice_state.speech_session_id.load(Ordering::Acquire);
                            let pre_turn_gen = if !is_standby_gate {
                                let gen =
                                    voice_state.turn_generation.fetch_add(1, Ordering::AcqRel) + 1;
                                voice_state
                                    .active_brain_turn_gen
                                    .store(0, Ordering::Release);
                                cancel_active_stream(&voice_state);
                                voice_state.brain.cancel_now();
                                voice_state.continuation_step.store(0, Ordering::Release);
                                voice_state.verify_retry_count.store(0, Ordering::Release);
                                voice_state.safety.reset_abort();
                                voice_state.wake_tracker.lock().unwrap().set_busy(true);
                                *voice_state.last_model_reply.lock().unwrap() = None;
                                *voice_state.agent_state.lock().unwrap() = AgentState::Thinking;
                                *voice_state.subtitle.lock().unwrap() = "…".into();
                                emit_caption_delta(&voice_handle, "…", true, false);
                                emit_state(&voice_handle, &voice_state);
                                Some(gen)
                            } else {
                                None
                            };

                            let h_turn = voice_handle.clone();
                            let s_turn = Arc::clone(&voice_state);
                            tauri::async_runtime::spawn(async move {
                                // 0) Speculative parallel UIA pre-extraction during active voice turns
                                //    AND standby first-breath commands (>=750ms, e.g. "sky，帮我..."):
                                //    overlaps the 20-80ms UIA walk with SenseVoice's ~60-90ms decode
                                //    so complex LLM turns get ~0ms UIA wait, while fast local or
                                //    pixel-free commands ignore the receiver with 0ms penalty!
                                let prefetched_ui_rx = if provider.uses_local_voice_pipeline()
                                    && (!is_standby_gate || wav_bytes.len() > 24_000)
                                {
                                    let (ui_tx, ui_rx) = tokio::sync::oneshot::channel();
                                    let vis_pre = Arc::clone(&s_turn.vision);
                                    tokio::task::spawn_blocking(move || {
                                        let _ = ui_tx.send(vis_pre.extract_ui_elements().ok());
                                    });
                                    Some(ui_rx)
                                } else {
                                    None
                                };

                                // 1) Run SenseVoice offline ASR ONCE (~50-90ms) to get BOTH clean open
                                //    bilingual transcript AND any fast local command match.
                                let voice_for_stt = s_turn.voice.clone();
                                let wav_for_stt = wav_bytes.clone();
                                let tr = match tokio::task::spawn_blocking(move || {
                                    voice_for_stt.transcribe_and_match_fast_wav(&wav_for_stt)
                                })
                                .await
                                {
                                    Ok(res) => res,
                                    Err(e) => {
                                        warn!("SenseVoice ASR worker join error: {e}");
                                        *s_turn.agent_state.lock().unwrap() = AgentState::Idle;
                                        emit_state(&h_turn, &s_turn);
                                        unpause_wake_without_reset(&h_turn, &s_turn);
                                        return;
                                    }
                                };

                                sync_asr_engine_status(&h_turn, &s_turn);

                                let standby_superseded = if let Some(expected_gen) = pre_turn_gen {
                                    if s_turn.safety.is_aborted()
                                        || s_turn.turn_generation.load(Ordering::Acquire)
                                            != expected_gen
                                    {
                                        return;
                                    }
                                    false
                                } else {
                                    s_turn.speech_session_id.load(Ordering::Acquire)
                                        != standby_session
                                };

                                // 2) Hands-Free optional "sky" wake-word & anti-tedium follow-up gate.
                                //    Even if the user started speaking their follow-up command while
                                //    SenseVoice was still decoding "sky" (`standby_superseded == true`),
                                //    we STILL activate the wake window so neither "sky" nor the
                                //    immediate follow-up command is ever lost!
                                let (effective_transcript, turn_gen) = if hands_free_active
                                    && s_turn.wake_tracker.lock().unwrap().is_enabled()
                                {
                                    let decision = s_turn
                                        .wake_tracker
                                        .lock()
                                        .unwrap()
                                        .evaluate_utterance(&tr.text, true, Instant::now());
                                    match decision {
                                        WakeDecision::IgnoredStandby => {
                                            if standby_superseded {
                                                return;
                                            }
                                            // Quietly discard background chatter: ZERO TTS, ZERO cloud call, ZERO caption.
                                            let mut cur = s_turn.agent_state.lock().unwrap();
                                            if *cur == AgentState::Listening {
                                                *cur = AgentState::Idle;
                                                let mut sub = s_turn.subtitle.lock().unwrap();
                                                if sub.as_str() == "正在聆听..." {
                                                    sub.clear();
                                                }
                                            }
                                            drop(cur);
                                            emit_state(&h_turn, &s_turn);
                                            return;
                                        }
                                        WakeDecision::Dismissed => {
                                            s_turn.voice.play_cue(AudioCue::ListenEnd);
                                            s_turn.turn_generation.fetch_add(1, Ordering::AcqRel);
                                            s_turn
                                                .active_brain_turn_gen
                                                .store(0, Ordering::Release);
                                            s_turn.verify_retry_count.store(0, Ordering::Release);
                                            *s_turn.agent_state.lock().unwrap() = AgentState::Idle;
                                            let reply = "好，有事叫我。".to_string();
                                            *s_turn.subtitle.lock().unwrap() = reply.clone();
                                            emit_caption_delta(&h_turn, reply.clone(), true, true);
                                            emit_state(&h_turn, &s_turn);
                                            if let Err(e) = s_turn.voice.speak_text(&reply) {
                                                debug!("Wake dismissal TTS skipped: {e}");
                                            }
                                            return;
                                        }
                                        WakeDecision::AwakenedBare => {
                                            s_turn.voice.play_cue(AudioCue::ListenStart);
                                            if standby_superseded {
                                                // User already started speaking their command right after "sky":
                                                // wake window is now Active, so stay quiet (don't talk over them!)
                                                // and let their active utterance flow straight through!
                                                *s_turn.agent_state.lock().unwrap() =
                                                    AgentState::Listening;
                                                emit_state(&h_turn, &s_turn);
                                                return;
                                            }
                                            s_turn.wake_tracker.lock().unwrap().set_busy(true);
                                            *s_turn.agent_state.lock().unwrap() = AgentState::Idle;
                                            let reply = "我在。".to_string();
                                            *s_turn.subtitle.lock().unwrap() = reply.clone();
                                            emit_caption_delta(&h_turn, reply.clone(), true, true);
                                            emit_state(&h_turn, &s_turn);
                                            if s_turn.voice.speak_text(&reply).is_err() {
                                                s_turn
                                                    .wake_tracker
                                                    .lock()
                                                    .unwrap()
                                                    .on_assistant_reply_finished();
                                                emit_state(&h_turn, &s_turn);
                                            } else {
                                                // Safety net: ensure full follow-up countdown starts even if TTS device is muted/headless.
                                                let h_wd = h_turn.clone();
                                                let s_wd = Arc::clone(&s_turn);
                                                let wake_sess = s_turn
                                                    .speech_session_id
                                                    .load(Ordering::Acquire);
                                                tauri::async_runtime::spawn(async move {
                                                    tokio::time::sleep(Duration::from_millis(2500))
                                                        .await;
                                                    if s_wd.speech_session_id.load(Ordering::Acquire)
                                                        == wake_sess
                                                        && s_wd.wake_tracker.lock().unwrap().is_busy()
                                                    {
                                                        maybe_finish_wake_turn(&h_wd, &s_wd);
                                                    }
                                                });
                                            }
                                            return;
                                        }
                                        WakeDecision::AwakenedWithCommand(clean_cmd) => {
                                            s_turn.voice.play_cue(AudioCue::ListenStart);
                                            s_turn.wake_tracker.lock().unwrap().set_busy(true);
                                            let gen = match pre_turn_gen {
                                                Some(g) => g,
                                                None => {
                                                    let g = s_turn
                                                        .turn_generation
                                                        .fetch_add(1, Ordering::AcqRel)
                                                        + 1;
                                                    s_turn
                                                        .active_brain_turn_gen
                                                        .store(0, Ordering::Release);
                                                    s_turn.brain.cancel_now();
                                                    s_turn
                                                        .continuation_step
                                                        .store(0, Ordering::Release);
                                                    s_turn
                                                        .verify_retry_count
                                                        .store(0, Ordering::Release);
                                                    s_turn.safety.reset_abort();
                                                    *s_turn.last_model_reply.lock().unwrap() = None;
                                                    *s_turn.agent_state.lock().unwrap() =
                                                        AgentState::Thinking;
                                                    *s_turn.subtitle.lock().unwrap() = "…".into();
                                                    emit_caption_delta(&h_turn, "…", true, false);
                                                    emit_state(&h_turn, &s_turn);
                                                    g
                                                }
                                            };
                                            (clean_cmd.trim().to_string(), gen)
                                        }
                                        WakeDecision::PassThrough(clean_cmd) => {
                                            let trimmed_cmd = clean_cmd.trim().to_string();
                                            if !trimmed_cmd.is_empty() {
                                                s_turn.wake_tracker.lock().unwrap().set_busy(true);
                                            }
                                            let gen = match pre_turn_gen {
                                                Some(g) => g,
                                                None => {
                                                    let g = s_turn
                                                        .turn_generation
                                                        .fetch_add(1, Ordering::AcqRel)
                                                        + 1;
                                                    s_turn.safety.reset_abort();
                                                    s_turn
                                                        .verify_retry_count
                                                        .store(0, Ordering::Release);
                                                    g
                                                }
                                            };
                                            (trimmed_cmd, gen)
                                        }
                                    }
                                } else {
                                    let gen = match pre_turn_gen {
                                        Some(g) => g,
                                        None => {
                                            s_turn.turn_generation.fetch_add(1, Ordering::AcqRel)
                                                + 1
                                        }
                                    };
                                    (tr.text.trim().to_string(), gen)
                                };

                                // 3) Re-check local fast command on the wake-stripped transcript so
                                //    e.g. "sky，打开浏览器" hits the <100ms local fast path immediately!
                                if let Some(canonical_fast) =
                                    match_fast_command_phrase(&effective_transcript)
                                {
                                    if s_turn.brain.is_exact_fast_voice_command(&canonical_fast) {
                                        info!(
                                            transcript = %effective_transcript,
                                            fast_command = %canonical_fast,
                                            asr_engine = %tr.engine,
                                            latency_ms = tr.latency_ms,
                                            "SenseVoice local fast voice command matched"
                                        );
                                        dispatch_user_text_command(
                                            &h_turn,
                                            &s_turn,
                                            &canonical_fast,
                                            turn_gen,
                                        );
                                        return;
                                    }
                                }

                                if !effective_transcript.is_empty()
                                    && s_turn
                                        .brain
                                        .is_exact_fast_voice_command(&effective_transcript)
                                {
                                    info!(
                                        transcript = %effective_transcript,
                                        asr_engine = %tr.engine,
                                        latency_ms = tr.latency_ms,
                                        "SenseVoice exact local voice command matched"
                                    );
                                    dispatch_user_text_command(
                                        &h_turn,
                                        &s_turn,
                                        &effective_transcript,
                                        turn_gen,
                                    );
                                    return;
                                }

                                // 4) Speed Optimization with Modern Offline ASR:
                                //    When we have a clean non-empty transcript, send the clean text turn
                                //    directly (reusing the speculatively pre-extracted UIA tree!).
                                if !effective_transcript.is_empty() {
                                    info!(
                                        transcript = %effective_transcript,
                                        asr_engine = %tr.engine,
                                        latency_ms = tr.latency_ms,
                                        "Dispatching clean SenseVoice transcript turn"
                                    );
                                    dispatch_user_text_command_with_prefetched_ui(
                                        &h_turn,
                                        &s_turn,
                                        &effective_transcript,
                                        turn_gen,
                                        prefetched_ui_rx,
                                    );
                                    return;
                                }

                                // 5) Strict empty-transcript / silent-WAV guard: ONLY forward raw
                                //    WAV to Antigravity ACP when SenseVoice is NOT loaded yet AND
                                //    the WAV contains real audible audio. Never send silent or
                                //    post-ASR empty recordings with a screenshot to guess actions!
                                let has_audible = skydive_voice::wav_has_audible_signal(&wav_bytes);
                                let asr_loaded = s_turn.voice.is_asr_loaded();
                                let has_active_device =
                                    s_turn.voice.active_input_device_name().is_some();
                                match decide_empty_transcript_fallback(
                                    provider,
                                    asr_loaded,
                                    hands_free_active,
                                    has_audible,
                                    has_active_device,
                                ) {
                                    EmptyTranscriptDecision::ForwardAudibleWavToBrain => {}
                                    EmptyTranscriptDecision::ShowHint(hint) => {
                                        debug!(
                                            ?provider,
                                            asr_loaded,
                                            hands_free_active,
                                            has_audible,
                                            has_active_device,
                                            hint,
                                            "Suppressed empty-transcript brain call with user hint"
                                        );
                                        {
                                            let mut cur = s_turn.agent_state.lock().unwrap();
                                            *cur = AgentState::Idle;
                                            *s_turn.subtitle.lock().unwrap() = hint.into();
                                        }
                                        emit_caption_delta(&h_turn, hint, true, true);
                                        unpause_wake_without_reset(&h_turn, &s_turn);
                                        emit_state(&h_turn, &s_turn);
                                        return;
                                    }
                                    EmptyTranscriptDecision::ClearTransientSilently => {
                                        debug!(
                                            ?provider,
                                            asr_loaded,
                                            hands_free_active,
                                            has_audible,
                                            "Suppressed empty-transcript brain call silently"
                                        );
                                        let cleared = {
                                            let mut cur = s_turn.agent_state.lock().unwrap();
                                            *cur = AgentState::Idle;
                                            let mut sub = s_turn.subtitle.lock().unwrap();
                                            if matches!(sub.as_str(), "…" | "正在聆听...") {
                                                sub.clear();
                                                true
                                            } else {
                                                false
                                            }
                                        };
                                        if cleared {
                                            emit_caption_delta(&h_turn, "", true, true);
                                        }
                                        // Unpause without resetting the follow-up countdown so an empty
                                        // cough/noise never extends the active window!
                                        unpause_wake_without_reset(&h_turn, &s_turn);
                                        emit_state(&h_turn, &s_turn);
                                        return;
                                    }
                                }

                                clear_active_goal(&s_turn);
                                *s_turn.last_model_reply.lock().unwrap() = None;
                                *s_turn.subtitle.lock().unwrap() = "…".into();
                                emit_caption_delta(&h_turn, "…", true, false);
                                emit_state(&h_turn, &s_turn);

                                let vis = Arc::clone(&s_turn.vision);
                                let screen_opt = tokio::task::spawn_blocking(move || {
                                    capture_screen_smart(&vis, None, provider)
                                })
                                .await
                                .ok()
                                .flatten();

                                if s_turn.safety.is_aborted()
                                    || s_turn.turn_generation.load(Ordering::Acquire) != turn_gen
                                {
                                    return;
                                }

                                s_turn
                                    .active_brain_turn_gen
                                    .store(turn_gen, Ordering::Release);
                                if let Err(e) =
                                    s_turn.brain.submit_audio_wav(wav_bytes, screen_opt).await
                                {
                                    if !s_turn.safety.is_aborted()
                                        && s_turn.turn_generation.load(Ordering::Acquire)
                                            == turn_gen
                                    {
                                        let msg = e.friendly_zh_message();
                                        warn!("Voice WAV brain call failed ({e}): {msg}");
                                        *s_turn.agent_state.lock().unwrap() = AgentState::Idle;
                                        *s_turn.subtitle.lock().unwrap() = msg.clone();
                                        emit_caption_delta(&h_turn, msg, true, true);
                                        emit_state(&h_turn, &s_turn);
                                        maybe_finish_wake_turn(&h_turn, &s_turn);
                                    }
                                }
                            });
                        }
                        Ok(VoiceEvent::PlaybackState(playing)) => {
                            debug!("Voice playback state changed: playing={playing}");
                            emit_speaking_state(&voice_handle, playing);
                            if playing {
                                voice_state.wake_tracker.lock().unwrap().set_busy(true);
                            } else {
                                maybe_finish_wake_turn(&voice_handle, &voice_state);
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            debug!("Voice event stream lagged by {skipped} frames");
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });

            // 3) Unified 3-Brain Event Loop (Generation-Guarded Streaming Captions + Clause TTS + Overlays + Batches)
            let brain_handle = handle.clone();
            let brain_state = Arc::clone(&shared_state);
            tauri::async_runtime::spawn(async move {
                let mut observed_turn_gen: u64 = 0;
                let mut streamed_delta = false;
                let mut spoke_clause_this_turn = false;
                let mut halted_stream_batch_id: Option<String> = None;
                while let Some(ev) = brain_rx.recv().await {
                    let Some(turn_gen_snap) = current_active_brain_turn(&brain_state) else {
                        debug!("Dropping stale BrainEvent from superseded/interrupted turn");
                        continue;
                    };
                    if turn_gen_snap != observed_turn_gen {
                        observed_turn_gen = turn_gen_snap;
                        streamed_delta = false;
                        spoke_clause_this_turn = false;
                        halted_stream_batch_id = None;
                        cancel_active_stream(&brain_state);
                    }

                    match ev {
                        BrainEvent::Status(st) => {
                            if st == AgentState::Stopped && !brain_state.safety.is_aborted() {
                                // Ignore late cancellation status from a superseded turn once a new turn is active.
                                continue;
                            }
                            let has_pending_confirm =
                                brain_state.pending_approval.lock().unwrap().is_some();
                            let cur_state = *brain_state.agent_state.lock().unwrap();
                            if should_preserve_agent_state_on_brain_status(
                                cur_state,
                                st,
                                has_pending_confirm,
                                brain_state.safety.is_ai_acting(),
                            ) {
                                continue;
                            }
                            if st == AgentState::Thinking {
                                streamed_delta = false;
                                spoke_clause_this_turn = false;
                                brain_state.wake_tracker.lock().unwrap().set_busy(true);
                            }
                            *brain_state.agent_state.lock().unwrap() = st;
                            emit_state(&brain_handle, &brain_state);
                            if should_finish_wake_on_status(st) {
                                maybe_finish_wake_turn(&brain_handle, &brain_state);
                            }
                        }
                        BrainEvent::TextDelta(delta) => {
                            if !delta.is_empty() {
                                if !streamed_delta {
                                    streamed_delta = true;
                                    *brain_state.subtitle.lock().unwrap() = delta.clone();
                                    *brain_state.last_model_reply.lock().unwrap() =
                                        Some(delta.clone());
                                    emit_caption_delta(&brain_handle, delta, true, false);
                                } else {
                                    brain_state.subtitle.lock().unwrap().push_str(&delta);
                                    {
                                        let mut reply_buf =
                                            brain_state.last_model_reply.lock().unwrap();
                                        reply_buf.get_or_insert_with(String::new).push_str(&delta);
                                    }
                                    emit_caption_delta(&brain_handle, delta, false, false);
                                }
                            }
                        }
                        BrainEvent::SpeakClause(clause) => {
                            let clean_clause = clause.trim();
                            let provider = brain_state.config.lock().unwrap().brain_provider;
                            if provider.uses_local_voice_pipeline()
                                && !clean_clause.is_empty()
                                && current_active_brain_turn(&brain_state) == Some(turn_gen_snap)
                            {
                                spoke_clause_this_turn = true;
                                brain_state.wake_tracker.lock().unwrap().set_busy(true);
                                if let Err(e) = brain_state.voice.enqueue_speech_text(clean_clause)
                                {
                                    debug!("Streaming SpeakClause TTS skipped: {e}");
                                    maybe_finish_wake_turn(&brain_handle, &brain_state);
                                }
                            }
                        }
                        BrainEvent::FinalReply(reply) => {
                            streamed_delta = false;
                            let already_spoke = spoke_clause_this_turn;
                            spoke_clause_this_turn = false;

                            let clean = reply.trim().to_string();
                            if !clean.is_empty() {
                                *brain_state.last_model_reply.lock().unwrap() = Some(clean.clone());
                                *brain_state.subtitle.lock().unwrap() = clean.clone();
                                emit_caption_delta(&brain_handle, clean.clone(), true, true);
                                emit_state(&brain_handle, &brain_state);

                                let provider = brain_state.config.lock().unwrap().brain_provider;
                                if provider.uses_local_voice_pipeline()
                                    && !already_spoke
                                    && current_active_brain_turn(&brain_state)
                                        == Some(turn_gen_snap)
                                {
                                    brain_state.wake_tracker.lock().unwrap().set_busy(true);
                                    if let Err(e) = brain_state.voice.enqueue_speech_text(&clean) {
                                        debug!("FinalReply TTS playback skipped: {e}");
                                        maybe_finish_wake_turn(&brain_handle, &brain_state);
                                    }
                                }
                            } else {
                                emit_caption_delta(&brain_handle, "", false, true);
                            }
                        }
                        BrainEvent::AudioOutPcm24k(pcm) => {
                            if current_active_brain_turn(&brain_state) == Some(turn_gen_snap) {
                                brain_state.wake_tracker.lock().unwrap().set_busy(true);
                                if let Err(e) = brain_state.voice.play_pcm_24k(&pcm) {
                                    debug!("Realtime 24k PCM playback skipped: {e}");
                                    maybe_finish_wake_turn(&brain_handle, &brain_state);
                                }
                            }
                        }
                        BrainEvent::ResizeCaption(dir) => {
                            emit_caption_scale(&brain_handle, dir);
                        }
                        BrainEvent::Overlay(cmd) => {
                            if current_active_brain_turn(&brain_state) != Some(turn_gen_snap) {
                                continue;
                            }
                            {
                                let mut cur = brain_state.agent_state.lock().unwrap();
                                if *cur != AgentState::Acting && *cur != AgentState::AwaitingConfirm
                                {
                                    *cur = AgentState::Guiding;
                                }
                            }
                            emit_overlay(&brain_handle, cmd);
                            emit_state(&brain_handle, &brain_state);
                        }
                        BrainEvent::StreamedAction {
                            batch_id,
                            intent,
                            target_window_title,
                            action,
                            is_first,
                        } => {
                            if current_active_brain_turn(&brain_state) != Some(turn_gen_snap) {
                                continue;
                            }
                            if !is_first
                                && halted_stream_batch_id.as_deref() == Some(batch_id.as_str())
                            {
                                continue;
                            }

                            let step_count = brain_state.continuation_step.load(Ordering::Acquire);
                            let single_batch = ActionBatch {
                                batch_id: batch_id.clone(),
                                intent: intent.clone(),
                                target_window_title,
                                actions: vec![action],
                                risk_hint: RiskLevel::Safe,
                                continue_after: false,
                            };

                            // Block unrequested auto-refresh (e.g. blank loading page -> F5 loop).
                            let active_goal_snap = brain_state.active_goal.lock().unwrap().clone();
                            if is_unrequested_auto_refresh(
                                &single_batch.intent,
                                &single_batch.actions,
                                active_goal_snap.as_deref(),
                                step_count,
                            ) {
                                info!(
                                    intent = %single_batch.intent,
                                    step = step_count,
                                    "Blocked unrequested streamed auto-refresh action"
                                );
                                halted_stream_batch_id = Some(batch_id.clone());
                                if cancel_active_stream(&brain_state) {
                                    brain_state.safety.trigger_abort();
                                }
                                action_log::record(
                                    ActionLogEntry::new(ActionLogEvent::ActionError)
                                        .with_turn_gen(turn_gen_snap)
                                        .with_batch_id(batch_id)
                                        .with_foreground_title(foreground_elevation().foreground_title)
                                        .with_action_summary(summarize_actions(&single_batch.actions))
                                        .with_outcome("blocked_unrequested_refresh"),
                                );
                                emit_overlay(
                                    &brain_handle,
                                    OverlayCommand::AiCursor {
                                        x: 0.0,
                                        y: 0.0,
                                        visible: false,
                                        clicking: false,
                                        label: None,
                                    },
                                );
                                brain_state.voice.stop_speaking();
                                *brain_state.agent_state.lock().unwrap() = AgentState::Idle;
                                let msg = "页面正在加载，稍等片刻即可。".to_string();
                                *brain_state.subtitle.lock().unwrap() = msg.clone();
                                emit_caption_delta(&brain_handle, msg, true, true);
                                emit_state(&brain_handle, &brain_state);
                                maybe_finish_wake_turn(&brain_handle, &brain_state);
                                continue;
                            }

                            // Tier-1 high-risk check BEFORE enqueueing any streamed action!
                            let elev = foreground_elevation();
                            let check = skydive_input::safety::evaluate_batch_risk(
                                &single_batch,
                                &elev.foreground_title,
                            );
                            if check.level == RiskLevel::HighRisk {
                                halted_stream_batch_id = Some(batch_id);
                                if cancel_active_stream(&brain_state) {
                                    brain_state.safety.trigger_abort();
                                }
                                emit_overlay(
                                    &brain_handle,
                                    OverlayCommand::AiCursor {
                                        x: 0.0,
                                        y: 0.0,
                                        visible: false,
                                        clicking: false,
                                        label: None,
                                    },
                                );
                                stage_danger_confirmation(
                                    &brain_handle,
                                    &brain_state,
                                    single_batch,
                                    check.matched_rule,
                                    BatchRunOpts {
                                        already_approved: false,
                                        preserve_subtitle: true,
                                        skip_verify: true,
                                        turn_gen: turn_gen_snap,
                                        step_count,
                                    },
                                );
                                continue;
                            }

                            if is_first {
                                halted_stream_batch_id = None;
                                cancel_active_stream(&brain_state);
                                brain_state.safety.reset_abort();
                                brain_state.wake_tracker.lock().unwrap().set_busy(true);
                                *brain_state.agent_state.lock().unwrap() = AgentState::Acting;
                                {
                                    let mut sub = brain_state.subtitle.lock().unwrap();
                                    if sub.trim().is_empty() {
                                        *sub = format!("正在执行：{intent}");
                                    }
                                }
                                emit_state(&brain_handle, &brain_state);

                                action_log::record(
                                    ActionLogEntry::new(ActionLogEvent::ActionBatchStart)
                                        .with_turn_gen(turn_gen_snap)
                                        .with_batch_id(batch_id.clone())
                                        .with_foreground_title(elev.foreground_title.clone())
                                        .with_action_summary(intent.clone())
                                        .with_outcome("stream_started"),
                                );

                                let (tx, rx) = std::sync::mpsc::channel::<StreamStep>();
                                let cancelled = Arc::new(AtomicBool::new(false));
                                let _ = tx.send(StreamStep::Action {
                                    batch: single_batch,
                                });
                                *brain_state.active_stream.lock().unwrap() =
                                    Some(ActiveStreamQueue {
                                        batch_id: batch_id.clone(),
                                        turn_gen: turn_gen_snap,
                                        tx: Some(tx),
                                        cancelled: Arc::clone(&cancelled),
                                    });
                                spawn_stream_action_worker(
                                    brain_handle.clone(),
                                    Arc::clone(&brain_state),
                                    batch_id,
                                    turn_gen_snap,
                                    step_count,
                                    cancelled,
                                    rx,
                                );
                            } else {
                                let guard = brain_state.active_stream.lock().unwrap();
                                if let Some(q) = guard.as_ref() {
                                    if q.batch_id == batch_id
                                        && q.turn_gen == turn_gen_snap
                                        && !q.cancelled.load(Ordering::Acquire)
                                    {
                                        if let Some(tx) = q.tx.as_ref() {
                                            let _ = tx.send(StreamStep::Action {
                                                batch: single_batch,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        BrainEvent::StreamedBatchEnd {
                            batch_id,
                            intent,
                            continue_after,
                        } => {
                            if current_active_brain_turn(&brain_state) != Some(turn_gen_snap) {
                                continue;
                            }
                            if halted_stream_batch_id.as_deref() == Some(batch_id.as_str()) {
                                continue;
                            }
                            let mut guard = brain_state.active_stream.lock().unwrap();
                            if let Some(q) = guard.as_mut() {
                                if q.batch_id == batch_id
                                    && q.turn_gen == turn_gen_snap
                                    && !q.cancelled.load(Ordering::Acquire)
                                {
                                    if let Some(tx) = q.tx.take() {
                                        let _ = tx.send(StreamStep::End {
                                            intent,
                                            continue_after,
                                        });
                                    }
                                }
                            }
                        }
                        BrainEvent::ExecuteBatch(batch) => {
                            if current_active_brain_turn(&brain_state) != Some(turn_gen_snap) {
                                continue;
                            }
                            if halted_stream_batch_id.as_deref() == Some(batch.batch_id.as_str()) {
                                continue;
                            }
                            cancel_active_stream(&brain_state);
                            let step_count = brain_state.continuation_step.load(Ordering::Acquire);
                            spawn_action_batch_managed(
                                &brain_handle,
                                &brain_state,
                                batch,
                                BatchRunOpts {
                                    already_approved: false,
                                    preserve_subtitle: true,
                                    skip_verify: false,
                                    turn_gen: turn_gen_snap,
                                    step_count,
                                },
                            );
                        }
                        BrainEvent::DelegateToAntigravity { reason, .. } => {
                            if let Some(r) = reason.filter(|s| !s.trim().is_empty()) {
                                let msg = format!("已转交本机反重力深度处理：{r}");
                                *brain_state.subtitle.lock().unwrap() = msg.clone();
                                emit_caption_delta(&brain_handle, msg, true, false);
                                emit_state(&brain_handle, &brain_state);
                            }
                        }
                        BrainEvent::Error(err) => {
                            streamed_delta = false;
                            spoke_clause_this_turn = false;
                            halted_stream_batch_id = None;
                            cancel_active_stream(&brain_state);
                            warn!("Brain event error: {err}");
                            *brain_state.agent_state.lock().unwrap() = AgentState::Idle;
                            *brain_state.subtitle.lock().unwrap() = err.clone();
                            emit_caption_delta(&brain_handle, err, true, true);
                            emit_state(&brain_handle, &brain_state);
                            maybe_finish_wake_turn(&brain_handle, &brain_state);
                        }
                    }
                }
            });

            // 4) Unified Low-Overhead Foreground Elevation & Protection Watchdog (1200ms)
            //    Combines UIPI elevation tracking + FullscreenExclusiveGame / ProtectedSecurityControl
            //    detection into a single lightweight background pass (cutting syscalls & threads >50%).
            let prot_handle = handle.clone();
            let prot_state = Arc::clone(&shared_state);
            tauri::async_runtime::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(1200));
                let mut last_elev = false;
                let mut last_elev_title = String::new();
                let mut last_active_input_device = prot_state.voice.active_input_device_name();
                loop {
                    ticker.tick().await;
                    let (elev, detected) = tokio::task::spawn_blocking(|| {
                        let elev = foreground_elevation();
                        let prot = inspect_foreground_protection();
                        (elev, prot)
                    })
                    .await
                    .unwrap_or_else(|_| (foreground_elevation(), None));

                    let mut changed = false;
                    let cur_active_input_device = prot_state.voice.active_input_device_name();
                    if cur_active_input_device != last_active_input_device {
                        last_active_input_device = cur_active_input_device;
                        changed = true;
                    }
                    if elev.foreground_elevated != last_elev
                        || (elev.foreground_elevated && elev.foreground_title != last_elev_title)
                    {
                        last_elev = elev.foreground_elevated;
                        last_elev_title = elev.foreground_title.clone();
                        changed = true;
                    }

                    match detected {
                        Some(mut notice)
                            if matches!(
                                notice.kind,
                                ForegroundProtectionKind::FullscreenExclusiveGame
                                    | ForegroundProtectionKind::ProtectedSecurityControl
                            ) =>
                        {
                            let is_dismissed = prot_state
                                .dismissed_protection
                                .lock()
                                .unwrap()
                                .as_ref()
                                .is_some_and(|(k, t)| {
                                    *k == notice.kind && t == &notice.window_title
                                });
                            if is_dismissed {
                                let mut fg = prot_state.foreground_protection.lock().unwrap();
                                if fg.is_some() {
                                    *fg = None;
                                    changed = true;
                                }
                            } else {
                                let mut fg = prot_state.foreground_protection.lock().unwrap();
                                // Preserve `blocked_action = true` if already triggered on this exact window.
                                if let Some(prev) = fg.as_ref() {
                                    if prev.kind == notice.kind
                                        && prev.window_title == notice.window_title
                                        && prev.blocked_action
                                    {
                                        notice.blocked_action = true;
                                    }
                                }
                                if fg.as_ref() != Some(&notice) {
                                    *fg = Some(notice);
                                    changed = true;
                                }
                            }
                        }
                        Some(elev_notice) => {
                            // Casual ElevatedWindow: do NOT proactively spam a banner; preserve an
                            // action-blocked ElevatedWindow banner only while staying on that same window.
                            let mut fg = prot_state.foreground_protection.lock().unwrap();
                            let keep_existing_blocked = fg.as_ref().is_some_and(|prev| {
                                prev.kind == ForegroundProtectionKind::ElevatedWindow
                                    && prev.blocked_action
                                    && prev.window_title == elev_notice.window_title
                            });
                            if !keep_existing_blocked && fg.is_some() {
                                *fg = None;
                                changed = true;
                            }
                        }
                        None => {
                            // User left any protected/fullscreen window -> lift dismissal & auto-clear!
                            *prot_state.dismissed_protection.lock().unwrap() = None;
                            let mut fg = prot_state.foreground_protection.lock().unwrap();
                            if fg.is_some() {
                                *fg = None;
                                changed = true;
                            }
                        }
                    }

                    if changed {
                        emit_state(&prot_handle, &prot_state);
                    }
                }
            });

            // 5) Authenticated Localhost IPC Bridge for `skydive-mcp` Single-Engine Proxy
            let ipc_handle = handle.clone();
            let ipc_state = Arc::clone(&shared_state);
            tauri::async_runtime::spawn(async move {
                let h_state = Arc::clone(&ipc_state);
                let h_app = ipc_handle.clone();
                match ipc::start_ipc_server(move |req| {
                    let h_state = Arc::clone(&h_state);
                    let h_app = h_app.clone();
                    async move {
                        match req {
                            LocalIpcRequest::Ping => LocalIpcResponse {
                                ok: true,
                                message: "pong".into(),
                                payload: None,
                            },
                            LocalIpcRequest::GetStatus => {
                                let snap = h_state.snapshot();
                                let cfg = h_state.config.lock().unwrap().clone();
                                LocalIpcResponse {
                                    ok: true,
                                    message: "ok".into(),
                                    payload: ipc::build_status_payload(&snap, &cfg),
                                }
                            }
                            LocalIpcRequest::ObserveScreen { include_image } => {
                                let vis = Arc::clone(&h_state.vision);
                                match tokio::task::spawn_blocking(move || {
                                    vis.capture_snapshot(include_image)
                                })
                                .await
                                {
                                    Ok(Ok(summary)) => LocalIpcResponse {
                                        ok: true,
                                        message: format!(
                                            "captured {}x{} ({} UI elements)",
                                            summary.width,
                                            summary.height,
                                            summary.elements.len()
                                        ),
                                        payload: serde_json::to_value(summary).ok(),
                                    },
                                    Ok(Err(e)) => LocalIpcResponse {
                                        ok: false,
                                        message: format!("screen observation failed: {e}"),
                                        payload: None,
                                    },
                                    Err(e) => LocalIpcResponse {
                                        ok: false,
                                        message: format!("screen observation task failed: {e}"),
                                        payload: None,
                                    },
                                }
                            }
                            LocalIpcRequest::Overlay { command } => {
                                emit_overlay(&h_app, command);
                                LocalIpcResponse {
                                    ok: true,
                                    message: "overlay dispatched".into(),
                                    payload: None,
                                }
                            }
                            LocalIpcRequest::EmergencyStop { reason } => {
                                trigger_full_stop(&h_app, &h_state, reason);
                                let ev = make_stop_event(reason);
                                LocalIpcResponse {
                                    ok: true,
                                    message: ev.message,
                                    payload: None,
                                }
                            }
                            LocalIpcRequest::ExecuteBatch { batch } => {
                                let app_for_batch = h_app.clone();
                                let state_for_batch = Arc::clone(&h_state);
                                match tokio::task::spawn_blocking(move || {
                                    execute_batch_sync(
                                        &app_for_batch,
                                        &state_for_batch,
                                        batch,
                                        BatchRunOpts {
                                            already_approved: false,
                                            preserve_subtitle: false,
                                            skip_verify: false,
                                            turn_gen: 0,
                                            step_count: 0,
                                        },
                                    )
                                })
                                .await
                                {
                                    Ok(Ok(())) => LocalIpcResponse {
                                        ok: true,
                                        message: "batch executed".into(),
                                        payload: None,
                                    },
                                    Ok(Err(msg)) => LocalIpcResponse {
                                        ok: false,
                                        message: msg,
                                        payload: None,
                                    },
                                    Err(e) => LocalIpcResponse {
                                        ok: false,
                                        message: format!("batch execution task failed: {e}"),
                                        payload: None,
                                    },
                                }
                            }
                        }
                    }
                })
                .await
                {
                    Ok(port) => {
                        *ipc_state.ipc_port.lock().unwrap() = port;
                        emit_state(&ipc_handle, &ipc_state);
                    }
                    Err(e) => warn!("IPC bridge failed to start: {e}"),
                }
            });

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Antigravity Skydive");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_mute_command_blocks_hidden_mute_in_ptt_and_toggles_in_hands_free() {
        let voice = VoiceEngine::new(VoiceConfig {
            trigger_mode: VoiceTriggerMode::PushToTalkRightAlt,
            disable_hardware_audio: true,
            ..VoiceConfig::default()
        });

        // In Push-to-Talk mode, both toggle and set(true) MUST keep mic unmuted (false).
        assert!(!apply_mic_mute_command(
            &voice,
            VoiceTriggerMode::PushToTalkRightAlt,
            None
        ));
        assert!(!voice.is_muted());
        assert!(!apply_mic_mute_command(
            &voice,
            VoiceTriggerMode::PushToTalkRightAlt,
            Some(true)
        ));
        assert!(!voice.is_muted());

        // Switching to Hands-Free allows toggling & explicit setting cleanly.
        voice.set_trigger_mode(VoiceTriggerMode::HandsFreeVad);
        assert!(apply_mic_mute_command(
            &voice,
            VoiceTriggerMode::HandsFreeVad,
            None
        ));
        assert!(voice.is_muted());
        assert!(!apply_mic_mute_command(
            &voice,
            VoiceTriggerMode::HandsFreeVad,
            None
        ));
        assert!(!voice.is_muted());
        assert!(apply_mic_mute_command(
            &voice,
            VoiceTriggerMode::HandsFreeVad,
            Some(true)
        ));
        assert!(voice.is_muted());

        // Returning to PTT clears any active mute immediately.
        assert!(!apply_mic_mute_command(
            &voice,
            VoiceTriggerMode::PushToTalkRightAlt,
            Some(true)
        ));
        assert!(!voice.is_muted());
    }

    #[test]
    fn wake_finish_status_covers_idle_guiding_and_stopped_only() {
        assert!(should_finish_wake_on_status(AgentState::Idle));
        assert!(should_finish_wake_on_status(AgentState::Guiding));
        assert!(should_finish_wake_on_status(AgentState::Stopped));

        assert!(!should_finish_wake_on_status(AgentState::Thinking));
        assert!(!should_finish_wake_on_status(AgentState::Acting));
        assert!(!should_finish_wake_on_status(AgentState::AwaitingConfirm));
        assert!(!should_finish_wake_on_status(AgentState::Listening));
    }

    #[test]
    fn explicit_ptt_trigger_activates_hands_free_standby_for_command() {
        let now = Instant::now();
        let mut tracker = WakeConversationTracker::new(true, "sky", 15);
        assert_eq!(tracker.current_state(true, now), (WakeState::Standby, 0));

        // Explicit trigger (hotkey hold or mic click) activates tracker cleanly.
        tracker.activate(now);
        assert_eq!(tracker.current_state(true, now), (WakeState::Active, 15));

        // Spoken command without "sky" prefix now passes through instead of IgnoredStandby!
        assert_eq!(
            tracker.evaluate_utterance("打开浏览器", true, now + Duration::from_secs(1)),
            WakeDecision::PassThrough("打开浏览器".into())
        );
    }

    #[tokio::test]
    async fn approval_flow_transitions_confirming_to_acting_to_idle_non_blocking_after_mouse_stop() {
        let safety = SafetyController::new();
        let agent_state = Arc::new(Mutex::new(AgentState::AwaitingConfirm));
        let wake_tracker = Arc::new(Mutex::new(WakeConversationTracker::new(true, "sky", 15)));
        wake_tracker.lock().unwrap().activate(Instant::now());
        wake_tracker.lock().unwrap().set_busy(true);

        let batch = ActionBatch {
            batch_id: "b-high-risk-approve".into(),
            intent: "确认删除测试项".into(),
            target_window_title: None,
            risk_hint: RiskLevel::HighRisk,
            continue_after: false,
            actions: vec![
                DesktopAction::Annotate {
                    command: OverlayCommand::Clear {
                        id: Some("danger-confirm-box".into()),
                    },
                },
                DesktopAction::Wait { ms: 25 },
            ],
        };
        let req = DangerConfirmationRequest {
            request_id: "req-approve-001".into(),
            summary: batch.intent.clone(),
            matched_rule: "keyword:删除".into(),
            target_rect: None,
            timestamp_ms: now_ms(),
        };
        let pending_approval = Mutex::new(Some(PendingApprovalEntry {
            request: req,
            batch,
            target_hwnd: None,
            target_title: None,
            turn_gen: 3,
            step_count: 0,
        }));

        // Reproduce CRITICAL SUSPECT #1: stale emergency stop triggered before clicking 允许一次.
        safety.set_awaiting_confirm(true);
        safety.trigger_abort();
        assert!(safety.is_aborted());

        // 1. Synchronous click handler phase (must return immediately without blocking UI!).
        let click_start = Instant::now();
        let plan =
            take_pending_approval(&pending_approval, Some("req-approve-001")).expect("plan");
        prepare_safety_for_approval(&safety);
        *agent_state.lock().unwrap() = AgentState::Acting;
        assert!(
            click_start.elapsed() < Duration::from_millis(20),
            "approval click handler must return non-blockingly"
        );
        assert!(pending_approval.lock().unwrap().is_none());
        assert_eq!(*agent_state.lock().unwrap(), AgentState::Acting);
        assert!(!safety.is_aborted());
        assert!(!safety.is_awaiting_confirm());
        assert!(!safety.is_ai_acting());

        // v2.3 safety rule: one-time approved High-Risk batch must NEVER run post-action auto-retry.
        assert!(!should_run_post_action_verification(
            &plan.batch,
            true,
            plan.turn_gen
        ));

        // 2. Async off-UI-thread settle + spawn_blocking execution phase.
        let safety_exec = safety.clone();
        let state_exec = Arc::clone(&agent_state);
        let wake_exec = Arc::clone(&wake_tracker);
        let worker = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(!safety_exec.is_aborted());

            let s_blocking = safety_exec.clone();
            let batch_blocking = plan.batch;
            let res = tokio::task::spawn_blocking(move || {
                execute_approved_batch(&batch_blocking, &s_blocking, |_, _, _| {}, |_| {})
            })
            .await
            .expect("spawn_blocking join");

            assert!(res.is_ok(), "approved batch must execute cleanly: {res:?}");
            *state_exec.lock().unwrap() = AgentState::Idle;
            wake_exec.lock().unwrap().on_assistant_reply_finished();
        });

        // Caller continues immediately while worker runs in background (`Acting`).
        assert_eq!(*agent_state.lock().unwrap(), AgentState::Acting);

        worker.await.expect("worker finished");
        assert_eq!(*agent_state.lock().unwrap(), AgentState::Idle);
        assert!(!safety.is_ai_acting());
        assert!(!wake_tracker.lock().unwrap().is_busy());
    }

    #[tokio::test]
    async fn fresh_emergency_stop_during_approval_settle_aborts_cleanly_without_hanging() {
        let safety = SafetyController::new();
        safety.set_awaiting_confirm(true);
        prepare_safety_for_approval(&safety);

        let agent_state = Arc::new(Mutex::new(AgentState::Acting));
        let safety_bg = safety.clone();
        let state_bg = Arc::clone(&agent_state);

        let handle = tokio::spawn(async move {
            let slices = APPROVAL_UI_SETTLE_MS.div_ceil(15).max(1);
            for _ in 0..slices {
                if safety_bg.is_aborted() {
                    *state_bg.lock().unwrap() = AgentState::Stopped;
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            true
        });

        // Simulate user pressing Double-Esc 20ms AFTER clicking 允许一次.
        tokio::time::sleep(Duration::from_millis(20)).await;
        safety.trigger_abort();

        let executed = handle.await.expect("settle task");
        assert!(!executed, "fresh Double-Esc during settle must cancel execution");
        assert_eq!(*agent_state.lock().unwrap(), AgentState::Stopped);
    }

    #[test]
    fn self_heal_stuck_wake_busy_unfreezes_15s_countdown_cleanly() {
        let mut tracker = WakeConversationTracker::new(true, "sky", 15);
        let t0 = Instant::now();
        tracker.activate(t0);
        tracker.set_busy_at(true, t0);
        assert!(tracker.is_busy());
        assert_eq!(tracker.current_state(true, t0 + Duration::from_secs(10)), (WakeState::Active, 15));

        // While still Thinking/Acting/Listening or TTS speaking -> must stay paused (NOT heal early).
        assert!(!self_heal_stuck_wake_busy(&mut tracker, AgentState::Thinking, false));
        assert!(!self_heal_stuck_wake_busy(&mut tracker, AgentState::Idle, true));
        assert!(tracker.is_busy());

        // Once both agent & TTS are idle -> immediately heals & starts counting down 15 -> 0 -> Standby!
        assert!(self_heal_stuck_wake_busy(&mut tracker, AgentState::Idle, false));
        assert!(!tracker.is_busy());
        let healed_now = Instant::now();
        let (ws_after_5s, rem_5s) = tracker.current_state(true, healed_now + Duration::from_secs(5));
        assert_eq!(ws_after_5s, WakeState::Active);
        assert!((9..=10).contains(&rem_5s), "expected ~10s remaining, got {rem_5s}");
        assert_eq!(
            tracker.current_state(true, healed_now + Duration::from_secs(16)),
            (WakeState::Standby, 0)
        );
    }

    #[test]
    fn ai_cursor_throttler_caps_glide_and_draw_at_60hz_while_preserving_transitions() {
        let mut throttler = AiCursorThrottler::new();
        let t0 = Instant::now();

        // First visible emit always fires immediately.
        assert!(throttler.should_emit_at(true, false, t0));
        // Rapid 120Hz glide updates (<16ms) are throttled.
        assert!(!throttler.should_emit_at(true, false, t0 + Duration::from_millis(8)));
        assert!(!throttler.should_emit_at(true, false, t0 + Duration::from_millis(15)));
        // At >=16ms, next glide update fires cleanly.
        assert!(throttler.should_emit_at(true, false, t0 + Duration::from_millis(16)));

        // Clicking edge (false -> true) fires IMMEDIATELY even 2ms later!
        assert!(throttler.should_emit_at(true, true, t0 + Duration::from_millis(18)));
        // Sustained clicking during DrawPath 120Hz stroke is throttled to ~60Hz!
        assert!(!throttler.should_emit_at(true, true, t0 + Duration::from_millis(26)));
        assert!(throttler.should_emit_at(true, true, t0 + Duration::from_millis(34)));

        // Release edge (true -> false) fires IMMEDIATELY!
        assert!(throttler.should_emit_at(true, false, t0 + Duration::from_millis(36)));
        // Hide transition (visible == false) fires IMMEDIATELY!
        assert!(throttler.should_emit_at(false, false, t0 + Duration::from_millis(37)));
    }

    #[test]
    fn should_skip_continuation_delay_skips_for_already_running_launch_and_focus_window() {
        let launch_batch = ActionBatch {
            batch_id: "b-launch".into(),
            intent: "打开微信".into(),
            target_window_title: None,
            actions: vec![DesktopAction::LaunchApp {
                name: "wechat".into(),
                args: vec![],
            }],
            risk_hint: RiskLevel::Safe,
            continue_after: true,
        };
        assert!(should_skip_continuation_delay(&launch_batch, false, true));
        assert!(!should_skip_continuation_delay(&launch_batch, false, false));

        let focus_batch = ActionBatch {
            batch_id: "b-focus".into(),
            intent: "切到QQ音乐".into(),
            target_window_title: None,
            actions: vec![DesktopAction::FocusWindow {
                title_contains: "QQ音乐".into(),
            }],
            risk_hint: RiskLevel::Safe,
            continue_after: true,
        };
        assert!(should_skip_continuation_delay(&focus_batch, false, false));

        let url_batch = ActionBatch {
            batch_id: "b-url".into(),
            intent: "打开网页".into(),
            target_window_title: None,
            actions: vec![DesktopAction::OpenUrl {
                url: "https://example.com".into(),
            }],
            risk_hint: RiskLevel::Safe,
            continue_after: true,
        };
        assert!(!should_skip_continuation_delay(&url_batch, true, true));

        let click_batch = ActionBatch {
            batch_id: "b-click".into(),
            intent: "点搜索".into(),
            target_window_title: None,
            actions: vec![DesktopAction::Click {
                at: ScreenPoint { x: 100, y: 100 },
                button: skydive_protocol::MouseButton::Left,
                double: false,
            }],
            risk_hint: RiskLevel::Safe,
            continue_after: true,
        };
        assert!(!should_skip_continuation_delay(&click_batch, false, false));
        assert!(should_skip_continuation_delay(&click_batch, true, false));

        // Verify smart continuation wait mode classification across cold launch / URL / in-app.
        assert_eq!(
            classify_continuation_wait(&url_batch, false, false),
            ContinuationWaitMode::WebOrColdLaunch
        );
        assert_eq!(
            classify_continuation_wait(&url_batch, true, true),
            ContinuationWaitMode::WebOrColdLaunch
        );
        assert_eq!(
            classify_continuation_wait(&launch_batch, false, false),
            ContinuationWaitMode::WebOrColdLaunch
        );
        assert_eq!(
            classify_continuation_wait(&launch_batch, false, true),
            ContinuationWaitMode::AlreadySettled
        );
        assert_eq!(
            classify_continuation_wait(&focus_batch, false, false),
            ContinuationWaitMode::AlreadySettled
        );
        assert_eq!(
            classify_continuation_wait(&click_batch, false, false),
            ContinuationWaitMode::Standard
        );
        assert_eq!(
            classify_continuation_wait(&click_batch, true, false),
            ContinuationWaitMode::AlreadySettled
        );
    }

    #[test]
    fn decide_empty_transcript_fallback_never_forwards_silent_or_post_asr_wav() {
        // ONLY AntigravityAcp + !asr_loaded + has_audible may forward raw WAV to the brain.
        assert_eq!(
            decide_empty_transcript_fallback(
                BrainProvider::AntigravityAcp,
                false,
                false,
                true,
                true,
            ),
            EmptyTranscriptDecision::ForwardAudibleWavToBrain
        );
        assert_eq!(
            decide_empty_transcript_fallback(
                BrainProvider::AntigravityAcp,
                false,
                true,
                true,
                true,
            ),
            EmptyTranscriptDecision::ForwardAudibleWavToBrain
        );

        // Regression test: when SenseVoice IS loaded, empty PTT transcript on audible audio MUST
        // NOT forward WAV + screenshot to AntigravityAcp (stops desktop-action guessing!).
        assert_eq!(
            decide_empty_transcript_fallback(
                BrainProvider::AntigravityAcp,
                true,
                false,
                true,
                true,
            ),
            EmptyTranscriptDecision::ShowHint(UNCLEAR_SPEECH_HINT)
        );

        // Silent PTT recording NEVER forwards to brain even before SenseVoice loads.
        for asr_loaded in [false, true] {
            for provider in [
                BrainProvider::AntigravityAcp,
                BrainProvider::DeepSeek,
                BrainProvider::DomesticRealtime,
                BrainProvider::GoogleGeminiLive,
            ] {
                assert_eq!(
                    decide_empty_transcript_fallback(provider, asr_loaded, false, false, true),
                    EmptyTranscriptDecision::ShowHint(SILENT_MIC_HINT),
                    "silent PTT with active mic must show muted-mic hint for {provider:?} (asr={asr_loaded})"
                );
                assert_eq!(
                    decide_empty_transcript_fallback(provider, asr_loaded, false, false, false),
                    EmptyTranscriptDecision::ShowHint(NO_MIC_DEVICE_HINT),
                    "silent PTT with no mic must show no-mic hint for {provider:?} (asr={asr_loaded})"
                );
            }
        }

        // DeepSeek before SenseVoice loads shows the local ASR warming hint on audible speech
        // (and on Hands-Free where PTT muted-mic branch does not fire).
        assert_eq!(
            decide_empty_transcript_fallback(BrainProvider::DeepSeek, false, false, true, true),
            EmptyTranscriptDecision::ShowHint(DEEPSEEK_ASR_WARMING_HINT)
        );
        assert_eq!(
            decide_empty_transcript_fallback(BrainProvider::DeepSeek, false, true, true, true),
            EmptyTranscriptDecision::ShowHint(DEEPSEEK_ASR_WARMING_HINT)
        );
        assert_eq!(
            decide_empty_transcript_fallback(BrainProvider::DeepSeek, false, true, false, true),
            EmptyTranscriptDecision::ShowHint(DEEPSEEK_ASR_WARMING_HINT)
        );

        // DeepSeek after SenseVoice loads: PTT shows unclear hint, Hands-Free clears silently.
        assert_eq!(
            decide_empty_transcript_fallback(BrainProvider::DeepSeek, true, false, true, true),
            EmptyTranscriptDecision::ShowHint(UNCLEAR_SPEECH_HINT)
        );
        assert_eq!(
            decide_empty_transcript_fallback(BrainProvider::DeepSeek, true, true, true, true),
            EmptyTranscriptDecision::ClearTransientSilently
        );

        // Hands-Free background noise / silent frames clear transient captions with zero spam.
        assert_eq!(
            decide_empty_transcript_fallback(
                BrainProvider::AntigravityAcp,
                true,
                true,
                true,
                true,
            ),
            EmptyTranscriptDecision::ClearTransientSilently
        );
        assert_eq!(
            decide_empty_transcript_fallback(
                BrainProvider::AntigravityAcp,
                true,
                true,
                false,
                true,
            ),
            EmptyTranscriptDecision::ClearTransientSilently
        );
        assert_eq!(
            decide_empty_transcript_fallback(
                BrainProvider::AntigravityAcp,
                false,
                true,
                false,
                true,
            ),
            EmptyTranscriptDecision::ClearTransientSilently
        );

        // Realtime providers NEVER take raw WAV fallback.
        for provider in [
            BrainProvider::DomesticRealtime,
            BrainProvider::GoogleGeminiLive,
        ] {
            for asr_loaded in [false, true] {
                for hands_free in [false, true] {
                    for has_audible in [false, true] {
                        assert_ne!(
                            decide_empty_transcript_fallback(
                                provider,
                                asr_loaded,
                                hands_free,
                                has_audible,
                                true,
                            ),
                            EmptyTranscriptDecision::ForwardAudibleWavToBrain
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn empty_transcript_guard_pairs_with_wav_has_audible_signal() {
        let silent_pcm = vec![0i16; 16_000 / 2]; // 500ms digital silence
        let silent_wav = skydive_voice::dsp::encode_wav_pcm16(&silent_pcm, 16_000, 1);
        assert!(!skydive_voice::wav_has_audible_signal(&silent_wav));
        assert_eq!(
            decide_empty_transcript_fallback(
                BrainProvider::AntigravityAcp,
                false,
                false,
                skydive_voice::wav_has_audible_signal(&silent_wav),
                true,
            ),
            EmptyTranscriptDecision::ShowHint(SILENT_MIC_HINT)
        );

        // Soft audible voice tone (~0.02 RMS) passes audibility check cleanly.
        let audible_pcm: Vec<i16> = (0..8_000)
            .map(|i| ((i as f32 * 0.12).sin() * 900.0) as i16)
            .collect();
        let audible_wav = skydive_voice::dsp::encode_wav_pcm16(&audible_pcm, 16_000, 1);
        assert!(skydive_voice::wav_has_audible_signal(&audible_wav));
        assert_eq!(
            decide_empty_transcript_fallback(
                BrainProvider::AntigravityAcp,
                false,
                false,
                skydive_voice::wav_has_audible_signal(&audible_wav),
                true,
            ),
            EmptyTranscriptDecision::ForwardAudibleWavToBrain
        );
        assert_eq!(
            decide_empty_transcript_fallback(
                BrainProvider::AntigravityAcp,
                true,
                false,
                skydive_voice::wav_has_audible_signal(&audible_wav),
                true,
            ),
            EmptyTranscriptDecision::ShowHint(UNCLEAR_SPEECH_HINT)
        );
    }

    #[test]
    fn silent_capture_hint_and_state_transitions_and_260ms_timer_guard() {
        // Duration threshold: < 220ms clears transient silently; >= 220ms shows device-aware hint.
        assert_eq!(
            decide_silent_capture_outcome(0, true),
            SilentCaptureOutcome::ClearTransient
        );
        assert_eq!(
            decide_silent_capture_outcome(219, false),
            SilentCaptureOutcome::ClearTransient
        );
        assert_eq!(
            decide_silent_capture_outcome(220, true),
            SilentCaptureOutcome::ShowHint(SILENT_MIC_HINT)
        );
        assert_eq!(
            decide_silent_capture_outcome(850, false),
            SilentCaptureOutcome::ShowHint(NO_MIC_DEVICE_HINT)
        );

        // Listening -> Idle with helpful muted-mic hint, and 260ms SpeechEnded timer must NOT clear it.
        let speech_session_id = AtomicU64::new(7);
        let ended_session = speech_session_id.load(Ordering::Acquire);
        let mut state = AgentState::Listening;
        let mut subtitle = "正在聆听...".to_string();

        // Simulate SilentCapture arriving right after SpeechEnded.
        speech_session_id.fetch_add(1, Ordering::AcqRel);
        let delta = apply_silent_capture_state(
            &mut state,
            &mut subtitle,
            decide_silent_capture_outcome(600, true),
        );
        assert_eq!(state, AgentState::Idle);
        assert_eq!(subtitle, SILENT_MIC_HINT);
        assert_eq!(delta.as_deref(), Some(SILENT_MIC_HINT));

        // Simulate 260ms SpeechEnded fallback timer waking up afterward: both session check and
        // Listening check prevent it from overwriting the muted-mic hint!
        if speech_session_id.load(Ordering::Acquire) == ended_session
            && state == AgentState::Listening
            && subtitle == "正在聆听..."
        {
            state = AgentState::Idle;
            subtitle.clear();
        }
        assert_eq!(state, AgentState::Idle);
        assert_eq!(subtitle, SILENT_MIC_HINT);

        // Thinking -> Idle when no active mic is detected.
        let mut st_thinking = AgentState::Thinking;
        let mut sub_thinking = "…".to_string();
        let delta2 = apply_silent_capture_state(
            &mut st_thinking,
            &mut sub_thinking,
            decide_silent_capture_outcome(300, false),
        );
        assert_eq!(st_thinking, AgentState::Idle);
        assert_eq!(sub_thinking, NO_MIC_DEVICE_HINT);
        assert_eq!(delta2.as_deref(), Some(NO_MIC_DEVICE_HINT));

        // Accidental brief tap (< 220ms) clears transient captions without caption spam.
        let mut st_tap = AgentState::Listening;
        let mut sub_tap = "正在聆听...".to_string();
        assert_eq!(
            apply_silent_capture_state(
                &mut st_tap,
                &mut sub_tap,
                decide_silent_capture_outcome(120, true),
            ),
            Some(String::new())
        );
        assert_eq!(st_tap, AgentState::Idle);
        assert!(sub_tap.is_empty());

        // Brief tap must NOT erase a non-transient subtitle (e.g., previous answer).
        let mut st_prev = AgentState::Listening;
        let mut sub_prev = "已为你打开浏览器".to_string();
        assert_eq!(
            apply_silent_capture_state(
                &mut st_prev,
                &mut sub_prev,
                decide_silent_capture_outcome(120, true),
            ),
            None
        );
        assert_eq!(st_prev, AgentState::Idle);
        assert_eq!(sub_prev, "已为你打开浏览器");

        // Stopped / emergency-stop state must NOT be clobbered by a late SilentCapture.
        let mut st_stopped = AgentState::Stopped;
        let mut sub_stopped = "已急停".to_string();
        assert_eq!(
            apply_silent_capture_state(
                &mut st_stopped,
                &mut sub_stopped,
                decide_silent_capture_outcome(600, true),
            ),
            None
        );
        assert_eq!(st_stopped, AgentState::Stopped);
        assert_eq!(sub_stopped, "已急停");
    }

    #[test]
    fn voice_engine_wiring_propagates_and_normalizes_preferred_input_device() {
        let initial_pref = config_store::normalize_preferred_input_device(Some(
            "  HyperX Virtual Surround Sound  ".into(),
        ));
        let voice = VoiceEngine::new(VoiceConfig {
            trigger_mode: VoiceTriggerMode::PushToTalkRightAlt,
            capture: CaptureConfig {
                preferred_input_device: initial_pref.clone(),
                ..CaptureConfig::default()
            },
            disable_hardware_audio: true,
            ..VoiceConfig::default()
        });
        assert_eq!(
            voice.preferred_input_device().as_deref(),
            Some("HyperX Virtual Surround Sound")
        );
        assert_eq!(voice.active_input_device_name(), None);

        // Hot-updating to whitespace normalizes cleanly to None (auto-follow system default).
        voice
            .set_preferred_input_device(config_store::normalize_preferred_input_device(Some(
                "   ".into(),
            )))
            .expect("set_preferred_input_device");
        assert_eq!(voice.preferred_input_device(), None);
    }
}

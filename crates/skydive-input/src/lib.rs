//! `skydive-input`: Native Win32 magic-tagged mouse/keyboard automation,
//! Bezier smooth cursor glide & smooth drag, lossless clipboard Chinese input,
//! per-step foreground window focus verification, 1ms zero-false-positive hardware
//! emergency-stop hook, UIPI elevation probe + `runas` relaunch, and local
//! millisecond two-tier safety rules.

pub mod hook;
pub mod protection;
pub mod safety;
pub mod win32_input;

use skydive_protocol::{
    ActionBatch, DesktopAction, ElevationStatus, EmergencyStopEvent, MediaCommand, MouseButton,
    RiskLevel, ScreenPoint, StopReason,
};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use thiserror::Error;

pub use hook::{last_physical_input_ms, GlobalHookHandle, HookGuard};
pub use protection::{
    classify_foreground_signals, inspect_foreground_protection, ForegroundSignals,
    NotificationState, RectBounds,
};
pub use win32_input::{
    last_launch_was_already_running, reset_last_launch_already_running, HighResTimerGuard,
    SmtcSessionSnapshot,
};

/// Enter a scoped 1ms Windows multimedia timer resolution guard (`timeBeginPeriod(1)` ->
/// `timeEndPeriod(1)` on drop) for active input flight with 0% idle power impact.
pub fn enter_high_res_timer() -> HighResTimerGuard {
    HighResTimerGuard::enter()
}

/// Unique extra-info signature stamped onto every synthetic `SendInput` event
/// emitted by Antigravity Skydive so the low-level hook never confuses AI
/// motion with genuine physical human mouse/keyboard takeover.
pub const SKYDIVE_MAGIC_TAG: usize = 0x534B_5944_4956_4501;

#[derive(Debug, Error)]
pub enum InputError {
    #[error("execution aborted by emergency stop: {0}")]
    Aborted(String),
    #[error("high-risk action requires user confirmation: {0}")]
    NeedsConfirmation(String),
    #[error("foreground window is elevated (UIPI); run as administrator to control '{0}'")]
    ElevationRequired(String),
    #[error("[PROTECTED_INPUT] {0}")]
    ProtectedInput(String),
    #[error("foreground window focus changed unexpectedly: expected '{expected}', got '{actual}'")]
    FocusChanged { expected: String, actual: String },
    #[error("win32 input error: {0}")]
    Win32(String),
    #[error("clipboard error: {0}")]
    Clipboard(String),
}

/// Shared runtime guard coordinating 1ms hook aborts and active-flight state.
#[derive(Debug, Clone)]
pub struct SafetyController {
    abort_flag: Arc<AtomicBool>,
    ai_acting: Arc<AtomicBool>,
    armed: Arc<AtomicBool>,
    awaiting_confirm: Arc<AtomicBool>,
}

impl Default for SafetyController {
    fn default() -> Self {
        Self::new()
    }
}

impl SafetyController {
    pub fn new() -> Self {
        Self {
            abort_flag: Arc::new(AtomicBool::new(false)),
            ai_acting: Arc::new(AtomicBool::new(false)),
            armed: Arc::new(AtomicBool::new(true)),
            awaiting_confirm: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn is_aborted(&self) -> bool {
        self.abort_flag.load(Ordering::SeqCst)
    }

    pub fn trigger_abort(&self) {
        self.abort_flag.store(true, Ordering::SeqCst);
        self.ai_acting.store(false, Ordering::SeqCst);
    }

    pub fn reset_abort(&self) {
        self.abort_flag.store(false, Ordering::SeqCst);
    }

    pub fn set_ai_acting(&self, acting: bool) {
        self.ai_acting.store(acting, Ordering::SeqCst);
    }

    pub fn is_ai_acting(&self) -> bool {
        self.ai_acting.load(Ordering::SeqCst)
    }

    pub fn set_armed(&self, armed: bool) {
        self.armed.store(armed, Ordering::SeqCst);
    }

    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::SeqCst)
    }

    pub fn set_awaiting_confirm(&self, awaiting: bool) {
        self.awaiting_confirm.store(awaiting, Ordering::SeqCst);
    }

    pub fn is_awaiting_confirm(&self) -> bool {
        self.awaiting_confirm.load(Ordering::SeqCst)
    }
}

/// Events emitted by the dedicated Win32 low-level hook thread.
#[derive(Debug, Clone)]
pub enum HookSignal {
    EmergencyStop(EmergencyStopEvent),
    PushToTalkChanged(bool),
    ConfirmApproveShortcut,
    ConfirmRejectShortcut,
}

/// Inspect foreground window elevation status (Windows UIPI guard).
pub fn foreground_elevation() -> ElevationStatus {
    win32_input::check_foreground_elevation()
}

/// Read current foreground window title.
pub fn foreground_window_title() -> String {
    win32_input::get_foreground_window_title()
}

/// Returns `true` if the current process is already running elevated as Administrator.
pub fn is_self_elevated() -> bool {
    win32_input::is_self_elevated()
}

/// Read current cursor coordinates in virtual desktop pixels.
pub fn cursor_position() -> ScreenPoint {
    win32_input::get_cursor_pos()
}

/// Case-insensitive trimmed substring match between expected `target_window_title`
/// and the live foreground window title. Empty/whitespace expected matches any window.
pub fn window_title_matches(expected: &str, actual: &str) -> bool {
    let exp = expected.trim();
    if exp.is_empty() {
        return true;
    }
    actual.trim().to_lowercase().contains(&exp.to_lowercase())
}

/// Verify UIPI elevation and optional expected foreground window title before an input step.
pub fn verify_step_focus(
    expected_title: Option<&str>,
    actual_title: &str,
    foreground_elevated: bool,
    self_elevated: bool,
) -> Result<(), InputError> {
    if foreground_elevated && !self_elevated {
        return Err(InputError::ElevationRequired(actual_title.to_string()));
    }
    if let Some(expected) = expected_title {
        if !window_title_matches(expected, actual_title) {
            return Err(InputError::FocusChanged {
                expected: expected.to_string(),
                actual: actual_title.to_string(),
            });
        }
    }
    Ok(())
}

/// Smoothly drag from `from` to `to` while holding `button`, with 1ms abort checks and
/// guaranteed mouse-button release on abort/error.
pub fn drag_mouse_smooth<F>(
    from: ScreenPoint,
    to: ScreenPoint,
    button: MouseButton,
    duration_ms: u32,
    controller: &SafetyController,
    mut on_cursor: F,
) -> Result<(), InputError>
where
    F: FnMut(f64, f64, bool),
{
    let elev = foreground_elevation();
    if elev.foreground_elevated && !elev.self_elevated {
        return Err(InputError::ElevationRequired(elev.foreground_title));
    }
    controller.reset_abort();
    controller.set_ai_acting(true);
    let res = win32_input::drag_mouse_smooth(
        from,
        to,
        button,
        duration_ms,
        controller,
        &mut on_cursor,
    );
    controller.set_ai_acting(false);
    res
}

/// Smoothly draw a continuous polyline path while holding `button`, with ~120Hz interpolation,
/// 1ms abort checks, and guaranteed RAII mouse-button release on abort/error.
pub fn draw_path_smooth<F>(
    points: &[ScreenPoint],
    button: MouseButton,
    duration_ms: u32,
    controller: &SafetyController,
    mut on_cursor: F,
) -> Result<(), InputError>
where
    F: FnMut(f64, f64, bool),
{
    let elev = foreground_elevation();
    if elev.foreground_elevated && !elev.self_elevated {
        return Err(InputError::ElevationRequired(elev.foreground_title));
    }
    controller.reset_abort();
    controller.set_ai_acting(true);
    let res = win32_input::draw_path_smooth(
        points,
        button,
        duration_ms,
        controller,
        &mut on_cursor,
    );
    controller.set_ai_acting(false);
    res
}

/// Smoothly scroll at an optional position using stepped wheel increments with 1ms abort checks.
pub fn scroll_mouse_smooth<F>(
    at: Option<ScreenPoint>,
    delta_x: i32,
    delta_y: i32,
    steps: u32,
    controller: &SafetyController,
    mut on_cursor: F,
) -> Result<(), InputError>
where
    F: FnMut(f64, f64, bool),
{
    let elev = foreground_elevation();
    if elev.foreground_elevated && !elev.self_elevated {
        return Err(InputError::ElevationRequired(elev.foreground_title));
    }
    let _timer = enter_high_res_timer();
    if let Some(pt) = at {
        let glide = win32_input::adaptive_glide_duration_ms(win32_input::get_cursor_pos(), pt, 48);
        win32_input::move_mouse_smooth(pt, glide, controller, &mut on_cursor)?;
    }
    win32_input::scroll_mouse_smooth(delta_x, delta_y, steps, controller)
}

/// Relaunch the current process with Windows Administrator privileges (`ShellExecuteW("runas")`)
/// so the user can one-click elevate when encountering a UIPI-protected admin window.
pub fn relaunch_as_admin() -> Result<(), InputError> {
    win32_input::relaunch_as_admin()
}

/// Relaunch a specific executable path with Windows Administrator privileges (`ShellExecuteW("runas")`).
pub fn relaunch_exe_as_admin(exe_path: &Path, args: &[String]) -> Result<(), InputError> {
    win32_input::relaunch_exe_as_admin(exe_path, args)
}

/// Find a running visible/minimized window by Chinese/English title or process alias,
/// restore it if minimized, and bring it reliably to the foreground.
pub fn focus_window_by_title(query: &str) -> Result<String, InputError> {
    win32_input::focus_window_by_title(query)
}

/// Switch immediately to a running app window if already open (when `args` is empty),
/// or launch the app cleanly via Win32 `ShellExecuteExW("open", ...)` with smart alias resolution
/// and an abortable window-ready wait (up to 2500ms + 180ms initial render settle).
pub fn launch_app_or_focus_abortable(
    name: &str,
    args: &[String],
    controller: Option<&SafetyController>,
) -> Result<String, InputError> {
    win32_input::launch_app_or_focus_abortable(name, args, controller)
}

/// Switch immediately to a running app window if already open (when `args` is empty),
/// or launch the app cleanly via Win32 `ShellExecuteExW("open", ...)` with smart alias resolution.
pub fn launch_app_or_focus(name: &str, args: &[String]) -> Result<String, InputError> {
    win32_input::launch_app_or_focus(name, args)
}

/// Validate an `http://` or `https://` URL and open it in the default browser.
pub fn open_url(url: &str) -> Result<(), InputError> {
    win32_input::open_url(url)
}

/// Inspect active Windows WinRT SMTC media sessions without modifying playback state.
pub fn list_smtc_sessions() -> Result<Vec<SmtcSessionSnapshot>, InputError> {
    win32_input::list_smtc_sessions()
}

/// Send a targeted media control command using Windows WinRT SMTC (falling back safely to
/// magic-tagged hardware keys when appropriate), avoiding browser SMTC hijacking.
pub fn send_media_command_targeted(
    cmd: MediaCommand,
    target_app: Option<&str>,
) -> Result<(), InputError> {
    win32_input::send_media_command_targeted(cmd, target_app)
}

/// Send a media/volume command via SMTC or magic-tagged Win32 hardware keys.
pub fn send_media_command(cmd: MediaCommand) -> Result<(), InputError> {
    win32_input::send_media_command(cmd)
}

fn is_focus_independent_action(action: &DesktopAction) -> bool {
    matches!(
        action,
        DesktopAction::Annotate { .. }
            | DesktopAction::Wait { .. }
            | DesktopAction::LaunchApp { .. }
            | DesktopAction::FocusWindow { .. }
            | DesktopAction::OpenUrl { .. }
            | DesktopAction::MediaControl { .. }
    )
}

fn is_focus_changing_action(action: &DesktopAction) -> bool {
    matches!(
        action,
        DesktopAction::LaunchApp { .. }
            | DesktopAction::FocusWindow { .. }
            | DesktopAction::OpenUrl { .. }
    )
}

/// Return the focus-settle delay (ms) required before `TypeText` fires `Ctrl+V`
/// when it immediately follows an action that changes input focus (Click, Hotkey,
/// FocusWindow, LaunchApp), so Chromium/Edge/WeChat finishes focusing the text box.
pub(crate) fn pre_type_text_settle_ms(prev_action: Option<&DesktopAction>) -> u64 {
    match prev_action {
        Some(
            DesktopAction::Click { .. }
            | DesktopAction::FocusWindow { .. }
            | DesktopAction::LaunchApp { .. },
        ) => 90,
        Some(DesktopAction::Hotkey { .. }) => 55,
        _ => 0,
    }
}

/// Returns `true` if pre-batch focus/UIPI validation should run before executing the batch.
/// Skips pre-batch validation when the batch contains no direct pointer/keyboard input actions
/// OR intentionally switches/launches a window before the first pointer/keyboard input action.
fn batch_needs_prebatch_focus_check(actions: &[DesktopAction]) -> bool {
    for act in actions {
        if matches!(
            act,
            DesktopAction::Annotate { .. } | DesktopAction::Wait { .. }
        ) {
            continue;
        }
        if is_focus_changing_action(act) {
            return false;
        }
        if !is_focus_independent_action(act) {
            return true;
        }
    }
    false
}

/// Execute an `ActionBatch` step-by-step with:
/// - Pre-batch UIPI + two-tier local high-risk safety checks,
/// - Per-step 1ms emergency-stop checks,
/// - Per-step foreground window title/focus & UIPI verification (cleanly aborts mid-batch
///   with `InputError::FocusChanged` if `target_window_title` is set and focus switches away).
pub fn execute_batch<F, O>(
    batch: &ActionBatch,
    controller: &SafetyController,
    on_cursor: F,
    on_overlay: O,
) -> Result<(), InputError>
where
    F: FnMut(f64, f64, bool),
    O: FnMut(skydive_protocol::OverlayCommand),
{
    execute_batch_with_options(batch, controller, false, on_cursor, on_overlay)
}

/// Unified batch executor handling ALL `DesktopAction` variants (`Drag`, `DrawPath`, targeted
/// `MediaControl`, abortable window-ready `LaunchApp`, etc.). Pass `skip_risk_check = true`
/// ONLY after explicit user confirmation in the top capsule.
pub fn execute_batch_with_options<F, O>(
    batch: &ActionBatch,
    controller: &SafetyController,
    skip_risk_check: bool,
    on_cursor: F,
    on_overlay: O,
) -> Result<(), InputError>
where
    F: FnMut(f64, f64, bool),
    O: FnMut(skydive_protocol::OverlayCommand),
{
    execute_batch_with_probe(
        batch,
        controller,
        skip_risk_check,
        foreground_elevation,
        on_cursor,
        on_overlay,
    )
}

fn execute_batch_with_probe<P, F, O>(
    batch: &ActionBatch,
    controller: &SafetyController,
    skip_risk_check: bool,
    mut probe_elevation: P,
    mut on_cursor: F,
    mut on_overlay: O,
) -> Result<(), InputError>
where
    P: FnMut() -> ElevationStatus,
    F: FnMut(f64, f64, bool),
    O: FnMut(skydive_protocol::OverlayCommand),
{
    reset_last_launch_already_running();

    let elev = probe_elevation();
    if batch_needs_prebatch_focus_check(&batch.actions) {
        verify_step_focus(
            batch.target_window_title.as_deref(),
            &elev.foreground_title,
            elev.foreground_elevated,
            elev.self_elevated,
        )?;
    }

    if !skip_risk_check {
        let check = safety::evaluate_batch_risk(batch, &elev.foreground_title);
        if check.level == RiskLevel::HighRisk {
            return Err(InputError::NeedsConfirmation(check.reason));
        }
    }

    controller.reset_abort();
    controller.set_ai_acting(true);

    let mut active_target_title = batch.target_window_title.clone();

    let result = (|| {
        let _timer = enter_high_res_timer();
        let mut prev_action: Option<&DesktopAction> = None;
        for act in &batch.actions {
            if controller.is_aborted() {
                return Err(InputError::Aborted("收到 1ms 急停信号".into()));
            }

            // Per-step focus & UIPI verification only for direct pointer/keyboard actions.
            // System actions (`LaunchApp`, `FocusWindow`, `OpenUrl`, `MediaControl`) intentionally
            // switch focus or emit targeted media commands and must NOT fail on the old foreground window.
            if !is_focus_independent_action(act) {
                let step_elev = probe_elevation();
                verify_step_focus(
                    active_target_title.as_deref(),
                    &step_elev.foreground_title,
                    step_elev.foreground_elevated,
                    step_elev.self_elevated,
                )?;
            }

            match act {
                DesktopAction::MoveMouse { to, duration_ms } => {
                    win32_input::move_mouse_smooth(*to, *duration_ms, controller, &mut on_cursor)?;
                }
                DesktopAction::Click { at, button, double } => {
                    let glide = win32_input::adaptive_glide_duration_ms(
                        win32_input::get_cursor_pos(),
                        *at,
                        62,
                    );
                    win32_input::move_mouse_smooth(*at, glide, controller, &mut on_cursor)?;
                    on_cursor(at.x as f64, at.y as f64, true);
                    win32_input::click_mouse(*button, *double)?;
                    on_cursor(at.x as f64, at.y as f64, false);
                }
                DesktopAction::Drag {
                    from,
                    to,
                    button,
                    duration_ms,
                } => {
                    win32_input::drag_mouse_smooth(
                        *from,
                        *to,
                        *button,
                        *duration_ms,
                        controller,
                        &mut on_cursor,
                    )?;
                }
                DesktopAction::DrawPath {
                    points,
                    button,
                    duration_ms,
                } => {
                    win32_input::draw_path_smooth(
                        points,
                        *button,
                        *duration_ms,
                        controller,
                        &mut on_cursor,
                    )?;
                }
                DesktopAction::Scroll {
                    at,
                    delta_x,
                    delta_y,
                } => {
                    if let Some(pt) = at {
                        let glide = win32_input::adaptive_glide_duration_ms(
                            win32_input::get_cursor_pos(),
                            *pt,
                            48,
                        );
                        win32_input::move_mouse_smooth(*pt, glide, controller, &mut on_cursor)?;
                    }
                    let magnitude = delta_x.abs().max(delta_y.abs());
                    if magnitude >= 240 {
                        let steps = ((magnitude / 120) as u32).clamp(2, 8);
                        win32_input::scroll_mouse_smooth(*delta_x, *delta_y, steps, controller)?;
                    } else {
                        win32_input::scroll_mouse(*delta_x, *delta_y)?;
                    }
                }
                DesktopAction::TypeText { text, press_enter } => {
                    let settle_ms = pre_type_text_settle_ms(prev_action);
                    if settle_ms > 0 {
                        win32_input::sleep_abortable_1ms(
                            std::time::Duration::from_millis(settle_ms),
                            controller,
                            "输入前聚焦等待阶段收到急停",
                        )?;
                    }
                    win32_input::type_text_lossless(text, *press_enter, controller)?;
                }
                DesktopAction::Hotkey { keys } => {
                    win32_input::send_hotkey(keys)?;
                }
                DesktopAction::Wait { ms } => {
                    let steps = (*ms / 15).max(1);
                    let slice = std::time::Duration::from_millis((*ms / steps).max(1));
                    for _ in 0..steps {
                        if controller.is_aborted() {
                            return Err(InputError::Aborted("等待阶段收到急停".into()));
                        }
                        std::thread::sleep(slice);
                    }
                }
                DesktopAction::Annotate { command } => {
                    on_overlay(command.clone());
                }
                DesktopAction::LaunchApp { name, args } => {
                    let _ = win32_input::launch_app_or_focus_abortable(
                        name,
                        args,
                        Some(controller),
                    )?;
                    active_target_title = None;
                }
                DesktopAction::FocusWindow { title_contains } => {
                    let _ = win32_input::focus_window_by_title(title_contains)?;
                    active_target_title = None;
                }
                DesktopAction::OpenUrl { url } => {
                    win32_input::open_url(url)?;
                    active_target_title = None;
                }
                DesktopAction::MediaControl {
                    command,
                    target_app,
                } => {
                    win32_input::send_media_command_targeted(*command, target_app.as_deref())?;
                }
            }

            if !matches!(act, DesktopAction::Annotate { .. }) {
                prev_action = Some(act);
            }
        }
        Ok(())
    })();

    controller.set_ai_acting(false);
    result
}

/// Helper to build an `EmergencyStopEvent` with a human-friendly Chinese message.
pub fn make_stop_event(reason: StopReason) -> EmergencyStopEvent {
    let message = match reason {
        StopReason::UserMouseTakeover => "检测到你移动了鼠标，AI 已在 1 毫秒内松手急停",
        StopReason::DoubleEscape => "检测到连按两下 Esc，AI 已在 1 毫秒内急停",
        StopReason::CapsuleStopButton => "已通过顶部胶囊按钮立即停止",
        StopReason::VoiceInterrupt => "检测到你的语音打断，已立即停止",
        StopReason::ExternalCancel => "收到外部取消指令，已立即停止",
    }
    .to_string();

    EmergencyStopEvent {
        reason,
        message,
        timestamp_ms: skydive_protocol::now_ms(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skydive_protocol::OverlayCommand;
    use std::cell::Cell;

    #[test]
    fn window_title_matching_handles_case_and_substrings() {
        assert!(window_title_matches("设置", "系统设置 - Windows"));
        assert!(window_title_matches("chrome", "Antigravity - Google Chrome"));
        assert!(window_title_matches("   ", "任意窗口"));
        assert!(!window_title_matches("微信", "任务管理器"));
    }

    #[test]
    fn verify_step_focus_detects_uipi_and_focus_switch() {
        assert!(verify_step_focus(Some("记事本"), "无标题 - 记事本", false, false).is_ok());

        let err = verify_step_focus(Some("记事本"), "Google Chrome", false, false).unwrap_err();
        assert!(matches!(
            err,
            InputError::FocusChanged { expected, actual }
                if expected == "记事本" && actual == "Google Chrome"
        ));

        let uipi = verify_step_focus(Some("任务管理器"), "任务管理器", true, false).unwrap_err();
        assert!(matches!(uipi, InputError::ElevationRequired(t) if t == "任务管理器"));

        // If self is also elevated, elevated foreground window is permitted.
        assert!(verify_step_focus(Some("任务管理器"), "任务管理器", true, true).is_ok());
    }

    #[test]
    fn execute_batch_aborts_cleanly_when_foreground_switches_mid_batch() {
        let controller = SafetyController::new();
        let batch = ActionBatch {
            batch_id: "focus-mid-batch".into(),
            intent: "在记事本里等待后切换".into(),
            target_window_title: Some("记事本".into()),
            risk_hint: RiskLevel::Safe,
            continue_after: false,
            actions: vec![
                DesktopAction::Annotate {
                    command: OverlayCommand::Clear { id: None },
                },
                DesktopAction::Wait { ms: 5 },
                // Step 3 requires focus verification and simulates a sudden popup switch before firing!
                DesktopAction::Hotkey { keys: vec![] },
            ],
        };

        let call_count = Cell::new(0u32);
        let mut overlays_seen = 0usize;
        let res = execute_batch_with_probe(
            &batch,
            &controller,
            false,
            || {
                let n = call_count.get();
                call_count.set(n + 1);
                if n == 0 {
                    // Initial pre-batch check sees the expected window.
                    ElevationStatus {
                        foreground_title: "测试.txt - 记事本".into(),
                        foreground_elevated: false,
                        self_elevated: false,
                    }
                } else {
                    // Mid-batch check sees an unexpected popup took foreground focus!
                    ElevationStatus {
                        foreground_title: "突发弹窗 - 其他应用".into(),
                        foreground_elevated: false,
                        self_elevated: false,
                    }
                }
            },
            |_, _, _| {},
            |_| overlays_seen += 1,
        );

        assert_eq!(overlays_seen, 1);
        assert!(!controller.is_ai_acting());
        assert!(matches!(
            res,
            Err(InputError::FocusChanged { expected, actual })
                if expected == "记事本" && actual.contains("突发弹窗")
        ));
    }

    #[test]
    fn windows_arg_quoting_handles_spaces_and_quotes() {
        let formatted = win32_input::format_windows_args(&[
            "--flag".into(),
            "C:\\Program Files\\Skydive\\app.exe".into(),
            "say \"hi\"".into(),
        ]);
        assert_eq!(
            formatted,
            "--flag \"C:\\Program Files\\Skydive\\app.exe\" \"say \\\"hi\\\"\""
        );
    }

    #[test]
    fn relaunch_nonexistent_exe_returns_clean_error() {
        let missing = Path::new("C:\\nonexistent_skydive_path_12345\\missing.exe");
        let res = relaunch_exe_as_admin(missing, &[]);
        assert!(res.is_err());
    }

    #[test]
    fn app_alias_window_scoring_covers_chinese_and_english_apps() {
        assert!(win32_input::score_window_candidate(
            "qq音乐",
            "QQ音乐",
            "QQMusic",
            "TXGuiFoundation",
            false,
            false
        )
        .is_some());

        assert!(win32_input::score_window_candidate(
            "谷歌浏览器",
            "Antigravity - Google Chrome",
            "chrome",
            "Chrome_WidgetWin_1",
            false,
            false
        )
        .is_some());

        // "浏览器" matches both chrome and msedge, preferring chrome slightly when both exist.
        let chrome_score = win32_input::score_window_candidate(
            "浏览器",
            "New Tab - Google Chrome",
            "chrome",
            "Chrome_WidgetWin_1",
            false,
            false,
        )
        .unwrap();
        let edge_score = win32_input::score_window_candidate(
            "浏览器",
            "New Tab - Microsoft Edge",
            "msedge",
            "Chrome_WidgetWin_1",
            false,
            false,
        )
        .unwrap();
        assert!(chrome_score > edge_score);

        // Weixin / WeChat 4.x & 3.x aliases.
        assert!(win32_input::score_window_candidate(
            "微信",
            "微信",
            "Weixin",
            "Qt51514QWindowIcon",
            false,
            false
        )
        .is_some());

        // NetEase CloudMusic.
        assert!(win32_input::score_window_candidate(
            "网易云",
            "网易云音乐",
            "cloudmusic",
            "OrpheusBrowserHost",
            false,
            false
        )
        .is_some());

        // Settings inside ApplicationFrameHost must require matching title, not match Calculator!
        assert!(win32_input::score_window_candidate(
            "设置",
            "设置",
            "ApplicationFrameHost",
            "ApplicationFrameWindow",
            false,
            false
        )
        .is_some());
        assert!(win32_input::score_window_candidate(
            "设置",
            "计算器",
            "ApplicationFrameHost",
            "ApplicationFrameWindow",
            false,
            false
        )
        .is_none());

        // Explorer desktop/taskbar must NOT match "文件管理器", only CabinetWClass!
        assert!(win32_input::score_window_candidate(
            "文件管理器",
            "Program Manager",
            "explorer",
            "Progman",
            false,
            false
        )
        .is_none());
        assert!(win32_input::score_window_candidate(
            "文件管理器",
            "此电脑",
            "explorer",
            "CabinetWClass",
            false,
            false
        )
        .is_some());

        // "qq" must NOT accidentally match QQMusic!
        assert!(win32_input::score_window_candidate(
            "qq",
            "QQ音乐",
            "QQMusic",
            "TXGuiFoundation",
            false,
            false
        )
        .is_none());

        // MS Paint aliases ("画板", "画画", "画图工具", "画图", "mspaint").
        for alias in ["画板", "画画", "画图工具", "画图", "mspaint"] {
            assert!(
                win32_input::score_window_candidate(
                    alias,
                    "无标题 - 画图",
                    "mspaint",
                    "MSPaintApp",
                    false,
                    false
                )
                .is_some(),
                "expected Paint alias '{alias}' to match mspaint"
            );
        }
    }

    #[test]
    fn polyline_sampler_preserves_vertices_and_handles_edge_cases() {
        assert!(win32_input::sample_polyline_points(&[], 40).is_empty());
        let single = vec![ScreenPoint { x: 10, y: 20 }];
        assert_eq!(win32_input::sample_polyline_points(&single, 40), single);

        let triangle = vec![
            ScreenPoint { x: 100, y: 100 },
            ScreenPoint { x: 300, y: 100 },
            ScreenPoint { x: 200, y: 280 },
            ScreenPoint { x: 100, y: 100 },
        ];
        let sampled = win32_input::sample_polyline_points(&triangle, 60);
        assert!(sampled.len() >= 50);
        assert_eq!(sampled.first(), Some(&triangle[0]));
        assert_eq!(sampled.last(), Some(&triangle[3]));
        assert!(sampled.contains(&triangle[1]));
        assert!(sampled.contains(&triangle[2]));
    }

    #[test]
    fn smtc_planner_targets_qqmusic_and_prevents_edge_douyin_hijack() {
        use win32_input::{plan_smtc_action, SmtcOp};

        let edge_playing = SmtcSessionSnapshot {
            app_id: "MSEdge".into(),
            is_playing: true,
            is_paused: false,
            is_current: true,
            can_play: true,
            can_pause: true,
            can_next: true,
            can_previous: true,
        };
        let qq_paused = SmtcSessionSnapshot {
            app_id: "QQMusic.exe".into(),
            is_playing: false,
            is_paused: true,
            is_current: false,
            can_play: true,
            can_pause: true,
            can_next: true,
            can_previous: true,
        };

        // Real-world PC scenario: Edge (Douyin) is CURRENT & Playing while QQMusic is Paused.
        // Play(target_app="qqmusic") MUST pause Edge first and Play QQMusic directly!
        let plan = plan_smtc_action(
            MediaCommand::Play,
            Some("qqmusic"),
            &[edge_playing.clone(), qq_paused.clone()],
        );
        assert_eq!(plan.pause_first_indices, vec![0]);
        assert_eq!(plan.target_ops, vec![(1, SmtcOp::Play)]);
        assert_eq!(plan.fallback_hw_key, None);

        // Next(target_app="music") MUST target QQMusic, NOT Edge!
        let next_plan = plan_smtc_action(
            MediaCommand::Next,
            Some("music"),
            &[edge_playing.clone(), qq_paused.clone()],
        );
        assert_eq!(next_plan.target_ops, vec![(1, SmtcOp::SkipNext)]);
        assert_eq!(next_plan.fallback_hw_key, None);

        // Pause(target_app=None) MUST pause Edge (the currently playing session).
        let pause_plan = plan_smtc_action(
            MediaCommand::Pause,
            None,
            &[edge_playing.clone(), qq_paused.clone()],
        );
        assert_eq!(pause_plan.target_ops, vec![(0, SmtcOp::Pause)]);
        assert_eq!(pause_plan.fallback_hw_key, None);

        // Pause(target_app=None) when ALL sessions are already paused MUST NOT send PlayPause!
        let pause_noop =
            plan_smtc_action(MediaCommand::Pause, None, std::slice::from_ref(&qq_paused));
        assert!(pause_noop.target_ops.is_empty());
        assert_eq!(pause_noop.fallback_hw_key, None);

        // When QQMusic isn't in SMTC yet AND Edge is hijacking SMTC, Play("qqmusic") focuses
        // QQMusic, pauses Edge if playing, and MUST NOT fire global VK_MEDIA_PLAY_PAUSE!
        let no_qq_edge_hijack =
            plan_smtc_action(MediaCommand::Play, Some("qqmusic"), &[edge_playing]);
        assert_eq!(no_qq_edge_hijack.pause_first_indices, vec![0]);
        assert_eq!(
            no_qq_edge_hijack.fallback_focus_app.as_deref(),
            Some("qqmusic")
        );
        assert_eq!(no_qq_edge_hijack.fallback_hw_key, None);

        // When NO SMTC sessions exist at all, Play("qqmusic") focuses QQMusic and falls back cleanly.
        let empty_play = plan_smtc_action(MediaCommand::Play, Some("qqmusic"), &[]);
        assert_eq!(empty_play.fallback_focus_app.as_deref(), Some("qqmusic"));
        assert_eq!(empty_play.fallback_hw_key, Some(MediaCommand::PlayPause));

        // Volume keys always map to hardware keys.
        let vol = plan_smtc_action(MediaCommand::VolumeUp, None, &[qq_paused]);
        assert_eq!(vol.fallback_hw_key, Some(MediaCommand::VolumeUp));
    }

    #[test]
    fn execute_batch_with_options_respects_skip_risk_check_and_handles_draw_path() {
        let controller = SafetyController::new();
        let risky_batch = ActionBatch {
            batch_id: "risk-opt".into(),
            intent: "删除临时草稿".into(),
            target_window_title: None,
            risk_hint: RiskLevel::HighRisk,
            continue_after: false,
            actions: vec![
                DesktopAction::DrawPath {
                    points: vec![],
                    button: MouseButton::Left,
                    duration_ms: 200,
                },
                DesktopAction::Annotate {
                    command: OverlayCommand::Clear { id: None },
                },
            ],
        };

        // skip_risk_check = false blocks on NeedsConfirmation.
        let blocked = execute_batch_with_probe(
            &risky_batch,
            &controller,
            false,
            || ElevationStatus {
                foreground_title: "无标题 - 画图".into(),
                foreground_elevated: false,
                self_elevated: false,
            },
            |_, _, _| {},
            |_| {},
        );
        assert!(matches!(blocked, Err(InputError::NeedsConfirmation(_))));

        // skip_risk_check = true executes approved batch cleanly (empty DrawPath is a safe no-op).
        let mut overlays = 0usize;
        let approved = execute_batch_with_probe(
            &risky_batch,
            &controller,
            true,
            || ElevationStatus {
                foreground_title: "无标题 - 画图".into(),
                foreground_elevated: false,
                self_elevated: false,
            },
            |_, _, _| {},
            |_| overlays += 1,
        );
        assert!(approved.is_ok());
        assert_eq!(overlays, 1);
    }

    #[test]
    fn open_url_validates_http_and_https_strictly() {
        assert_eq!(
            win32_input::validate_http_url("  https://www.google.com/search?q=skydive ").unwrap(),
            "https://www.google.com/search?q=skydive"
        );
        assert_eq!(
            win32_input::validate_http_url("HTTP://localhost:8080").unwrap(),
            "HTTP://localhost:8080"
        );
        assert!(win32_input::validate_http_url("javascript:alert(1)").is_err());
        assert!(win32_input::validate_http_url("file:///C:/Windows/System32/cmd.exe").is_err());
        assert!(win32_input::validate_http_url("https://").is_err());
        assert!(win32_input::validate_http_url("https://example.com\nfoo").is_err());
        assert!(open_url("ftp://example.com").is_err());
    }

    #[test]
    fn system_actions_do_not_fail_on_old_foreground_focus_or_uipi() {
        assert!(!batch_needs_prebatch_focus_check(&[
            DesktopAction::LaunchApp {
                name: "qqmusic".into(),
                args: vec![],
            },
            DesktopAction::Hotkey { keys: vec![] },
        ]));
        assert!(!batch_needs_prebatch_focus_check(&[
            DesktopAction::FocusWindow {
                title_contains: "Chrome".into(),
            },
        ]));
        assert!(!batch_needs_prebatch_focus_check(&[
            DesktopAction::OpenUrl {
                url: "https://example.com".into(),
            },
        ]));
        assert!(!batch_needs_prebatch_focus_check(&[
            DesktopAction::MediaControl {
                command: MediaCommand::PlayPause,
                target_app: Some("qqmusic".into()),
            },
        ]));
        assert!(batch_needs_prebatch_focus_check(&[
            DesktopAction::Drag {
                from: ScreenPoint { x: 10, y: 10 },
                to: ScreenPoint { x: 100, y: 100 },
                button: MouseButton::Left,
                duration_ms: 200,
            },
        ]));
        assert!(batch_needs_prebatch_focus_check(&[
            DesktopAction::DrawPath {
                points: vec![ScreenPoint { x: 10, y: 10 }],
                button: MouseButton::Left,
                duration_ms: 200,
            },
        ]));
        assert!(batch_needs_prebatch_focus_check(&[
            DesktopAction::Annotate {
                command: OverlayCommand::Clear { id: None },
            },
            DesktopAction::Hotkey { keys: vec![] },
        ]));

        // Verify a batch with an invalid OpenUrl fails on URL validation (not FocusChanged / ElevationRequired!).
        let controller = SafetyController::new();
        let batch = ActionBatch {
            batch_id: "sys-skip-focus".into(),
            intent: "打开指定网页".into(),
            target_window_title: Some("完全不同的旧窗口".into()),
            risk_hint: RiskLevel::Safe,
            continue_after: false,
            actions: vec![DesktopAction::OpenUrl {
                url: "file:///invalid".into(),
            }],
        };
        let err = execute_batch_with_probe(
            &batch,
            &controller,
            false,
            || ElevationStatus {
                foreground_title: "管理员: 命令提示符".into(),
                foreground_elevated: true,
                self_elevated: false,
            },
            |_, _, _| {},
            |_| {},
        )
        .unwrap_err();
        assert!(
            matches!(err, InputError::Win32(ref m) if m.contains("仅支持 http:// 或 https://")),
            "expected URL validation error rather than focus/UIPI error, got: {err:?}"
        );
    }

    #[test]
    fn send_input_zero_returns_protected_input_error_with_chinese_reason() {
        use skydive_protocol::{ForegroundProtectionKind, ForegroundProtectionNotice};

        // Empty slice is a no-op, never flagged as blocked.
        assert!(win32_input::evaluate_send_input_result(0, 0, || None).is_ok());

        // SendInput == 0 with a detected bank security control notice.
        let bank_err = win32_input::evaluate_send_input_result(0, 2, || {
            Some(ForegroundProtectionNotice {
                kind: ForegroundProtectionKind::ProtectedSecurityControl,
                window_title: "网银登录".into(),
                message: protection::MSG_PROTECTED_SECURITY_CONTROL.into(),
                blocked_action: false,
            })
        })
        .unwrap_err();
        assert_eq!(
            bank_err.to_string(),
            format!(
                "[PROTECTED_INPUT] {}",
                protection::MSG_PROTECTED_SECURITY_CONTROL
            )
        );
        assert!(matches!(bank_err, InputError::ProtectedInput(_)));

        // SendInput == 0 when foreground probe returns None still returns clear fallback message.
        let fallback_err = win32_input::evaluate_send_input_result(0, 1, || None).unwrap_err();
        assert_eq!(
            fallback_err.to_string(),
            "[PROTECTED_INPUT] 当前窗口受系统安全限制，无法自动操作，请手动完成"
        );

        // Full delivery succeeds.
        assert!(win32_input::evaluate_send_input_result(4, 4, || None).is_ok());

        // Distance-adaptive glide durations stay snappy across short, medium, and long hops.
        let origin = ScreenPoint { x: 100, y: 100 };
        assert_eq!(
            win32_input::adaptive_glide_duration_ms(origin, ScreenPoint { x: 105, y: 102 }, 62),
            0
        );
        assert_eq!(
            win32_input::adaptive_glide_duration_ms(origin, ScreenPoint { x: 180, y: 120 }, 62),
            26
        );
        assert_eq!(
            win32_input::adaptive_glide_duration_ms(origin, ScreenPoint { x: 400, y: 200 }, 62),
            42
        );
        assert_eq!(
            win32_input::adaptive_glide_duration_ms(origin, ScreenPoint { x: 1600, y: 900 }, 62),
            60
        );
        assert_eq!(
            win32_input::adaptive_glide_duration_ms(origin, ScreenPoint { x: 1600, y: 900 }, 48),
            48
        );
    }

    #[cfg(windows)]
    #[test]
    fn live_windows_elevation_and_cursor_probe_works() {
        let _pos = cursor_position();
        let elev = foreground_elevation();
        assert_eq!(elev.self_elevated, is_self_elevated());
        assert_eq!(SKYDIVE_MAGIC_TAG, 0x534B_5944_4956_4501);
        assert!(focus_window_by_title("nonexistent_skydive_window_xyz_99999").is_err());

        // Read-only SMTC session discovery smoke check on this live PC (does not alter playback).
        let sessions = list_smtc_sessions().expect("SMTC session discovery failed");
        eprintln!(
            "[smtc-smoke] discovered {} SMTC session(s): {:?}",
            sessions.len(),
            sessions
        );
    }

    #[test]
    fn high_res_timer_guard_and_launch_already_running_tracking_work() {
        // 1) Scoped RAII timer guard acquires cleanly (nested & sequential) and restores on drop.
        {
            let outer = enter_high_res_timer();
            #[cfg(windows)]
            assert!(
                outer.is_active(),
                "timeBeginPeriod(1) should succeed on Windows"
            );
            {
                let inner = HighResTimerGuard::enter();
                #[cfg(windows)]
                assert!(inner.is_active());
                let t0 = std::time::Instant::now();
                std::thread::sleep(std::time::Duration::from_millis(1));
                eprintln!(
                    "[timer-smoke] Sleep(1) under HighResTimerGuard took {:?}",
                    t0.elapsed()
                );
            }
            #[cfg(windows)]
            assert!(outer.is_active());
        }

        // 2) LaunchApp already-running flag tracks set/reset and clears at start of execute_batch.
        reset_last_launch_already_running();
        assert!(!last_launch_was_already_running());

        win32_input::set_last_launch_already_running(true);
        assert!(last_launch_was_already_running());

        // execute_batch resets stale already-running state before running new actions.
        let controller = SafetyController::new();
        let batch = ActionBatch {
            batch_id: "reset-launch-flag".into(),
            intent: "清空旧标记".into(),
            target_window_title: None,
            risk_hint: RiskLevel::Safe,
            continue_after: false,
            actions: vec![DesktopAction::Annotate {
                command: OverlayCommand::Clear { id: None },
            }],
        };
        execute_batch_with_probe(
            &batch,
            &controller,
            false,
            || ElevationStatus {
                foreground_title: "桌面".into(),
                foreground_elevated: false,
                self_elevated: false,
            },
            |_, _, _| {},
            |_| {},
        )
        .expect("annotate batch should succeed");
        assert!(
            !last_launch_was_already_running(),
            "execute_batch must reset LAST_LAUNCH_ALREADY_RUNNING at entry"
        );

        // 3) Cached is_self_elevated() returns consistent results across repeated calls.
        let e1 = is_self_elevated();
        let e2 = is_self_elevated();
        assert_eq!(e1, e2);
    }

    #[test]
    fn oem_punctuation_hotkeys_parse_and_unknown_keys_return_error() {
        use win32_input::{parse_vk_code, resolve_hotkey_vks, send_hotkey};

        let expected = [
            ("/", 0xBF),
            ("slash", 0xBF),
            (".", 0xBE),
            ("period", 0xBE),
            ("dot", 0xBE),
            (",", 0xBC),
            ("comma", 0xBC),
            (";", 0xBA),
            ("semicolon", 0xBA),
            ("'", 0xDE),
            ("quote", 0xDE),
            ("[", 0xDB),
            ("lbracket", 0xDB),
            ("]", 0xDD),
            ("rbracket", 0xDD),
            ("\\", 0xDC),
            ("backslash", 0xDC),
            ("`", 0xC0),
            ("backtick", 0xC0),
            ("grave", 0xC0),
            ("insert", 0x2D),
            ("capslock", 0x14),
            ("printscreen", 0x2C),
        ];
        for (token, vk) in expected {
            assert_eq!(
                parse_vk_code(token),
                Some(vk),
                "expected key token '{token}' to map to 0x{vk:02X}"
            );
        }

        // Gmail search shortcut `/` and chord `Ctrl+/` resolve cleanly.
        assert_eq!(resolve_hotkey_vks(&["/".into()]).unwrap(), vec![0xBF]);
        assert_eq!(
            resolve_hotkey_vks(&["Ctrl".into(), "/".into()]).unwrap(),
            vec![0x11, 0xBF]
        );

        // Empty slice remains a safe no-op.
        assert!(resolve_hotkey_vks(&[]).unwrap().is_empty());
        assert!(send_hotkey(&[]).is_ok());

        // Unknown / unparseable key tokens MUST return Err(InputError::Win32(_)), never silent Ok(()).
        let err_single = send_hotkey(&["nonexistent_key_xyz".into()]).unwrap_err();
        assert!(matches!(err_single, InputError::Win32(_)));

        let err_chord = send_hotkey(&["Ctrl".into(), "bogus_key".into()]).unwrap_err();
        assert!(matches!(err_chord, InputError::Win32(_)));

        let err_blank = send_hotkey(&["   ".into()]).unwrap_err();
        assert!(matches!(err_blank, InputError::Win32(_)));
    }

    #[test]
    fn click_to_type_text_settle_timing_and_paste_enter_delays_are_guarded() {
        // Pre-TypeText settle timing table.
        assert_eq!(
            pre_type_text_settle_ms(Some(&DesktopAction::Click {
                at: ScreenPoint { x: 100, y: 100 },
                button: MouseButton::Left,
                double: false,
            })),
            90
        );
        assert_eq!(
            pre_type_text_settle_ms(Some(&DesktopAction::FocusWindow {
                title_contains: "Edge".into(),
            })),
            90
        );
        assert_eq!(
            pre_type_text_settle_ms(Some(&DesktopAction::LaunchApp {
                name: "wechat".into(),
                args: vec![],
            })),
            90
        );
        assert_eq!(
            pre_type_text_settle_ms(Some(&DesktopAction::Hotkey {
                keys: vec!["/".into()],
            })),
            55
        );
        assert_eq!(pre_type_text_settle_ms(Some(&DesktopAction::Wait { ms: 50 })), 0);
        assert_eq!(
            pre_type_text_settle_ms(Some(&DesktopAction::MoveMouse {
                to: ScreenPoint { x: 10, y: 20 },
                duration_ms: 40,
            })),
            0
        );
        assert_eq!(pre_type_text_settle_ms(None), 0);

        // Paste-to-Enter and async clipboard restore timing invariants.
        assert_eq!(win32_input::PASTE_TO_ENTER_DELAY_MS, 115);
        assert_eq!(win32_input::CLIPBOARD_RESTORE_DELAY_MS, 180);
        assert!(win32_input::CLIPBOARD_RESTORE_DELAY_MS > win32_input::PASTE_TO_ENTER_DELAY_MS);

        // Abort-checked sleep exits immediately when emergency stop is already triggered.
        let controller = SafetyController::new();
        controller.trigger_abort();
        let t0 = std::time::Instant::now();
        let aborted = win32_input::sleep_abortable_1ms(
            std::time::Duration::from_millis(200),
            &controller,
            "test abort",
        );
        assert!(matches!(aborted, Err(InputError::Aborted(_))));
        assert!(t0.elapsed() < std::time::Duration::from_millis(50));
    }
}

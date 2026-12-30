//! Phase-2 integration helpers bridging `skydive-vision`, `skydive-brain`,
//! `skydive-voice`, and `skydive-input` inside the single Tauri desktop engine.

use serde::Serialize;
use skydive_brain::{
    is_pixel_free_action_prompt, needs_visual_inspection, should_attach_image,
    CaptionScaleDirective,
};
use skydive_input::{InputError, SafetyController};
use skydive_protocol::{
    now_ms, ActionBatch, AgentState, BrainProvider, DangerConfirmationRequest, DesktopAction,
    OverlayCommand, RiskLevel, ScreenFrameSummary, ScreenPoint, ScreenRect,
};
use skydive_vision::{
    compute_frame_fingerprint, compute_local_patch_fingerprint, frames_differ,
    local_patches_differ, CapturedFrame, FrameFingerprint, LocalPatchFingerprint, UiTreeSnapshot,
    VisionBackend, WindowsVisionBackend,
};
use std::sync::Mutex;
use std::time::Duration;
use tracing::warn;

/// Streaming caption delta payload emitted over `skydive://caption-delta`.
#[derive(Debug, Clone, Serialize)]
pub struct CaptionDeltaPayload {
    pub text: String,
    pub reset: bool,
    pub done: bool,
}

/// Convert `CaptionScaleDirective` to the exact snake_case string expected by `CapsuleBar.tsx`.
pub fn caption_scale_str(dir: CaptionScaleDirective) -> &'static str {
    match dir {
        CaptionScaleDirective::Bigger => "bigger",
        CaptionScaleDirective::Smaller => "smaller",
        CaptionScaleDirective::SuperBig => "super_big",
        CaptionScaleDirective::Reset => "reset",
    }
}

/// Natural concise confirmation text for instant caption-scale commands.
pub fn caption_scale_reply(dir: CaptionScaleDirective) -> &'static str {
    match dir {
        CaptionScaleDirective::SuperBig => "字调到超大号了。",
        CaptionScaleDirective::Bigger => "字放大了一档。",
        CaptionScaleDirective::Smaller => "字调小了一档。",
        CaptionScaleDirective::Reset => "恢复默认字号了。",
    }
}

/// Build a zero-UIA, zero-pixel minimal `ScreenFrameSummary` (<1ms) for pure
/// pixel-free shortcut/scroll/window prompts so the brain gets live foreground title
/// and display geometry without paying UIA walk or prompt token bloat.
pub fn build_minimal_pixel_free_screen_summary() -> ScreenFrameSummary {
    let fg = skydive_vision::display::foreground_window_meta();
    let (width, height, scale_factor) = match skydive_vision::display::primary_display_info() {
        Ok(d) => (d.width.max(1) as u32, d.height.max(1) as u32, d.scale_factor),
        Err(_) => (1920, 1080, 1.0),
    };
    ScreenFrameSummary {
        width,
        height,
        scale_factor,
        foreground_title: fg.title,
        foreground_elevated: fg.elevated,
        elements: Vec::new(),
        image_base64: None,
        image_mime: None,
        image_width: None,
        image_height: None,
        captured_at_ms: now_ms(),
    }
}

/// Capture a fresh screen summary using the zero-duplicate-UIA speed optimization:
/// - If `prompt_hint` is a pure pixel-free action (`is_pixel_free_action_prompt`), skip walking
///   UIA completely and return minimal foreground + display metadata in <1ms!
/// - If `allow_image_capture == false` (e.g. text-only DeepSeek models like `deepseek-chat`),
///   skip WGC + SoM JPEG encoding completely and return the rich UIA tree directly!
/// - If `prompt_hint` ALREADY obviously requires pixels (`needs_visual_inspection`, e.g. drawing,
///   visual queries, song selection), run WGC + UIA in parallel once (0ms wasted on UIA-first!).
/// - Otherwise extract UIA once (or reuse `prefetched_ui` captured in parallel with SenseVoice!),
///   and if `should_attach_image` decides pixels are needed, call `attach_som_image_to_summary`
///   so UIA is NEVER walked twice!
pub fn capture_screen_smart_with_options(
    vision: &WindowsVisionBackend,
    prompt_hint: Option<&str>,
    provider: BrainProvider,
    mut prefetched_ui: Option<UiTreeSnapshot>,
    allow_image_capture: bool,
) -> Option<ScreenFrameSummary> {
    if provider.uses_local_voice_pipeline() {
        if let Some(prompt) = prompt_hint {
            // Fast branch 0: pure pixel-free action (scroll, refresh, tab/window/app/edit shortcut)
            // skips BOTH UIA tree walk and screenshot upload completely (<1ms) while still running
            // through the real AI with live foreground title + display metadata!
            if is_pixel_free_action_prompt(prompt) {
                return Some(build_minimal_pixel_free_screen_summary());
            }
        }

        // Fast branch 0b: text-only brain (e.g. `deepseek-chat` / `deepseek-reasoner`) skips
        // WGC + SoM JPEG encoding completely and sends only the rich UIA accessibility tree.
        if !allow_image_capture {
            if let Some(ui) = prefetched_ui.take() {
                if let Ok(fast_frame) = vision.assemble_from_precaptured_ui(ui, false) {
                    return Some(fast_frame);
                }
            }
            return vision.capture_snapshot(false).ok();
        }

        if let Some(prompt) = prompt_hint {
            // Fast branch 1: we already have a fresh UIA snapshot extracted in parallel with ASR!
            if let Some(ui) = prefetched_ui.take() {
                if needs_visual_inspection(prompt) {
                    match vision.assemble_from_precaptured_ui(ui.clone(), true) {
                        Ok(full_frame) => return Some(full_frame),
                        Err(e) => {
                            warn!("SoM image attach on prefetched UIA failed ({e}); using UIA-only");
                            return vision.assemble_from_precaptured_ui(ui, false).ok();
                        }
                    }
                }
                if let Ok(fast_frame) = vision.assemble_from_precaptured_ui(ui, false) {
                    let mut probe = fast_frame.clone();
                    probe.image_base64 = Some("1".into());
                    if !should_attach_image(Some(prompt), Some(&probe), false) {
                        return Some(fast_frame);
                    }
                    return match vision.attach_som_image_to_summary(&fast_frame) {
                        Ok(full_frame) => Some(full_frame),
                        Err(e) => {
                            warn!("SoM image upgrade failed ({e}); falling back to UIA-only frame");
                            Some(fast_frame)
                        }
                    };
                }
            }

            // Fast branch 2: prompt obviously requires pixels -> parallel WGC + UIA in one shot!
            if needs_visual_inspection(prompt) {
                return match vision.capture_snapshot(true) {
                    Ok(frame) => Some(frame),
                    Err(e) => {
                        warn!("Direct visual snapshot failed ({e}); retrying UIA-only");
                        vision.capture_snapshot(false).ok()
                    }
                };
            }

            // Fast branch 3: UIA once, upgrade with pixels ONLY if sparse/required (ZERO double UIA!).
            match vision.capture_snapshot(false) {
                Ok(fast_frame) => {
                    let mut probe = fast_frame.clone();
                    probe.image_base64 = Some("1".into());
                    if !should_attach_image(Some(prompt), Some(&probe), false) {
                        return Some(fast_frame);
                    }
                    match vision.attach_som_image_to_summary(&fast_frame) {
                        Ok(full_frame) => return Some(full_frame),
                        Err(e) => {
                            warn!("SoM image capture failed ({e}); falling back to UIA-only frame");
                            return Some(fast_frame);
                        }
                    }
                }
                Err(e) => {
                    warn!("Fast UIA capture failed ({e}); retrying with full capture");
                }
            }
        }
    }

    if let Some(ui) = prefetched_ui {
        if let Ok(frame) = vision.assemble_from_precaptured_ui(ui, allow_image_capture) {
            return Some(frame);
        }
    }

    match vision.capture_snapshot(allow_image_capture) {
        Ok(frame) => Some(frame),
        Err(e) => {
            warn!("Full vision snapshot failed ({e}); retrying UIA-only snapshot");
            vision.capture_snapshot(false).ok()
        }
    }
}

/// Convenience wrapper reusing a pre-fetched UIA snapshot with image capture enabled.
#[cfg(test)]
pub fn capture_screen_smart_with_prefetched_ui(
    vision: &WindowsVisionBackend,
    prompt_hint: Option<&str>,
    provider: BrainProvider,
    prefetched_ui: Option<UiTreeSnapshot>,
) -> Option<ScreenFrameSummary> {
    capture_screen_smart_with_options(vision, prompt_hint, provider, prefetched_ui, true)
}

/// Convenience wrapper without pre-fetched UIA snapshot.
pub fn capture_screen_smart(
    vision: &WindowsVisionBackend,
    prompt_hint: Option<&str>,
    provider: BrainProvider,
) -> Option<ScreenFrameSummary> {
    capture_screen_smart_with_options(vision, prompt_hint, provider, None, true)
}

fn bounding_rect_from_points(points: &[ScreenPoint]) -> Option<ScreenRect> {
    let first = *points.first()?;
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (first.x, first.x, first.y, first.y);
    for pt in &points[1..] {
        min_x = min_x.min(pt.x);
        max_x = max_x.max(pt.x);
        min_y = min_y.min(pt.y);
        max_y = max_y.max(pt.y);
    }
    let pad = 20;
    let x = (min_x - pad).max(8);
    let y = (min_y - pad).max(8);
    let width = ((max_x - min_x) + pad * 2).max(64);
    let height = ((max_y - min_y) + pad * 2).max(48);
    Some(ScreenRect {
        x,
        y,
        width,
        height,
    })
}

/// Best-effort target screen rectangle extracted from a high-risk `ActionBatch`
/// so the 144Hz transparent overlay can frame the dangerous control in crimson.
pub fn extract_target_rect(batch: &ActionBatch) -> Option<ScreenRect> {
    for act in &batch.actions {
        match act {
            DesktopAction::Annotate {
                command: OverlayCommand::HighlightBox { rect, .. },
            } => return Some(*rect),
            DesktopAction::Click { at, .. } | DesktopAction::MoveMouse { to: at, .. } => {
                return Some(ScreenRect {
                    x: (at.x - 72).max(8),
                    y: (at.y - 26).max(8),
                    width: 144,
                    height: 52,
                });
            }
            DesktopAction::Drag { from, to, .. } => {
                return bounding_rect_from_points(&[*from, *to]);
            }
            DesktopAction::DrawPath { points, .. } => {
                if let Some(rect) = bounding_rect_from_points(points) {
                    return Some(rect);
                }
            }
            _ => {}
        }
    }
    None
}

/// Maximum autonomous multi-step continuation depth (`continue_after == true`).
pub const MAX_CONTINUATION_STEPS: u8 = 5;

/// Delay (ms) after a `continue_after` batch completes so newly launched/focused windows settle
/// before capturing the next SoM snapshot (`LaunchApp` already waits for window-ready + render).
/// Checked in 15ms slices for 1ms-responsive abort.
pub const CONTINUATION_RENDER_DELAY_MS: u64 = 140;

/// Minimum wait (ms) after `OpenUrl` or a cold `LaunchApp` before polling foreground window title
/// readiness so freshly opened browser tabs have time to leave `"无标题"` / `"New Tab"`.
pub const CONTINUATION_WEB_LOAD_MIN_MS: u64 = 450;

/// Maximum cap (ms) for smart web-load / cold-launch continuation wait.
pub const CONTINUATION_WEB_LOAD_MAX_MS: u64 = 1600;

/// Polling cadence (ms) for checking foreground window title readiness during web-load wait.
pub const CONTINUATION_WEB_LOAD_POLL_MS: u64 = 60;

/// Recency window (ms) during which a short follow-up nudge/refinement preserves and extends
/// the previous `active_goal` instead of overwriting it.
pub const ACTIVE_GOAL_FOLLOWUP_WINDOW_MS: u64 = 90_000;

/// Wait strategy used by `schedule_continuation_turn` before capturing the next screen snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationWaitMode {
    /// Post-action settle already elapsed, or `FocusWindow` / already-running `LaunchApp`.
    AlreadySettled,
    /// Normal in-app continuation step (`CONTINUATION_RENDER_DELAY_MS = 140ms`).
    Standard,
    /// Cold `LaunchApp` or `OpenUrl`: wait >= 450ms then poll title readiness up to 1600ms.
    WebOrColdLaunch,
}

/// Returns `true` when `title` indicates a freshly opened browser tab or window is still blank
/// or loading (empty, `"无标题"`, `"Untitled"`, `"New Tab"`, `"新标签页"`, etc.).
pub fn is_loading_or_placeholder_window_title(title: &str) -> bool {
    let trimmed = title.trim_matches(|c: char| c.is_whitespace() || c == '\u{200b}');
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_lowercase();
    let first_seg = lower
        .split(" - ")
        .next()
        .unwrap_or(&lower)
        .trim_matches(|c: char| c.is_whitespace() || c == '\u{200b}');

    const PLACEHOLDERS: &[&str] = &[
        "无标题",
        "untitled",
        "new tab",
        "新标签页",
        "about:blank",
        "blank",
        "loading",
        "正在加载",
    ];
    PLACEHOLDERS
        .iter()
        .any(|p| first_seg == *p || lower == *p)
        || first_seg.starts_with("正在加载")
        || first_seg.starts_with("loading...")
}

/// Returns `true` when `batch` contains pointer or keyboard input actions where Skye's floating
/// `capsule` window should become recording-safe click-through (`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`)
/// so synthetic clicks pass straight through the orb & live captions without stealing focus.
pub fn batch_needs_click_through(batch: &ActionBatch) -> bool {
    batch.actions.iter().any(|act| {
        matches!(
            act,
            DesktopAction::Click { .. }
                | DesktopAction::MoveMouse { .. }
                | DesktopAction::Drag { .. }
                | DesktopAction::DrawPath { .. }
                | DesktopAction::Scroll { .. }
                | DesktopAction::TypeText { .. }
                | DesktopAction::Hotkey { .. }
        )
    })
}

/// Returns `true` when an individual streamed `DesktopAction` is an interactive GUI action
/// that should participate in post-action visual verification at `StreamStep::End`.
pub fn action_is_stream_verifiable(act: &DesktopAction) -> bool {
    matches!(
        act,
        DesktopAction::Click { .. }
            | DesktopAction::Drag { .. }
            | DesktopAction::TypeText { .. }
            | DesktopAction::Hotkey { .. }
    )
}

/// Extracts the first `Click` or `Drag` target point from a batch for dense local-patch diffing.
pub fn extract_click_or_drag_point(batch: &ActionBatch) -> Option<ScreenPoint> {
    for act in &batch.actions {
        match act {
            DesktopAction::Click { at, .. } => return Some(*at),
            DesktopAction::Drag { to, .. } => return Some(*to),
            _ => {}
        }
    }
    None
}

/// When an action batch finishes cleanly without any spoken model reply (`last_model_reply` is
/// absent/empty) while the subtitle is still stuck on a transient placeholder (`"「...」…"`,
/// `"…"`, `"正在执行：..."`, or empty), returns `Some("已完成：{intent}")` so captions never look dead.
pub fn should_show_completion_fallback_caption(
    last_model_reply: Option<&str>,
    current_subtitle: &str,
    intent: &str,
) -> Option<String> {
    let has_reply = last_model_reply
        .map(str::trim)
        .is_some_and(|r| !r.is_empty());
    if has_reply {
        return None;
    }
    let clean_intent = intent.trim();
    if clean_intent.is_empty() {
        return None;
    }
    let sub = current_subtitle.trim();
    let is_transient = sub.is_empty()
        || sub == "…"
        || sub == "..."
        || sub == "正在聆听..."
        || sub.starts_with("正在执行：")
        || (sub.starts_with('「') && sub.ends_with("」…"));
    if is_transient {
        Some(format!("已完成：{clean_intent}"))
    } else {
        None
    }
}

fn is_generic_goal_placeholder(s: &str) -> bool {
    let t = s.trim();
    t.is_empty()
        || t == "继续完成用户的语音指令"
        || t == "(语音指令)"
        || t == "正在理解..."
        || t == "正在聆听..."
        || t == "…"
        || t == "..."
        || (t.starts_with('「') && t.ends_with("」…"))
}

fn looks_like_brand_new_launch_command(text: &str) -> bool {
    let lower = text.to_lowercase();
    const NEW_TASK_STARTERS_ZH: &[&str] = &[
        "打开", "启动", "运行", "放首歌", "放一首", "播放", "听歌", "画个", "画一", "新建",
        "关闭", "关掉", "退出", "切到", "切换到", "发微信", "发邮件", "写一", "帮我写",
        "查天气", "查一下天气", "上b站", "去b站", "去淘宝", "去京东",
    ];
    if NEW_TASK_STARTERS_ZH.iter().any(|kw| text.starts_with(kw)) {
        return true;
    }
    const NEW_TASK_CONTAINS_ZH: &[&str] = &[
        "打开微信", "打开浏览器", "打开设置", "打开音乐", "打开记事本", "打开画图",
        "打开淘宝", "打开b站", "打开抖音", "放首歌", "放一首歌", "换首歌",
    ];
    if NEW_TASK_CONTAINS_ZH.iter().any(|kw| lower.contains(kw)) {
        return true;
    }
    lower.starts_with("open ") || lower.starts_with("launch ") || lower.starts_with("play ")
}

fn is_short_followup_nudge(new_clean: &str) -> bool {
    let char_count = new_clean.chars().count();
    if char_count == 0 || char_count > 14 {
        return false;
    }
    if looks_like_brand_new_launch_command(new_clean) {
        return false;
    }

    // Explicit continuation, retry, correction, or in-place location refinement cues.
    const NUDGE_SIGNALS_ZH: &[&str] = &[
        "继续", "接着", "重试", "重新", "再来", "再试", "再点", "再搜", "再筛", "里面", "这里",
        "这边", "不对", "不是", "错了", "快点", "还没", "还是", "那个", "这个", "上面", "下面",
        "左边", "右边",
    ];
    if NUDGE_SIGNALS_ZH.iter().any(|sig| new_clean.contains(sig)) {
        return true;
    }

    // Terse modal-particle nudges (e.g. `"筛选啊。"`, `"点一下吧"`, `"搜啊"`), <= 5 core chars.
    let core = new_clean.trim_end_matches(|c: char| {
        matches!(
            c,
            '。' | '！' | '？' | '.' | '!' | '?' | '，' | ',' | '~' | '～' | ' '
        )
    });
    let core_len = core.chars().count();
    if (2..=5).contains(&core_len)
        && core.ends_with(['啊', '呢', '吧', '嘛', '呀', '哦'])
    {
        return true;
    }

    let lower = new_clean.to_lowercase();
    const NUDGE_SIGNALS_EN: &[&str] = &[
        "retry", "again", "continue", "here", "inside", "faster", "go on",
    ];
    NUDGE_SIGNALS_EN.iter().any(|sig| lower.contains(sig))
}

/// Returns `true` when the user's goal explicitly asked to refresh or reload a page.
pub fn user_requested_refresh(goal: Option<&str>) -> bool {
    let Some(g) = goal.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let lower = g.to_lowercase();
    const REFRESH_CUES: &[&str] = &["刷新", "重新加载", "重刷", "reload", "refresh", "f5"];
    REFRESH_CUES
        .iter()
        .any(|cue| g.contains(cue) || lower.contains(cue))
}

/// Returns `true` if `keys` represents a browser page refresh shortcut (`F5`, `Ctrl+R`,
/// `Ctrl+F5`, `Ctrl+Shift+R`, `Shift+F5`).
pub fn is_refresh_hotkey(keys: &[String]) -> bool {
    if keys.is_empty() {
        return false;
    }
    let norm: Vec<String> = keys.iter().map(|k| k.trim().to_lowercase()).collect();
    let has_f5 = norm.iter().any(|k| k == "f5");
    if has_f5
        && norm.iter().all(|k| {
            matches!(
                k.as_str(),
                "f5" | "ctrl" | "control" | "lctrl" | "rctrl" | "shift" | "lshift" | "rshift"
            )
        })
    {
        return true;
    }
    let has_ctrl = norm
        .iter()
        .any(|k| matches!(k.as_str(), "ctrl" | "control" | "lctrl" | "rctrl"));
    let has_r = norm.iter().any(|k| k == "r");
    has_ctrl
        && has_r
        && norm.iter().all(|k| {
            matches!(
                k.as_str(),
                "r" | "ctrl" | "control" | "lctrl" | "rctrl" | "shift" | "lshift" | "rshift"
            )
        })
}

/// Programmatic anti-auto-refresh guardrail: returns `true` when the AI attempts to refresh a
/// loading/blank web page (via `F5`/`Ctrl+R` or a refresh intent) even though the user NEVER
/// asked to refresh. Prevents infinite blank -> F5 -> blank -> F5 loops!
pub fn is_unrequested_auto_refresh(
    intent: &str,
    actions: &[DesktopAction],
    active_goal: Option<&str>,
    _step_count: u8,
) -> bool {
    if user_requested_refresh(active_goal) {
        return false;
    }

    let intent_lower = intent.trim().to_lowercase();
    let intent_is_refresh = ["刷新", "重新加载", "重刷", "refresh", "reload"]
        .iter()
        .any(|kw| intent.contains(kw) || intent_lower.contains(kw));
    if intent_is_refresh {
        return true;
    }

    actions.iter().any(|act| match act {
        DesktopAction::Hotkey { keys } => is_refresh_hotkey(keys),
        _ => false,
    })
}

/// Returns `true` when `continue_after` should be suppressed because the batch ONLY opened a URL
/// (e.g. `"打开谷歌邮箱。"`) and the user's goal contains no second-step in-page action.
pub fn should_suppress_unnecessary_continuation(
    actions: &[DesktopAction],
    active_goal: Option<&str>,
) -> bool {
    let has_open_url = actions
        .iter()
        .any(|a| matches!(a, DesktopAction::OpenUrl { .. }));
    let only_open_url_or_wait = has_open_url
        && actions.iter().all(|a| {
            matches!(
                a,
                DesktopAction::OpenUrl { .. }
                    | DesktopAction::Wait { .. }
                    | DesktopAction::Annotate { .. }
            )
        });
    if !only_open_url_or_wait {
        return false;
    }
    let Some(goal) = active_goal.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let lower = goal.to_lowercase();
    const SECOND_STEP_HINTS: &[&str] = &[
        "搜", "筛", "过滤", "查", "找", "点", "发", "填", "写", "画", "播", "放", "听", "买",
        "下", "看", "读", "翻译", "然后", "接着", "并且", "顺便", "里面", "并", "再",
        "search", "filter", "click", "send", "type", "play", "find", "and ", "then ",
    ];
    !SECOND_STEP_HINTS
        .iter()
        .any(|hint| goal.contains(hint) || lower.contains(hint))
}

fn cap_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Preserves the original `active_goal` when the user sends a short follow-up nudge/refinement
/// (e.g. `"在谷歌邮箱里面筛选。"` or `"筛选啊。"`) within 90 seconds of the previous goal,
/// combining them into `"{prev_base}（补充：{new_text}）"` instead of overwriting and losing
/// the original goal across continuation turns.
pub fn merge_or_replace_active_goal(
    prev_goal: Option<&str>,
    prev_updated_ms: u64,
    now_ms: u64,
    new_text: &str,
) -> String {
    let new_clean = new_text.trim();
    if new_clean.is_empty() {
        return prev_goal
            .map(str::trim)
            .filter(|g| !is_generic_goal_placeholder(g))
            .unwrap_or("")
            .to_string();
    }

    let Some(prev_raw) = prev_goal
        .map(str::trim)
        .filter(|g| !is_generic_goal_placeholder(g))
    else {
        return new_clean.to_string();
    };

    let within_window = prev_updated_ms > 0
        && now_ms >= prev_updated_ms
        && (now_ms - prev_updated_ms) <= ACTIVE_GOAL_FOLLOWUP_WINDOW_MS;

    if !within_window || !is_short_followup_nudge(new_clean) {
        return new_clean.to_string();
    }

    // Strip any prior `（补充：...）` suffix so repeated nudges never nest unboundedly.
    let prev_base = prev_raw
        .split_once("（补充：")
        .map(|(base, _)| base.trim())
        .filter(|base| !base.is_empty())
        .unwrap_or(prev_raw);

    if prev_base == new_clean || prev_raw == new_clean {
        return prev_raw.to_string();
    }

    let capped_base = cap_chars(prev_base, 80);
    let combined = format!("{capped_base}（补充：{new_clean}）");
    cap_chars(&combined, 140)
}

/// Maximum bounded post-action visual verification retries per user turn (1 crisp retry max so
/// Skydive never gets stuck in sluggish multi-round retry loops).
pub const MAX_VERIFY_RETRIES: u8 = 1;

/// Short settle window (ms) after a pointer GUI batch before taking the lightweight
/// post-action frame & local-patch fingerprint (~20ms, zero UIA, zero JPEG).
pub const POST_ACTION_SETTLE_MS: u64 = 95;

/// Normalized frame-diff threshold used to confirm a visible screen change after GUI input.
const VISUAL_VERIFY_DIFF_THRESHOLD: f32 = 0.003;

/// Lightweight pre/post action checkpoint (zero UIA tree walk, zero JPEG encoding),
/// including a dense 16x16 local patch right around the pointer target when available.
#[derive(Debug, Clone)]
pub struct PostActionCheckpoint {
    pub fingerprint: FrameFingerprint,
    pub local_patch: Option<LocalPatchFingerprint>,
    pub foreground_title: String,
}

/// Extracts the primary pointer target screen point from a batch for dense local-patch diffing.
pub fn extract_primary_pointer_point(batch: &ActionBatch) -> Option<ScreenPoint> {
    for act in &batch.actions {
        match act {
            DesktopAction::Click { at, .. } => return Some(*at),
            DesktopAction::Drag { to, .. } => return Some(*to),
            DesktopAction::DrawPath { points, .. } => {
                if let Some(mid) = points.get(points.len() / 2) {
                    return Some(*mid);
                }
            }
            _ => {}
        }
    }
    None
}

/// Result of zero-LLM post-action visual verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationOutcome {
    Succeeded,
    NoVisibleChange,
    ObstructedByPopup { popup_title: String },
}

/// Compute a lightweight screen fingerprint + optional dense local target patch directly
/// from an already-captured `CapturedFrame` (~0.02ms, zero WGC capture!).
fn checkpoint_from_frame(
    frame: &CapturedFrame,
    target_point: Option<ScreenPoint>,
) -> PostActionCheckpoint {
    let fingerprint = compute_frame_fingerprint(&frame.rgba, frame.width, frame.height);
    let local_patch = target_point.map(|pt| {
        compute_local_patch_fingerprint(
            &frame.rgba,
            frame.width,
            frame.height,
            frame.origin_x,
            frame.origin_y,
            pt.x,
            pt.y,
        )
    });
    let foreground_title = skydive_vision::display::foreground_window_meta().title;
    PostActionCheckpoint {
        fingerprint,
        local_patch,
        foreground_title,
    }
}

/// Capture a lightweight screen fingerprint + dense local target patch + foreground title (~20ms).
pub fn capture_lightweight_checkpoint_for_point(
    vision: &WindowsVisionBackend,
    target_point: Option<ScreenPoint>,
) -> Option<PostActionCheckpoint> {
    let frame = vision.capture_screen_frame().ok()?;
    Some(checkpoint_from_frame(&frame, target_point))
}

/// Fast pre-action checkpoint: checks `vision.recent_captured_frame_if_fresh(max_age_ms)` FIRST
/// so BOTH the global fingerprint AND dense `target_point` local patch are computed directly from
/// the cached `Arc<CapturedFrame>` in ~0.02ms (zero pre-click WGC hesitation!). Falls back to
/// live screen capture only when no fresh cached frame exists.
pub fn capture_lightweight_checkpoint_or_cached(
    vision: &WindowsVisionBackend,
    max_age_ms: u64,
    target_point: Option<ScreenPoint>,
) -> Option<PostActionCheckpoint> {
    if let Some(frame) = vision.recent_captured_frame_if_fresh(max_age_ms) {
        return Some(checkpoint_from_frame(&frame, target_point));
    }
    if target_point.is_none() {
        if let Some(fingerprint) = vision.recent_fingerprint_if_fresh(max_age_ms) {
            let foreground_title = skydive_vision::display::foreground_window_meta().title;
            return Some(PostActionCheckpoint {
                fingerprint,
                local_patch: None,
                foreground_title,
            });
        }
    }
    capture_lightweight_checkpoint_for_point(vision, target_point)
}

/// Returns `true` ONLY when a batch should undergo post-action visual verification:
/// must belong to an active brain turn (`turn_gen > 0`), must NOT be an already-approved
/// Tier-1 high-risk confirmation batch (authorized for single execution only!), and must pass
/// [`batch_needs_visual_verification`].
pub fn should_run_post_action_verification(
    batch: &ActionBatch,
    already_approved: bool,
    turn_gen: u64,
) -> bool {
    !already_approved && turn_gen > 0 && batch_needs_visual_verification(batch)
}

/// Returns `true` when `actions` includes a submit-style `TypeText { press_enter: true }`
/// (e.g. searching in Gmail or sending a chat message in WeChat). Post-action 95ms pixel-diff
/// auto-retry MUST skip these batches so slow network search responses never trigger a duplicate
/// paste (`is:unread is:unread`) or double-sent message!
pub fn batch_contains_submit_typing(actions: &[DesktopAction]) -> bool {
    actions.iter().any(|act| {
        matches!(
            act,
            DesktopAction::TypeText {
                press_enter: true,
                ..
            }
        )
    })
}

/// Returns `true` ONLY when `batch` is a single-step (`!continue_after`), non-high-risk batch
/// containing a targeted pointer `Click` or `Drag` where coordinate miss detection is valuable.
///
/// Explicitly skips:
/// - `continue_after == true` batches (the continuation turn ALREADY captures a full fresh screenshot!),
/// - batches containing `TypeText { press_enter: true }` (prevents 95ms false-positive retries
///   from double-pasting `is:unread is:unread` or double-sending chat messages!),
/// - `DrawPath` canvas strokes (thin anti-aliased strokes routinely fall under sparse diff grids
///   and must NEVER waste 10–18s on phantom "no visible change" retries!),
/// - Pure `TypeText`, `Scroll`, `Hotkey`, `MediaControl`, `Wait`, `Annotate`, `MoveMouse`,
///   `LaunchApp`, `FocusWindow`, and `OpenUrl` batches!
pub fn batch_needs_visual_verification(batch: &ActionBatch) -> bool {
    if batch.risk_hint == RiskLevel::HighRisk
        || batch.continue_after
        || batch_contains_submit_typing(&batch.actions)
    {
        return false;
    }
    batch
        .actions
        .iter()
        .any(|act| matches!(act, DesktopAction::Click { .. } | DesktopAction::Drag { .. }))
}

fn title_has_popup_signal(title: &str) -> bool {
    const POPUP_KEYWORDS_ZH: &[&str] = &[
        "更新", "升级", "广告", "提示", "弹窗", "通知", "错误", "警告",
    ];
    const POPUP_KEYWORDS_EN: &[&str] = &[
        "update", "upgrade", "notice", "alert", "error", "warning",
    ];
    if POPUP_KEYWORDS_ZH.iter().any(|kw| title.contains(kw)) {
        return true;
    }
    let lower = title.to_lowercase();
    POPUP_KEYWORDS_EN.iter().any(|kw| lower.contains(kw))
}

/// Evaluates whether an interactive GUI `batch` visibly succeeded, produced no visible screen
/// change, or was interrupted by an unexpected popup/update/ad/error dialog.
pub fn evaluate_post_action_verification(
    pre: &PostActionCheckpoint,
    post: &PostActionCheckpoint,
    batch: &ActionBatch,
) -> VerificationOutcome {
    let pre_title = pre.foreground_title.trim();
    let post_title = post.foreground_title.trim();
    let title_changed = post_title != pre_title;

    // 1. Check popup obstruction FIRST so unexpected update/ad/error dialogs are never misread
    //    as successful navigation.
    let batch_switches_window = batch.actions.iter().any(|act| {
        matches!(
            act,
            DesktopAction::LaunchApp { .. }
                | DesktopAction::FocusWindow { .. }
                | DesktopAction::OpenUrl { .. }
        )
    });
    let matches_declared_target = batch
        .target_window_title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .is_some_and(|expected| skydive_input::window_title_matches(expected, post_title));

    if title_changed
        && !post_title.is_empty()
        && !batch_switches_window
        && !matches_declared_target
        && title_has_popup_signal(post_title)
    {
        return VerificationOutcome::ObstructedByPopup {
            popup_title: post_title.to_string(),
        };
    }

    // 2. Any legitimate foreground window change OR dense local target-patch change
    //    OR >= 0.3% global screen luminance diff -> Succeeded!
    let local_changed = match (&pre.local_patch, &post.local_patch) {
        (Some(a), Some(b)) => local_patches_differ(a, b),
        _ => false,
    };
    if title_changed
        || local_changed
        || frames_differ(
            &pre.fingerprint,
            &post.fingerprint,
            VISUAL_VERIFY_DIFF_THRESHOLD,
        )
    {
        return VerificationOutcome::Succeeded;
    }

    // 3. Same window title AND screen visually unchanged -> trigger bounded self-correction.
    VerificationOutcome::NoVisibleChange
}

/// Builds a concise Chinese self-correction prompt for the brain when post-action verification
/// detects no visible screen change or an unexpected popup obstruction.
///
/// When `continue_after == true`, merges the retry guidance and continuation goal into ONE prompt
/// so Skydive never fires two separate LLM calls.
pub fn build_verification_retry_prompt(
    goal: &str,
    batch_intent: &str,
    outcome: &VerificationOutcome,
    continue_after: bool,
) -> String {
    let goal_clean = goal.trim();
    let intent_clean = batch_intent.trim();
    let action_desc = if intent_clean.is_empty() {
        "上一步操作"
    } else {
        intent_clean
    };

    match outcome {
        VerificationOutcome::NoVisibleChange => {
            if continue_after {
                format!(
                    "刚执行「{action_desc}」后屏幕几乎没有变化（可能点偏了一点、控件未获得焦点，或已处于目标状态）。请观察当前最新屏幕：若未生效请微调坐标或先聚焦重试一次，确认生效后继续完成任务：{goal_clean}；若目标其实已完成请不要重复点击，直接结束并告知用户。"
                )
            } else {
                format!(
                    "刚执行「{action_desc}」后屏幕几乎没有变化（可能点偏了一点、控件未获得焦点，或其实已经生效）。请观察当前最新屏幕：若未生效请微调坐标或先聚焦重试一次以完成「{goal_clean}」；若其实已完成请不要重复操作，直接简短回复用户。"
                )
            }
        }
        VerificationOutcome::ObstructedByPopup { popup_title } => {
            if continue_after {
                format!(
                    "刚执行「{action_desc}」时突然弹出「{popup_title}」挡住了焦点。请观察当前最新屏幕，先关闭或妥善处理该弹窗，再继续完成任务：{goal_clean}"
                )
            } else {
                format!(
                    "刚执行「{action_desc}」时突然弹出「{popup_title}」挡住了焦点。请观察当前最新屏幕，先关闭或妥善处理该弹窗，然后继续完成「{goal_clean}」。"
                )
            }
        }
        VerificationOutcome::Succeeded => {
            if continue_after {
                build_continuation_prompt(goal_clean)
            } else {
                format!("上一步「{action_desc}」已生效，请确认任务「{goal_clean}」是否已完成。")
            }
        }
    }
}

/// Build the follow-up brain prompt for a `continue_after` autonomous step.
pub fn build_continuation_prompt(original_goal: &str) -> String {
    format!(
        "上一步已完成，请观察当前最新屏幕继续完成任务：{original_goal}（注意：若页面正在加载或暂时空白，严禁按F5或点击刷新按钮，直接简短回复稍等即可；若操作已发出或已完成请直接结束）"
    )
}

/// Resolve the concrete multi-step continuation goal when `continue_after == true`.
/// When `active_goal` is absent or a generic placeholder (e.g. from raw-audio voice fallback),
/// uses `batch_intent` and the model's latest reply so multi-step voice flows retain their task.
pub fn resolve_continuation_goal(
    active_goal: Option<&str>,
    batch_intent: &str,
    latest_reply: Option<&str>,
) -> String {
    let is_generic = |s: &str| {
        let t = s.trim();
        t.is_empty()
            || t == "继续完成用户的语音指令"
            || t == "(语音指令)"
            || t == "正在理解..."
            || t == "正在聆听..."
            || t == "…"
            || t == "..."
            || (t.starts_with('「') && t.ends_with("」…"))
    };

    if let Some(goal) = active_goal.map(str::trim).filter(|g| !is_generic(g)) {
        return goal.to_string();
    }

    let intent = batch_intent.trim();
    let reply = latest_reply.map(str::trim).filter(|r| !is_generic(r));

    match (intent.is_empty(), reply) {
        (false, Some(r)) if r != intent && !intent.contains(r) => {
            let short_reply: String = r.chars().take(80).collect();
            format!("{intent}（刚才回复：{short_reply}）")
        }
        (false, _) => intent.to_string(),
        (true, Some(r)) => r.chars().take(120).collect(),
        (true, None) => "继续完成上一步未完的桌面操作".to_string(),
    }
}

/// Short settle window (ms) after clicking `允许一次` / pressing `Ctrl+Shift+Y` so:
/// 1) WebView2 hides the confirmation card & resizes the capsule window off target pixels;
/// 2) the user's hand finishes releasing the mouse while `safety.is_ai_acting() == false`,
///    preventing post-click mouse drift from triggering a false 1ms mouse-takeover stop.
pub const APPROVAL_UI_SETTLE_MS: u64 = 75;

/// Brief settle window (ms) after restoring the target app to Windows foreground before
/// `execute_approved_batch` checks focus and dispatches clicks/typing/hotkeys.
pub const APPROVAL_FOCUS_SETTLE_MS: u64 = 35;

/// Single atomic record holding everything needed for a staged high-risk confirmation,
/// eliminating lock-ordering or partial-state races between confirmation UI and batch payload.
#[derive(Debug, Clone)]
pub struct PendingApprovalEntry {
    pub request: DangerConfirmationRequest,
    pub batch: ActionBatch,
    pub target_hwnd: Option<isize>,
    pub target_title: Option<String>,
    pub turn_gen: u64,
    pub step_count: u8,
}

/// Extracted payload returned by [`take_pending_approval`] once a pending confirmation is consumed.
#[derive(Debug, Clone)]
pub struct ApprovalPlan {
    pub batch: ActionBatch,
    pub target_hwnd: Option<isize>,
    pub target_title: Option<String>,
    pub turn_gen: u64,
    pub step_count: u8,
}

/// Atomically consumes a staged high-risk confirmation entry.
///
/// - When `expected_request_id` is `Some(id)` (non-empty, e.g. from the `允许一次` / `取消` button),
///   verifies it matches the currently staged `request.request_id`; a stale/mismatched ID leaves
///   the current pending entry untouched and returns `None`.
/// - When `expected_request_id` is `None` (e.g. `Ctrl+Shift+Y` / `Esc` shortcut), consumes whatever
///   entry is currently staged.
/// - Guarantees at-most-once consumption so double-clicks or concurrent button + hotkey clicks
///   can NEVER execute a high-risk batch twice.
pub fn take_pending_approval(
    slot: &Mutex<Option<PendingApprovalEntry>>,
    expected_request_id: Option<&str>,
) -> Option<ApprovalPlan> {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(expected) = expected_request_id.map(str::trim).filter(|s| !s.is_empty()) {
        if guard.as_ref()?.request.request_id != expected {
            return None;
        }
    }
    guard.take().map(|entry| ApprovalPlan {
        batch: entry.batch,
        target_hwnd: entry.target_hwnd,
        target_title: entry.target_title,
        turn_gen: entry.turn_gen,
        step_count: entry.step_count,
    })
}

/// Resets safety flags cleanly when the user approves a pending high-risk batch:
/// - clears `awaiting_confirm` so confirmation shortcuts disarm;
/// - keeps `ai_acting = false` throughout the UI-collapse & focus-restore settle window so
///   post-click physical mouse drift is harmlessly absorbed by the mouse hook;
/// - clears any stale `abort_flag` set prior to clicking `允许一次` so execution is never
///   aborted immediately on start (while still honoring any fresh Double-Esc / Stop after click).
pub fn prepare_safety_for_approval(safety: &SafetyController) {
    safety.set_awaiting_confirm(false);
    safety.set_ai_acting(false);
    safety.reset_abort();
}

/// Reconciles `batch.target_window_title` right after restoring focus to the target application
/// for an approved batch.
///
/// Clicking `允许一次` briefly focuses Skydive's own `"Antigravity Skydive"` capsule window. Once
/// we restore the real external app window (via `focus_window_by_title`, saved `HWND`, or Z-order
/// fallback), models sometimes specify a logical dialog/alias name (e.g. `"收银台"` or `"WeChat"`)
/// that does not substring-match the real Win32 title (e.g. `"Google Chrome"` or `"微信"`).
/// Reconciling to the verified non-Skydive foreground title prevents false `InputError::FocusChanged`
/// aborts while preserving mid-batch popup focus protection.
pub fn reconcile_approved_target_window(
    batch: &mut ActionBatch,
    live_fg_title: &str,
    live_fg_is_own_process: bool,
    restored_window_title: Option<&str>,
) {
    if live_fg_is_own_process {
        return;
    }
    let live_clean = live_fg_title.trim();
    if live_clean.is_empty() {
        return;
    }
    if let Some(expected) = batch.target_window_title.as_deref() {
        if !skydive_input::window_title_matches(expected, live_clean)
            && restored_window_title.is_some()
        {
            batch.target_window_title = Some(live_clean.to_string());
        }
    }
}

/// Returns `true` when an incoming `BrainEvent::Status` should NOT overwrite the current
/// `AgentState` (e.g. a trailing `Status(Idle)` / `Status(Acting)` / `Status(Guiding)` must
/// never clobber an active `AwaitingConfirm` popup, and trailing `Status(Idle)` must never
/// clobber a running `Acting` batch).
pub fn should_preserve_agent_state_on_brain_status(
    current: AgentState,
    incoming: AgentState,
    has_pending_confirm: bool,
    ai_acting: bool,
) -> bool {
    if (has_pending_confirm || current == AgentState::AwaitingConfirm)
        && matches!(
            incoming,
            AgentState::Idle | AgentState::Acting | AgentState::Guiding
        )
    {
        return true;
    }
    if incoming != AgentState::Idle {
        return false;
    }
    ai_acting || current == AgentState::Acting
}

/// Sleeps for `total_ms` in 15ms abort-checked slices. Returns `true` if the full interval
/// elapsed cleanly, or `false` if `safety.is_aborted()` became `true` during the wait.
pub fn sleep_abortable_ms(total_ms: u64, safety: &SafetyController) -> bool {
    if total_ms == 0 {
        return !safety.is_aborted();
    }
    let slices = total_ms.div_ceil(15).max(1);
    let step_ms = (total_ms / slices).max(1);
    for _ in 0..slices {
        if safety.is_aborted() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(step_ms));
    }
    !safety.is_aborted()
}

/// Execute an `ActionBatch` that the user explicitly approved via the floating
/// danger confirmation card (`允许一次` or `Ctrl+Shift+Y`).
///
/// Delegates directly to `skydive_input::execute_batch_with_options(..., skip_risk_check = true)`
/// so `Drag`, `DrawPath`, targeted `MediaControl`, abortable window-ready `LaunchApp`,
/// 1ms physical emergency stop, and UIPI focus checks behave identically to normal runs.
pub fn execute_approved_batch<F, O>(
    batch: &ActionBatch,
    controller: &SafetyController,
    on_cursor: F,
    on_overlay: O,
) -> Result<(), InputError>
where
    F: FnMut(f64, f64, bool),
    O: FnMut(OverlayCommand),
{
    skydive_input::execute_batch_with_options(batch, controller, true, on_cursor, on_overlay)
}

#[cfg(test)]
mod tests {
    use super::*;
    use skydive_protocol::{MediaCommand, MouseButton, OverlayTone, RiskLevel};

    fn solid_fingerprint(rgb: [u8; 3]) -> FrameFingerprint {
        let mut rgba = Vec::with_capacity(64 * 36 * 4);
        for _ in 0..(64 * 36) {
            rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        compute_frame_fingerprint(&rgba, 64, 36)
    }

    fn sample_batch(actions: Vec<DesktopAction>, risk_hint: RiskLevel) -> ActionBatch {
        ActionBatch {
            batch_id: "b-verify".into(),
            intent: "点击搜索按钮".into(),
            target_window_title: None,
            risk_hint,
            continue_after: false,
            actions,
        }
    }

    #[test]
    fn extract_target_rect_derives_box_around_first_click() {
        let batch = ActionBatch {
            batch_id: "b-1".into(),
            intent: "点击支付".into(),
            target_window_title: None,
            risk_hint: RiskLevel::HighRisk,
            continue_after: false,
            actions: vec![DesktopAction::Click {
                at: ScreenPoint { x: 500, y: 300 },
                button: MouseButton::Left,
                double: false,
            }],
        };
        let rect = extract_target_rect(&batch).unwrap();
        assert_eq!(rect.center(), ScreenPoint { x: 500, y: 300 });
        assert_eq!(rect.width, 144);
        assert_eq!(rect.height, 52);
    }

    #[test]
    fn extract_target_rect_handles_drag_and_draw_path() {
        let drag_batch = ActionBatch {
            batch_id: "b-drag".into(),
            intent: "拖动文件到回收站".into(),
            target_window_title: None,
            risk_hint: RiskLevel::HighRisk,
            continue_after: false,
            actions: vec![DesktopAction::Drag {
                from: ScreenPoint { x: 300, y: 200 },
                to: ScreenPoint { x: 100, y: 400 },
                button: MouseButton::Left,
                duration_ms: 300,
            }],
        };
        let drag_rect = extract_target_rect(&drag_batch).unwrap();
        assert_eq!(drag_rect.x, 80);
        assert_eq!(drag_rect.y, 180);
        assert_eq!(drag_rect.width, 240);
        assert_eq!(drag_rect.height, 240);

        let draw_batch = ActionBatch {
            batch_id: "b-draw".into(),
            intent: "绘制路径".into(),
            target_window_title: None,
            risk_hint: RiskLevel::Safe,
            continue_after: false,
            actions: vec![DesktopAction::DrawPath {
                points: vec![
                    ScreenPoint { x: 200, y: 300 },
                    ScreenPoint { x: 420, y: 250 },
                    ScreenPoint { x: 350, y: 500 },
                ],
                button: MouseButton::Left,
                duration_ms: 500,
            }],
        };
        let draw_rect = extract_target_rect(&draw_batch).unwrap();
        assert_eq!(draw_rect.x, 180);
        assert_eq!(draw_rect.y, 230);
        assert_eq!(draw_rect.width, 260);
        assert_eq!(draw_rect.height, 290);
    }

    #[test]
    fn caption_delta_payload_serializes_cleanly() {
        let payload = CaptionDeltaPayload {
            text: "你好".into(),
            reset: true,
            done: false,
        };
        let v = serde_json::to_value(payload).unwrap();
        assert_eq!(v["text"], "你好");
        assert_eq!(v["reset"], true);
        assert_eq!(v["done"], false);
        assert_eq!(caption_scale_str(CaptionScaleDirective::SuperBig), "super_big");
    }

    #[test]
    fn continuation_prompt_and_render_delay_are_configured() {
        assert_eq!(CONTINUATION_RENDER_DELAY_MS, 140);
        let p = build_continuation_prompt("在QQ音乐播放周杰伦的晴天");
        assert!(p.contains("上一步已完成"));
        assert!(p.contains("在QQ音乐播放周杰伦的晴天"));
    }

    #[test]
    fn resolve_continuation_goal_prefers_concrete_goal_and_avoids_generic_placeholder() {
        assert_eq!(
            resolve_continuation_goal(
                Some("打开画板帮我画个太阳"),
                "打开画图",
                Some("好，打开画图这就画。")
            ),
            "打开画板帮我画个太阳"
        );

        let from_voice = resolve_continuation_goal(
            None,
            "打开画图准备画笑脸",
            Some("好，打开画图这就画个笑脸。"),
        );
        assert!(from_voice.contains("打开画图准备画笑脸"));
        assert!(from_voice.contains("画个笑脸"));
        assert!(!from_voice.contains("继续完成用户的语音指令"));

        let replaced_generic = resolve_continuation_goal(
            Some("继续完成用户的语音指令"),
            "在QQ音乐搜索晴天",
            None,
        );
        assert_eq!(replaced_generic, "在QQ音乐搜索晴天");

        let replaced_ellipsis = resolve_continuation_goal(Some("…"), "打开画图", Some("…"));
        assert_eq!(replaced_ellipsis, "打开画图");
    }

    #[test]
    fn batch_needs_visual_verification_only_for_non_high_risk_interactive_gui() {
        // Non-interactive / zero-overhead batches MUST return false
        let zero_cost_cases = vec![
            sample_batch(vec![], RiskLevel::Safe),
            sample_batch(
                vec![DesktopAction::MediaControl {
                    command: MediaCommand::PlayPause,
                    target_app: None,
                }],
                RiskLevel::Safe,
            ),
            sample_batch(vec![DesktopAction::Wait { ms: 200 }], RiskLevel::Safe),
            sample_batch(
                vec![DesktopAction::Annotate {
                    command: OverlayCommand::HighlightBox {
                        id: "h1".into(),
                        rect: ScreenRect {
                            x: 10,
                            y: 10,
                            width: 100,
                            height: 40,
                        },
                        label: None,
                        tone: OverlayTone::Guide,
                        duration_ms: Some(1500),
                    },
                }],
                RiskLevel::Safe,
            ),
            sample_batch(
                vec![DesktopAction::MoveMouse {
                    to: ScreenPoint { x: 200, y: 200 },
                    duration_ms: 150,
                }],
                RiskLevel::Safe,
            ),
            sample_batch(
                vec![DesktopAction::LaunchApp {
                    name: "chrome".into(),
                    args: vec![],
                }],
                RiskLevel::Safe,
            ),
            sample_batch(
                vec![DesktopAction::OpenUrl {
                    url: "https://example.com".into(),
                }],
                RiskLevel::Safe,
            ),
            sample_batch(
                vec![DesktopAction::FocusWindow {
                    title_contains: "设置".into(),
                }],
                RiskLevel::Safe,
            ),
            // HighRisk interactive click MUST return false
            sample_batch(
                vec![DesktopAction::Click {
                    at: ScreenPoint { x: 300, y: 300 },
                    button: MouseButton::Left,
                    double: false,
                }],
                RiskLevel::HighRisk,
            ),
        ];

        for batch in zero_cost_cases {
            assert!(
                !batch_needs_visual_verification(&batch),
                "expected zero-overhead skip for {:?}",
                batch.actions
            );
        }

        // Spatial pointer batches MUST return true
        let interactive_cases = vec![
            DesktopAction::Click {
                at: ScreenPoint { x: 100, y: 100 },
                button: MouseButton::Left,
                double: false,
            },
            DesktopAction::Drag {
                from: ScreenPoint { x: 10, y: 10 },
                to: ScreenPoint { x: 80, y: 80 },
                button: MouseButton::Left,
                duration_ms: 200,
            },
        ];

        for act in interactive_cases {
            let batch = sample_batch(vec![act], RiskLevel::Safe);
            assert!(batch_needs_visual_verification(&batch));
        }

        // DrawPath strokes and `continue_after: true` batches MUST skip blind diff retries!
        let draw_batch = sample_batch(
            vec![DesktopAction::DrawPath {
                points: vec![
                    ScreenPoint { x: 10, y: 10 },
                    ScreenPoint { x: 50, y: 50 },
                ],
                button: MouseButton::Left,
                duration_ms: 300,
            }],
            RiskLevel::Safe,
        );
        assert!(!batch_needs_visual_verification(&draw_batch));

        let mut cont_click = sample_batch(
            vec![DesktopAction::Click {
                at: ScreenPoint { x: 100, y: 100 },
                button: MouseButton::Left,
                double: false,
            }],
            RiskLevel::Safe,
        );
        cont_click.continue_after = true;
        assert!(!batch_needs_visual_verification(&cont_click));

        // Click + TypeText(press_enter: true) MUST skip 95ms auto-retry so slow web search / chat
        // submit responses NEVER cause duplicate pastes (`is:unread is:unread`) or double-sends!
        let click_and_submit = sample_batch(
            vec![
                DesktopAction::Click {
                    at: ScreenPoint { x: 672, y: 138 },
                    button: MouseButton::Left,
                    double: false,
                },
                DesktopAction::TypeText {
                    text: "is:unread".into(),
                    press_enter: true,
                },
            ],
            RiskLevel::Safe,
        );
        assert!(batch_contains_submit_typing(&click_and_submit.actions));
        assert!(!batch_needs_visual_verification(&click_and_submit));

        // Pure TypeText / Scroll / Hotkey batches MUST skip visual-diff auto-retry so Skydive
        // NEVER double-types text or wastes 4s retrying hotkeys on subtle screen changes!
        for no_retry_act in [
            DesktopAction::TypeText {
                text: "hello".into(),
                press_enter: true,
            },
            DesktopAction::Scroll {
                at: None,
                delta_x: 0,
                delta_y: -240,
            },
            DesktopAction::Hotkey {
                keys: vec!["Ctrl".into(), "C".into()],
            },
            DesktopAction::Hotkey {
                keys: vec!["F5".into()],
            },
        ] {
            let batch = sample_batch(vec![no_retry_act], RiskLevel::Safe);
            assert!(!batch_needs_visual_verification(&batch));
        }

        // CRITICAL SAFETY: user-approved Tier-1 High-Risk confirmation batches (even when model
        // sent `risk_hint: Safe`) MUST NEVER trigger post-action visual verification or auto-retry!
        let approved_payment_click = sample_batch(
            vec![DesktopAction::Click {
                at: ScreenPoint { x: 600, y: 400 },
                button: MouseButton::Left,
                double: false,
            }],
            RiskLevel::Safe,
        );
        assert!(should_run_post_action_verification(
            &approved_payment_click,
            false,
            1
        ));
        assert!(!should_run_post_action_verification(
            &approved_payment_click,
            true,
            1
        ));
        assert!(!should_run_post_action_verification(
            &approved_payment_click,
            false,
            0
        ));
    }

    #[test]
    fn evaluate_post_action_verification_covers_happy_unchanged_and_popup_cases() {
        let fp_dark = solid_fingerprint([30, 32, 38]);
        let fp_bright = solid_fingerprint([220, 224, 230]);

        let click_batch = sample_batch(
            vec![DesktopAction::Click {
                at: ScreenPoint { x: 400, y: 300 },
                button: MouseButton::Left,
                double: false,
            }],
            RiskLevel::Safe,
        );

        // 1. Happy path: same window title, pixels changed visibly -> Succeeded
        let pre = PostActionCheckpoint {
            fingerprint: fp_dark.clone(),
            local_patch: None,
            foreground_title: "Google Chrome".into(),
        };
        let post_changed = PostActionCheckpoint {
            fingerprint: fp_bright.clone(),
            local_patch: None,
            foreground_title: "Google Chrome".into(),
        };
        assert_eq!(
            evaluate_post_action_verification(&pre, &post_changed, &click_batch),
            VerificationOutcome::Succeeded
        );

        // 2. Happy path: legitimate window navigation to another app -> Succeeded
        let post_nav = PostActionCheckpoint {
            fingerprint: fp_dark.clone(),
            local_patch: None,
            foreground_title: "设置 - 显示".into(),
        };
        assert_eq!(
            evaluate_post_action_verification(&pre, &post_nav, &click_batch),
            VerificationOutcome::Succeeded
        );

        // 3. Unchanged: same title + identical fingerprint -> NoVisibleChange
        let post_same = PostActionCheckpoint {
            fingerprint: fp_dark.clone(),
            local_patch: None,
            foreground_title: "Google Chrome".into(),
        };
        assert_eq!(
            evaluate_post_action_verification(&pre, &post_same, &click_batch),
            VerificationOutcome::NoVisibleChange
        );

        // 4. Popup obstruction (Chinese & English signals) -> ObstructedByPopup
        let post_popup_zh = PostActionCheckpoint {
            fingerprint: fp_bright.clone(),
            local_patch: None,
            foreground_title: "发现新版本更新提示".into(),
        };
        assert_eq!(
            evaluate_post_action_verification(&pre, &post_popup_zh, &click_batch),
            VerificationOutcome::ObstructedByPopup {
                popup_title: "发现新版本更新提示".into()
            }
        );

        let post_popup_en = PostActionCheckpoint {
            fingerprint: fp_bright.clone(),
            local_patch: None,
            foreground_title: "Software Update Alert".into(),
        };
        assert_eq!(
            evaluate_post_action_verification(&pre, &post_popup_en, &click_batch),
            VerificationOutcome::ObstructedByPopup {
                popup_title: "Software Update Alert".into()
            }
        );

        // 5. Explicitly targeting an update window OR launching an app -> NOT treated as popup
        let mut target_update_batch = click_batch.clone();
        target_update_batch.target_window_title = Some("更新".into());
        assert_eq!(
            evaluate_post_action_verification(&pre, &post_popup_zh, &target_update_batch),
            VerificationOutcome::Succeeded
        );

        let launch_and_click = sample_batch(
            vec![
                DesktopAction::LaunchApp {
                    name: "updater".into(),
                    args: vec![],
                },
                DesktopAction::Click {
                    at: ScreenPoint { x: 400, y: 300 },
                    button: MouseButton::Left,
                    double: false,
                },
            ],
            RiskLevel::Safe,
        );
        assert_eq!(
            evaluate_post_action_verification(&pre, &post_popup_zh, &launch_and_click),
            VerificationOutcome::Succeeded
        );
    }

    #[test]
    fn build_verification_retry_prompt_merges_continue_after_into_single_prompt() {
        assert_eq!(MAX_VERIFY_RETRIES, 1);
        assert_eq!(POST_ACTION_SETTLE_MS, 95);

        let p_no_change = build_verification_retry_prompt(
            "搜索周杰伦",
            "点击搜索框",
            &VerificationOutcome::NoVisibleChange,
            false,
        );
        assert!(p_no_change.contains("点击搜索框"));
        assert!(p_no_change.contains("搜索周杰伦"));
        assert!(p_no_change.contains("没有变化"));

        let p_no_change_cont = build_verification_retry_prompt(
            "在QQ音乐播放晴天",
            "点击搜索结果",
            &VerificationOutcome::NoVisibleChange,
            true,
        );
        assert!(p_no_change_cont.contains("点击搜索结果"));
        assert!(p_no_change_cont.contains("继续完成任务"));
        assert!(p_no_change_cont.contains("在QQ音乐播放晴天"));

        let p_popup = build_verification_retry_prompt(
            "提交表单",
            "点击提交",
            &VerificationOutcome::ObstructedByPopup {
                popup_title: "广告升级弹窗".into(),
            },
            true,
        );
        assert!(p_popup.contains("广告升级弹窗"));
        assert!(p_popup.contains("先关闭或妥善处理该弹窗"));
        assert!(p_popup.contains("继续完成任务：提交表单"));
    }

    #[test]
    fn approval_clears_stale_emergency_stop_and_disarms_ai_acting_during_settle() {
        let safety = SafetyController::new();
        // Simulate stale mouse-movement emergency stop triggered before user clicked 允许一次.
        safety.set_awaiting_confirm(true);
        safety.set_ai_acting(true);
        safety.trigger_abort();
        assert!(safety.is_aborted());
        assert!(safety.is_awaiting_confirm());

        prepare_safety_for_approval(&safety);

        assert!(!safety.is_aborted(), "stale abort must be cleared on approval");
        assert!(
            !safety.is_awaiting_confirm(),
            "awaiting_confirm must clear immediately on approval"
        );
        assert!(
            !safety.is_ai_acting(),
            "ai_acting must stay false during card collapse & focus settle so post-click mouse drift never false-stops"
        );

        // Settle completes cleanly when no fresh emergency stop arrives.
        assert!(sleep_abortable_ms(20, &safety));

        // Fresh emergency stop AFTER approval MUST still abort settle immediately!
        safety.trigger_abort();
        assert!(!sleep_abortable_ms(60, &safety));
    }

    #[test]
    fn take_pending_approval_is_at_most_once_and_validates_request_id() {
        let batch = sample_batch(
            vec![DesktopAction::Wait { ms: 5 }],
            RiskLevel::HighRisk,
        );
        let entry = PendingApprovalEntry {
            request: DangerConfirmationRequest {
                request_id: "req-123".into(),
                summary: "确认删除文件".into(),
                matched_rule: "keyword:删除".into(),
                target_rect: None,
                timestamp_ms: 1,
            },
            batch,
            target_hwnd: Some(0x1234),
            target_title: Some("文件资源管理器".into()),
            turn_gen: 7,
            step_count: 1,
        };
        let slot = Mutex::new(Some(entry));

        // Wrong request_id MUST NOT consume the staged entry.
        assert!(take_pending_approval(&slot, Some("req-stale")).is_none());
        assert!(slot.lock().unwrap().is_some());

        // Matching request_id consumes it cleanly once.
        let plan = take_pending_approval(&slot, Some("req-123")).expect("approved plan");
        assert_eq!(plan.target_hwnd, Some(0x1234));
        assert_eq!(plan.target_title.as_deref(), Some("文件资源管理器"));
        assert_eq!(plan.turn_gen, 7);
        assert_eq!(plan.step_count, 1);

        // Double-click or simultaneous Ctrl+Shift+Y MUST NOT execute twice.
        assert!(take_pending_approval(&slot, Some("req-123")).is_none());
        assert!(take_pending_approval(&slot, None).is_none());
    }

    #[test]
    fn reconcile_approved_target_window_prevents_false_focus_abort_after_restore() {
        let mut batch = sample_batch(
            vec![DesktopAction::Click {
                at: ScreenPoint { x: 420, y: 310 },
                button: MouseButton::Left,
                double: false,
            }],
            RiskLevel::HighRisk,
        );
        batch.target_window_title = Some("收银台".into());

        // If foreground is still Skydive's own window, NEVER overwrite target_window_title!
        reconcile_approved_target_window(
            &mut batch,
            "Antigravity Skydive",
            true,
            Some("Google Chrome"),
        );
        assert_eq!(batch.target_window_title.as_deref(), Some("收银台"));

        // Once the real saved browser window is restored to foreground, reconcile mismatched
        // dialog alias ("收银台") to the real Win32 title ("支付宝 - Google Chrome") so
        // execute_approved_batch succeeds while still guarding against mid-batch popups.
        reconcile_approved_target_window(
            &mut batch,
            "支付宝 - Google Chrome",
            false,
            Some("支付宝 - Google Chrome"),
        );
        assert_eq!(
            batch.target_window_title.as_deref(),
            Some("支付宝 - Google Chrome")
        );
    }

    #[test]
    fn brain_status_idle_never_clobbers_awaiting_confirm_or_acting() {
        assert!(should_preserve_agent_state_on_brain_status(
            AgentState::AwaitingConfirm,
            AgentState::Idle,
            true,
            false
        ));
        assert!(should_preserve_agent_state_on_brain_status(
            AgentState::AwaitingConfirm,
            AgentState::Acting,
            true,
            false
        ));
        assert!(should_preserve_agent_state_on_brain_status(
            AgentState::AwaitingConfirm,
            AgentState::Guiding,
            true,
            false
        ));
        assert!(should_preserve_agent_state_on_brain_status(
            AgentState::Idle,
            AgentState::Acting,
            true,
            false
        ));
        assert!(should_preserve_agent_state_on_brain_status(
            AgentState::Acting,
            AgentState::Idle,
            false,
            true
        ));
        assert!(!should_preserve_agent_state_on_brain_status(
            AgentState::Thinking,
            AgentState::Idle,
            false,
            false
        ));
        assert!(!should_preserve_agent_state_on_brain_status(
            AgentState::AwaitingConfirm,
            AgentState::Stopped,
            true,
            false
        ));
    }

    #[test]
    fn execute_approved_batch_runs_high_risk_batch_off_thread_and_never_reprompts() {
        let safety = SafetyController::new();
        // Simulate stale mouse emergency stop before clicking 允许一次.
        safety.set_awaiting_confirm(true);
        safety.trigger_abort();
        prepare_safety_for_approval(&safety);

        let batch = ActionBatch {
            batch_id: "approved-high-risk".into(),
            intent: "确认删除临时测试项".into(),
            target_window_title: None,
            risk_hint: RiskLevel::HighRisk,
            continue_after: false,
            actions: vec![
                DesktopAction::Annotate {
                    command: OverlayCommand::Clear {
                        id: Some("danger-confirm-box".into()),
                    },
                },
                DesktopAction::Wait { ms: 5 },
            ],
        };

        // v2.3 safety rule: approved High-Risk batches NEVER trigger post-action auto-retry.
        assert!(!should_run_post_action_verification(&batch, true, 1));

        // Execute off the caller thread (mirroring tokio::task::spawn_blocking).
        let safety_bg = safety.clone();
        let batch_bg = batch.clone();
        let handle = std::thread::spawn(move || {
            let mut overlay_count = 0usize;
            let res = execute_approved_batch(
                &batch_bg,
                &safety_bg,
                |_, _, _| {},
                |_| overlay_count += 1,
            );
            (res, overlay_count)
        });

        let (res, overlay_count) = handle.join().expect("approved worker should not panic");
        assert!(res.is_ok(), "approved high-risk batch must execute cleanly: {res:?}");
        assert_eq!(overlay_count, 1);
        assert!(!safety.is_ai_acting());
    }

    #[test]
    fn pixel_free_prompt_returns_minimal_screen_summary_without_uia_or_image() {
        let vision = WindowsVisionBackend::new();
        let summary = capture_screen_smart_with_prefetched_ui(
            &vision,
            Some("往下滚"),
            BrainProvider::AntigravityAcp,
            None,
        )
        .expect("pixel-free prompt should return minimal summary");

        assert!(summary.elements.is_empty(), "pixel-free prompt must skip UIA walk");
        assert!(summary.image_base64.is_none(), "pixel-free prompt must not capture image");
        assert!(summary.width > 0 && summary.height > 0);
    }

    #[test]
    fn checkpoint_from_frame_computes_both_global_fingerprint_and_local_patch() {
        let width = 128u32;
        let height = 96u32;
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let idx = ((y * width + x) * 4) as usize;
                rgba[idx] = (x * 2) as u8;
                rgba[idx + 1] = (y * 2) as u8;
                rgba[idx + 2] = 128;
                rgba[idx + 3] = 255;
            }
        }
        let frame = CapturedFrame {
            width,
            height,
            origin_x: 0,
            origin_y: 0,
            scale_factor: 1.0,
            rgba,
            captured_at_ms: now_ms(),
            backend: skydive_vision::CaptureMethod::Synthetic,
        };

        let cp = checkpoint_from_frame(&frame, Some(ScreenPoint { x: 64, y: 48 }));
        assert_eq!(cp.fingerprint.width, width);
        assert_eq!(cp.fingerprint.height, height);
        assert!(
            cp.local_patch.is_some(),
            "cached frame checkpoint must populate local_patch for pointer target"
        );
    }

    #[test]
    fn merge_or_replace_active_goal_preserves_goal_on_short_nudges_and_replaces_on_new_tasks() {
        let t0 = 1_700_000_000_000u64;

        // Short refinement within 90s combines with original goal.
        let merged1 = merge_or_replace_active_goal(
            Some("筛选未读邮件。"),
            t0,
            t0 + 12_000,
            "在谷歌邮箱里面筛选。",
        );
        assert_eq!(merged1, "筛选未读邮件。（补充：在谷歌邮箱里面筛选。）");

        // Second terse nudge reuses prev_base cleanly without nested `（补充：...）`.
        let merged2 =
            merge_or_replace_active_goal(Some(&merged1), t0 + 12_000, t0 + 25_000, "筛选啊。");
        assert_eq!(merged2, "筛选未读邮件。（补充：筛选啊。）");

        // Short corrective nudges preserve original goal.
        let merged3 = merge_or_replace_active_goal(
            Some("筛选未读邮件。"),
            t0,
            t0 + 5_000,
            "不对，点第一个",
        );
        assert_eq!(merged3, "筛选未读邮件。（补充：不对，点第一个）");

        // Brand-new app/site launches MUST replace active_goal even within 90s & <= 14 chars!
        assert_eq!(
            merge_or_replace_active_goal(Some("筛选未读邮件。"), t0, t0 + 5_000, "打开微信"),
            "打开微信"
        );
        assert_eq!(
            merge_or_replace_active_goal(Some("筛选未读邮件。"), t0, t0 + 5_000, "放首歌"),
            "放首歌"
        );
        assert_eq!(
            merge_or_replace_active_goal(Some("筛选未读邮件。"), t0, t0 + 5_000, "放首歌啊"),
            "放首歌啊"
        );

        // Expired (> 90s) goal MUST be replaced cleanly.
        assert_eq!(
            merge_or_replace_active_goal(
                Some("筛选未读邮件。"),
                t0,
                t0 + ACTIVE_GOAL_FOLLOWUP_WINDOW_MS + 1,
                "筛选啊。"
            ),
            "筛选啊。"
        );

        // Long new request (> 14 chars) MUST replace active_goal.
        let long_req = "帮我打开记事本写一份明天早会的产品评审纪要";
        assert_eq!(
            merge_or_replace_active_goal(Some("筛选未读邮件。"), t0, t0 + 5_000, long_req),
            long_req
        );

        // Standalone new verb+object task MUST replace active_goal instead of gluing onto `"打开谷歌邮箱。"`.
        assert_eq!(
            merge_or_replace_active_goal(Some("打开谷歌邮箱。"), t0, t0 + 16_000, "筛选未读邮件。"),
            "筛选未读邮件。"
        );
        assert_eq!(
            merge_or_replace_active_goal(Some("打开谷歌邮箱。"), t0, t0 + 16_000, "筛选未读有证。"),
            "筛选未读有证。"
        );

        // Unset prev_updated_ms (0) or missing prev_goal replaces cleanly.
        assert_eq!(
            merge_or_replace_active_goal(Some("筛选未读邮件。"), 0, t0, "筛选啊。"),
            "筛选啊。"
        );
        assert_eq!(
            merge_or_replace_active_goal(None, t0, t0 + 1_000, "筛选啊。"),
            "筛选啊。"
        );
    }

    #[test]
    fn unrequested_auto_refresh_guardrail_blocks_f5_and_refresh_unless_user_asked() {
        let f5_actions = vec![DesktopAction::Hotkey {
            keys: vec!["F5".into()],
        }];
        let ctrl_r_actions = vec![DesktopAction::Hotkey {
            keys: vec!["Ctrl".into(), "R".into()],
        }];
        let click_reload_actions = vec![DesktopAction::Click {
            at: ScreenPoint { x: 70, y: 75 },
            button: MouseButton::Left,
            double: false,
        }];

        // Blocked when user asked to open Gmail or filter unread emails (NOT refresh).
        assert!(is_unrequested_auto_refresh(
            "刷新Gmail页面",
            &f5_actions,
            Some("打开谷歌邮箱。"),
            1
        ));
        assert!(is_unrequested_auto_refresh(
            "刷新Gmail搜索结果",
            &ctrl_r_actions,
            Some("筛选未读邮件。"),
            1
        ));
        assert!(is_unrequested_auto_refresh(
            "刷新Gmail未读搜索结果",
            &click_reload_actions,
            Some("筛选未读邮件。"),
            2
        ));
        assert!(is_unrequested_auto_refresh(
            "继续操作",
            &f5_actions,
            Some("筛选未读邮件。"),
            1
        ));

        // Allowed when user EXPLICITLY requested refresh!
        assert!(!is_unrequested_auto_refresh(
            "刷新当前网页",
            &f5_actions,
            Some("刷新一下网页"),
            0
        ));
        assert!(!is_unrequested_auto_refresh(
            "Reload page",
            &ctrl_r_actions,
            Some("please reload this page"),
            0
        ));

        // Non-refresh actions are never blocked.
        let search_actions = vec![
            DesktopAction::Click {
                at: ScreenPoint { x: 774, y: 140 },
                button: MouseButton::Left,
                double: false,
            },
            DesktopAction::TypeText {
                text: "is:unread".into(),
                press_enter: true,
            },
        ];
        assert!(!is_unrequested_auto_refresh(
            "在Gmail搜索未读邮件",
            &search_actions,
            Some("筛选未读邮件。"),
            0
        ));
    }

    #[test]
    fn suppress_unnecessary_continuation_stops_pure_open_url_and_keeps_compound_tasks() {
        let open_only = vec![DesktopAction::OpenUrl {
            url: "https://mail.google.com/mail/u/0/".into(),
        }];
        assert!(should_suppress_unnecessary_continuation(
            &open_only,
            Some("打开谷歌邮箱。")
        ));
        assert!(should_suppress_unnecessary_continuation(
            &open_only,
            Some("打开知乎")
        ));
        // Compound task MUST still continue!
        assert!(!should_suppress_unnecessary_continuation(
            &open_only,
            Some("打开谷歌邮箱筛选未读邮件")
        ));
        assert!(!should_suppress_unnecessary_continuation(
            &open_only,
            Some("打开淘宝搜一下外套")
        ));
    }

    #[test]
    fn loading_or_placeholder_window_title_detects_blank_and_untitled_tabs() {
        assert!(is_loading_or_placeholder_window_title(""));
        assert!(is_loading_or_placeholder_window_title("   "));
        assert!(is_loading_or_placeholder_window_title("无标题"));
        assert!(is_loading_or_placeholder_window_title(
            "无标题 - 个人 - Microsoft\u{200b} Edge"
        ));
        assert!(is_loading_or_placeholder_window_title("Untitled"));
        assert!(is_loading_or_placeholder_window_title("Untitled - Google Chrome"));
        assert!(is_loading_or_placeholder_window_title("New Tab"));
        assert!(is_loading_or_placeholder_window_title("New Tab - Microsoft Edge"));
        assert!(is_loading_or_placeholder_window_title("新标签页"));
        assert!(is_loading_or_placeholder_window_title("新标签页 - Microsoft Edge"));

        assert!(!is_loading_or_placeholder_window_title(
            "收件箱 - user@gmail.com - Gmail - Microsoft Edge"
        ));
        assert!(!is_loading_or_placeholder_window_title("Gmail - Google Chrome"));
        assert!(!is_loading_or_placeholder_window_title("微信"));
    }

    #[test]
    fn completion_fallback_caption_fires_only_when_reply_is_empty_and_subtitle_is_transient() {
        assert_eq!(
            should_show_completion_fallback_caption(None, "「筛选未读邮件」…", "筛选未读邮件"),
            Some("已完成：筛选未读邮件".into())
        );
        assert_eq!(
            should_show_completion_fallback_caption(Some(""), "…", "点击搜索框"),
            Some("已完成：点击搜索框".into())
        );
        assert_eq!(
            should_show_completion_fallback_caption(Some("   "), "正在执行：打开邮件", "打开邮件"),
            Some("已完成：打开邮件".into())
        );
        // When model emitted a real reply, NEVER overwrite it.
        assert_eq!(
            should_show_completion_fallback_caption(
                Some("已经帮你筛选出未读邮件了。"),
                "已经帮你筛选出未读邮件了。",
                "筛选未读邮件"
            ),
            None
        );
        // When subtitle already holds a non-transient message (e.g. fast-path reply), preserve it.
        assert_eq!(
            should_show_completion_fallback_caption(None, "好，打开浏览器了。", "打开浏览器"),
            None
        );
    }

    #[test]
    fn batch_needs_click_through_and_stream_verifiable_classify_actions_cleanly() {
        let click_batch = sample_batch(
            vec![DesktopAction::Click {
                at: ScreenPoint { x: 400, y: 80 },
                button: MouseButton::Left,
                double: false,
            }],
            RiskLevel::Safe,
        );
        assert!(batch_needs_click_through(&click_batch));
        assert!(action_is_stream_verifiable(&click_batch.actions[0]));
        assert_eq!(
            extract_click_or_drag_point(&click_batch),
            Some(ScreenPoint { x: 400, y: 80 })
        );

        let type_batch = sample_batch(
            vec![DesktopAction::TypeText {
                text: "is:unread".into(),
                press_enter: true,
            }],
            RiskLevel::Safe,
        );
        assert!(batch_needs_click_through(&type_batch));
        assert!(action_is_stream_verifiable(&type_batch.actions[0]));
        assert_eq!(extract_click_or_drag_point(&type_batch), None);

        let hotkey_batch = sample_batch(
            vec![DesktopAction::Hotkey {
                keys: vec!["Ctrl".into(), "F".into()],
            }],
            RiskLevel::Safe,
        );
        assert!(batch_needs_click_through(&hotkey_batch));
        assert!(action_is_stream_verifiable(&hotkey_batch.actions[0]));

        let wait_batch = sample_batch(vec![DesktopAction::Wait { ms: 50 }], RiskLevel::Safe);
        assert!(!batch_needs_click_through(&wait_batch));
        assert!(!action_is_stream_verifiable(&wait_batch.actions[0]));
    }
}

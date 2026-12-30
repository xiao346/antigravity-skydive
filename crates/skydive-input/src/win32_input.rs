//! Native Win32 `SendInput` driver with magic-tag stamping, Bezier smooth glide,
//! smooth drag with RAII button release, smooth scroll, virtual-desktop DPI mapping,
//! lossless clipboard Chinese typing, UIPI elevation check, and UAC `runas` relaunch.

use crate::{InputError, SafetyController, SKYDIVE_MAGIC_TAG};
use skydive_protocol::{now_ms, ElevationStatus, MediaCommand, MouseButton, ScreenPoint};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Scoped RAII guard requesting 1ms Windows multimedia timer resolution (`timeBeginPeriod(1)`)
/// strictly during active pointer flight / drawing / batch execution, automatically calling
/// `timeEndPeriod(1)` on drop for 0% idle power impact.
#[must_use = "dropping HighResTimerGuard immediately restores default OS timer resolution"]
pub struct HighResTimerGuard {
    #[cfg(windows)]
    active: bool,
}

#[cfg(windows)]
mod winmm_timer {
    pub(super) const TIMERR_NOERROR: u32 = 0;

    #[link(name = "winmm")]
    extern "system" {
        pub(super) fn timeBeginPeriod(u_period: u32) -> u32;
        pub(super) fn timeEndPeriod(u_period: u32) -> u32;
    }
}

impl HighResTimerGuard {
    /// Request 1ms OS timer resolution for the lifetime of this guard.
    pub fn enter() -> Self {
        #[cfg(windows)]
        {
            let res = unsafe { winmm_timer::timeBeginPeriod(1) };
            Self {
                active: res == winmm_timer::TIMERR_NOERROR,
            }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }

    /// Returns `true` if 1ms timer resolution was successfully acquired on this platform.
    pub fn is_active(&self) -> bool {
        #[cfg(windows)]
        {
            self.active
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.active {
            unsafe {
                winmm_timer::timeEndPeriod(1);
            }
        }
    }
}

/// Tracks whether the most recent `LaunchApp` call focused an already-running window
/// (fast ~5ms path) rather than cold-launching a new process via `ShellExecuteExW`.
static LAST_LAUNCH_ALREADY_RUNNING: AtomicBool = AtomicBool::new(false);

/// Resets the `LaunchApp` already-running flag to `false` (called at the start of `execute_batch`).
pub fn reset_last_launch_already_running() {
    LAST_LAUNCH_ALREADY_RUNNING.store(false, Ordering::Release);
}

/// Returns `true` if the most recent `launch_app_or_focus_abortable` focused an already-open
/// window instead of cold-launching a new process.
pub fn last_launch_was_already_running() -> bool {
    LAST_LAUNCH_ALREADY_RUNNING.load(Ordering::Acquire)
}

pub(crate) fn set_last_launch_already_running(already_running: bool) {
    LAST_LAUNCH_ALREADY_RUNNING.store(already_running, Ordering::Release);
}

/// Compute a snappy, natural distance-adaptive Bezier glide duration (ms) for pointer hops
/// before clicks, drags, drawing strokes, and targeted scrolls.
pub(crate) fn adaptive_glide_duration_ms(
    from: ScreenPoint,
    to: ScreenPoint,
    max_ms: u32,
) -> u32 {
    let dx = (to.x - from.x) as f64;
    let dy = (to.y - from.y) as f64;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < 10.0 {
        return 0;
    }
    let scaled = if dist < 140.0 {
        26
    } else if dist < 450.0 {
        42
    } else {
        60
    };
    scaled.min(max_ms.max(20))
}

/// Abort-checked 1ms-resolution sleep helper used across pointer flight,
/// pre-TypeText focus settle waits, and paste-to-Enter delays.
pub(crate) fn sleep_abortable_1ms(
    dur: Duration,
    controller: &SafetyController,
    abort_msg: &str,
) -> Result<(), InputError> {
    let deadline = std::time::Instant::now() + dur;
    loop {
        if controller.is_aborted() {
            return Err(InputError::Aborted(abort_msg.into()));
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(remaining.min(Duration::from_millis(1)));
    }
}

/// Delay (ms) after `Ctrl+V` before pressing `VK_RETURN` when `press_enter == true`
/// so Chromium/Electron/WeChat finishes reading the pasted clipboard content before submit.
pub(crate) const PASTE_TO_ENTER_DELAY_MS: u64 = 115;

/// Delay (ms) before asynchronously restoring the user's previous clipboard text
/// (strictly greater than `PASTE_TO_ENTER_DELAY_MS` so paste + submit never races restore).
pub(crate) const CLIPBOARD_RESTORE_DELAY_MS: u64 = 180;

/// Parse a logical key name or single punctuation/alphanumeric symbol into a Win32 virtual key code.
pub(crate) fn parse_vk_code(key: &str) -> Option<u16> {
    match key.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(0x11),
        "shift" => Some(0x10),
        "alt" => Some(0x12),
        "enter" | "return" => Some(0x0D),
        "esc" | "escape" => Some(0x1B),
        "tab" => Some(0x09),
        "space" => Some(0x20),
        "backspace" => Some(0x08),
        "delete" | "del" => Some(0x2E),
        "insert" | "ins" => Some(0x2D),
        "capslock" | "caps_lock" | "caps" => Some(0x14),
        "printscreen" | "print_screen" | "prtsc" | "prtscr" | "snapshot" => Some(0x2C),
        "win" | "lwin" | "meta" | "super" => Some(0x5B),
        "rwin" => Some(0x5C),
        "left" | "arrowleft" => Some(0x25),
        "up" | "arrowup" => Some(0x26),
        "right" | "arrowright" => Some(0x27),
        "down" | "arrowdown" => Some(0x28),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "pgup" => Some(0x21),
        "pagedown" | "pgdn" => Some(0x22),
        "f1" => Some(0x70),
        "f2" => Some(0x71),
        "f3" => Some(0x72),
        "f4" => Some(0x73),
        "f5" => Some(0x74),
        "f6" => Some(0x75),
        "f7" => Some(0x76),
        "f8" => Some(0x77),
        "f9" => Some(0x78),
        "f10" => Some(0x79),
        "f11" => Some(0x7A),
        "f12" => Some(0x7B),
        "plus" | "+" | "equal" | "equals" | "=" => Some(0xBB),
        "minus" | "-" => Some(0xBD),
        "/" | "slash" | "forwardslash" => Some(0xBF),
        "." | "period" | "dot" => Some(0xBE),
        "," | "comma" => Some(0xBC),
        ";" | "semicolon" => Some(0xBA),
        "'" | "quote" | "apostrophe" => Some(0xDE),
        "[" | "lbracket" | "leftbracket" => Some(0xDB),
        "]" | "rbracket" | "rightbracket" => Some(0xDD),
        "\\" | "backslash" => Some(0xDC),
        "`" | "backtick" | "grave" => Some(0xC0),
        s if s.len() == 1 => {
            let b = s.as_bytes()[0].to_ascii_uppercase();
            if b.is_ascii_alphanumeric() {
                Some(b as u16)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Resolve a hotkey sequence into Win32 virtual key codes.
/// Returns `Ok(vec![])` only when `keys` itself is empty; returns `Err(InputError::Win32(_))`
/// if any key token cannot be parsed so unsupported shortcuts never silently succeed.
pub(crate) fn resolve_hotkey_vks(keys: &[String]) -> Result<Vec<u16>, InputError> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut vks = Vec::with_capacity(keys.len());
    for key in keys {
        match parse_vk_code(key) {
            Some(vk) => vks.push(vk),
            None => {
                return Err(InputError::Win32(format!(
                    "无法识别的快捷键按键: {key:?}"
                )));
            }
        }
    }
    if vks.is_empty() {
        return Err(InputError::Win32("快捷键按键列表为空".into()));
    }
    Ok(vks)
}

/// Fallback plain-Chinese message when `SendInput` returns `0` without a more specific foreground notice.
pub(crate) const FALLBACK_PROTECTED_INPUT_MESSAGE: &str =
    "当前窗口受系统安全限制，无法自动操作，请手动完成";

/// Evaluate the return count of Win32 `SendInput`.
/// Never silently ignores `sent == 0` for non-empty slices: queries foreground protection and
/// returns `InputError::ProtectedInput` (whose Display is prefixed with `"[PROTECTED_INPUT] "`).
pub(crate) fn evaluate_send_input_result<F>(
    sent: u32,
    expected: usize,
    inspect_protection: F,
) -> Result<(), InputError>
where
    F: FnOnce() -> Option<skydive_protocol::ForegroundProtectionNotice>,
{
    if expected == 0 {
        return Ok(());
    }
    if sent == 0 {
        let reason = inspect_protection()
            .map(|notice| notice.message)
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| FALLBACK_PROTECTED_INPUT_MESSAGE.to_string());
        return Err(InputError::ProtectedInput(reason));
    }
    if sent as usize != expected {
        if let Some(notice) = inspect_protection() {
            if !notice.message.trim().is_empty() {
                return Err(InputError::ProtectedInput(notice.message));
            }
        }
        return Err(InputError::Win32(format!(
            "SendInput sent {sent}/{expected} events (possible UIPI elevation block)"
        )));
    }
    Ok(())
}

/// Alias specification mapping Chinese/English app names to process names,
/// window titles, launch targets, and Start Menu shortcut keywords.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AppAliasRule {
    pub(crate) canonical: &'static str,
    pub(crate) query_aliases: &'static [&'static str],
    pub(crate) exe_stems: &'static [&'static str],
    pub(crate) title_keywords: &'static [&'static str],
    /// UWP apps hosted inside `ApplicationFrameHost.exe` require a matching title keyword.
    pub(crate) uwp_title_keywords: &'static [&'static str],
    pub(crate) launch_targets: &'static [&'static str],
    pub(crate) shortcut_keywords: &'static [&'static str],
}

pub(crate) const APP_ALIAS_RULES: &[AppAliasRule] = &[
    AppAliasRule {
        canonical: "qqmusic",
        query_aliases: &["qqmusic", "qq音乐", "qq 音乐", "扣扣音乐"],
        exe_stems: &["qqmusic"],
        title_keywords: &["qq音乐", "qqmusic"],
        uwp_title_keywords: &[],
        launch_targets: &["QQMusic.exe", "qqmusic://"],
        shortcut_keywords: &["qq音乐", "qqmusic"],
    },
    AppAliasRule {
        canonical: "chrome",
        query_aliases: &["chrome", "google chrome", "谷歌", "谷歌浏览器"],
        exe_stems: &["chrome"],
        title_keywords: &["google chrome", "chrome"],
        uwp_title_keywords: &[],
        launch_targets: &["chrome.exe", "msedge.exe", "https://www.google.com"],
        shortcut_keywords: &["google chrome", "chrome"],
    },
    AppAliasRule {
        canonical: "browser",
        query_aliases: &["浏览器", "browser", "网页浏览器"],
        exe_stems: &["chrome", "msedge", "firefox", "brave"],
        title_keywords: &["google chrome", "chrome", "microsoft edge", "edge", "firefox"],
        uwp_title_keywords: &[],
        launch_targets: &["chrome.exe", "msedge.exe", "https://www.google.com"],
        shortcut_keywords: &["google chrome", "microsoft edge"],
    },
    AppAliasRule {
        canonical: "edge",
        query_aliases: &["edge", "msedge", "microsoft edge", "微软浏览器"],
        exe_stems: &["msedge"],
        title_keywords: &["microsoft edge", "edge"],
        uwp_title_keywords: &[],
        launch_targets: &["msedge.exe"],
        shortcut_keywords: &["microsoft edge", "edge"],
    },
    AppAliasRule {
        canonical: "weixin",
        query_aliases: &["weixin", "wechat", "微信"],
        exe_stems: &["weixin", "wechat"],
        title_keywords: &["微信", "wechat", "weixin"],
        uwp_title_keywords: &[],
        launch_targets: &["Weixin.exe", "WeChat.exe"],
        shortcut_keywords: &["微信", "weixin", "wechat"],
    },
    AppAliasRule {
        canonical: "cloudmusic",
        query_aliases: &["网易云", "网易云音乐", "cloudmusic", "netease music"],
        exe_stems: &["cloudmusic"],
        title_keywords: &["网易云音乐", "cloudmusic"],
        uwp_title_keywords: &[],
        launch_targets: &["cloudmusic.exe", "orpheus://"],
        shortcut_keywords: &["网易云音乐", "cloudmusic"],
    },
    AppAliasRule {
        canonical: "settings",
        query_aliases: &["设置", "系统设置", "settings", "windows设置", "windows settings"],
        exe_stems: &["systemsettings"],
        title_keywords: &["设置", "settings"],
        uwp_title_keywords: &["设置", "settings"],
        launch_targets: &["ms-settings:"],
        shortcut_keywords: &[],
    },
    AppAliasRule {
        canonical: "notepad",
        query_aliases: &["notepad", "记事本"],
        exe_stems: &["notepad"],
        title_keywords: &["记事本", "notepad"],
        uwp_title_keywords: &[],
        launch_targets: &["notepad.exe"],
        shortcut_keywords: &["记事本", "notepad"],
    },
    AppAliasRule {
        canonical: "calc",
        query_aliases: &["calc", "calculator", "计算器"],
        exe_stems: &["calculatorapp", "calculator", "calc"],
        title_keywords: &["计算器", "calculator"],
        uwp_title_keywords: &["计算器", "calculator"],
        launch_targets: &["calc.exe"],
        shortcut_keywords: &["计算器", "calculator"],
    },
    AppAliasRule {
        canonical: "explorer",
        query_aliases: &[
            "explorer",
            "文件管理器",
            "资源管理器",
            "文件资源管理器",
            "此电脑",
            "file explorer",
        ],
        exe_stems: &["explorer"],
        title_keywords: &["文件资源管理器", "file explorer", "此电脑", "主文件夹"],
        uwp_title_keywords: &[],
        launch_targets: &["explorer.exe"],
        shortcut_keywords: &[],
    },
    AppAliasRule {
        canonical: "terminal",
        query_aliases: &["terminal", "终端", "windows terminal", "wt", "命令行"],
        exe_stems: &["windowsterminal", "pwsh", "powershell", "cmd"],
        title_keywords: &["terminal", "终端", "powershell", "命令提示符"],
        uwp_title_keywords: &[],
        launch_targets: &["wt.exe", "powershell.exe", "cmd.exe"],
        shortcut_keywords: &["终端", "windows terminal"],
    },
    AppAliasRule {
        canonical: "vscode",
        query_aliases: &["vscode", "vs code", "visual studio code"],
        exe_stems: &["code"],
        title_keywords: &["visual studio code"],
        uwp_title_keywords: &[],
        launch_targets: &["Code.exe"],
        shortcut_keywords: &["visual studio code"],
    },
    AppAliasRule {
        canonical: "qq",
        query_aliases: &["qq", "腾讯qq"],
        exe_stems: &["qq"],
        title_keywords: &["qq"],
        uwp_title_keywords: &[],
        launch_targets: &["QQ.exe"],
        shortcut_keywords: &["腾讯qq", "qq"],
    },
    AppAliasRule {
        canonical: "taskmgr",
        query_aliases: &["taskmgr", "任务管理器", "task manager"],
        exe_stems: &["taskmgr"],
        title_keywords: &["任务管理器", "task manager"],
        uwp_title_keywords: &[],
        launch_targets: &["taskmgr.exe"],
        shortcut_keywords: &[],
    },
    AppAliasRule {
        canonical: "mspaint",
        query_aliases: &["mspaint", "paint", "画图", "画板", "画画", "画图工具"],
        exe_stems: &["mspaint"],
        title_keywords: &["画图", "paint"],
        uwp_title_keywords: &[],
        launch_targets: &["mspaint.exe"],
        shortcut_keywords: &["画图", "paint"],
    },
];

/// Sample a polyline into smoothly spaced integer screen points (~120Hz cadence),
/// preserving every sharp corner vertex while keeping stroke speed uniform.
pub(crate) fn sample_polyline_points(
    points: &[ScreenPoint],
    target_steps: u32,
) -> Vec<ScreenPoint> {
    if points.len() <= 1 {
        return points.to_vec();
    }

    let mut seg_lens = Vec::with_capacity(points.len() - 1);
    let mut total_len = 0.0f64;
    for pair in points.windows(2) {
        let dx = (pair[1].x - pair[0].x) as f64;
        let dy = (pair[1].y - pair[0].y) as f64;
        let len = (dx * dx + dy * dy).sqrt();
        seg_lens.push(len);
        total_len += len;
    }

    if total_len < 1.0 {
        return vec![points[0], *points.last().unwrap()];
    }

    let steps_budget = target_steps.max((points.len() - 1) as u32) as f64;
    let mut sampled = Vec::with_capacity((steps_budget as usize) + points.len());
    sampled.push(points[0]);

    for (idx, pair) in points.windows(2).enumerate() {
        let len = seg_lens[idx];
        if len < 0.5 {
            continue;
        }
        let p0 = pair[0];
        let p1 = pair[1];
        let seg_steps = ((steps_budget * (len / total_len)).round().max(1.0)) as u32;
        for step in 1..=seg_steps {
            let pt = if step == seg_steps {
                p1
            } else {
                let t = (step as f64) / (seg_steps as f64);
                ScreenPoint {
                    x: (p0.x as f64 + (p1.x - p0.x) as f64 * t).round() as i32,
                    y: (p0.y as f64 + (p1.y - p0.y) as f64 * t).round() as i32,
                }
            };
            if sampled.last() != Some(&pt) {
                sampled.push(pt);
            }
        }
    }

    if let Some(&last) = points.last() {
        if sampled.last() != Some(&last) {
            sampled.push(last);
        }
    }

    sampled
}

/// Snapshot of a Windows System Media Transport Controls (SMTC) session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmtcSessionSnapshot {
    pub app_id: String,
    pub is_playing: bool,
    pub is_paused: bool,
    pub is_current: bool,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_next: bool,
    pub can_previous: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SmtcOp {
    Play,
    Pause,
    TogglePlayPause,
    SkipNext,
    SkipPrevious,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SmtcPlan {
    /// Competing browser sessions to pause first so audio doesn't clash.
    pub pause_first_indices: Vec<usize>,
    /// Primary SMTC operations to execute `(session_index, op)`.
    pub target_ops: Vec<(usize, SmtcOp)>,
    /// Optional app query to bring to foreground when no matching SMTC session exists yet.
    pub fallback_focus_app: Option<String>,
    /// Optional hardware `VK_MEDIA_*` / `VK_VOLUME_*` fallback command.
    pub fallback_hw_key: Option<MediaCommand>,
}

pub(crate) fn is_music_app_id(app_id: &str) -> bool {
    let a = app_id.trim().to_lowercase();
    const MUSIC_TOKENS: &[&str] = &[
        "qqmusic",
        "cloudmusic",
        "kugou",
        "kuwo",
        "spotify",
        "applemusic",
        "apple music",
        "foobar",
        "musicbee",
        "zunemusic",
        "groove",
        "windowsmedia",
        "tidal",
        "aimp",
        "yesplaymusic",
        "lx-music",
        "listen1",
        "potplayer",
    ];
    MUSIC_TOKENS.iter().any(|tok| a.contains(tok))
}

pub(crate) fn is_browser_app_id(app_id: &str) -> bool {
    let a = app_id.trim().to_lowercase();
    const BROWSER_TOKENS: &[&str] = &[
        "msedge",
        "edge",
        "chrome",
        "firefox",
        "brave",
        "opera",
        "vivaldi",
        "360se",
        "360chrome",
        "qqbrowser",
        "quark",
        "arc",
        "douyin",
        "bilibili",
    ];
    BROWSER_TOKENS.iter().any(|tok| a.contains(tok))
}

pub(crate) fn is_browser_target_name(target: &str) -> bool {
    let t = target.trim().to_lowercase();
    matches!(
        t.as_str(),
        "edge"
            | "msedge"
            | "microsoft edge"
            | "微软浏览器"
            | "chrome"
            | "google chrome"
            | "谷歌"
            | "谷歌浏览器"
            | "browser"
            | "浏览器"
            | "网页浏览器"
            | "firefox"
            | "douyin"
            | "抖音"
            | "bilibili"
            | "b站"
    )
}

pub(crate) fn smtc_app_matches(app_id: &str, target_app: &str) -> bool {
    let t = target_app.trim().to_lowercase();
    let a = app_id.trim().to_lowercase();
    if t.is_empty() || a.is_empty() {
        return false;
    }
    match t.as_str() {
        "music" | "音乐" | "音乐播放器" | "player" => is_music_app_id(&a),
        "qqmusic" | "qq音乐" | "qq 音乐" | "扣扣音乐" => a.contains("qqmusic"),
        "cloudmusic" | "网易云" | "网易云音乐" | "netease" | "netease music" => {
            a.contains("cloudmusic") || a.contains("netease")
        }
        "kugou" | "酷狗" | "酷狗音乐" => a.contains("kugou"),
        "kuwo" | "酷我" | "酷我音乐" => a.contains("kuwo"),
        "spotify" => a.contains("spotify"),
        "applemusic" | "apple music" => a.contains("applemusic") || a.contains("apple music"),
        "edge" | "msedge" | "microsoft edge" | "微软浏览器" => {
            a.contains("msedge") || a.contains("edge")
        }
        "chrome" | "google chrome" | "谷歌" | "谷歌浏览器" => a.contains("chrome"),
        "browser" | "浏览器" | "网页浏览器" => is_browser_app_id(&a),
        _ => {
            let stem = t.strip_suffix(".exe").unwrap_or(&t);
            if stem == "qq" && a.contains("qqmusic") {
                return false;
            }
            a.contains(stem)
        }
    }
}

fn pick_best_smtc_session<F>(
    sessions: &[SmtcSessionSnapshot],
    predicate: F,
    prefer_playing: bool,
) -> Option<usize>
where
    F: Fn(&SmtcSessionSnapshot) -> bool,
{
    let mut best: Option<(i32, usize)> = None;
    for (idx, s) in sessions.iter().enumerate() {
        if !predicate(s) {
            continue;
        }
        let mut score = 10i32;
        if prefer_playing {
            if s.is_playing {
                score += 40;
            } else if s.is_paused {
                score += 15;
            }
        } else if s.is_paused || s.can_play {
            score += 25;
        } else if s.is_playing {
            score += 20;
        }
        if s.can_play {
            score += 10;
        }
        if s.is_current {
            score += 5;
        }
        if best.map(|(bs, _)| score > bs).unwrap_or(true) {
            best = Some((score, idx));
        }
    }
    best.map(|(_, idx)| idx)
}

fn competing_playing_browsers(
    sessions: &[SmtcSessionSnapshot],
    exclude_idx: Option<usize>,
) -> Vec<usize> {
    sessions
        .iter()
        .enumerate()
        .filter(|(idx, s)| {
            Some(*idx) != exclude_idx && is_browser_app_id(&s.app_id) && s.is_playing
        })
        .map(|(idx, _)| idx)
        .collect()
}

fn fallback_focus_name_for_target(target: &str) -> String {
    let t = target.trim().to_lowercase();
    match t.as_str() {
        "music" | "音乐" | "音乐播放器" | "player" => "qqmusic".to_string(),
        _ => target.trim().to_string(),
    }
}

/// Pure-Rust targeted SMTC planner separating session selection/anti-hijack rules from COM calls.
pub(crate) fn plan_smtc_action(
    cmd: MediaCommand,
    target_app: Option<&str>,
    sessions: &[SmtcSessionSnapshot],
) -> SmtcPlan {
    let target = target_app.map(str::trim).filter(|s| !s.is_empty());

    match cmd {
        MediaCommand::VolumeUp | MediaCommand::VolumeDown | MediaCommand::Mute => SmtcPlan {
            pause_first_indices: Vec::new(),
            target_ops: Vec::new(),
            fallback_focus_app: None,
            fallback_hw_key: Some(cmd),
        },
        MediaCommand::Play => {
            if let Some(t) = target {
                if let Some(idx) =
                    pick_best_smtc_session(sessions, |s| smtc_app_matches(&s.app_id, t), false)
                {
                    let pause_first = if !is_browser_app_id(&sessions[idx].app_id) {
                        competing_playing_browsers(sessions, Some(idx))
                    } else {
                        Vec::new()
                    };
                    let target_ops = if sessions[idx].is_playing {
                        Vec::new()
                    } else {
                        vec![(idx, SmtcOp::Play)]
                    };
                    SmtcPlan {
                        pause_first_indices: pause_first,
                        target_ops,
                        fallback_focus_app: None,
                        fallback_hw_key: None,
                    }
                } else {
                    // Target music session does not exist in SMTC yet:
                    // focus the app and ONLY send VK_MEDIA_PLAY_PAUSE if no other app hijacks SMTC!
                    let pause_first = if !is_browser_target_name(t) {
                        competing_playing_browsers(sessions, None)
                    } else {
                        Vec::new()
                    };
                    let fallback_hw_key = if sessions.is_empty() {
                        Some(MediaCommand::PlayPause)
                    } else {
                        None
                    };
                    SmtcPlan {
                        pause_first_indices: pause_first,
                        target_ops: Vec::new(),
                        fallback_focus_app: Some(fallback_focus_name_for_target(t)),
                        fallback_hw_key,
                    }
                }
            } else if let Some(idx) =
                pick_best_smtc_session(sessions, |s| is_music_app_id(&s.app_id), false)
            {
                let pause_first = competing_playing_browsers(sessions, Some(idx));
                let target_ops = if sessions[idx].is_playing {
                    Vec::new()
                } else {
                    vec![(idx, SmtcOp::Play)]
                };
                SmtcPlan {
                    pause_first_indices: pause_first,
                    target_ops,
                    fallback_focus_app: None,
                    fallback_hw_key: None,
                }
            } else if let Some(idx) = pick_best_smtc_session(sessions, |_| true, false) {
                let target_ops = if sessions[idx].is_playing {
                    Vec::new()
                } else {
                    vec![(idx, SmtcOp::Play)]
                };
                SmtcPlan {
                    pause_first_indices: Vec::new(),
                    target_ops,
                    fallback_focus_app: None,
                    fallback_hw_key: None,
                }
            } else {
                SmtcPlan {
                    pause_first_indices: Vec::new(),
                    target_ops: Vec::new(),
                    fallback_focus_app: None,
                    fallback_hw_key: Some(MediaCommand::PlayPause),
                }
            }
        }
        MediaCommand::Pause => {
            if let Some(t) = target {
                let playing_matches: Vec<(usize, SmtcOp)> = sessions
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| smtc_app_matches(&s.app_id, t) && s.is_playing)
                    .map(|(idx, _)| (idx, SmtcOp::Pause))
                    .collect();
                if !playing_matches.is_empty() {
                    SmtcPlan {
                        pause_first_indices: Vec::new(),
                        target_ops: playing_matches,
                        fallback_focus_app: None,
                        fallback_hw_key: None,
                    }
                } else {
                    SmtcPlan {
                        pause_first_indices: Vec::new(),
                        target_ops: Vec::new(),
                        fallback_focus_app: None,
                        fallback_hw_key: if sessions.is_empty() {
                            Some(MediaCommand::PlayPause)
                        } else {
                            None
                        },
                    }
                }
            } else {
                let playing_all: Vec<(usize, SmtcOp)> = sessions
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.is_playing)
                    .map(|(idx, _)| (idx, SmtcOp::Pause))
                    .collect();
                if !playing_all.is_empty() {
                    SmtcPlan {
                        pause_first_indices: Vec::new(),
                        target_ops: playing_all,
                        fallback_focus_app: None,
                        fallback_hw_key: None,
                    }
                } else {
                    // Only fall back to hardware Play/Pause when zero SMTC sessions exist;
                    // never toggle already-paused SMTC sessions back into Playing!
                    SmtcPlan {
                        pause_first_indices: Vec::new(),
                        target_ops: Vec::new(),
                        fallback_focus_app: None,
                        fallback_hw_key: if sessions.is_empty() {
                            Some(MediaCommand::PlayPause)
                        } else {
                            None
                        },
                    }
                }
            }
        }
        MediaCommand::PlayPause => {
            if let Some(t) = target {
                if let Some(idx) =
                    pick_best_smtc_session(sessions, |s| smtc_app_matches(&s.app_id, t), true)
                {
                    if sessions[idx].is_playing {
                        SmtcPlan {
                            pause_first_indices: Vec::new(),
                            target_ops: vec![(idx, SmtcOp::Pause)],
                            fallback_focus_app: None,
                            fallback_hw_key: None,
                        }
                    } else {
                        let pause_first = if !is_browser_app_id(&sessions[idx].app_id) {
                            competing_playing_browsers(sessions, Some(idx))
                        } else {
                            Vec::new()
                        };
                        SmtcPlan {
                            pause_first_indices: pause_first,
                            target_ops: vec![(idx, SmtcOp::Play)],
                            fallback_focus_app: None,
                            fallback_hw_key: None,
                        }
                    }
                } else {
                    SmtcPlan {
                        pause_first_indices: Vec::new(),
                        target_ops: Vec::new(),
                        fallback_focus_app: Some(fallback_focus_name_for_target(t)),
                        fallback_hw_key: if sessions.is_empty() {
                            Some(MediaCommand::PlayPause)
                        } else {
                            None
                        },
                    }
                }
            } else if let Some(idx) =
                pick_best_smtc_session(sessions, |s| s.is_playing, true)
            {
                SmtcPlan {
                    pause_first_indices: Vec::new(),
                    target_ops: vec![(idx, SmtcOp::Pause)],
                    fallback_focus_app: None,
                    fallback_hw_key: None,
                }
            } else if let Some(idx) =
                pick_best_smtc_session(sessions, |s| is_music_app_id(&s.app_id), false)
            {
                SmtcPlan {
                    pause_first_indices: Vec::new(),
                    target_ops: vec![(idx, SmtcOp::Play)],
                    fallback_focus_app: None,
                    fallback_hw_key: None,
                }
            } else if let Some(idx) = pick_best_smtc_session(sessions, |_| true, true) {
                SmtcPlan {
                    pause_first_indices: Vec::new(),
                    target_ops: vec![(idx, SmtcOp::TogglePlayPause)],
                    fallback_focus_app: None,
                    fallback_hw_key: None,
                }
            } else {
                SmtcPlan {
                    pause_first_indices: Vec::new(),
                    target_ops: Vec::new(),
                    fallback_focus_app: None,
                    fallback_hw_key: Some(MediaCommand::PlayPause),
                }
            }
        }
        MediaCommand::Next | MediaCommand::Previous => {
            let op = if cmd == MediaCommand::Next {
                SmtcOp::SkipNext
            } else {
                SmtcOp::SkipPrevious
            };
            let chosen = if let Some(t) = target {
                pick_best_smtc_session(sessions, |s| smtc_app_matches(&s.app_id, t), true)
                    .or_else(|| {
                        if t.eq_ignore_ascii_case("music") || t == "音乐" {
                            pick_best_smtc_session(sessions, |s| s.is_playing, true)
                        } else {
                            None
                        }
                    })
            } else {
                pick_best_smtc_session(
                    sessions,
                    |s| is_music_app_id(&s.app_id) && s.is_playing,
                    true,
                )
                .or_else(|| {
                    pick_best_smtc_session(sessions, |s| is_music_app_id(&s.app_id), true)
                })
                .or_else(|| pick_best_smtc_session(sessions, |s| s.is_playing, true))
                .or_else(|| pick_best_smtc_session(sessions, |_| true, true))
            };

            if let Some(idx) = chosen {
                SmtcPlan {
                    pause_first_indices: Vec::new(),
                    target_ops: vec![(idx, op)],
                    fallback_focus_app: None,
                    fallback_hw_key: None,
                }
            } else {
                SmtcPlan {
                    pause_first_indices: Vec::new(),
                    target_ops: Vec::new(),
                    fallback_focus_app: None,
                    fallback_hw_key: Some(cmd),
                }
            }
        }
    }
}

pub(crate) fn lookup_app_alias(query: &str) -> Option<&'static AppAliasRule> {
    let norm = query.trim().to_lowercase();
    let stripped = norm.strip_suffix(".exe").unwrap_or(&norm);
    APP_ALIAS_RULES.iter().find(|rule| {
        rule.query_aliases
            .iter()
            .any(|a| *a == norm || *a == stripped)
    })
}

/// Score a candidate top-level window against a user query using both direct title/exe matching
/// and Chinese/English app alias rules. Higher score wins; `None` means not a match.
pub(crate) fn score_window_candidate(
    query: &str,
    title: &str,
    exe_stem: &str,
    class_name: &str,
    is_iconic: bool,
    is_owned_or_tool: bool,
) -> Option<i32> {
    const IGNORED_CLASSES: &[&str] = &[
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "Progman",
        "WorkerW",
        "NotifyIconOverflowWindow",
        "DummyDWMListenerWindow",
        "EdgeUiInputTopWndClass",
        "ApplicationManager_DesktopShellWindow",
    ];
    if IGNORED_CLASSES.contains(&class_name) {
        return None;
    }

    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let q_stem = q.strip_suffix(".exe").unwrap_or(&q);
    let t = title.trim().to_lowercase();
    let e = exe_stem.trim().to_lowercase();

    // Never confuse desktop/taskbar helper windows owned by explorer.exe with real Explorer windows.
    if e == "explorer" && class_name != "CabinetWClass" && class_name != "ExploreWClass" {
        return None;
    }

    let mut score = 0i32;

    if let Some(rule) = lookup_app_alias(&q) {
        // Avoid matching QQMusic when the user specifically asked for chat app "qq".
        if rule.canonical == "qq"
            && (e == "qqmusic" || t.contains("qq音乐") || t.contains("qqmusic"))
        {
            return None;
        }

        if let Some(idx) = rule.exe_stems.iter().position(|s| *s == e) {
            score = score.max(110 - (idx as i32 * 5));
        }
        if e == "applicationframehost"
            && !rule.uwp_title_keywords.is_empty()
            && rule.uwp_title_keywords.iter().any(|k| t.contains(k))
        {
            score = score.max(105);
        }
        if !t.is_empty() {
            if rule.title_keywords.iter().any(|k| t == *k) {
                score = score.max(95);
            } else if rule.title_keywords.iter().any(|k| t.contains(k)) {
                score = score.max(85);
            }
        }
    }

    // Also allow direct title or process-name match for any arbitrary app/window title.
    if !e.is_empty() && e == q_stem {
        score = score.max(100);
    } else if !t.is_empty() && t == q {
        score = score.max(95);
    } else if !t.is_empty() && t.contains(&q) {
        // Guard "qq" direct title match from hitting "qq音乐".
        if !(q == "qq" && (e == "qqmusic" || t.contains("qq音乐") || t.contains("qqmusic"))) {
            score = score.max(80);
        }
    } else if !e.is_empty() && q_stem.len() >= 3 && e.contains(q_stem) {
        score = score.max(70);
    }

    if score == 0 {
        return None;
    }

    if !t.is_empty() {
        score += 10;
    } else {
        score -= 25;
    }
    if is_owned_or_tool {
        score -= 30;
    }
    if is_iconic {
        score -= 5;
    }

    Some(score)
}

/// Strictly validate that a URL uses `http://` or `https://` with a non-empty host
/// and contains no control characters before handing it to `ShellExecute`.
pub(crate) fn validate_http_url(url: &str) -> Result<&str, InputError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(InputError::Win32("网址不能为空".into()));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(InputError::Win32("网址包含非法控制字符".into()));
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return Err(InputError::Win32(format!(
            "仅支持 http:// 或 https:// 网址，已拒绝: {trimmed}"
        )));
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err(InputError::Win32(format!("无效网址主机名: {trimmed}")));
    }
    Ok(trimmed)
}

/// Collect `.lnk` shortcuts from prioritized `(root_dir, max_depth, per_root_budget)` specs
/// using per-root FIFO traversal so Start Menu shortcuts are NEVER starved by large Desktop folders.
pub(crate) fn collect_shortcuts_from_roots(roots: &[(PathBuf, u8, usize)]) -> Vec<PathBuf> {
    use std::collections::VecDeque;

    let mut shortcuts = Vec::new();
    for (root, max_depth, budget) in roots {
        let mut visited = 0usize;
        let mut queue: VecDeque<(PathBuf, u8)> = VecDeque::new();
        queue.push_back((root.clone(), 0));

        while let Some((dir, depth)) = queue.pop_front() {
            if depth > *max_depth || visited >= *budget {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                visited += 1;
                if visited >= *budget {
                    break;
                }
                let path = entry.path();
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_dir() {
                    if depth < *max_depth {
                        queue.push_back((path, depth + 1));
                    }
                    continue;
                }
                if !ft.is_file() {
                    continue;
                }
                let is_lnk = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("lnk"))
                    .unwrap_or(false);
                if is_lnk {
                    shortcuts.push(path);
                }
            }
        }
    }
    shortcuts
}

#[cfg(windows)]
fn cached_start_menu_shortcuts() -> Vec<PathBuf> {
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    type ShortcutCache = Mutex<Option<(Instant, Vec<PathBuf>)>>;
    const CACHE_TTL: Duration = Duration::from_secs(60);
    static CACHE: OnceLock<ShortcutCache> = OnceLock::new();
    let slot = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = slot.lock() {
        if let Some((captured_at, paths)) = guard.as_ref() {
            if captured_at.elapsed() < CACHE_TTL {
                return paths.clone();
            }
        }
    }

    // Scan Start Menu first (depth 4, dedicated budget per root), then Desktop TOP-LEVEL ONLY
    // (depth 0) so large user folders on Desktop never starve Start Menu apps like QQMusic!
    let mut roots: Vec<(PathBuf, u8, usize)> = Vec::new();
    if let Ok(progdata) = std::env::var("ProgramData") {
        roots.push((
            PathBuf::from(progdata).join(r"Microsoft\Windows\Start Menu\Programs"),
            4,
            1500,
        ));
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        roots.push((
            PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs"),
            4,
            1500,
        ));
    }
    if let Ok(public) = std::env::var("PUBLIC") {
        roots.push((PathBuf::from(public).join("Desktop"), 0, 400));
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        roots.push((PathBuf::from(profile).join("Desktop"), 0, 400));
    }

    let shortcuts = collect_shortcuts_from_roots(&roots);

    if let Ok(mut guard) = slot.lock() {
        *guard = Some((Instant::now(), shortcuts.clone()));
    }
    shortcuts
}

/// Checks Windows Registry (`HKEY_CLASSES_ROOT\<scheme>\URL Protocol`) before invoking a
/// custom URI protocol (e.g. `qqmusic://`, `orpheus://`) so unregistered schemes NEVER pop up
/// Windows' "获取打开此链接的应用 / Microsoft Store" modal dialog!
#[cfg(windows)]
fn is_custom_uri_scheme_registered(uri: &str) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CLASSES_ROOT, KEY_READ,
    };

    let Some((scheme, _)) = uri.split_once("://") else {
        return true;
    };
    let lower = scheme.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "http" || lower == "https" {
        return true;
    }

    let key_wide: Vec<u16> = std::ffi::OsStr::new(&lower)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let val_wide: Vec<u16> = std::ffi::OsStr::new("URL Protocol")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CLASSES_ROOT,
            PCWSTR(key_wide.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let has_protocol = RegQueryValueExW(
            hkey,
            PCWSTR(val_wide.as_ptr()),
            None,
            None,
            None,
            None,
        ) == ERROR_SUCCESS;
        let _ = RegCloseKey(hkey);
        has_protocol
    }
}

/// Scan Windows Start Menu and Desktop shortcuts (`.lnk`) for a matching application launcher
/// using a 60s in-memory index so repeated app launches avoid disk traversal overhead.
/// Strictly ignores uninstaller shortcuts ("卸载" / "uninstall").
#[cfg(windows)]
fn find_start_menu_shortcut(keywords: &[String]) -> Option<PathBuf> {
    let normalized: Vec<String> = keywords
        .iter()
        .map(|k| k.trim().to_lowercase())
        .filter(|k| !k.is_empty())
        .collect();
    if normalized.is_empty() {
        return None;
    }

    let mut best: Option<(i32, PathBuf)> = None;
    for path in cached_start_menu_shortcuts() {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let stem_lower = stem.to_lowercase();
        if stem_lower.contains("卸载") || stem_lower.contains("uninstall") {
            continue;
        }

        let mut score = 0i32;
        for (idx, kw) in normalized.iter().enumerate() {
            if stem_lower == *kw {
                score = score.max(100 - (idx as i32 * 5));
            } else if stem_lower.contains(kw) {
                // Guard "qq" from matching "QQ音乐".
                if !(kw == "qq"
                    && (stem_lower.contains("qq音乐") || stem_lower.contains("qqmusic")))
                {
                    score = score.max(75 - (idx as i32 * 5));
                }
            }
        }
        if score > 0 {
            // Prefer shorter shortcut names (e.g. "QQ音乐.lnk" over "QQ音乐 助手.lnk").
            score -= (stem_lower.chars().count() as i32).min(25);
            if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                best = Some((score, path));
            }
        }
    }

    best.map(|(_, p)| p)
}

#[cfg(windows)]
fn known_install_paths(canonical: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let pf = std::env::var("ProgramFiles").ok();
    let pf86 = std::env::var("ProgramFiles(x86)").ok();
    let local = std::env::var("LOCALAPPDATA").ok();

    match canonical {
        "chrome" | "browser" => {
            for base in [&pf, &pf86, &local].into_iter().flatten() {
                out.push(PathBuf::from(base).join(r"Google\Chrome\Application\chrome.exe"));
            }
            if canonical == "browser" {
                for base in [&pf86, &pf].into_iter().flatten() {
                    out.push(PathBuf::from(base).join(r"Microsoft\Edge\Application\msedge.exe"));
                }
            }
        }
        "edge" => {
            for base in [&pf86, &pf].into_iter().flatten() {
                out.push(PathBuf::from(base).join(r"Microsoft\Edge\Application\msedge.exe"));
            }
        }
        "qqmusic" => {
            for base in [&pf86, &pf].into_iter().flatten() {
                out.push(PathBuf::from(base).join(r"Tencent\QQMusic\QQMusic.exe"));
            }
            for p in [
                r"D:\Program Files (x86)\Tencent\QQMusic\QQMusic.exe",
                r"D:\Program Files\Tencent\QQMusic\QQMusic.exe",
                r"D:\QQMusic\QQMusic.exe",
                r"E:\QQMusic\QQMusic.exe",
            ] {
                out.push(PathBuf::from(p));
            }
        }
        "weixin" => {
            for base in [&pf, &pf86].into_iter().flatten() {
                out.push(PathBuf::from(base).join(r"Tencent\Weixin\Weixin.exe"));
                out.push(PathBuf::from(base).join(r"Tencent\WeChat\WeChat.exe"));
            }
            for p in [
                r"D:\Program Files\Tencent\Weixin\Weixin.exe",
                r"D:\Program Files (x86)\Tencent\WeChat\WeChat.exe",
                r"D:\Weixin\Weixin.exe",
                r"D:\WeChat\WeChat.exe",
            ] {
                out.push(PathBuf::from(p));
            }
        }
        "cloudmusic" => {
            for base in [&pf86, &pf].into_iter().flatten() {
                out.push(PathBuf::from(base).join(r"Netease\CloudMusic\cloudmusic.exe"));
            }
            for p in [
                r"D:\Program Files (x86)\Netease\CloudMusic\cloudmusic.exe",
                r"D:\CloudMusic\cloudmusic.exe",
            ] {
                out.push(PathBuf::from(p));
            }
        }
        "vscode" => {
            if let Some(base) = &local {
                out.push(PathBuf::from(base).join(r"Programs\Microsoft VS Code\Code.exe"));
            }
            if let Some(base) = &pf {
                out.push(PathBuf::from(base).join(r"Microsoft VS Code\Code.exe"));
            }
        }
        _ => {}
    }

    out.into_iter().filter(|p| p.is_file()).collect()
}

/// Format CLI arguments into a Windows CreateProcess/ShellExecute command-line parameter string.
pub(crate) fn format_windows_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.is_empty() || arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
                let mut quoted = String::with_capacity(arg.len() + 2);
                quoted.push('"');
                let mut backslashes = 0usize;
                for ch in arg.chars() {
                    if ch == '\\' {
                        backslashes += 1;
                    } else if ch == '"' {
                        for _ in 0..(backslashes * 2 + 1) {
                            quoted.push('\\');
                        }
                        quoted.push('"');
                        backslashes = 0;
                    } else {
                        for _ in 0..backslashes {
                            quoted.push('\\');
                        }
                        backslashes = 0;
                        quoted.push(ch);
                    }
                }
                for _ in 0..(backslashes * 2) {
                    quoted.push('\\');
                }
                quoted.push('"');
                quoted
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSession,
        GlobalSystemMediaTransportControlsSessionManager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus,
    };
    use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE, HWND, LPARAM, POINT, TRUE};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::Threading::{
        AttachThreadInput, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId,
        OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
        MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
        MOUSE_EVENT_FLAGS, VIRTUAL_KEY, VK_CONTROL, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE,
        VK_MEDIA_PREV_TRACK, VK_RETURN, VK_V, VK_VOLUME_DOWN, VK_VOLUME_MUTE,
        VK_VOLUME_UP,
    };
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, ShellExecuteW, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GetClassNameW, GetCursorPos,
        GetForegroundWindow, GetSystemMetrics, GetWindow, GetWindowLongW, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow, SetWindowPos,
        ShowWindow, ASFW_ANY, GWL_EXSTYLE, GW_OWNER, HWND_NOTOPMOST, HWND_TOPMOST,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOMOVE,
        SWP_NOSIZE, SWP_SHOWWINDOW, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNORMAL,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };

    pub fn get_cursor_pos() -> ScreenPoint {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        ScreenPoint { x: pt.x, y: pt.y }
    }

    fn normalize_virtual_coords(x: i32, y: i32) -> (i32, i32) {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

            let nx = (((x - vx) as f64) * 65535.0 / ((vw - 1).max(1) as f64)).round() as i32;
            let ny = (((y - vy) as f64) * 65535.0 / ((vh - 1).max(1) as f64)).round() as i32;
            (nx.clamp(0, 65535), ny.clamp(0, 65535))
        }
    }

    fn send_inputs(inputs: &[INPUT]) -> Result<(), InputError> {
        if inputs.is_empty() {
            return Ok(());
        }
        let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        evaluate_send_input_result(
            sent,
            inputs.len(),
            crate::protection::inspect_foreground_protection,
        )
    }

    fn move_cursor_raw(x: i32, y: i32) -> Result<(), InputError> {
        let (nx, ny) = normalize_virtual_coords(x, y);
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: nx,
                    dy: ny,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: SKYDIVE_MAGIC_TAG,
                },
            },
        };
        send_inputs(&[input])
    }

    fn mouse_button_flags(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
        match button {
            MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        }
    }

    fn mouse_flag_input(flags: MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: SKYDIVE_MAGIC_TAG,
                },
            },
        }
    }

    fn move_mouse_bezier<F>(
        to: ScreenPoint,
        duration_ms: u32,
        dragging: bool,
        controller: &SafetyController,
        on_cursor: &mut F,
    ) -> Result<(), InputError>
    where
        F: FnMut(f64, f64, bool),
    {
        let start = get_cursor_pos();
        let dx = (to.x - start.x) as f64;
        let dy = (to.y - start.y) as f64;
        let dist = (dx * dx + dy * dy).sqrt();
        if dist < 2.0 || duration_ms == 0 {
            move_cursor_raw(to.x, to.y)?;
            on_cursor(to.x as f64, to.y as f64, dragging);
            return Ok(());
        }

        // Subtle arc control point for human-like Skydive motion (flatter when dragging sliders/windows).
        let arc_scale = if dragging { 0.03 } else { 0.08 };
        let arc_offset = (dist * arc_scale).clamp(4.0, if dragging { 18.0 } else { 42.0 });
        let perp_x = -dy / dist;
        let perp_y = dx / dist;
        let ctrl_x = (start.x as f64 + to.x as f64) * 0.5 + perp_x * arc_offset;
        let ctrl_y = (start.y as f64 + to.y as f64) * 0.5 + perp_y * arc_offset;

        let clamped_ms = duration_ms.clamp(20, 900);
        let steps = ((clamped_ms as f64) / 7.5).round().clamp(5.0, 120.0) as u32;
        let sleep_dur = Duration::from_micros(((clamped_ms as u64) * 1000) / (steps as u64));

        for i in 1..=steps {
            if controller.is_aborted() {
                return Err(InputError::Aborted(
                    "鼠标滑行过程中收到 1ms 物理急停信号".into(),
                ));
            }
            let raw_t = (i as f64) / (steps as f64);
            // Smooth cubic ease-out: fast start, gentle landing.
            let t = 1.0 - (1.0 - raw_t).powi(3);
            let inv = 1.0 - t;
            let px = inv * inv * (start.x as f64)
                + 2.0 * inv * t * ctrl_x
                + t * t * (to.x as f64);
            let py = inv * inv * (start.y as f64)
                + 2.0 * inv * t * ctrl_y
                + t * t * (to.y as f64);

            move_cursor_raw(px.round() as i32, py.round() as i32)?;
            on_cursor(px, py, dragging);
            std::thread::sleep(sleep_dur);
        }

        Ok(())
    }

    pub fn move_mouse_smooth<F>(
        to: ScreenPoint,
        duration_ms: u32,
        controller: &SafetyController,
        on_cursor: &mut F,
    ) -> Result<(), InputError>
    where
        F: FnMut(f64, f64, bool),
    {
        let _timer = HighResTimerGuard::enter();
        move_mouse_bezier(to, duration_ms, false, controller, on_cursor)
    }

    /// RAII guard guaranteeing a pressed mouse button is always released even if 1ms abort fires mid-drag.
    struct MouseHoldGuard {
        up_flag: MOUSE_EVENT_FLAGS,
        released: bool,
    }

    impl MouseHoldGuard {
        fn release(&mut self) -> Result<(), InputError> {
            if !self.released {
                self.released = true;
                send_inputs(&[mouse_flag_input(self.up_flag)])?;
            }
            Ok(())
        }
    }

    impl Drop for MouseHoldGuard {
        fn drop(&mut self) {
            if !self.released {
                self.released = true;
                let _ = send_inputs(&[mouse_flag_input(self.up_flag)]);
            }
        }
    }

    /// Smoothly glide to `from`, press `button`, drag smoothly to `to`, and always release `button` cleanly.
    pub fn drag_mouse_smooth<F>(
        from: ScreenPoint,
        to: ScreenPoint,
        button: MouseButton,
        duration_ms: u32,
        controller: &SafetyController,
        on_cursor: &mut F,
    ) -> Result<(), InputError>
    where
        F: FnMut(f64, f64, bool),
    {
        if controller.is_aborted() {
            return Err(InputError::Aborted("拖拽开始前收到 1ms 急停信号".into()));
        }
        let _timer = HighResTimerGuard::enter();
        let pre_glide = adaptive_glide_duration_ms(get_cursor_pos(), from, 62);
        move_mouse_smooth(from, pre_glide, controller, on_cursor)?;
        let (down_flag, up_flag) = mouse_button_flags(button);
        send_inputs(&[mouse_flag_input(down_flag)])?;
        let mut hold = MouseHoldGuard {
            up_flag,
            released: false,
        };
        on_cursor(from.x as f64, from.y as f64, true);
        std::thread::sleep(Duration::from_millis(12));

        move_mouse_bezier(to, duration_ms.max(50), true, controller, on_cursor)?;
        std::thread::sleep(Duration::from_millis(10));
        hold.release()?;
        on_cursor(to.x as f64, to.y as f64, false);
        Ok(())
    }

    /// Smoothly draw a continuous polyline stroke (~120Hz interpolation) while holding `button`,
    /// checking `controller.is_aborted()` every 1ms and always releasing `button` via RAII `MouseHoldGuard`.
    pub fn draw_path_smooth<F>(
        points: &[ScreenPoint],
        button: MouseButton,
        duration_ms: u32,
        controller: &SafetyController,
        on_cursor: &mut F,
    ) -> Result<(), InputError>
    where
        F: FnMut(f64, f64, bool),
    {
        if points.is_empty() {
            return Ok(());
        }
        if controller.is_aborted() {
            return Err(InputError::Aborted("绘制路径开始前收到 1ms 急停信号".into()));
        }
        let _timer = HighResTimerGuard::enter();
        if points.len() == 1 {
            let pt = points[0];
            let pre_glide = adaptive_glide_duration_ms(get_cursor_pos(), pt, 55);
            move_mouse_smooth(pt, pre_glide, controller, on_cursor)?;
            on_cursor(pt.x as f64, pt.y as f64, true);
            click_mouse(button, false)?;
            on_cursor(pt.x as f64, pt.y as f64, false);
            return Ok(());
        }

        let start = points[0];
        let pre_glide = adaptive_glide_duration_ms(get_cursor_pos(), start, 55);
        move_mouse_smooth(start, pre_glide, controller, on_cursor)?;

        let clamped_ms = duration_ms.clamp(45, 420);
        // Target ~120Hz (~8.33ms per emitted step) while preserving every polyline vertex.
        let target_steps = ((clamped_ms as f64) / 8.333)
            .round()
            .max((points.len() - 1) as f64)
            .clamp(12.0, 960.0) as u32;
        let sampled = sample_polyline_points(points, target_steps);

        let (down_flag, up_flag) = mouse_button_flags(button);
        send_inputs(&[mouse_flag_input(down_flag)])?;
        let mut hold = MouseHoldGuard {
            up_flag,
            released: false,
        };
        on_cursor(start.x as f64, start.y as f64, true);
        sleep_abortable_1ms(
            Duration::from_millis(10),
            controller,
            "落笔阶段收到 1ms 物理急停信号",
        )?;

        let move_count = sampled.len().saturating_sub(1).max(1) as u64;
        let step_us = ((clamped_ms as u64) * 1000 / move_count).clamp(2000, 33000);
        let step_dur = Duration::from_micros(step_us);

        for pt in sampled.iter().skip(1) {
            if controller.is_aborted() {
                return Err(InputError::Aborted(
                    "绘制路径过程中收到 1ms 物理急停信号".into(),
                ));
            }
            move_cursor_raw(pt.x, pt.y)?;
            on_cursor(pt.x as f64, pt.y as f64, true);
            sleep_abortable_1ms(
                step_dur,
                controller,
                "绘制路径过程中收到 1ms 物理急停信号",
            )?;
        }

        sleep_abortable_1ms(
            Duration::from_millis(10),
            controller,
            "收笔阶段收到 1ms 物理急停信号",
        )?;
        hold.release()?;
        if let Some(last) = sampled.last() {
            on_cursor(last.x as f64, last.y as f64, false);
        }
        Ok(())
    }

    pub fn click_mouse(button: MouseButton, double: bool) -> Result<(), InputError> {
        let (down_flag, up_flag) = mouse_button_flags(button);
        let click_once = || -> Result<(), InputError> {
            send_inputs(&[mouse_flag_input(down_flag)])?;
            std::thread::sleep(Duration::from_millis(10));
            send_inputs(&[mouse_flag_input(up_flag)])
        };

        click_once()?;
        if double {
            std::thread::sleep(Duration::from_millis(28));
            click_once()?;
        }
        Ok(())
    }

    pub fn scroll_mouse(delta_x: i32, delta_y: i32) -> Result<(), InputError> {
        let mut inputs = Vec::new();
        if delta_y != 0 {
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: delta_y as u32,
                        dwFlags: MOUSEEVENTF_WHEEL,
                        time: 0,
                        dwExtraInfo: SKYDIVE_MAGIC_TAG,
                    },
                },
            });
        }
        if delta_x != 0 {
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: delta_x as u32,
                        dwFlags: MOUSEEVENTF_HWHEEL,
                        time: 0,
                        dwExtraInfo: SKYDIVE_MAGIC_TAG,
                    },
                },
            });
        }
        if !inputs.is_empty() {
            send_inputs(&inputs)?;
        }
        Ok(())
    }

    /// Split a large scroll gesture into smooth incremental wheel ticks with 1ms abort checks.
    pub fn scroll_mouse_smooth(
        delta_x: i32,
        delta_y: i32,
        steps: u32,
        controller: &SafetyController,
    ) -> Result<(), InputError> {
        let _timer = HighResTimerGuard::enter();
        let steps = steps.clamp(1, 24) as i32;
        let mut rem_x = delta_x;
        let mut rem_y = delta_y;
        for step in 0..steps {
            if controller.is_aborted() {
                return Err(InputError::Aborted("滚轮滚动过程中收到急停信号".into()));
            }
            let left = steps - step;
            let sx = rem_x / left;
            let sy = rem_y / left;
            rem_x -= sx;
            rem_y -= sy;
            if sx != 0 || sy != 0 {
                scroll_mouse(sx, sy)?;
            }
            if step + 1 < steps {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(())
    }

    fn key_input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if up {
                        KEYEVENTF_KEYUP
                    } else {
                        Default::default()
                    },
                    time: 0,
                    dwExtraInfo: SKYDIVE_MAGIC_TAG,
                },
            },
        }
    }

    static CLIPBOARD_PASTE_GEN: AtomicU64 = AtomicU64::new(0);
    static LAST_PASTE_MS: AtomicU64 = AtomicU64::new(0);

    pub fn type_text_lossless(
        text: &str,
        press_enter: bool,
        controller: &SafetyController,
    ) -> Result<(), InputError> {
        if controller.is_aborted() {
            return Err(InputError::Aborted("输入前收到急停信号".into()));
        }

        // If a previous lossless paste happened <125ms ago in the same batch, wait only the
        // remaining window so Chromium/Electron finishes reading the first paste cleanly.
        let last_paste = LAST_PASTE_MS.load(Ordering::Acquire);
        if last_paste > 0 {
            let elapsed = now_ms().saturating_sub(last_paste);
            if elapsed < 125 {
                sleep_abortable_1ms(
                    Duration::from_millis(125 - elapsed),
                    controller,
                    "等待上一段文本粘贴时收到急停信号",
                )?;
            }
        }

        let gen = CLIPBOARD_PASTE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        let mut clipboard =
            arboard::Clipboard::new().map_err(|e| InputError::Clipboard(e.to_string()))?;
        let previous = clipboard.get_text().ok();
        clipboard
            .set_text(text.to_string())
            .map_err(|e| InputError::Clipboard(e.to_string()))?;

        // Win32 SetClipboardData is synchronous; a brief 8ms tick is plenty before Ctrl+V.
        std::thread::sleep(Duration::from_millis(8));

        let paste_res = send_inputs(&[
            key_input(VK_CONTROL, false),
            key_input(VK_V, false),
            key_input(VK_V, true),
            key_input(VK_CONTROL, true),
        ]);
        LAST_PASTE_MS.store(now_ms(), Ordering::Release);

        // Restore the user's original clipboard asynchronously after 180ms so Chromium/Electron/
        // WeChat still receive the full lossless paste + Enter submit window WITHOUT blocking!
        if let Some(prev) = previous {
            let pasted = text.to_string();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(CLIPBOARD_RESTORE_DELAY_MS));
                if CLIPBOARD_PASTE_GEN.load(Ordering::Acquire) != gen {
                    return;
                }
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    if cb.get_text().ok().as_deref() == Some(pasted.as_str()) {
                        let _ = cb.set_text(prev);
                    }
                }
            });
        }

        paste_res?;

        if press_enter {
            sleep_abortable_1ms(
                Duration::from_millis(PASTE_TO_ENTER_DELAY_MS),
                controller,
                "回车提交前收到急停信号",
            )?;
            send_inputs(&[key_input(VK_RETURN, false), key_input(VK_RETURN, true)])?;
        }
        Ok(())
    }

    pub fn send_hotkey(keys: &[String]) -> Result<(), InputError> {
        if keys.is_empty() {
            return Ok(());
        }
        if keys.len() == 1 {
            let k = keys[0].trim().to_lowercase();
            let sw = match k.as_str() {
                "windowminimize" | "window_minimize" | "minimize_window" => Some(SW_MINIMIZE),
                "windowmaximize" | "window_maximize" | "maximize_window" => Some(SW_MAXIMIZE),
                "windowrestore" | "window_restore" | "restore_window" => Some(SW_RESTORE),
                _ => None,
            };
            if let Some(cmd) = sw {
                unsafe {
                    let hwnd = GetForegroundWindow();
                    if !hwnd.0.is_null() {
                        let _ = ShowWindow(hwnd, cmd);
                    }
                }
                return Ok(());
            }
        }
        let vks: Vec<VIRTUAL_KEY> = resolve_hotkey_vks(keys)?
            .into_iter()
            .map(VIRTUAL_KEY)
            .collect();
        let mut seq = Vec::with_capacity(vks.len() * 2);
        for &vk in &vks {
            seq.push(key_input(vk, false));
        }
        for &vk in vks.iter().rev() {
            seq.push(key_input(vk, true));
        }
        send_inputs(&seq)
    }

    fn is_token_elevated(token: HANDLE) -> bool {
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok()
        };
        ok && elev.TokenIsElevated != 0
    }

    pub fn is_self_elevated() -> bool {
        static SELF_ELEVATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *SELF_ELEVATED.get_or_init(|| unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let res = is_token_elevated(token);
            let _ = CloseHandle(token);
            res
        })
    }

    fn window_title(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if len <= 0 {
            return String::new();
        }
        OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned()
    }

    pub fn get_foreground_window_title() -> String {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            return String::new();
        }
        window_title(hwnd)
    }

    pub fn check_foreground_elevation() -> ElevationStatus {
        let self_elevated = is_self_elevated();
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            return ElevationStatus {
                foreground_title: String::new(),
                foreground_elevated: false,
                self_elevated,
            };
        }

        let title = window_title(hwnd);
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid == 0 {
            return ElevationStatus {
                foreground_title: title,
                foreground_elevated: false,
                self_elevated,
            };
        }

        let foreground_elevated = unsafe {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(proc_handle) => {
                    let mut token = HANDLE::default();
                    let elevated =
                        if OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token).is_ok() {
                            let val = is_token_elevated(token);
                            let _ = CloseHandle(token);
                            val
                        } else {
                            // Unable to open process token from non-elevated context implies higher IL.
                            !self_elevated
                        };
                    let _ = CloseHandle(proc_handle);
                    elevated
                }
                Err(_) => {
                    // Access denied when querying a foreground process from standard user token
                    // reliably indicates an elevated / protected process under Windows UIPI.
                    !self_elevated
                }
            }
        };

        ElevationStatus {
            foreground_title: title,
            foreground_elevated,
            self_elevated,
        }
    }

    fn to_wide_null(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Launch the specified executable elevated via Windows UAC `ShellExecuteW("runas", ...)`.
    /// Callers should exit their current non-elevated process after this returns `Ok(())`.
    pub fn relaunch_exe_as_admin(exe_path: &Path, args: &[String]) -> Result<(), InputError> {
        if !exe_path.exists() {
            return Err(InputError::Win32(format!(
                "待提权重启的程序不存在: {}",
                exe_path.display()
            )));
        }

        let file_wide = to_wide_null(exe_path.as_os_str());
        let params_str = format_windows_args(args);
        let params_wide: Vec<u16> = if params_str.is_empty() {
            Vec::new()
        } else {
            to_wide_null(std::ffi::OsStr::new(&params_str))
        };
        let cwd_wide: Vec<u16> = exe_path
            .parent()
            .map(|p| to_wide_null(p.as_os_str()))
            .unwrap_or_default();

        let params_ptr = if params_wide.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(params_wide.as_ptr())
        };
        let cwd_ptr = if cwd_wide.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(cwd_wide.as_ptr())
        };

        let result = unsafe {
            ShellExecuteW(
                HWND::default(),
                w!("runas"),
                PCWSTR(file_wide.as_ptr()),
                params_ptr,
                cwd_ptr,
                SW_SHOWNORMAL,
            )
        };

        let code = result.0 as isize;
        if code > 32 {
            Ok(())
        } else if code == 5 {
            Err(InputError::Win32(
                "管理员提权请求被拒绝或已取消 (ShellExecuteW code=5)".into(),
            ))
        } else {
            Err(InputError::Win32(format!(
                "ShellExecuteW(\"runas\") 启动提权实例失败 (code={code})"
            )))
        }
    }

    /// Relaunch the current executable with UAC administrator privileges (`ShellExecuteW("runas")`)
    /// so Antigravity Skydive can seamlessly interact with UIPI-protected admin windows.
    pub fn relaunch_as_admin() -> Result<(), InputError> {
        let exe = std::env::current_exe().map_err(|e| {
            InputError::Win32(format!("无法定位当前可执行文件路径: {e}"))
        })?;
        let args: Vec<String> = std::env::args().skip(1).collect();
        relaunch_exe_as_admin(&exe, &args)
    }

    fn window_class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        if len <= 0 {
            return String::new();
        }
        OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned()
    }

    fn process_exe_stem(pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        unsafe {
            let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            else {
                return String::new();
            };
            let mut buf = [0u16; 512];
            let mut size = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                proc_handle,
                PROCESS_NAME_WIN32,
                PWSTR::from_raw(buf.as_mut_ptr()),
                &mut size,
            )
            .is_ok();
            let _ = CloseHandle(proc_handle);
            if !ok || size == 0 {
                return String::new();
            }
            let full = OsString::from_wide(&buf[..size as usize]);
            Path::new(&full)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        }
    }

    struct EnumCandidate {
        hwnd: HWND,
        title: String,
        exe_stem: String,
        score: i32,
    }

    struct EnumContext<'a> {
        query: &'a str,
        self_pid: u32,
        best: Option<EnumCandidate>,
    }

    unsafe extern "system" fn enum_windows_match_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !IsWindowVisible(hwnd).as_bool() {
            return TRUE;
        }
        let ctx = &mut *(lparam.0 as *mut EnumContext<'_>);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.self_pid {
            return TRUE;
        }

        let title = window_title(hwnd);
        let class_name = window_class_name(hwnd);
        let exe_stem = process_exe_stem(pid);

        if title.is_empty() && exe_stem.is_empty() {
            return TRUE;
        }

        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let is_tool = (ex_style & WS_EX_TOOLWINDOW.0) != 0;
        let has_owner = GetWindow(hwnd, GW_OWNER)
            .map(|h| !h.0.is_null())
            .unwrap_or(false);
        let is_iconic = IsIconic(hwnd).as_bool();

        if let Some(score) = score_window_candidate(
            ctx.query,
            &title,
            &exe_stem,
            &class_name,
            is_iconic,
            is_tool || has_owner,
        ) {
            if ctx.best.as_ref().map(|b| score > b.score).unwrap_or(true) {
                ctx.best = Some(EnumCandidate {
                    hwnd,
                    title,
                    exe_stem,
                    score,
                });
            }
        }
        TRUE
    }

    fn bring_hwnd_to_foreground(hwnd: HWND) {
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }

            let fg_hwnd = GetForegroundWindow();
            let fg_tid = if !fg_hwnd.0.is_null() {
                GetWindowThreadProcessId(fg_hwnd, None)
            } else {
                0
            };
            let target_tid = GetWindowThreadProcessId(hwnd, None);
            let cur_tid = GetCurrentThreadId();

            let attached_fg =
                fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let attached_target = target_tid != 0
                && target_tid != cur_tid
                && target_tid != fg_tid
                && AttachThreadInput(cur_tid, target_tid, true).as_bool();

            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);

            // Fallback z-order nudge if Windows foreground lock initially ignored SetForegroundWindow.
            if GetForegroundWindow() != hwnd {
                let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                let already_topmost = (ex_style & WS_EX_TOPMOST.0) != 0;
                if !already_topmost {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_NOTOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                }
                let _ = BringWindowToTop(hwnd);
                let _ = SetForegroundWindow(hwnd);
            }

            if attached_target {
                let _ = AttachThreadInput(cur_tid, target_tid, false);
            }
            if attached_fg {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
        }
    }

    /// Find a running visible/minimized Windows 11 window by Chinese/English title or process alias,
    /// restore it if minimized, and bring it reliably to the foreground.
    pub fn focus_window_by_title(query: &str) -> Result<String, InputError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err(InputError::Win32("窗口匹配关键字不能为空".into()));
        }

        let mut ctx = EnumContext {
            query: trimmed,
            self_pid: unsafe { GetCurrentProcessId() },
            best: None,
        };
        unsafe {
            let _ = EnumWindows(
                Some(enum_windows_match_proc),
                LPARAM((&mut ctx as *mut EnumContext<'_>) as isize),
            );
        }

        let Some(candidate) = ctx.best else {
            return Err(InputError::Win32(format!(
                "未找到匹配「{trimmed}」的运行中窗口"
            )));
        };

        bring_hwnd_to_foreground(candidate.hwnd);
        let label = if !candidate.title.is_empty() {
            candidate.title
        } else {
            candidate.exe_stem
        };
        Ok(label)
    }

    /// Launch a file, executable, `.lnk` shortcut, or URI via Win32 `ShellExecuteExW("open", ...)`
    /// with `SEE_MASK_FLAG_NO_UI` so missing fallback candidates never pop up error dialogs.
    fn shell_open_silent(target: &std::ffi::OsStr, args: &[String]) -> Result<(), InputError> {
        let file_wide = to_wide_null(target);
        let params_str = format_windows_args(args);
        let params_wide: Vec<u16> = if params_str.is_empty() {
            Vec::new()
        } else {
            to_wide_null(std::ffi::OsStr::new(&params_str))
        };
        let params_ptr = if params_wide.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(params_wide.as_ptr())
        };

        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_FLAG_NO_UI,
            hwnd: HWND::default(),
            lpVerb: w!("open"),
            lpFile: PCWSTR(file_wide.as_ptr()),
            lpParameters: params_ptr,
            lpDirectory: PCWSTR::null(),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };

        unsafe { ShellExecuteExW(&mut sei) }.map_err(|e| {
            InputError::Win32(format!(
                "ShellExecuteExW(\"open\", {:?}) 失败: {e}",
                target
            ))
        })
    }

    fn wait_for_launched_window(
        poll_query: &str,
        fallback_label: String,
        controller: Option<&SafetyController>,
    ) -> Result<String, InputError> {
        let deadline = std::time::Instant::now() + Duration::from_millis(2500);
        loop {
            if controller.is_some_and(SafetyController::is_aborted) {
                return Err(InputError::Aborted(
                    "等待应用窗口启动就绪时收到急停信号".into(),
                ));
            }
            if let Ok(focused) = focus_window_by_title(poll_query) {
                // Allow brief initial frame/canvas render so Step 2 sees a ready app window.
                let mut rendered_ms = 0u64;
                while rendered_ms < 85 {
                    if controller.is_some_and(SafetyController::is_aborted) {
                        return Err(InputError::Aborted(
                            "等待应用首帧渲染时收到急停信号".into(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(12));
                    rendered_ms += 12;
                }
                return Ok(focused);
            }
            if std::time::Instant::now() >= deadline {
                return Ok(fallback_label);
            }
            // Poll in 20ms slices while checking abort every 10ms for rapid launch detection.
            for _ in 0..2 {
                if controller.is_some_and(SafetyController::is_aborted) {
                    return Err(InputError::Aborted(
                        "等待应用窗口启动就绪时收到急停信号".into(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// Instantly focus a matching running app window (~20ms), or launch it cleanly via Windows
    /// `ShellExecuteExW("open", ...)` and smartly wait up to 2500ms (abortable in 50ms slices)
    /// until the new window appears, comes to foreground, and completes initial 180ms render.
    pub fn launch_app_or_focus_abortable(
        name: &str,
        args: &[String],
        controller: Option<&SafetyController>,
    ) -> Result<String, InputError> {
        set_last_launch_already_running(false);
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(InputError::Win32("应用名称不能为空".into()));
        }
        if controller.is_some_and(SafetyController::is_aborted) {
            return Err(InputError::Aborted("启动应用前收到急停信号".into()));
        }

        // 1) Fast path: if no explicit CLI arguments were passed, switch to an already-running window.
        if args.is_empty() {
            if let Ok(focused) = focus_window_by_title(trimmed) {
                set_last_launch_already_running(true);
                return Ok(focused);
            }
        }

        // 2) Direct file path if the caller provided an existing executable or shortcut path.
        let direct_path = Path::new(trimmed);
        if direct_path.is_file() {
            set_last_launch_already_running(false);
            shell_open_silent(direct_path.as_os_str(), args)?;
            let poll_query = direct_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(trimmed);
            return wait_for_launched_window(poll_query, trimmed.to_string(), controller);
        }

        let mut candidates: Vec<std::ffi::OsString> = Vec::new();
        let mut push_unique = |cand: std::ffi::OsString| {
            if !candidates
                .iter()
                .any(|c| c.to_string_lossy().eq_ignore_ascii_case(&cand.to_string_lossy()))
            {
                candidates.push(cand);
            }
        };

        if let Some(rule) = lookup_app_alias(trimmed) {
            // Known absolute install paths first (instant, zero Start Menu disk scan!).
            let known = known_install_paths(rule.canonical);
            for path in &known {
                push_unique(path.clone().into_os_string());
            }
            // Only query cached Start Menu / Desktop `.lnk` shortcuts if no known path exists.
            if known.is_empty() && !rule.shortcut_keywords.is_empty() {
                let kws: Vec<String> = rule.shortcut_keywords.iter().map(|s| (*s).into()).collect();
                if let Some(lnk) = find_start_menu_shortcut(&kws) {
                    push_unique(lnk.into_os_string());
                }
            }
            // Alias shell targets (e.g. `chrome.exe`, `msedge.exe`, `ms-settings:`, `notepad.exe`).
            for target in rule.launch_targets {
                // Skip URL fallbacks when caller supplied explicit CLI args.
                if !args.is_empty()
                    && (target.starts_with("http://") || target.starts_with("https://"))
                {
                    continue;
                }
                push_unique(std::ffi::OsString::from(*target));
            }
        } else {
            // Generic Start Menu / Desktop `.lnk` lookup for arbitrary apps (e.g. "剪映", "飞书").
            if let Some(lnk) = find_start_menu_shortcut(&[trimmed.to_string()]) {
                push_unique(lnk.into_os_string());
            }
            push_unique(std::ffi::OsString::from(trimmed));
            if !trimmed.to_ascii_lowercase().ends_with(".exe")
                && !trimmed.contains(':')
                && !trimmed.contains('\\')
                && !trimmed.contains('/')
            {
                push_unique(std::ffi::OsString::from(format!("{trimmed}.exe")));
            }
        }

        let mut last_err = None;
        for cand in candidates {
            let cand_str = cand.to_string_lossy().into_owned();
            // Never hand an unregistered custom URI scheme (like `qqmusic://`) to ShellExecuteExW,
            // which otherwise pops up Windows' "获取打开此链接的应用 / Microsoft Store" modal!
            if cand_str.contains("://") && !is_custom_uri_scheme_registered(&cand_str) {
                continue;
            }
            // URI targets (ms-settings:, https://, qqmusic://) ignore CLI args cleanly.
            let pass_args: &[String] = if cand_str.contains("://") || cand_str.ends_with(':') {
                &[]
            } else {
                args
            };
            set_last_launch_already_running(false);
            match shell_open_silent(&cand, pass_args) {
                Ok(()) => return wait_for_launched_window(trimmed, cand_str, controller),
                Err(e) => last_err = Some(e),
            }
        }

        Err(last_err.unwrap_or_else(|| {
            InputError::Win32(format!("未能启动或找到应用「{trimmed}」"))
        }))
    }

    pub fn launch_app_or_focus(name: &str, args: &[String]) -> Result<String, InputError> {
        launch_app_or_focus_abortable(name, args, None)
    }

    /// Validate an `http://` or `https://` URL and open it immediately in the default browser.
    pub fn open_url(url: &str) -> Result<(), InputError> {
        let valid = validate_http_url(url)?;
        shell_open_silent(std::ffi::OsStr::new(valid), &[])
    }

    fn send_hardware_media_key(cmd: MediaCommand) -> Result<(), InputError> {
        let vk = match cmd {
            MediaCommand::Play | MediaCommand::Pause | MediaCommand::PlayPause => {
                VK_MEDIA_PLAY_PAUSE
            }
            MediaCommand::Next => VK_MEDIA_NEXT_TRACK,
            MediaCommand::Previous => VK_MEDIA_PREV_TRACK,
            MediaCommand::VolumeUp => VK_VOLUME_UP,
            MediaCommand::VolumeDown => VK_VOLUME_DOWN,
            MediaCommand::Mute => VK_VOLUME_MUTE,
        };
        send_inputs(&[key_input(vk, false), key_input(vk, true)])
    }

    type SmtcControlOutcome = Result<(Option<String>, Option<MediaCommand>), InputError>;

    enum SmtcWorkerJob {
        List(std::sync::mpsc::SyncSender<Result<Vec<SmtcSessionSnapshot>, InputError>>),
        Control {
            cmd: MediaCommand,
            target_app: Option<String>,
            reply: std::sync::mpsc::SyncSender<SmtcControlOutcome>,
        },
    }

    fn smtc_worker_tx() -> Result<&'static std::sync::mpsc::Sender<SmtcWorkerJob>, InputError> {
        use std::sync::OnceLock;
        static SMTC_TX: OnceLock<std::sync::mpsc::Sender<SmtcWorkerJob>> = OnceLock::new();
        Ok(SMTC_TX.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<SmtcWorkerJob>();
            let _ = std::thread::Builder::new()
                .name("skydive-smtc".into())
                .spawn(move || {
                    let com_inited =
                        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
                    let mut cached_manager: Option<GlobalSystemMediaTransportControlsSessionManager> =
                        None;

                    while let Ok(job) = rx.recv() {
                        match job {
                            SmtcWorkerJob::List(reply) => {
                                let res = inspect_smtc_sessions_with_cache(&mut cached_manager)
                                    .map(|(_, snaps)| snaps);
                                let _ = reply.send(res);
                            }
                            SmtcWorkerJob::Control {
                                cmd,
                                target_app,
                                reply,
                            } => {
                                let res = (|| {
                                    let (sessions, snapshots) =
                                        inspect_smtc_sessions_with_cache(&mut cached_manager)?;
                                    let plan =
                                        plan_smtc_action(cmd, target_app.as_deref(), &snapshots);

                                    for &idx in &plan.pause_first_indices {
                                        if let (Some(sess), Some(snap)) =
                                            (sessions.get(idx), snapshots.get(idx))
                                        {
                                            let _ = execute_smtc_op(sess, snap, SmtcOp::Pause);
                                        }
                                    }

                                    let mut any_target_failed_skip = false;
                                    for &(idx, op) in &plan.target_ops {
                                        if let (Some(sess), Some(snap)) =
                                            (sessions.get(idx), snapshots.get(idx))
                                        {
                                            let ok = execute_smtc_op(sess, snap, op);
                                            if !ok
                                                && matches!(
                                                    op,
                                                    SmtcOp::SkipNext | SmtcOp::SkipPrevious
                                                )
                                            {
                                                any_target_failed_skip = true;
                                            }
                                        }
                                    }

                                    let has_competing_current = snapshots.iter().any(|s| {
                                        s.is_current
                                            && target_app
                                                .as_deref()
                                                .is_some_and(|t| !smtc_app_matches(&s.app_id, t))
                                    });

                                    let hw_fallback = plan.fallback_hw_key.or(
                                        if any_target_failed_skip && !has_competing_current {
                                            Some(cmd)
                                        } else {
                                            None
                                        },
                                    );

                                    Ok((plan.fallback_focus_app, hw_fallback))
                                })();
                                let _ = reply.send(res);
                            }
                        }
                    }

                    drop(cached_manager);
                    if com_inited {
                        unsafe { CoUninitialize() };
                    }
                });
            tx
        }))
    }

    fn inspect_smtc_sessions_with_cache(
        cached_manager: &mut Option<GlobalSystemMediaTransportControlsSessionManager>,
    ) -> Result<
        (
            Vec<GlobalSystemMediaTransportControlsSession>,
            Vec<SmtcSessionSnapshot>,
        ),
        InputError,
    > {
        if let Some(mgr) = cached_manager.as_ref() {
            if let Ok(res) = inspect_smtc_sessions_from_manager(mgr) {
                return Ok(res);
            }
            *cached_manager = None;
        }
        let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
            .map_err(|e| InputError::Win32(format!("SMTC RequestAsync failed: {e}")))?
            .get()
            .map_err(|e| InputError::Win32(format!("SMTC manager get failed: {e}")))?;
        let res = inspect_smtc_sessions_from_manager(&manager)?;
        *cached_manager = Some(manager);
        Ok(res)
    }

    fn inspect_smtc_sessions_from_manager(
        manager: &GlobalSystemMediaTransportControlsSessionManager,
    ) -> Result<
        (
            Vec<GlobalSystemMediaTransportControlsSession>,
            Vec<SmtcSessionSnapshot>,
        ),
        InputError,
    > {

        let current_session = manager.GetCurrentSession().ok();
        let current_app_id = current_session
            .as_ref()
            .and_then(|s| s.SourceAppUserModelId().ok())
            .map(|h| h.to_string_lossy());

        let vec_view = manager
            .GetSessions()
            .map_err(|e| InputError::Win32(format!("SMTC GetSessions failed: {e}")))?;
        let count = vec_view.Size().unwrap_or(0);

        let mut sessions = Vec::with_capacity(count as usize);
        let mut snapshots = Vec::with_capacity(count as usize);
        let mut current_marked = false;

        for idx in 0..count {
            let Ok(session) = vec_view.GetAt(idx) else {
                continue;
            };
            let app_id = session
                .SourceAppUserModelId()
                .map(|h| h.to_string_lossy())
                .unwrap_or_default();
            let playback = session.GetPlaybackInfo().ok();
            let status = playback.as_ref().and_then(|p| p.PlaybackStatus().ok());
            let controls = playback.as_ref().and_then(|p| p.Controls().ok());

            let is_playing = status
                == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
            let is_paused = status
                == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused);
            let is_current = current_session
                .as_ref()
                .is_some_and(|cur| cur == &session);
            if is_current {
                current_marked = true;
            }

            let can_play = controls
                .as_ref()
                .and_then(|c| c.IsPlayEnabled().ok())
                .unwrap_or(false);
            let can_pause = controls
                .as_ref()
                .and_then(|c| c.IsPauseEnabled().ok())
                .unwrap_or(false);
            let can_next = controls
                .as_ref()
                .and_then(|c| c.IsNextEnabled().ok())
                .unwrap_or(false);
            let can_previous = controls
                .as_ref()
                .and_then(|c| c.IsPreviousEnabled().ok())
                .unwrap_or(false);

            sessions.push(session);
            snapshots.push(SmtcSessionSnapshot {
                app_id,
                is_playing,
                is_paused,
                is_current,
                can_play,
                can_pause,
                can_next,
                can_previous,
            });
        }

        // Fallback current match by app_id if COM wrapper pointer identity differed.
        if !current_marked {
            if let Some(cur_id) = current_app_id {
                if let Some(snap) = snapshots
                    .iter_mut()
                    .find(|s| s.app_id.eq_ignore_ascii_case(&cur_id))
                {
                    snap.is_current = true;
                }
            }
        }

        Ok((sessions, snapshots))
    }

    /// Read-only inspection of all active Windows WinRT SMTC media sessions (via warm MTA worker).
    pub fn list_smtc_sessions() -> Result<Vec<SmtcSessionSnapshot>, InputError> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        smtc_worker_tx()?
            .send(SmtcWorkerJob::List(tx))
            .map_err(|_| InputError::Win32("SMTC worker channel closed".into()))?;
        rx.recv_timeout(Duration::from_millis(800))
            .map_err(|_| InputError::Win32("SMTC session listing timed out".into()))?
    }

    fn execute_smtc_op(
        session: &GlobalSystemMediaTransportControlsSession,
        snap: &SmtcSessionSnapshot,
        op: SmtcOp,
    ) -> bool {
        match op {
            SmtcOp::Play => {
                let played = session
                    .TryPlayAsync()
                    .and_then(|a| a.get())
                    .unwrap_or(false);
                if played {
                    true
                } else if snap.is_paused {
                    session
                        .TryTogglePlayPauseAsync()
                        .and_then(|a| a.get())
                        .unwrap_or(false)
                } else {
                    false
                }
            }
            SmtcOp::Pause => session
                .TryPauseAsync()
                .and_then(|a| a.get())
                .unwrap_or(false),
            SmtcOp::TogglePlayPause => session
                .TryTogglePlayPauseAsync()
                .and_then(|a| a.get())
                .unwrap_or(false),
            SmtcOp::SkipNext => session
                .TrySkipNextAsync()
                .and_then(|a| a.get())
                .unwrap_or(false),
            SmtcOp::SkipPrevious => session
                .TrySkipPreviousAsync()
                .and_then(|a| a.get())
                .unwrap_or(false),
        }
    }

    /// Targeted Windows WinRT SMTC media controller with hardware key fallback.
    /// Avoids browser SMTC hijacking (e.g. Edge/Douyin overriding QQMusic/NetEase CloudMusic).
    pub fn send_media_command_targeted(
        cmd: MediaCommand,
        target_app: Option<&str>,
    ) -> Result<(), InputError> {
        // Volume & Mute always use magic-tagged hardware keys.
        if matches!(
            cmd,
            MediaCommand::VolumeUp | MediaCommand::VolumeDown | MediaCommand::Mute
        ) {
            return send_hardware_media_key(cmd);
        }

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let outcome = smtc_worker_tx()
            .and_then(|worker| {
                worker
                    .send(SmtcWorkerJob::Control {
                        cmd,
                        target_app: target_app.map(str::to_string),
                        reply: tx,
                    })
                    .map_err(|_| InputError::Win32("SMTC worker channel closed".into()))
            })
            .and_then(|()| {
                rx.recv_timeout(Duration::from_millis(800))
                    .map_err(|_| InputError::Win32("SMTC control timed out".into()))?
            });

        match outcome {
            Ok((focus_app, hw_fallback)) => {
                if let Some(app_name) = focus_app {
                    if focus_window_by_title(&app_name).is_ok() && hw_fallback.is_some() {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                if let Some(hw_cmd) = hw_fallback {
                    send_hardware_media_key(hw_cmd)?;
                }
                Ok(())
            }
            Err(e) => {
                tracing::warn!("SMTC control unavailable, falling back to hardware media key: {e}");
                send_hardware_media_key(cmd)
            }
        }
    }

    /// Send a media/volume command via SMTC (or native hardware key fallback).
    pub fn send_media_command(cmd: MediaCommand) -> Result<(), InputError> {
        send_media_command_targeted(cmd, None)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn get_cursor_pos() -> ScreenPoint {
        ScreenPoint { x: 0, y: 0 }
    }
    pub fn move_mouse_smooth<F>(
        _to: ScreenPoint,
        _duration_ms: u32,
        _controller: &SafetyController,
        _on_cursor: &mut F,
    ) -> Result<(), InputError>
    where
        F: FnMut(f64, f64, bool),
    {
        Ok(())
    }
    pub fn drag_mouse_smooth<F>(
        _from: ScreenPoint,
        _to: ScreenPoint,
        _button: MouseButton,
        _duration_ms: u32,
        _controller: &SafetyController,
        _on_cursor: &mut F,
    ) -> Result<(), InputError>
    where
        F: FnMut(f64, f64, bool),
    {
        Ok(())
    }
    pub fn draw_path_smooth<F>(
        _points: &[ScreenPoint],
        _button: MouseButton,
        _duration_ms: u32,
        _controller: &SafetyController,
        _on_cursor: &mut F,
    ) -> Result<(), InputError>
    where
        F: FnMut(f64, f64, bool),
    {
        Ok(())
    }
    pub fn click_mouse(_button: MouseButton, _double: bool) -> Result<(), InputError> {
        Ok(())
    }
    pub fn scroll_mouse(_delta_x: i32, _delta_y: i32) -> Result<(), InputError> {
        Ok(())
    }
    pub fn scroll_mouse_smooth(
        _delta_x: i32,
        _delta_y: i32,
        _steps: u32,
        _controller: &SafetyController,
    ) -> Result<(), InputError> {
        Ok(())
    }
    pub fn type_text_lossless(
        _text: &str,
        _press_enter: bool,
        _controller: &SafetyController,
    ) -> Result<(), InputError> {
        Ok(())
    }
    pub fn send_hotkey(keys: &[String]) -> Result<(), InputError> {
        if keys.is_empty() {
            return Ok(());
        }
        if keys.len() == 1 {
            let k = keys[0].trim().to_lowercase();
            if matches!(
                k.as_str(),
                "windowminimize"
                    | "window_minimize"
                    | "minimize_window"
                    | "windowmaximize"
                    | "window_maximize"
                    | "maximize_window"
                    | "windowrestore"
                    | "window_restore"
                    | "restore_window"
            ) {
                return Ok(());
            }
        }
        let _ = resolve_hotkey_vks(keys)?;
        Ok(())
    }
    pub fn is_self_elevated() -> bool {
        false
    }
    pub fn get_foreground_window_title() -> String {
        String::new()
    }
    pub fn check_foreground_elevation() -> ElevationStatus {
        ElevationStatus {
            foreground_title: String::new(),
            foreground_elevated: false,
            self_elevated: false,
        }
    }
    pub fn relaunch_exe_as_admin(_exe_path: &Path, _args: &[String]) -> Result<(), InputError> {
        Err(InputError::Win32(
            "relaunch_as_admin is only supported on Windows".into(),
        ))
    }
    pub fn relaunch_as_admin() -> Result<(), InputError> {
        Err(InputError::Win32(
            "relaunch_as_admin is only supported on Windows".into(),
        ))
    }
    pub fn focus_window_by_title(query: &str) -> Result<String, InputError> {
        if query.trim().is_empty() {
            return Err(InputError::Win32("窗口匹配关键字不能为空".into()));
        }
        Err(InputError::Win32(
            "focus_window_by_title is only supported on Windows".into(),
        ))
    }
    pub fn launch_app_or_focus_abortable(
        name: &str,
        _args: &[String],
        _controller: Option<&SafetyController>,
    ) -> Result<String, InputError> {
        set_last_launch_already_running(false);
        if name.trim().is_empty() {
            return Err(InputError::Win32("应用名称不能为空".into()));
        }
        Err(InputError::Win32(
            "launch_app_or_focus is only supported on Windows".into(),
        ))
    }
    pub fn launch_app_or_focus(name: &str, args: &[String]) -> Result<String, InputError> {
        launch_app_or_focus_abortable(name, args, None)
    }
    pub fn open_url(url: &str) -> Result<(), InputError> {
        let _ = validate_http_url(url)?;
        Err(InputError::Win32(
            "open_url is only supported on Windows".into(),
        ))
    }
    pub fn list_smtc_sessions() -> Result<Vec<SmtcSessionSnapshot>, InputError> {
        Ok(Vec::new())
    }
    pub fn send_media_command_targeted(
        _cmd: MediaCommand,
        _target_app: Option<&str>,
    ) -> Result<(), InputError> {
        Ok(())
    }
    pub fn send_media_command(_cmd: MediaCommand) -> Result<(), InputError> {
        Ok(())
    }
}

pub use imp::*;

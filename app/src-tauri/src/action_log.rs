//! Lightweight persistent local action log (append-only JSONL) at
//! `%LOCALAPPDATA%\AntigravitySkydive\action_log.jsonl`.
//!
//! Designed to never panic and never block the Tauri UI or input worker threads:
//! - Writers enqueue structured entries via a bounded non-blocking `SyncSender`.
//! - A single background thread serializes JSONL lines and auto-rotates/truncates
//!   when the active log exceeds 2 MB so disk usage stays bounded.

use serde::Serialize;
use skydive_protocol::{now_ms, DesktopAction};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::sync::OnceLock;

/// Rotate/truncate threshold: 2 MiB.
pub const ACTION_LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Bounded queue depth so bursts never cause unbounded memory growth.
const LOG_CHANNEL_CAPACITY: usize = 512;

/// Structured event types recorded in `action_log.jsonl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionLogEvent {
    UserTurn,
    ActionBatchStart,
    ActionExec,
    ActionError,
    VerifyResult,
    Continuation,
}

/// One JSONL record written to `action_log.jsonl`.
#[derive(Debug, Clone, Serialize)]
pub struct ActionLogEntry {
    pub ts_ms: u64,
    pub local_time: String,
    pub event: ActionLogEvent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_gen: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreground_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uia_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_attached: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

impl ActionLogEntry {
    /// Create a new log entry stamped with the current epoch ms and local wall-clock time.
    pub fn new(event: ActionLogEvent) -> Self {
        Self {
            ts_ms: now_ms(),
            local_time: format_local_time_now(),
            event,
            turn_gen: None,
            batch_id: None,
            foreground_title: None,
            uia_count: None,
            image_attached: None,
            action_summary: None,
            outcome: None,
        }
    }

    pub fn with_turn_gen(mut self, turn_gen: u64) -> Self {
        if turn_gen > 0 {
            self.turn_gen = Some(turn_gen);
        }
        self
    }

    pub fn with_batch_id(mut self, batch_id: impl Into<String>) -> Self {
        let s = batch_id.into();
        if !s.trim().is_empty() {
            self.batch_id = Some(s);
        }
        self
    }

    pub fn with_foreground_title(mut self, title: impl Into<String>) -> Self {
        let s = title.into();
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            self.foreground_title = Some(truncate_chars(trimmed, 160));
        }
        self
    }

    pub fn with_uia_count(mut self, count: usize) -> Self {
        self.uia_count = Some(count);
        self
    }

    pub fn with_image_attached(mut self, attached: bool) -> Self {
        self.image_attached = Some(attached);
        self
    }

    pub fn with_action_summary(mut self, summary: impl Into<String>) -> Self {
        let s = summary.into();
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            self.action_summary = Some(truncate_chars(trimmed, 320));
        }
        self
    }

    pub fn with_outcome(mut self, outcome: impl Into<String>) -> Self {
        let s = outcome.into();
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            self.outcome = Some(truncate_chars(trimmed, 240));
        }
        self
    }
}

/// Default persistent log path: `%LOCALAPPDATA%\AntigravitySkydive\action_log.jsonl`.
pub fn default_action_log_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("AntigravitySkydive").join("action_log.jsonl")
}

/// Format the current local wall-clock time as `YYYY-MM-DD HH:MM:SS.mmm`.
#[cfg(windows)]
pub fn format_local_time_now() -> String {
    #[repr(C)]
    struct SystemTime {
        w_year: u16,
        w_month: u16,
        w_day_of_week: u16,
        w_day: u16,
        w_hour: u16,
        w_minute: u16,
        w_second: u16,
        w_milliseconds: u16,
    }

    extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTime);
    }

    let mut st = SystemTime {
        w_year: 0,
        w_month: 0,
        w_day_of_week: 0,
        w_day: 0,
        w_hour: 0,
        w_minute: 0,
        w_second: 0,
        w_milliseconds: 0,
    };
    unsafe {
        GetLocalTime(&mut st);
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.w_year,
        st.w_month,
        st.w_day,
        st.w_hour,
        st.w_minute,
        st.w_second,
        st.w_milliseconds
    )
}

#[cfg(not(windows))]
pub fn format_local_time_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    // Howard Hinnant's civil-from-days algorithm (UTC fallback on non-Windows).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Produce a concise, privacy-safe summary of a single `DesktopAction`
/// (click coords, hotkey keys, `TypeText` char count without raw content, URL, app name).
pub fn summarize_action(act: &DesktopAction) -> String {
    match act {
        DesktopAction::Click { at, button, double } => {
            if *double {
                format!("DoubleClick({button:?}, {}, {})", at.x, at.y)
            } else {
                format!("Click({button:?}, {}, {})", at.x, at.y)
            }
        }
        DesktopAction::MoveMouse { to, duration_ms } => {
            format!("MoveMouse({}, {}, {}ms)", to.x, to.y, duration_ms)
        }
        DesktopAction::Drag {
            from,
            to,
            button,
            duration_ms,
        } => {
            format!(
                "Drag({button:?}, ({},{})->({},{}), {}ms)",
                from.x, from.y, to.x, to.y, duration_ms
            )
        }
        DesktopAction::DrawPath {
            points,
            button,
            duration_ms,
        } => {
            format!("DrawPath({button:?}, pts={}, {}ms)", points.len(), duration_ms)
        }
        DesktopAction::Scroll {
            at,
            delta_x,
            delta_y,
        } => match at {
            Some(pt) => format!("Scroll({}, {}, dx={delta_x}, dy={delta_y})", pt.x, pt.y),
            None => format!("Scroll(dx={delta_x}, dy={delta_y})"),
        },
        DesktopAction::TypeText { text, press_enter } => {
            format!(
                "TypeText(chars={}, enter={press_enter})",
                text.chars().count()
            )
        }
        DesktopAction::Hotkey { keys } => {
            format!("Hotkey({})", keys.join("+"))
        }
        DesktopAction::MediaControl {
            command,
            target_app,
        } => match target_app.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(app) => format!("MediaControl({command:?}, app={app})"),
            None => format!("MediaControl({command:?})"),
        },
        DesktopAction::LaunchApp { name, args } => {
            if args.is_empty() {
                format!("LaunchApp({})", truncate_chars(name, 80))
            } else {
                format!("LaunchApp({}, args={})", truncate_chars(name, 80), args.len())
            }
        }
        DesktopAction::OpenUrl { url } => {
            format!("OpenUrl({})", truncate_chars(url, 160))
        }
        DesktopAction::FocusWindow { title_contains } => {
            format!("FocusWindow({})", truncate_chars(title_contains, 80))
        }
        DesktopAction::Wait { ms } => format!("Wait({ms}ms)"),
        DesktopAction::Annotate { .. } => "Annotate".to_string(),
    }
}

/// Produce a concise `; `-joined summary for a slice of `DesktopAction`s.
pub fn summarize_actions(actions: &[DesktopAction]) -> String {
    if actions.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = actions.iter().map(summarize_action).collect();
    truncate_chars(&parts.join("; "), 320)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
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

/// Append a single entry to `path`, auto-rotating/truncating when file size exceeds `max_bytes`.
/// Silently ignores all I/O errors so logging can never disrupt app execution.
pub fn append_entry_to_path(path: &Path, entry: &ActionLogEntry, max_bytes: u64) {
    let Ok(line) = serde_json::to_string(entry) else {
        return;
    };

    if let Some(parent) = path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return;
        }
    }

    if max_bytes > 0 {
        if let Ok(meta) = fs::metadata(path) {
            if meta.len() >= max_bytes {
                rotate_or_truncate(path);
            }
        }
    }

    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn rotate_or_truncate(path: &Path) {
    let mut backup_os = path.as_os_str().to_os_string();
    backup_os.push(".1");
    let backup = PathBuf::from(backup_os);

    let _ = fs::remove_file(&backup);
    if fs::rename(path, &backup).is_err() {
        // Fallback if another process holds a handle: truncate in place.
        let _ = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path);
    }
}

static LOG_SENDER: OnceLock<SyncSender<ActionLogEntry>> = OnceLock::new();

fn sender() -> &'static SyncSender<ActionLogEntry> {
    LOG_SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<ActionLogEntry>(LOG_CHANNEL_CAPACITY);
        let log_path = default_action_log_path();
        let _ = std::thread::Builder::new()
            .name("skydive-action-log".into())
            .spawn(move || {
                while let Ok(entry) = rx.recv() {
                    append_entry_to_path(&log_path, &entry, ACTION_LOG_MAX_BYTES);
                }
            });
        tx
    })
}

/// Non-blocking enqueue of an `ActionLogEntry` to `%LOCALAPPDATA%\AntigravitySkydive\action_log.jsonl`.
/// Never panics and never blocks UI/input threads.
pub fn record(entry: ActionLogEntry) {
    let _ = sender().try_send(entry);
}

#[cfg(test)]
mod tests {
    use super::*;
    use skydive_protocol::{MouseButton, ScreenPoint};

    #[test]
    fn summarize_actions_formats_coords_hotkeys_char_count_url_and_app() {
        let actions = vec![
            DesktopAction::Click {
                at: ScreenPoint { x: 412, y: 88 },
                button: MouseButton::Left,
                double: false,
            },
            DesktopAction::TypeText {
                text: "is:unread".into(),
                press_enter: true,
            },
            DesktopAction::Hotkey {
                keys: vec!["Ctrl".into(), "L".into()],
            },
            DesktopAction::OpenUrl {
                url: "https://mail.google.com".into(),
            },
            DesktopAction::LaunchApp {
                name: "msedge".into(),
                args: vec![],
            },
        ];

        let summary = summarize_actions(&actions);
        assert!(summary.contains("Click(Left, 412, 88)"));
        assert!(summary.contains("TypeText(chars=9, enter=true)"));
        assert!(
            !summary.contains("is:unread"),
            "TypeText summary must log char count rather than raw typed text"
        );
        assert!(summary.contains("Hotkey(Ctrl+L)"));
        assert!(summary.contains("OpenUrl(https://mail.google.com)"));
        assert!(summary.contains("LaunchApp(msedge)"));
    }

    #[test]
    fn append_entry_writes_valid_jsonl_and_rotates_when_exceeding_limit() {
        let dir = std::env::temp_dir().join(format!(
            "skydive-action-log-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("action_log.jsonl");

        let e1 = ActionLogEntry::new(ActionLogEvent::UserTurn)
            .with_turn_gen(1)
            .with_foreground_title("收件箱 - Gmail - Microsoft Edge")
            .with_uia_count(42)
            .with_image_attached(true)
            .with_action_summary("筛选未读邮件")
            .with_outcome("dispatched");
        append_entry_to_path(&path, &e1, 350);

        let e2 = ActionLogEntry::new(ActionLogEvent::ActionExec)
            .with_turn_gen(1)
            .with_batch_id("b-1")
            .with_foreground_title("收件箱 - Gmail - Microsoft Edge")
            .with_action_summary("Click(Left, 640, 120)")
            .with_outcome("ok");
        append_entry_to_path(&path, &e2, 350);

        // Next write sees size >= 350 and rotates to `.jsonl.1`.
        let e3 = ActionLogEntry::new(ActionLogEvent::VerifyResult)
            .with_turn_gen(1)
            .with_batch_id("b-1")
            .with_foreground_title("收件箱 - Gmail - Microsoft Edge")
            .with_outcome("succeeded");
        append_entry_to_path(&path, &e3, 350);

        let current_content = fs::read_to_string(&path).expect("current log exists");
        let lines: Vec<&str> = current_content.lines().collect();
        assert_eq!(lines.len(), 1, "rotated active log should contain newest entry");
        let parsed: serde_json::Value = serde_json::from_str(lines[0]).expect("valid json");
        assert_eq!(parsed["event"], "verify_result");
        assert_eq!(parsed["outcome"], "succeeded");
        assert!(parsed["ts_ms"].as_u64().unwrap_or(0) > 0);
        assert!(!parsed["local_time"].as_str().unwrap_or("").is_empty());

        let mut backup_os = path.as_os_str().to_os_string();
        backup_os.push(".1");
        let backup_path = PathBuf::from(backup_os);
        let backup_content = fs::read_to_string(&backup_path).expect("backup log exists");
        assert_eq!(backup_content.lines().count(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_action_log_path_targets_antigravity_skydive_dir() {
        let p = default_action_log_path();
        assert_eq!(p.file_name().and_then(|s| s.to_str()), Some("action_log.jsonl"));
        assert_eq!(
            p.parent().and_then(|s| s.file_name()).and_then(|s| s.to_str()),
            Some("AntigravitySkydive")
        );
    }
}

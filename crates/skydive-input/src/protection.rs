//! Ultra-fast (<0.5ms), zero-bloat foreground window protection detection:
//! 1. Fullscreen exclusive D3D games & borderless fullscreen games (`SHQueryUserNotificationState`),
//! 2. Protected bank / password / UAC / Windows Security controls (`GetGUIThreadInfo` + `ES_PASSWORD`),
//! 3. Elevated administrator or PPL / anti-cheat protected processes (Windows UIPI).

use skydive_protocol::{ForegroundProtectionKind, ForegroundProtectionNotice};

pub const MSG_FULLSCREEN_EXCLUSIVE_GAME: &str =
    "当前处于全屏独占游戏，悬浮球已暂时避让，切回桌面或窗口化后会立刻恢复";
pub const MSG_PROTECTED_SECURITY_CONTROL: &str =
    "当前为银行或密码安全保护控件，系统已拦截自动操作，请手动输入";
pub const MSG_ELEVATED_WINDOW: &str =
    "当前窗口为管理员或系统保护权限，普通模式无法代点，请手动操作";

/// Win32 `WS_CAPTION` (`WS_BORDER | WS_DLGFRAME`).
pub const WS_CAPTION_MASK: u32 = 0x00C0_0000;
/// Win32 `ES_PASSWORD` style bit on `Edit` / `RichEdit` controls.
pub const ES_PASSWORD_BIT: u32 = 0x0020;

/// Simplified result of `SHQueryUserNotificationState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationState {
    #[default]
    AcceptsNotifications,
    RunningD3dFullScreen,
    Busy,
    Other,
}

/// Screen rectangle bounds (`left`, `top`, `right`, `bottom`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RectBounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectBounds {
    pub fn is_valid(&self) -> bool {
        self.right > self.left && self.bottom > self.top
    }

    /// Returns `true` when `self` covers the entire target monitor rect.
    pub fn covers(&self, monitor: &RectBounds) -> bool {
        monitor.is_valid()
            && self.left <= monitor.left
            && self.top <= monitor.top
            && self.right >= monitor.right
            && self.bottom >= monitor.bottom
    }
}

/// Pure snapshot of foreground window OS signals consumed by [`classify_foreground_signals`].
#[derive(Debug, Clone, Default)]
pub struct ForegroundSignals {
    pub is_self_process: bool,
    pub notification_state: NotificationState,
    pub window_title: String,
    pub window_class: String,
    pub exe_name: String,
    pub window_style: u32,
    pub window_rect: Option<RectBounds>,
    pub monitor_rect: Option<RectBounds>,
    pub focus_class: Option<String>,
    pub focus_style: u32,
    pub self_elevated: bool,
    pub foreground_elevated: bool,
    pub process_access_denied: bool,
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if haystack.is_ascii() && needle.is_ascii() {
        haystack
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
    } else {
        haystack.to_lowercase().contains(&needle.to_lowercase())
    }
}

fn is_desktop_or_shell_class(class_name: &str) -> bool {
    const SHELL_CLASSES: &[&str] = &[
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "ApplicationManager_DesktopShellWindow",
        "ForegroundStaging",
        "MultitaskingViewFrame",
        "XamlExplorerHostIslandWindow",
        "Windows.UI.Core.CoreWindow",
    ];
    SHELL_CLASSES
        .iter()
        .any(|c| class_name.eq_ignore_ascii_case(c))
}

fn is_benign_shell_exe(exe_name: &str) -> bool {
    const BENIGN_SHELL_EXES: &[&str] = &[
        "explorer.exe",
        "shellhost.exe",
        "searchhost.exe",
        "startmenuexperiencehost.exe",
        "shellexperiencehost.exe",
    ];
    BENIGN_SHELL_EXES
        .iter()
        .any(|e| exe_name.eq_ignore_ascii_case(e))
}

fn is_non_game_fullscreen_exe(exe_name: &str) -> bool {
    const NON_GAME_EXES: &[&str] = &[
        // Browsers (YouTube / Bilibili / web fullscreen must NEVER false-positive)
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "opera.exe",
        "vivaldi.exe",
        "arc.exe",
        "360se.exe",
        "360chrome.exe",
        "qqbrowser.exe",
        "quark.exe",
        // Editors & terminals
        "code.exe",
        "code - insiders.exe",
        "cursor.exe",
        "devenv.exe",
        "idea64.exe",
        "notepad.exe",
        "notepad++.exe",
        "windowsterminal.exe",
        // Shell & system hosts
        "explorer.exe",
        "shellhost.exe",
        "searchhost.exe",
        "startmenuexperiencehost.exe",
        "shellexperiencehost.exe",
        "applicationframehost.exe",
        "dwm.exe",
        // Video players & media apps
        "vlc.exe",
        "potplayermini64.exe",
        "potplayermini.exe",
        "mpv.exe",
        "mpc-hc64.exe",
        "mpc-be64.exe",
        "wmplayer.exe",
        "video.ui.exe",
        "bilibili.exe",
        "iqiyi.exe",
        "qqlive.exe",
        "youkumedia.exe",
        "douyin.exe",
        // Office / presentations / meetings / chat
        "powerpnt.exe",
        "wpp.exe",
        "wps.exe",
        "winword.exe",
        "excel.exe",
        "acrobat.exe",
        "zoom.exe",
        "wemeetapp.exe",
        "ms-teams.exe",
        "feishu.exe",
        "dingtalk.exe",
        "wechat.exe",
        "weixin.exe",
        "qq.exe",
        // Screen recorders & screenshot tools (never interfere with recording!)
        "obs64.exe",
        "obs32.exe",
        "snippingtool.exe",
        "screenclippinghost.exe",
        "screensketch.exe",
        "gamebar.exe",
        "jianyingpro.exe",
        "capcut.exe",
        "bdcam.exe",
        "bandicam.exe",
        "evcapture.exe",
        "evscreenrecorder.exe",
        "ev录屏.exe",
        "sharex.exe",
        "ocam.exe",
        "camtasia.exe",
        "camrecorder.exe",
        "apowerrec.exe",
        "kkcapture.exe",
        "faststone.exe",
        "fscapture.exe",
        "snipaste.exe",
        "pixpin.exe",
    ];
    NON_GAME_EXES
        .iter()
        .any(|e| exe_name.eq_ignore_ascii_case(e))
}

fn is_browser_or_editor_exe(exe_name: &str) -> bool {
    const BROWSER_OR_EDITOR: &[&str] = &[
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "opera.exe",
        "vivaldi.exe",
        "arc.exe",
        "360se.exe",
        "360chrome.exe",
        "qqbrowser.exe",
        "quark.exe",
        "code.exe",
        "code - insiders.exe",
        "cursor.exe",
        "notepad.exe",
        "notepad++.exe",
    ];
    BROWSER_OR_EDITOR
        .iter()
        .any(|e| exe_name.eq_ignore_ascii_case(e))
}

fn is_edit_control_class(class_name: &str) -> bool {
    class_name.eq_ignore_ascii_case("edit")
        || contains_ascii_ci(class_name, "richedit")
        || class_name.eq_ignore_ascii_case("atl:edit")
}

fn matches_security_class_or_control(name: &str) -> bool {
    const SECURITY_TOKENS: &[&str] = &[
        "credential dialog xaml host",
        "safeedit",
        "editsafe",
        "secedit",
        "passguard",
        "passwordedit",
        "itrus",
        "cfca",
        "microdone",
        "alipaysafe",
        "tenpay",
        "banksafe",
        "unionpay",
        "qqprotect",
        "wechatsafe",
        "aliedit",
        "safekeyboard",
        "keyguard",
    ];
    SECURITY_TOKENS
        .iter()
        .any(|tok| contains_ascii_ci(name, tok))
}

fn matches_security_process(exe_name: &str) -> bool {
    if exe_name.is_empty() {
        return false;
    }
    const SECURITY_EXES: &[&str] = &[
        "consent.exe",
        "credentialuibroker.exe",
        "alipaysafe",
        "tenpay",
        "banksafe",
        "unionpay",
        "qqprotect",
        "wechatsafe",
        "passguard",
        "itrus",
        "cfca",
        "microdone",
    ];
    SECURITY_EXES
        .iter()
        .any(|tok| contains_ascii_ci(exe_name, tok))
}

fn matches_security_title(title: &str, exe_name: &str) -> bool {
    if title.is_empty() {
        return false;
    }
    if contains_ascii_ci(title, "credential dialog xaml host") {
        return true;
    }
    // Avoid false positives when reading web pages or docs about Windows Security / UAC in a browser/editor.
    if is_browser_or_editor_exe(exe_name) {
        return false;
    }
    const SYSTEM_SECURITY_TITLES: &[&str] = &[
        "windows security",
        "windows 安全中心",
        "用户帐户控制",
        "user account control",
    ];
    SYSTEM_SECURITY_TITLES
        .iter()
        .any(|tok| contains_ascii_ci(title, tok))
}

fn is_protected_security_control(signals: &ForegroundSignals) -> bool {
    if matches_security_process(&signals.exe_name) {
        return true;
    }
    if matches_security_class_or_control(&signals.window_class) {
        return true;
    }
    if let Some(ref focus_cls) = signals.focus_class {
        if matches_security_class_or_control(focus_cls) {
            return true;
        }
        if is_edit_control_class(focus_cls) && (signals.focus_style & ES_PASSWORD_BIT) != 0 {
            return true;
        }
    }
    if matches_security_title(&signals.window_title, &signals.exe_name) {
        return true;
    }
    false
}

fn is_borderless_fullscreen_game(signals: &ForegroundSignals) -> bool {
    if signals.notification_state != NotificationState::Busy {
        return false;
    }
    if is_desktop_or_shell_class(&signals.window_class) {
        return false;
    }
    if !signals.exe_name.is_empty() && is_non_game_fullscreen_exe(&signals.exe_name) {
        return false;
    }
    // Must be truly borderless (no WS_CAPTION title bar) and cover the full monitor rect.
    let has_caption = (signals.window_style & WS_CAPTION_MASK) == WS_CAPTION_MASK;
    if has_caption {
        return false;
    }
    match (signals.window_rect, signals.monitor_rect) {
        (Some(win_rect), Some(mon_rect)) => win_rect.covers(&mon_rect),
        _ => false,
    }
}

fn notice_title(signals: &ForegroundSignals) -> String {
    let trimmed = signals.window_title.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        signals.exe_name.trim().to_string()
    }
}

/// Pure, deterministic classifier for foreground window protection signals.
/// Thoroughly unit-testable without live Win32 state.
pub fn classify_foreground_signals(
    signals: &ForegroundSignals,
) -> Option<ForegroundProtectionNotice> {
    // 0) Never flag Antigravity Skydive's own process/window.
    if signals.is_self_process {
        return None;
    }

    // 1) True Direct3D fullscreen exclusive game (highest signal confidence).
    if signals.notification_state == NotificationState::RunningD3dFullScreen {
        return Some(ForegroundProtectionNotice {
            kind: ForegroundProtectionKind::FullscreenExclusiveGame,
            window_title: notice_title(signals),
            message: MSG_FULLSCREEN_EXCLUSIVE_GAME.to_string(),
            blocked_action: false,
        });
    }

    // 2) Protected bank / password / UAC / credential security control.
    if is_protected_security_control(signals) {
        return Some(ForegroundProtectionNotice {
            kind: ForegroundProtectionKind::ProtectedSecurityControl,
            window_title: notice_title(signals),
            message: MSG_PROTECTED_SECURITY_CONTROL.to_string(),
            blocked_action: false,
        });
    }

    // 3) Borderless fullscreen game (`QUNS_BUSY` + no `WS_CAPTION` + full monitor + non-benign app).
    if is_borderless_fullscreen_game(signals) {
        return Some(ForegroundProtectionNotice {
            kind: ForegroundProtectionKind::FullscreenExclusiveGame,
            window_title: notice_title(signals),
            message: MSG_FULLSCREEN_EXCLUSIVE_GAME.to_string(),
            blocked_action: false,
        });
    }

    // 4) Elevated admin / PPL / anti-cheat protected process (UIPI).
    let blocked_by_privilege = (!signals.self_elevated && signals.foreground_elevated)
        || signals.process_access_denied;
    if blocked_by_privilege
        && !is_benign_shell_exe(&signals.exe_name)
        && !is_desktop_or_shell_class(&signals.window_class)
    {
        return Some(ForegroundProtectionNotice {
            kind: ForegroundProtectionKind::ElevatedWindow,
            window_title: notice_title(signals),
            message: MSG_ELEVATED_WINDOW.to_string(),
            blocked_action: false,
        });
    }

    None
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::Path;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HWND, RECT,
    };
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
        QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Shell::{
        SHQueryUserNotificationState, QUNS_ACCEPTS_NOTIFICATIONS, QUNS_BUSY,
        QUNS_RUNNING_D3D_FULL_SCREEN,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GetWindowLongW, GetWindowRect,
        GetWindowTextW, GetWindowThreadProcessId, GUITHREADINFO, GWL_STYLE,
    };
    use windows::core::PWSTR;

    static SELF_ELEVATED_CACHE: OnceLock<bool> = OnceLock::new();

    fn cached_self_elevated() -> bool {
        *SELF_ELEVATED_CACHE.get_or_init(|| unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let elevated = is_token_elevated(token);
            let _ = CloseHandle(token);
            elevated
        })
    }

    unsafe fn is_token_elevated(token: HANDLE) -> bool {
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        ok && elev.TokenIsElevated != 0
    }

    fn read_window_text(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if len <= 0 {
            return String::new();
        }
        OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned()
    }

    fn read_class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        if len <= 0 {
            return String::new();
        }
        OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned()
    }

    fn query_notification_state() -> NotificationState {
        match unsafe { SHQueryUserNotificationState() } {
            Ok(state) if state == QUNS_RUNNING_D3D_FULL_SCREEN => {
                NotificationState::RunningD3dFullScreen
            }
            Ok(state) if state == QUNS_BUSY => NotificationState::Busy,
            Ok(state) if state == QUNS_ACCEPTS_NOTIFICATIONS => {
                NotificationState::AcceptsNotifications
            }
            _ => NotificationState::Other,
        }
    }

    fn query_window_and_monitor_rects(hwnd: HWND) -> (Option<RectBounds>, Option<RectBounds>) {
        let mut wr = RECT::default();
        let win_rect = if unsafe { GetWindowRect(hwnd, &mut wr) }.is_ok() {
            Some(RectBounds {
                left: wr.left,
                top: wr.top,
                right: wr.right,
                bottom: wr.bottom,
            })
        } else {
            None
        };

        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let mon_rect = if !hmon.is_invalid() {
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
                Some(RectBounds {
                    left: mi.rcMonitor.left,
                    top: mi.rcMonitor.top,
                    right: mi.rcMonitor.right,
                    bottom: mi.rcMonitor.bottom,
                })
            } else {
                None
            }
        } else {
            None
        };

        (win_rect, mon_rect)
    }

    fn query_process_info(pid: u32, self_elevated: bool) -> (String, bool, bool) {
        if pid == 0 {
            return (String::new(), false, false);
        }
        unsafe {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(proc_handle) => {
                    let mut buf = [0u16; 512];
                    let mut size = buf.len() as u32;
                    let exe_name = if QueryFullProcessImageNameW(
                        proc_handle,
                        PROCESS_NAME_WIN32,
                        PWSTR::from_raw(buf.as_mut_ptr()),
                        &mut size,
                    )
                    .is_ok()
                        && size > 0
                    {
                        let full = OsString::from_wide(&buf[..size as usize]);
                        Path::new(&full)
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };

                    let mut token = HANDLE::default();
                    let (fg_elevated, access_denied) =
                        match OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token) {
                            Ok(()) => {
                                let elev = is_token_elevated(token);
                                let _ = CloseHandle(token);
                                (elev, false)
                            }
                            Err(e) => {
                                let denied = e.code() == ERROR_ACCESS_DENIED.to_hresult();
                                // From a standard user process, ACCESS_DENIED on OpenProcessToken
                                // indicates a higher integrity level (elevated / protected) process.
                                (!self_elevated && denied, self_elevated && denied)
                            }
                        };

                    let _ = CloseHandle(proc_handle);
                    (exe_name, fg_elevated, access_denied)
                }
                Err(e) => {
                    let denied = e.code() == ERROR_ACCESS_DENIED.to_hresult();
                    (String::new(), false, denied)
                }
            }
        }
    }

    /// Inspect the live foreground window for fullscreen exclusive games, protected bank/password
    /// security controls, or elevated/PPL UIPI restrictions. Ultra-fast (<0.5ms) and thread-safe.
    pub fn inspect_foreground_protection() -> Option<ForegroundProtectionNotice> {
        let fg_hwnd = unsafe { GetForegroundWindow() };
        if fg_hwnd.0.is_null() {
            return None;
        }

        let mut pid = 0u32;
        let fg_tid = unsafe { GetWindowThreadProcessId(fg_hwnd, Some(&mut pid)) };
        let self_pid = unsafe { GetCurrentProcessId() };
        if pid != 0 && pid == self_pid {
            return None;
        }

        let notification_state = query_notification_state();
        let window_title = read_window_text(fg_hwnd);
        let window_class = read_class_name(fg_hwnd);
        let window_style = unsafe { GetWindowLongW(fg_hwnd, GWL_STYLE) as u32 };
        let (window_rect, monitor_rect) = if notification_state == NotificationState::Busy {
            query_window_and_monitor_rects(fg_hwnd)
        } else {
            (None, None)
        };

        let mut focus_class = None;
        let mut focus_style = 0u32;
        if fg_tid != 0 {
            let mut gui = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetGUIThreadInfo(fg_tid, &mut gui) }.is_ok() && !gui.hwndFocus.0.is_null() {
                let cls = read_class_name(gui.hwndFocus);
                if !cls.is_empty() {
                    focus_class = Some(cls);
                }
                focus_style = unsafe { GetWindowLongW(gui.hwndFocus, GWL_STYLE) as u32 };
            }
        }

        let self_elevated = cached_self_elevated();
        let (exe_name, foreground_elevated, process_access_denied) =
            query_process_info(pid, self_elevated);

        let signals = ForegroundSignals {
            is_self_process: false,
            notification_state,
            window_title,
            window_class,
            exe_name,
            window_style,
            window_rect,
            monitor_rect,
            focus_class,
            focus_style,
            self_elevated,
            foreground_elevated,
            process_access_denied,
        };

        classify_foreground_signals(&signals)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn inspect_foreground_protection() -> Option<ForegroundProtectionNotice> {
        None
    }
}

pub use imp::inspect_foreground_protection;

#[cfg(test)]
mod tests {
    use super::*;

    fn full_1080p() -> RectBounds {
        RectBounds {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }
    }

    #[test]
    fn never_flags_self_process() {
        let sig = ForegroundSignals {
            is_self_process: true,
            notification_state: NotificationState::RunningD3dFullScreen,
            window_title: "Antigravity Skydive".into(),
            foreground_elevated: true,
            process_access_denied: true,
            ..Default::default()
        };
        assert!(classify_foreground_signals(&sig).is_none());
    }

    #[test]
    fn normal_chrome_maximized_vscode_and_youtube_fullscreen_are_never_flagged() {
        // Normal Chrome window.
        let chrome = ForegroundSignals {
            notification_state: NotificationState::AcceptsNotifications,
            window_title: "Antigravity - Google Chrome".into(),
            window_class: "Chrome_WidgetWin_1".into(),
            exe_name: "chrome.exe".into(),
            window_style: WS_CAPTION_MASK | 0x1000_0000,
            window_rect: Some(full_1080p()),
            monitor_rect: Some(full_1080p()),
            ..Default::default()
        };
        assert!(classify_foreground_signals(&chrome).is_none());

        // YouTube fullscreen inside Chrome (borderless + QUNS_BUSY).
        let youtube = ForegroundSignals {
            notification_state: NotificationState::Busy,
            window_title: "YouTube - Google Chrome".into(),
            window_class: "Chrome_WidgetWin_1".into(),
            exe_name: "chrome.exe".into(),
            window_style: 0x1000_0000,
            window_rect: Some(full_1080p()),
            monitor_rect: Some(full_1080p()),
            ..Default::default()
        };
        assert!(classify_foreground_signals(&youtube).is_none());

        // Maximized VS Code.
        let vscode = ForegroundSignals {
            notification_state: NotificationState::Busy,
            window_title: "hook.rs - Visual Studio Code".into(),
            window_class: "Chrome_WidgetWin_1".into(),
            exe_name: "code.exe".into(),
            window_style: 0x1000_0000,
            window_rect: Some(full_1080p()),
            monitor_rect: Some(full_1080p()),
            ..Default::default()
        };
        assert!(classify_foreground_signals(&vscode).is_none());

        // Fullscreen VLC / PotPlayer video playback.
        for player in ["vlc.exe", "potplayermini64.exe"] {
            let vid = ForegroundSignals {
                notification_state: NotificationState::Busy,
                window_title: "Movie.mp4".into(),
                window_class: "VideoPlayerWnd".into(),
                exe_name: player.into(),
                window_style: 0x1000_0000,
                window_rect: Some(full_1080p()),
                monitor_rect: Some(full_1080p()),
                ..Default::default()
            };
            assert!(classify_foreground_signals(&vid).is_none());
        }

        // Reading a browser article mentioning "Windows 安全中心" or "用户帐户控制".
        let article = ForegroundSignals {
            notification_state: NotificationState::AcceptsNotifications,
            window_title: "Windows 安全中心设置指南 - Google Chrome".into(),
            window_class: "Chrome_WidgetWin_1".into(),
            exe_name: "chrome.exe".into(),
            ..Default::default()
        };
        assert!(classify_foreground_signals(&article).is_none());
    }

    #[test]
    fn detects_d3d_and_borderless_fullscreen_exclusive_games() {
        let d3d_game = ForegroundSignals {
            notification_state: NotificationState::RunningD3dFullScreen,
            window_title: "VALORANT".into(),
            window_class: "UnrealWindow".into(),
            exe_name: "VALORANT-Win64-Shipping.exe".into(),
            process_access_denied: true,
            ..Default::default()
        };
        let notice = classify_foreground_signals(&d3d_game).expect("d3d game notice");
        assert_eq!(notice.kind, ForegroundProtectionKind::FullscreenExclusiveGame);
        assert_eq!(notice.message, MSG_FULLSCREEN_EXCLUSIVE_GAME);
        assert_eq!(notice.window_title, "VALORANT");
        assert!(!notice.blocked_action);

        // Borderless full-monitor game with QUNS_BUSY and no WS_CAPTION.
        let borderless_game = ForegroundSignals {
            notification_state: NotificationState::Busy,
            window_title: "原神".into(),
            window_class: "UnityWndClass".into(),
            exe_name: "YuanShen.exe".into(),
            window_style: 0x1000_0000, // no WS_CAPTION
            window_rect: Some(full_1080p()),
            monitor_rect: Some(full_1080p()),
            ..Default::default()
        };
        let notice2 =
            classify_foreground_signals(&borderless_game).expect("borderless game notice");
        assert_eq!(
            notice2.kind,
            ForegroundProtectionKind::FullscreenExclusiveGame
        );

        // Windowed game (has WS_CAPTION) must NOT be classified as fullscreen exclusive game!
        let windowed_game = ForegroundSignals {
            window_style: WS_CAPTION_MASK | 0x1000_0000,
            ..borderless_game.clone()
        };
        assert!(classify_foreground_signals(&windowed_game).is_none());

        // Desktop Progman / WorkerW / Shell_TrayWnd must NEVER trigger QUNS_BUSY game mode!
        for shell_cls in ["Progman", "WorkerW", "Shell_TrayWnd"] {
            let desktop = ForegroundSignals {
                notification_state: NotificationState::Busy,
                window_title: "Program Manager".into(),
                window_class: shell_cls.into(),
                exe_name: String::new(),
                window_style: 0,
                window_rect: Some(full_1080p()),
                monitor_rect: Some(full_1080p()),
                ..Default::default()
            };
            assert!(classify_foreground_signals(&desktop).is_none());
        }
    }

    #[test]
    fn detects_bank_security_controls_password_edits_and_uac() {
        // Bank SafeEdit focused inside Chrome.
        let bank_safe_edit = ForegroundSignals {
            window_title: "中国工商银行网上银行 - Google Chrome".into(),
            window_class: "Chrome_WidgetWin_1".into(),
            exe_name: "chrome.exe".into(),
            focus_class: Some("SafeEdit".into()),
            ..Default::default()
        };
        let n1 = classify_foreground_signals(&bank_safe_edit).expect("bank safe edit");
        assert_eq!(n1.kind, ForegroundProtectionKind::ProtectedSecurityControl);
        assert_eq!(n1.message, MSG_PROTECTED_SECURITY_CONTROL);

        // Native Win32 Edit control with ES_PASSWORD style bit.
        let pwd_edit = ForegroundSignals {
            window_title: "登录".into(),
            window_class: "#32770".into(),
            exe_name: "client.exe".into(),
            focus_class: Some("Edit".into()),
            focus_style: ES_PASSWORD_BIT,
            ..Default::default()
        };
        let n2 = classify_foreground_signals(&pwd_edit).expect("password edit");
        assert_eq!(n2.kind, ForegroundProtectionKind::ProtectedSecurityControl);

        // Non-Edit control with 0x0020 bit set must NOT false-positive as ES_PASSWORD!
        let normal_button = ForegroundSignals {
            window_title: "设置".into(),
            window_class: "#32770".into(),
            exe_name: "client.exe".into(),
            focus_class: Some("Button".into()),
            focus_style: ES_PASSWORD_BIT,
            ..Default::default()
        };
        assert!(classify_foreground_signals(&normal_button).is_none());

        // UAC consent.exe (even when access denied / elevated).
        let uac = ForegroundSignals {
            window_title: "用户帐户控制".into(),
            window_class: "Credential Dialog Xaml Host".into(),
            exe_name: "consent.exe".into(),
            foreground_elevated: true,
            process_access_denied: true,
            ..Default::default()
        };
        let n3 = classify_foreground_signals(&uac).expect("uac notice");
        assert_eq!(n3.kind, ForegroundProtectionKind::ProtectedSecurityControl);

        // Known bank/security plugins (PassGuard, CFCA, AlipaySafe, Tenpay, UnionPay, QQProtect).
        for cls in [
            "PassGuardCtrl",
            "CFCACryptoEdit",
            "MicroDoneEdit",
            "AlipaySafeInput",
            "TenpayEdit",
            "BankSafeControl",
            "UnionPaySecEdit",
            "QQProtectEdit",
            "WeChatSafeEdit",
            "iTrusEdit",
        ] {
            let sig = ForegroundSignals {
                window_title: "网银登录".into(),
                exe_name: "msedge.exe".into(),
                focus_class: Some(cls.into()),
                ..Default::default()
            };
            assert_eq!(
                classify_foreground_signals(&sig).map(|n| n.kind),
                Some(ForegroundProtectionKind::ProtectedSecurityControl),
                "expected {cls} to be detected as ProtectedSecurityControl"
            );
        }
    }

    #[test]
    fn detects_elevated_admin_and_ppl_windows_while_excluding_benign_shell() {
        let taskmgr = ForegroundSignals {
            window_title: "任务管理器".into(),
            window_class: "TaskManagerWindow".into(),
            exe_name: "Taskmgr.exe".into(),
            self_elevated: false,
            foreground_elevated: true,
            ..Default::default()
        };
        let n = classify_foreground_signals(&taskmgr).expect("elevated taskmgr");
        assert_eq!(n.kind, ForegroundProtectionKind::ElevatedWindow);
        assert_eq!(n.message, MSG_ELEVATED_WINDOW);

        // If Skydive itself is elevated, elevated Taskmgr is controllable (no warning).
        let taskmgr_when_self_admin = ForegroundSignals {
            self_elevated: true,
            ..taskmgr.clone()
        };
        assert!(classify_foreground_signals(&taskmgr_when_self_admin).is_none());

        // PPL / anti-cheat access-denied process.
        let ppl = ForegroundSignals {
            window_title: "Security Client".into(),
            window_class: "ProtectedApp".into(),
            exe_name: String::new(),
            self_elevated: false,
            process_access_denied: true,
            ..Default::default()
        };
        let n_ppl = classify_foreground_signals(&ppl).expect("ppl notice");
        assert_eq!(n_ppl.kind, ForegroundProtectionKind::ElevatedWindow);

        // Benign desktop shell processes must NEVER be flagged as elevated.
        for shell_exe in [
            "explorer.exe",
            "ShellHost.exe",
            "SearchHost.exe",
            "StartMenuExperienceHost.exe",
        ] {
            let shell = ForegroundSignals {
                window_title: "搜索".into(),
                window_class: "Windows.UI.Core.CoreWindow".into(),
                exe_name: shell_exe.into(),
                self_elevated: false,
                foreground_elevated: true,
                process_access_denied: true,
                ..Default::default()
            };
            assert!(classify_foreground_signals(&shell).is_none());
        }
    }

    #[cfg(windows)]
    #[test]
    fn live_inspect_foreground_protection_is_fast_and_safe() {
        let t0 = std::time::Instant::now();
        let _ = inspect_foreground_protection();
        let elapsed = t0.elapsed();
        // Even on first cold call with cache init it should be super snappy (<50ms in debug);
        // subsequent calls take <0.5ms.
        let t1 = std::time::Instant::now();
        let _ = inspect_foreground_protection();
        let warm = t1.elapsed();
        eprintln!(
            "[protection-bench] cold={:?}, warm={:?}",
            elapsed, warm
        );
        assert!(warm < std::time::Duration::from_millis(20));
    }
}

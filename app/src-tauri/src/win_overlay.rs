//! Windows-specific window hardening & top-center orb anchor geometry.
//!
//! Anchoring the floating window on the top-center of the glass orb guarantees that
//! when live Skydive reply captions bloom or resize ("make text super big!") directly
//! beneath the orb, the orb stays rock-solid at the exact same screen pixel.

use tauri::{PhysicalPosition, PhysicalSize, WebviewWindow};

fn apply_atomic_window_bounds(win: &WebviewWindow, x: i32, y: i32, w: i32, h: i32) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
        };

        if let Ok(hwnd_raw) = win.hwnd() {
            let hwnd = HWND(hwnd_raw.0);
            if !hwnd.0.is_null() {
                let ok = unsafe {
                    SetWindowPos(
                        hwnd,
                        HWND::default(),
                        x,
                        y,
                        w,
                        h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .is_ok()
                };
                if ok {
                    return;
                }
            }
        }
    }

    let _ = win.set_size(PhysicalSize::new(w.max(1) as u32, h.max(1) as u32));
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

#[cfg(windows)]
pub fn harden_overlay_window(win: &WebviewWindow) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE,
        HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    };

    let _ = win.set_ignore_cursor_events(true);
    let _ = win.set_content_protected(false);

    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(1280);
        let h = GetSystemMetrics(SM_CYSCREEN).max(720);
        let _ = win.set_position(PhysicalPosition::new(0, 0));
        let _ = win.set_size(PhysicalSize::new(w as u32, h as u32));

        if let Ok(hwnd_raw) = win.hwnd() {
            let hwnd = HWND(hwnd_raw.0);
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let desired = ex
                | (WS_EX_LAYERED.0 as isize)
                | (WS_EX_TRANSPARENT.0 as isize)
                | (WS_EX_NOACTIVATE.0 as isize)
                | (WS_EX_TOOLWINDOW.0 as isize);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired);
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

#[cfg(not(windows))]
pub fn harden_overlay_window(win: &WebviewWindow) {
    let _ = win.set_ignore_cursor_events(true);
    let _ = win.set_content_protected(false);
}

fn monitor_work_bounds(win: &WebviewWindow) -> (i32, i32) {
    win.current_monitor()
        .ok()
        .flatten()
        .map(|m| (m.size().width as i32, m.size().height as i32))
        .unwrap_or((1920, 1080))
}

/// Dock the optical glass orb gracefully at top-center (matching official Skydive).
pub fn position_orb_top_center(win: &WebviewWindow, logical_w: f64, logical_h: f64) {
    let scale = win.scale_factor().unwrap_or(1.0);
    let pw = (logical_w * scale).round() as i32;
    let ph = (logical_h * scale).round() as i32;
    let (sw, _sh) = monitor_work_bounds(win);

    let x = ((sw - pw) / 2).max(12);
    let y = (16.0 * scale).round() as i32;

    apply_atomic_window_bounds(win, x, y, pw, ph);
}

/// Resize the floating widget atomically via a single Win32 `SetWindowPos` while preserving
/// the horizontal center & top Y of the orb, skipping redundant calls when live bounds match.
pub fn resize_anchored_top_center(win: &WebviewWindow, logical_w: f64, logical_h: f64) {
    let scale = win.scale_factor().unwrap_or(1.0);
    let new_w = (logical_w.clamp(100.0, 920.0) * scale).round() as i32;
    let new_h = (logical_h.clamp(92.0, 680.0) * scale).round() as i32;
    let (sw, sh) = monitor_work_bounds(win);

    let old_pos = win.outer_position().unwrap_or(PhysicalPosition::new(0, 0));
    let old_size = win
        .outer_size()
        .unwrap_or(PhysicalSize::new(new_w as u32, new_h as u32));

    let center_x = old_pos.x + (old_size.width as i32) / 2;
    let top_y = old_pos.y;

    let pad = (10.0 * scale).round() as i32;
    let new_x = (center_x - new_w / 2).clamp(pad, (sw - new_w - pad).max(pad));
    let new_y = top_y.clamp(pad, (sh - new_h - pad).max(pad));

    let target = (new_x, new_y, new_w, new_h);
    let current = (
        old_pos.x,
        old_pos.y,
        old_size.width as i32,
        old_size.height as i32,
    );
    if current == target {
        return;
    }

    apply_atomic_window_bounds(win, new_x, new_y, new_w, new_h);
}

/// Capture the active external (non-Skydive) foreground window `(hwnd, title)` at the moment a
/// high-risk action is intercepted. If Skydive's own capsule window currently holds foreground
/// focus (e.g. right after typing in the prompt pill), falls back to the topmost visible normal
/// external application window directly behind Skydive in Z-order.
#[cfg(windows)]
pub fn capture_external_foreground_window() -> Option<(isize, String)> {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, IsWindow,
    };

    unsafe {
        let self_pid = GetCurrentProcessId();
        let fg = GetForegroundWindow();
        if !fg.0.is_null() && IsWindow(fg).as_bool() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid != 0 && pid != self_pid {
                let title = read_window_title(fg);
                return Some((fg.0 as isize, title));
            }
        }
        find_top_external_window(self_pid).map(|(hwnd, title)| (hwnd.0 as isize, title))
    }
}

#[cfg(not(windows))]
pub fn capture_external_foreground_window() -> Option<(isize, String)> {
    None
}

/// Returns `true` when Windows' current foreground window belongs to Skydive's own process.
#[cfg(windows)]
pub fn is_foreground_own_process() -> bool {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        pid != 0 && pid == GetCurrentProcessId()
    }
}

#[cfg(not(windows))]
pub fn is_foreground_own_process() -> bool {
    false
}

/// Restore a previously captured external `HWND` back to foreground so approved clicks, typing,
/// and hotkeys land on the real target app instead of Skydive's capsule window.
#[cfg(windows)]
pub fn restore_foreground_window(hwnd_raw: isize) -> Option<String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowThreadProcessId, IsWindow, IsWindowVisible,
    };

    if hwnd_raw == 0 {
        return None;
    }
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    unsafe {
        if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return None;
        }
        bring_hwnd_to_foreground(hwnd);
        Some(read_window_title(hwnd))
    }
}

#[cfg(not(windows))]
pub fn restore_foreground_window(_hwnd_raw: isize) -> Option<String> {
    None
}

/// Safety-net fallback: bring the topmost visible external application window behind Skydive
/// to the foreground when the saved HWND is gone and no explicit `target_window_title` matched.
#[cfg(windows)]
pub fn focus_top_external_window() -> Option<String> {
    use windows::Win32::System::Threading::GetCurrentProcessId;

    unsafe {
        let self_pid = GetCurrentProcessId();
        let (hwnd, title) = find_top_external_window(self_pid)?;
        bring_hwnd_to_foreground(hwnd);
        Some(title)
    }
}

#[cfg(not(windows))]
pub fn focus_top_external_window() -> Option<String> {
    None
}

#[cfg(windows)]
unsafe fn read_window_title(hwnd: windows::Win32::Foundation::HWND) -> String {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};

    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = GetWindowTextW(hwnd, &mut buf);
    if copied <= 0 {
        return String::new();
    }
    OsString::from_wide(&buf[..copied as usize])
        .to_string_lossy()
        .into_owned()
}

#[cfg(windows)]
unsafe fn read_window_class(hwnd: windows::Win32::Foundation::HWND) -> String {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;

    let mut buf = [0u16; 128];
    let len = GetClassNameW(hwnd, &mut buf);
    if len <= 0 {
        return String::new();
    }
    OsString::from_wide(&buf[..len as usize])
        .to_string_lossy()
        .into_owned()
}

#[cfg(windows)]
unsafe fn find_top_external_window(
    self_pid: u32,
) -> Option<(windows::Win32::Foundation::HWND, String)> {
    use windows::Win32::Foundation::{BOOL, FALSE, HWND, LPARAM, TRUE};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowLongW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
    };

    const SHELL_CLASSES: &[&str] = &[
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "Progman",
        "WorkerW",
        "NotifyIconOverflowWindow",
        "DummyDWMListenerWindow",
        "EdgeUiInputTopWndClass",
        "ApplicationManager_DesktopShellWindow",
        "Windows.UI.Core.CoreWindow",
    ];

    struct TopExtCtx {
        self_pid: u32,
        found: Option<(HWND, String)>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut TopExtCtx);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return TRUE;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.self_pid {
            return TRUE;
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return TRUE;
        }
        let has_owner = GetWindow(hwnd, GW_OWNER)
            .map(|h| !h.0.is_null())
            .unwrap_or(false);
        if has_owner {
            return TRUE;
        }
        let cls = read_window_class(hwnd);
        if SHELL_CLASSES.contains(&cls.as_str()) {
            return TRUE;
        }
        let title = read_window_title(hwnd);
        if title.trim().is_empty() {
            return TRUE;
        }
        ctx.found = Some((hwnd, title));
        FALSE // stop at topmost Z-order match
    }

    let mut ctx = TopExtCtx {
        self_pid,
        found: None,
    };
    let _ = EnumWindows(
        Some(enum_proc),
        LPARAM((&mut ctx as *mut TopExtCtx) as isize),
    );
    ctx.found
}

#[cfg(windows)]
unsafe fn bring_hwnd_to_foreground(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow, GetWindowLongW,
        GetWindowThreadProcessId, IsIconic, SetForegroundWindow, SetWindowPos, ShowWindow,
        ASFW_ANY, GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE,
        SWP_SHOWWINDOW, SW_RESTORE, WS_EX_TOPMOST,
    };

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

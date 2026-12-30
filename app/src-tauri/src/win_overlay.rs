//! Windows-specific window hardening & top-center orb anchor geometry.
//!
//! Anchoring the floating window on the top-center of the glass orb guarantees that
//! when live Skydive reply captions bloom or resize ("make text super big!") directly
//! beneath the orb, the orb stays rock-solid at the exact same screen pixel.

use std::sync::atomic::{AtomicUsize, Ordering};
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewWindow};

/// Reference count for nested/overlapping `CapsuleClickThroughGuard` instances so the
/// capsule window returns to interactive mode only when the final active guard drops.
static CAPSULE_CLICK_THROUGH_DEPTH: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn compute_click_through_ex_style(
    current: isize,
    enabled: bool,
    transparent_bit: isize,
    noactivate_bit: isize,
) -> isize {
    let mask = transparent_bit | noactivate_bit;
    if enabled {
        current | mask
    } else {
        current & !mask
    }
}

/// Toggle recording-safe click-through on Skye's floating `capsule` window during AI actions.
///
/// Uses Win32 `WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` + `SetWindowPos(..., SWP_FRAMECHANGED)`
/// and `set_ignore_cursor_events(enabled)` so synthetic AI clicks pass straight through the
/// orb & live captions onto underlying apps (e.g. Edge tabs, address bar, Gmail search bar)
/// without stealing focus.
///
/// Recording guarantee: NEVER hides the window, NEVER modifies opacity, and NEVER enables
/// `set_content_protected(true)` — screen recorders see the orb and captions 100% solid
/// with zero flicker.
#[cfg(windows)]
pub fn set_capsule_click_through(win: &WebviewWindow, enabled: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_EX_NOACTIVATE,
        WS_EX_TRANSPARENT,
    };

    let _ = win.set_ignore_cursor_events(enabled);

    unsafe {
        if let Ok(hwnd_raw) = win.hwnd() {
            let hwnd = HWND(hwnd_raw.0);
            if !hwnd.0.is_null() {
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let desired = compute_click_through_ex_style(
                    ex,
                    enabled,
                    WS_EX_TRANSPARENT.0 as isize,
                    WS_EX_NOACTIVATE.0 as isize,
                );
                if desired != ex {
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired);
                    let _ = SetWindowPos(
                        hwnd,
                        HWND::default(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                }
            }
        }
    }
}

#[cfg(not(windows))]
pub fn set_capsule_click_through(win: &WebviewWindow, enabled: bool) {
    let _ = win.set_ignore_cursor_events(enabled);
}

/// RAII guard that enables recording-safe click-through on the `capsule` window on creation
/// and guarantees restoration on drop (including early returns, aborts, errors, or panics).
pub struct CapsuleClickThroughGuard {
    win: Option<WebviewWindow>,
}

fn enter_click_through_depth(depth: &AtomicUsize) -> bool {
    depth.fetch_add(1, Ordering::SeqCst) == 0
}

fn exit_click_through_depth(depth: &AtomicUsize) -> bool {
    let mut cur = depth.load(Ordering::SeqCst);
    while cur > 0 {
        match depth.compare_exchange_weak(cur, cur - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return cur == 1,
            Err(next) => cur = next,
        }
    }
    false
}

impl CapsuleClickThroughGuard {
    /// Enter click-through mode for a specific `WebviewWindow`.
    pub fn new(win: WebviewWindow) -> Self {
        if enter_click_through_depth(&CAPSULE_CLICK_THROUGH_DEPTH) {
            set_capsule_click_through(&win, true);
        }
        Self { win: Some(win) }
    }

    /// Enter click-through mode for the app's `"capsule"` window (safe no-op if absent).
    pub fn for_app(app: &AppHandle) -> Self {
        match app.get_webview_window("capsule") {
            Some(win) => Self::new(win),
            None => Self { win: None },
        }
    }
}

impl Drop for CapsuleClickThroughGuard {
    fn drop(&mut self) {
        if let Some(win) = self.win.take() {
            if exit_click_through_depth(&CAPSULE_CLICK_THROUGH_DEPTH) {
                set_capsule_click_through(&win, false);
            }
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_through_ex_style_toggles_transparent_and_noactivate_preserving_other_bits() {
        const LAYERED: isize = 0x0008_0000;
        const TOPMOST: isize = 0x0000_0008;
        const TRANSPARENT: isize = 0x0000_0020;
        const NOACTIVATE: isize = 0x0800_0000;

        let base = LAYERED | TOPMOST;
        let enabled = compute_click_through_ex_style(base, true, TRANSPARENT, NOACTIVATE);
        assert_eq!(enabled, base | TRANSPARENT | NOACTIVATE);

        // Idempotent when enabled twice.
        let enabled_again = compute_click_through_ex_style(enabled, true, TRANSPARENT, NOACTIVATE);
        assert_eq!(enabled_again, enabled);

        // Disabling restores exact original bits without disturbing WS_EX_LAYERED / WS_EX_TOPMOST.
        let disabled = compute_click_through_ex_style(enabled, false, TRANSPARENT, NOACTIVATE);
        assert_eq!(disabled, base);
    }

    #[test]
    fn click_through_depth_handles_nested_guards_and_restores_on_panic() {
        let depth = AtomicUsize::new(0);
        // Outer enter activates click-through (0 -> 1).
        assert!(enter_click_through_depth(&depth));
        // Nested enter stays active without redundant Win32 toggle (1 -> 2).
        assert!(!enter_click_through_depth(&depth));
        assert_eq!(depth.load(Ordering::SeqCst), 2);

        // Simulate panic unwinding an inner guard: first drop (2 -> 1) does NOT disable yet.
        struct TestGuard<'a>(&'a AtomicUsize, &'a std::sync::atomic::AtomicBool);
        impl Drop for TestGuard<'_> {
            fn drop(&mut self) {
                if exit_click_through_depth(self.0) {
                    self.1.store(true, Ordering::SeqCst);
                }
            }
        }

        let restored = std::sync::atomic::AtomicBool::new(false);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _inner = TestGuard(&depth, &restored);
            panic!("simulated action error");
        }));
        assert!(res.is_err());
        assert_eq!(depth.load(Ordering::SeqCst), 1);
        assert!(!restored.load(Ordering::SeqCst));

        // Final exit (1 -> 0) guarantees restoration.
        assert!(exit_click_through_depth(&depth));
        assert_eq!(depth.load(Ordering::SeqCst), 0);
        // Extra exit at 0 is a safe no-op without underflow.
        assert!(!exit_click_through_depth(&depth));
        assert_eq!(depth.load(Ordering::SeqCst), 0);
    }
}

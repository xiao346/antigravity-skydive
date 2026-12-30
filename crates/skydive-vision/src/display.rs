//! Display geometry, Per-Monitor DPI awareness, and foreground window inspection.

use crate::VisionError;
use skydive_protocol::{DisplayInfo, ScreenRect};

#[derive(Debug, Clone)]
pub struct MonitorGeometry {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: i32,
    pub height: i32,
    pub scale_factor: f64,
}

impl MonitorGeometry {
    pub fn as_rect(&self) -> ScreenRect {
        ScreenRect {
            x: self.origin_x,
            y: self.origin_y,
            width: self.width,
            height: self.height,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ForegroundWindowMeta {
    pub hwnd_raw: isize,
    pub title: String,
    pub elevated: bool,
    pub rect: Option<ScreenRect>,
}

/// Shell/system helper window classes that should never be treated as the user's active app
/// when walking Z-order beneath our own Skydive orb/capsule window or empty-title helper windows.
pub(crate) fn is_ignored_shell_class(class_name: &str) -> bool {
    const IGNORED_CLASSES: &[&str] = &[
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "Progman",
        "WorkerW",
        "NotifyIconOverflowWindow",
        "DummyDWMListenerWindow",
        "EdgeUiInputTopWndClass",
        "ApplicationManager_DesktopShellWindow",
        "Windows.UI.Core.CoreWindow",
        "Xaml_WindowedPopupClass",
        "ForegroundStaging",
        "MultitaskingViewFrame",
        "TaskListThumbnailWnd",
        "Shell_InputSwitchTopLevelWindow",
        "CEF-OSC-WIDGET",
        "tooltips_class32",
        "#32768",
    ];
    IGNORED_CLASSES.contains(&class_name)
}

/// Shell/system helper window classes that should never be treated as the user's active app
/// when walking Z-order beneath our own Skydive orb/capsule window.
pub(crate) fn is_ignored_shell_window(class_name: &str, title: &str) -> bool {
    if is_ignored_shell_class(class_name) {
        return true;
    }
    let t = title.trim();
    t.is_empty()
        || t.eq_ignore_ascii_case("Program Manager")
        || t.eq_ignore_ascii_case("Windows Input Experience")
        || t.eq_ignore_ascii_case("Microsoft Text Input Application")
}

/// Decide whether `foreground_window_meta` should walk Z-order below the current foreground
/// window via `find_real_window_below` instead of inspecting it directly.
///
/// - Always walks below our own Skydive orb/capsule (`fg_is_self == true`).
/// - Walks below transient empty-title foreground windows that belong to a shell/tool/popup
///   class (`is_ignored_shell_window` or `WS_EX_TOOLWINDOW`), avoiding spurious
///   `foreground_title: ""` / 0-element snapshots in Edge/WeChat/Windows shell transitions.
/// - Preserves genuine desktop focus (`Program Manager` / `Progman` or desktop `WorkerW` host).
pub(crate) fn should_fallback_below_foreground(
    fg_is_self: bool,
    title: &str,
    class_name: &str,
    is_tool_window: bool,
) -> bool {
    if fg_is_self {
        return true;
    }
    let trimmed = title.trim();
    if !trimmed.is_empty() {
        return false;
    }
    if class_name.eq_ignore_ascii_case("Progman") {
        return false;
    }
    is_tool_window || is_ignored_shell_window(class_name, trimmed)
}

/// Window bounds and capturability metadata used by recording-safe WGC window compositing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowCaptureBounds {
    pub extended_rect: Option<ScreenRect>,
    pub window_rect: Option<ScreenRect>,
    pub is_capturable: bool,
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::sync::Once;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, POINT, RECT};
    use windows::Win32::Graphics::Dwm::{
        DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
    };
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, HMONITOR, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::HiDpi::{
        GetDpiForMonitor, SetProcessDpiAwarenessContext,
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetTopWindow,
        GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
        IsIconic, IsWindowVisible, GWL_EXSTYLE, GW_HWNDNEXT, SM_CXSCREEN, SM_CXVIRTUALSCREEN,
        SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW,
    };

    static DPI_INIT: Once = Once::new();

    /// Ensure Per-Monitor V2 DPI awareness so Win32 GDI, WGC, and UIA all report
    /// physical screen pixels consistently across 100%/125%/150%/200% displays.
    pub fn ensure_dpi_aware() {
        DPI_INIT.call_once(|| unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        });
    }

    pub fn primary_monitor_handle() -> HMONITOR {
        ensure_dpi_aware();
        unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
    }

    pub fn monitor_geometry(hmon: HMONITOR) -> Result<MonitorGeometry, VisionError> {
        ensure_dpi_aware();
        unsafe {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(hmon, &mut info).as_bool() {
                let w = GetSystemMetrics(SM_CXSCREEN).max(1);
                let h = GetSystemMetrics(SM_CYSCREEN).max(1);
                return Ok(MonitorGeometry {
                    origin_x: 0,
                    origin_y: 0,
                    width: w,
                    height: h,
                    scale_factor: 1.0,
                });
            }

            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let scale_factor = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)
                .is_ok()
                && dpi_x > 0
            {
                (dpi_x as f64) / 96.0
            } else {
                1.0
            };

            let rc = info.rcMonitor;
            Ok(MonitorGeometry {
                origin_x: rc.left,
                origin_y: rc.top,
                width: (rc.right - rc.left).max(1),
                height: (rc.bottom - rc.top).max(1),
                scale_factor,
            })
        }
    }

    pub fn primary_display_info() -> Result<DisplayInfo, VisionError> {
        ensure_dpi_aware();
        let hmon = primary_monitor_handle();
        let geom = monitor_geometry(hmon)?;
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(geom.width);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(geom.height);
            Ok(DisplayInfo {
                width: geom.width,
                height: geom.height,
                virtual_x: vx,
                virtual_y: vy,
                virtual_width: vw,
                virtual_height: vh,
                scale_factor: geom.scale_factor,
            })
        }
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

    fn is_self_elevated() -> bool {
        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let res = is_token_elevated(token);
            let _ = CloseHandle(token);
            res
        }
    }

    fn read_window_title(hwnd: HWND) -> String {
        let mut buf = [0u16; 512];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if len <= 0 {
            return String::new();
        }
        OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned()
    }

    fn read_window_class(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        if len <= 0 {
            return String::new();
        }
        OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned()
    }

    fn is_window_cloaked(hwnd: HWND) -> bool {
        let mut cloaked: u32 = 0;
        let ok = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
            .is_ok()
        };
        ok && cloaked != 0
    }

    fn rect_to_screen_rect(rc: RECT) -> Option<ScreenRect> {
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w > 0 && h > 0 {
            Some(ScreenRect {
                x: rc.left,
                y: rc.top,
                width: w,
                height: h,
            })
        } else {
            None
        }
    }

    fn read_extended_frame_bounds(hwnd: HWND) -> Option<ScreenRect> {
        let mut rc = RECT::default();
        let ok = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut rc as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok()
        };
        if ok {
            rect_to_screen_rect(rc)
        } else {
            None
        }
    }

    fn read_window_rect(hwnd: HWND) -> Option<ScreenRect> {
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rc).is_ok() } {
            rect_to_screen_rect(rc)
        } else {
            None
        }
    }

    fn is_desktop_workerw(hwnd: HWND, class_name: &str) -> bool {
        if !class_name.eq_ignore_ascii_case("WorkerW") {
            return false;
        }
        unsafe {
            FindWindowExW(
                hwnd,
                HWND::default(),
                w!("SHELLDLL_DefView"),
                PCWSTR::null(),
            )
            .is_ok_and(|child| !child.0.is_null())
        }
    }

    /// Inspect whether `hwnd_raw` is a visible, non-minimized, non-shell user app window
    /// eligible for clean WGC `CreateForWindow` capture, returning both
    /// `DWMWA_EXTENDED_FRAME_BOUNDS` and `GetWindowRect` in physical pixels.
    pub(crate) fn inspect_window_for_capture(hwnd_raw: isize) -> WindowCaptureBounds {
        if hwnd_raw == 0 {
            return WindowCaptureBounds {
                extended_rect: None,
                window_rect: None,
                is_capturable: false,
            };
        }
        ensure_dpi_aware();
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        let self_pid = unsafe { GetCurrentProcessId() };
        let valid = unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                false
            } else {
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                let is_tool = (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0;
                if pid == 0 || pid == self_pid || is_tool || is_window_cloaked(hwnd) {
                    false
                } else {
                    let title = read_window_title(hwnd);
                    let class_name = read_window_class(hwnd);
                    !is_ignored_shell_window(&class_name, &title)
                }
            }
        };
        if !valid {
            return WindowCaptureBounds {
                extended_rect: None,
                window_rect: None,
                is_capturable: false,
            };
        }

        let extended_rect =
            read_extended_frame_bounds(hwnd).filter(|r| r.width >= 40 && r.height >= 40);
        let window_rect = read_window_rect(hwnd).filter(|r| r.width >= 40 && r.height >= 40);
        let is_capturable = extended_rect.is_some() || window_rect.is_some();
        WindowCaptureBounds {
            extended_rect,
            window_rect,
            is_capturable,
        }
    }

    fn is_real_user_app_window(hwnd: HWND, self_pid: u32) -> bool {
        if hwnd.0.is_null() {
            return false;
        }
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == self_pid {
                return false;
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
                return false;
            }
            if is_window_cloaked(hwnd) {
                return false;
            }
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_err() {
                return false;
            }
            if (rc.right - rc.left) < 40 || (rc.bottom - rc.top) < 40 {
                return false;
            }
            let title = read_window_title(hwnd);
            let class_name = read_window_class(hwnd);
            !is_ignored_shell_window(&class_name, &title)
        }
    }

    /// Walk top-level visible non-tool, non-shell windows in Z-order starting directly below
    /// `start_after` (or from the top of Z-order as fallback) to find the real user app window
    /// underneath our own Skydive orb/capsule.
    fn find_real_window_below(start_after: HWND, self_pid: u32) -> Option<HWND> {
        unsafe {
            let mut cur = GetWindow(start_after, GW_HWNDNEXT).ok();
            let mut steps = 0usize;
            while let Some(h) = cur {
                if h.0.is_null() || steps >= 512 {
                    break;
                }
                if is_real_user_app_window(h, self_pid) {
                    return Some(h);
                }
                cur = GetWindow(h, GW_HWNDNEXT).ok();
                steps += 1;
            }

            // Fallback: scan from the top of the Z-order in case `start_after` was not topmost.
            let mut top = GetTopWindow(None).ok();
            let mut top_steps = 0usize;
            while let Some(h) = top {
                if h.0.is_null() || top_steps >= 512 {
                    break;
                }
                if is_real_user_app_window(h, self_pid) {
                    return Some(h);
                }
                top = GetWindow(h, GW_HWNDNEXT).ok();
                top_steps += 1;
            }
        }
        None
    }

    pub fn foreground_window_meta() -> ForegroundWindowMeta {
        ensure_dpi_aware();
        let self_elevated = is_self_elevated();
        let self_pid = unsafe { GetCurrentProcessId() };
        let fg_hwnd = unsafe { GetForegroundWindow() };
        if fg_hwnd.0.is_null() {
            return ForegroundWindowMeta {
                hwnd_raw: 0,
                title: String::new(),
                elevated: false,
                rect: None,
            };
        }

        let mut fg_pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(fg_hwnd, Some(&mut fg_pid));
        }

        let fg_is_self = fg_pid == self_pid;
        let (fg_title, fg_class, fg_is_tool) = if fg_is_self {
            (String::new(), String::new(), false)
        } else {
            let ex_style = unsafe { GetWindowLongW(fg_hwnd, GWL_EXSTYLE) as u32 };
            (
                read_window_title(fg_hwnd),
                read_window_class(fg_hwnd),
                (ex_style & WS_EX_TOOLWINDOW.0) != 0,
            )
        };

        // Walk Z-order below our own Skydive orb/capsule OR transient empty-title shell/tool/popup
        // windows so snapshots never degrade to `foreground_title: ""` / 0 UI elements.
        // Genuine desktop focus (`Program Manager` / desktop `WorkerW` hosting `SHELLDLL_DefView`)
        // is preserved untouched.
        let need_fallback = if !fg_is_self && is_desktop_workerw(fg_hwnd, &fg_class) {
            false
        } else {
            should_fallback_below_foreground(fg_is_self, &fg_title, &fg_class, fg_is_tool)
        };

        let hwnd = if need_fallback {
            match find_real_window_below(fg_hwnd, self_pid) {
                Some(real_hwnd) => real_hwnd,
                None if fg_is_self => {
                    return ForegroundWindowMeta {
                        hwnd_raw: 0,
                        title: String::new(),
                        elevated: false,
                        rect: None,
                    };
                }
                None => fg_hwnd,
            }
        } else {
            fg_hwnd
        };

        let title = read_window_title(hwnd);
        let mut rc = RECT::default();
        let rect = unsafe {
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;
                if w > 0 && h > 0 {
                    Some(ScreenRect {
                        x: rc.left,
                        y: rc.top,
                        width: w,
                        height: h,
                    })
                } else {
                    None
                }
            } else {
                None
            }
        };

        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }

        let elevated = if pid == 0 {
            false
        } else {
            unsafe {
                match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                    Ok(proc_handle) => {
                        let mut token = HANDLE::default();
                        let val = if OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token).is_ok()
                        {
                            let v = is_token_elevated(token);
                            let _ = CloseHandle(token);
                            v
                        } else {
                            !self_elevated
                        };
                        let _ = CloseHandle(proc_handle);
                        val
                    }
                    Err(_) => !self_elevated,
                }
            }
        };

        ForegroundWindowMeta {
            hwnd_raw: hwnd.0 as isize,
            title,
            elevated,
            rect,
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn ensure_dpi_aware() {}

    pub fn primary_display_info() -> Result<DisplayInfo, VisionError> {
        Ok(DisplayInfo {
            width: 1920,
            height: 1080,
            virtual_x: 0,
            virtual_y: 0,
            virtual_width: 1920,
            virtual_height: 1080,
            scale_factor: 1.0,
        })
    }

    pub fn foreground_window_meta() -> ForegroundWindowMeta {
        ForegroundWindowMeta {
            hwnd_raw: 0,
            title: String::new(),
            elevated: false,
            rect: None,
        }
    }

    pub(crate) fn inspect_window_for_capture(_hwnd_raw: isize) -> WindowCaptureBounds {
        WindowCaptureBounds {
            extended_rect: None,
            window_rect: None,
            is_capturable: false,
        }
    }
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignored_shell_windows_rejects_taskbar_and_desktop_but_allows_user_apps() {
        assert!(is_ignored_shell_window("Shell_TrayWnd", ""));
        assert!(is_ignored_shell_window("Progman", "Program Manager"));
        assert!(is_ignored_shell_window("WorkerW", "Desktop"));
        assert!(is_ignored_shell_window("Windows.UI.Core.CoreWindow", "搜索"));
        assert!(is_ignored_shell_window("Chrome_WidgetWin_1", "   "));

        assert!(!is_ignored_shell_window("MSPaintApp", "无标题 - 画图"));
        assert!(!is_ignored_shell_window("TXGuiFoundation", "QQ音乐"));
        assert!(!is_ignored_shell_window("Chrome_WidgetWin_1", "Google Chrome"));
    }

    #[test]
    fn foreground_fallback_walks_below_self_and_empty_shell_tool_windows_but_preserves_desktop_and_apps()
    {
        // Self orb/capsule window always walks below.
        assert!(should_fallback_below_foreground(
            true,
            "Skydive",
            "TauriWindow",
            false
        ));

        // Empty-title shell, taskbar, popup, and WS_EX_TOOLWINDOW windows walk below.
        assert!(should_fallback_below_foreground(
            false,
            "",
            "Shell_TrayWnd",
            false
        ));
        assert!(should_fallback_below_foreground(
            false,
            "   ",
            "Xaml_WindowedPopupClass",
            false
        ));
        assert!(should_fallback_below_foreground(
            false,
            "",
            "Chrome_WidgetWin_1",
            true
        ));
        assert!(should_fallback_below_foreground(
            false,
            "",
            "NotifyIconOverflowWindow",
            false
        ));

        // Genuine desktop ("Program Manager" / Progman) is preserved.
        assert!(!should_fallback_below_foreground(
            false,
            "Program Manager",
            "Progman",
            false
        ));
        assert!(!should_fallback_below_foreground(
            false,
            "",
            "Progman",
            false
        ));

        // Titled user applications (Edge, WeChat, Paint) are never bypassed.
        assert!(!should_fallback_below_foreground(
            false,
            "Inbox - Gmail - Microsoft Edge",
            "Chrome_WidgetWin_1",
            false
        ));
        assert!(!should_fallback_below_foreground(
            false,
            "微信",
            "WeChatMainWndForPC",
            false
        ));
        assert!(!should_fallback_below_foreground(
            false,
            "无标题 - 画图",
            "MSPaintApp",
            false
        ));
    }
}

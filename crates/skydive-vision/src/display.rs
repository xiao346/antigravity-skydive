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
/// when walking Z-order beneath our own Skydive orb/capsule window.
pub(crate) fn is_ignored_shell_window(class_name: &str, title: &str) -> bool {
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
    ];
    if IGNORED_CLASSES.contains(&class_name) {
        return true;
    }
    let t = title.trim();
    t.is_empty()
        || t.eq_ignore_ascii_case("Program Manager")
        || t.eq_ignore_ascii_case("Windows Input Experience")
        || t.eq_ignore_ascii_case("Microsoft Text Input Application")
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::sync::Once;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, POINT, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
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
        GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetTopWindow, GetWindow,
        GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, GWL_EXSTYLE, GW_HWNDNEXT, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
        SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WS_EX_NOACTIVATE,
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

        // If our own Skydive orb/capsule currently holds foreground focus (e.g. user clicked
        // the orb or mic button), walk Z-order below it to inspect the real user app window.
        let hwnd = if fg_pid == self_pid {
            match find_real_window_below(fg_hwnd, self_pid) {
                Some(real_hwnd) => real_hwnd,
                None => {
                    return ForegroundWindowMeta {
                        hwnd_raw: 0,
                        title: String::new(),
                        elevated: false,
                        rect: None,
                    };
                }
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
}

//! Hybrid-GPU Windows Graphics Capture (WGC) with automatic Win32 GDI fallback,
//! plus ultra-fast frame-diff fingerprinting for static-screen skipping.

use crate::VisionError;
use serde::{Deserialize, Serialize};
use skydive_protocol::{now_ms, ScreenRect};

/// Which capture backend produced a `CapturedFrame`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMethod {
    /// Hardware-accelerated Windows Graphics Capture (hybrid GPU safe, respects WDA_EXCLUDEFROMCAPTURE).
    Wgc,
    /// Win32 GDI BitBlt fallback (also respects WDA_EXCLUDEFROMCAPTURE on Windows 10 2004+/11).
    GdiFallback,
    /// Synthetic frame created in tests.
    Synthetic,
}

/// Raw tightly-packed RGBA8 capture of the primary monitor in physical pixel space.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub scale_factor: f64,
    pub rgba: Vec<u8>,
    pub captured_at_ms: u64,
    pub backend: CaptureMethod,
}

/// Compact 32x18 luma fingerprint for sub-millisecond frame-change detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameFingerprint {
    pub width: u32,
    pub height: u32,
    pub grid_w: usize,
    pub grid_h: usize,
    pub luma: Vec<u8>,
}

const FINGERPRINT_W: usize = 64;
const FINGERPRINT_H: usize = 36;

/// Dense 16x16 local luminance patch sampled around an interactive click/drag target
/// (`192x128` region) so small button presses, checkboxes, and focus carets are detected
/// accurately without triggering false post-action retries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalPatchFingerprint {
    pub luma: Vec<u8>,
}

/// Samples a dense 16x16 luminance patch centered at physical screen point `(center_x, center_y)`
/// covering a `192x128` pixel window around the target (<0.02ms).
pub fn compute_local_patch_fingerprint(
    rgba: &[u8],
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    center_x: i32,
    center_y: i32,
) -> LocalPatchFingerprint {
    const PATCH_GRID: usize = 16;
    const HALF_W: i32 = 96;
    const HALF_H: i32 = 64;
    let mut luma = Vec::with_capacity(PATCH_GRID * PATCH_GRID);
    if width == 0 || height == 0 || rgba.len() < (width as usize * height as usize * 4) {
        luma.resize(PATCH_GRID * PATCH_GRID, 0);
        return LocalPatchFingerprint { luma };
    }
    let w = width as i32;
    let h = height as i32;
    let cx = (center_x - origin_x).clamp(0, w - 1);
    let cy = (center_y - origin_y).clamp(0, h - 1);
    let x0 = (cx - HALF_W).clamp(0, (w - 1).max(0));
    let y0 = (cy - HALF_H).clamp(0, (h - 1).max(0));
    let x1 = (cx + HALF_W).clamp(x0, w - 1);
    let y1 = (cy + HALF_H).clamp(y0, h - 1);
    let span_x = (x1 - x0).max(1) as usize;
    let span_y = (y1 - y0).max(1) as usize;

    for gy in 0..PATCH_GRID {
        let py = (y0 as usize + (gy * span_y) / (PATCH_GRID - 1)).min((h - 1) as usize);
        let row_off = py * (width as usize) * 4;
        for gx in 0..PATCH_GRID {
            let px = (x0 as usize + (gx * span_x) / (PATCH_GRID - 1)).min((width - 1) as usize);
            let idx = row_off + px * 4;
            let r = rgba[idx] as u32;
            let g = rgba[idx + 1] as u32;
            let b = rgba[idx + 2] as u32;
            luma.push(((77 * r + 150 * g + 29 * b) >> 8) as u8);
        }
    }
    LocalPatchFingerprint { luma }
}

/// Returns `true` if two local action-target patches show a genuine visual state change
/// (e.g. button highlight, checkbox toggle, dropdown open, or input focus ring).
pub fn local_patches_differ(prev: &LocalPatchFingerprint, next: &LocalPatchFingerprint) -> bool {
    if prev.luma.len() != next.luma.len() || prev.luma.is_empty() {
        return true;
    }
    let mut sum_abs: u64 = 0;
    let mut changed_cells: usize = 0;
    for (&a, &b) in prev.luma.iter().zip(next.luma.iter()) {
        let diff = a.abs_diff(b);
        sum_abs += diff as u64;
        if diff >= 8 {
            changed_cells += 1;
        }
    }
    let mean_norm = (sum_abs as f32) / (prev.luma.len() as f32 * 255.0);
    mean_norm >= 0.006 || changed_cells >= 3
}

/// Compute a lightweight 32x18 luminance fingerprint from a raw RGBA8 buffer.
/// Samples evenly across the frame in O(576) pixel reads (<0.1ms at 1080p).
pub fn compute_frame_fingerprint(rgba: &[u8], width: u32, height: u32) -> FrameFingerprint {
    let mut luma = Vec::with_capacity(FINGERPRINT_W * FINGERPRINT_H);
    if width == 0 || height == 0 || rgba.len() < (width as usize * height as usize * 4) {
        luma.resize(FINGERPRINT_W * FINGERPRINT_H, 0);
        return FrameFingerprint {
            width,
            height,
            grid_w: FINGERPRINT_W,
            grid_h: FINGERPRINT_H,
            luma,
        };
    }

    let w = width as usize;
    let h = height as usize;
    for gy in 0..FINGERPRINT_H {
        let py = ((gy * 2 + 1) * h) / (FINGERPRINT_H * 2);
        let py = py.min(h - 1);
        let row_offset = py * w * 4;
        for gx in 0..FINGERPRINT_W {
            let px = ((gx * 2 + 1) * w) / (FINGERPRINT_W * 2);
            let px = px.min(w - 1);
            let idx = row_offset + px * 4;
            let r = rgba[idx] as u32;
            let g = rgba[idx + 1] as u32;
            let b = rgba[idx + 2] as u32;
            // BT.601 integer luminance approximation.
            let y = ((77 * r + 150 * g + 29 * b) >> 8) as u8;
            luma.push(y);
        }
    }

    FrameFingerprint {
        width,
        height,
        grid_w: FINGERPRINT_W,
        grid_h: FINGERPRINT_H,
        luma,
    }
}

/// Returns `true` if two frame fingerprints differ meaningfully above `threshold` (0.0..1.0).
///
/// Uses a dual criterion:
/// 1. Mean normalized absolute luminance difference > `threshold`, OR
/// 2. At least 2.5% of sampled grid cells shifted by > 10 luminance levels (catches small UI popups/highlights).
pub fn frames_differ(prev: &FrameFingerprint, next: &FrameFingerprint, threshold: f32) -> bool {
    if prev.width != next.width
        || prev.height != next.height
        || prev.luma.len() != next.luma.len()
        || prev.luma.is_empty()
    {
        return true;
    }

    let n = prev.luma.len();
    let mut sum_abs: u64 = 0;
    let mut changed_cells: usize = 0;

    for (&a, &b) in prev.luma.iter().zip(next.luma.iter()) {
        let diff = a.abs_diff(b);
        sum_abs += diff as u64;
        if diff >= 10 {
            changed_cells += 1;
        }
    }

    let mean_norm = (sum_abs as f32) / (n as f32 * 255.0);
    let changed_ratio = (changed_cells as f32) / (n as f32);

    mean_norm > threshold.max(0.0) || changed_ratio >= 0.025
}

/// Exact pixel-aligned blit plan mapping a captured WGC window texture onto the primary
/// monitor `CapturedFrame` with zero coordinate drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WindowCompositePlan {
    pub src_x: u32,
    pub src_y: u32,
    pub dst_x: u32,
    pub dst_y: u32,
    pub copy_w: u32,
    pub copy_h: u32,
}

/// Compute a strictly size-verified, pixel-aligned compositing plan that maps a WGC
/// `CreateForWindow` texture (`win_tex_w` x `win_tex_h`) onto `monitor`.
///
/// Reconciles `DWMWA_EXTENDED_FRAME_BOUNDS` vs `GetWindowRect`:
/// - If `(win_tex_w, win_tex_h)` matches `extended_rect` (within <=2px), blits from `(0, 0)`
///   to `extended_rect` clipped against `monitor`.
/// - Else if `(win_tex_w, win_tex_h)` matches `window_rect` (within <=2px), uses `window_rect`
///   as the texture origin and clips the visible blit area to `extended_rect` (when nested inside
///   `window_rect`) so invisible DWM resize borders are stripped with 0px coordinate drift.
/// - Otherwise returns `None` so callers fall back silently to the unmodified monitor frame.
pub(crate) fn plan_window_composite(
    monitor: ScreenRect,
    win_tex_w: u32,
    win_tex_h: u32,
    extended_rect: Option<ScreenRect>,
    window_rect: Option<ScreenRect>,
) -> Option<WindowCompositePlan> {
    const SIZE_TOL: i32 = 2;
    if monitor.width <= 0 || monitor.height <= 0 || win_tex_w < 40 || win_tex_h < 40 {
        return None;
    }

    let matches_size = |r: ScreenRect| -> bool {
        r.width > 0
            && r.height > 0
            && (r.width - win_tex_w as i32).abs() <= SIZE_TOL
            && (r.height - win_tex_h as i32).abs() <= SIZE_TOL
    };

    let (tex_origin_x, tex_origin_y, clip_rect) = if let Some(ext) = extended_rect.filter(|r| matches_size(*r)) {
        (ext.x, ext.y, ext)
    } else if let Some(wr) = window_rect.filter(|r| matches_size(*r)) {
        let clip = if let Some(ext) = extended_rect.filter(|r| r.width > 0 && r.height > 0) {
            let ext_inside_wr = ext.x >= wr.x - SIZE_TOL
                && ext.y >= wr.y - SIZE_TOL
                && (ext.x + ext.width) <= (wr.x + wr.width) + SIZE_TOL
                && (ext.y + ext.height) <= (wr.y + wr.height) + SIZE_TOL;
            if ext_inside_wr {
                let ix0 = wr.x.max(ext.x);
                let iy0 = wr.y.max(ext.y);
                let ix1 = (wr.x + wr.width).min(ext.x + ext.width);
                let iy1 = (wr.y + wr.height).min(ext.y + ext.height);
                if ix1 - ix0 >= 40 && iy1 - iy0 >= 40 {
                    ScreenRect {
                        x: ix0,
                        y: iy0,
                        width: ix1 - ix0,
                        height: iy1 - iy0,
                    }
                } else {
                    wr
                }
            } else {
                wr
            }
        } else {
            wr
        };
        (wr.x, wr.y, clip)
    } else {
        return None;
    };

    let x0 = monitor.x.max(clip_rect.x).max(tex_origin_x);
    let y0 = monitor.y.max(clip_rect.y).max(tex_origin_y);
    let x1 = (monitor.x + monitor.width)
        .min(clip_rect.x + clip_rect.width)
        .min(tex_origin_x + win_tex_w as i32);
    let y1 = (monitor.y + monitor.height)
        .min(clip_rect.y + clip_rect.height)
        .min(tex_origin_y + win_tex_h as i32);

    if x1 - x0 < 40 || y1 - y0 < 40 {
        return None;
    }

    Some(WindowCompositePlan {
        src_x: (x0 - tex_origin_x) as u32,
        src_y: (y0 - tex_origin_y) as u32,
        dst_x: (x0 - monitor.x) as u32,
        dst_y: (y0 - monitor.y) as u32,
        copy_w: (x1 - x0) as u32,
        copy_h: (y1 - y0) as u32,
    })
}

/// Composite a WGC-captured foreground window RGBA buffer onto `base` according to `plan`.
///
/// Rejects completely transparent/blank window captures without mutating `base`.
/// Preserves transparent rounded window corners (`a == 0 && rgb == 0`) from the underlying
/// monitor frame while blending premultiplied anti-aliased edges cleanly.
pub(crate) fn composite_window_rgba_onto_frame(
    base: &mut CapturedFrame,
    win_rgba: &[u8],
    win_w: u32,
    win_h: u32,
    plan: WindowCompositePlan,
) -> bool {
    let base_w = base.width as usize;
    let base_h = base.height as usize;
    let src_w = win_w as usize;
    let src_h = win_h as usize;
    if base_w == 0
        || base_h == 0
        || src_w == 0
        || src_h == 0
        || base.rgba.len() < base_w * base_h * 4
        || win_rgba.len() < src_w * src_h * 4
    {
        return false;
    }
    if (plan.src_x as usize) + (plan.copy_w as usize) > src_w
        || (plan.src_y as usize) + (plan.copy_h as usize) > src_h
        || (plan.dst_x as usize) + (plan.copy_w as usize) > base_w
        || (plan.dst_y as usize) + (plan.copy_h as usize) > base_h
    {
        return false;
    }

    // Sanity-check an 8x8 sample grid inside the planned region so a completely empty/DRM
    // transparent surface never blanks out the monitor capture.
    let mut has_visible_pixel = false;
    'probe: for gy in 0..8usize {
        let sy = plan.src_y as usize + ((gy * 2 + 1) * plan.copy_h as usize) / 16;
        let row_off = sy * src_w * 4;
        for gx in 0..8usize {
            let sx = plan.src_x as usize + ((gx * 2 + 1) * plan.copy_w as usize) / 16;
            let idx = row_off + sx * 4;
            if win_rgba[idx + 3] != 0
                || win_rgba[idx] != 0
                || win_rgba[idx + 1] != 0
                || win_rgba[idx + 2] != 0
            {
                has_visible_pixel = true;
                break 'probe;
            }
        }
    }
    if !has_visible_pixel {
        return false;
    }

    let copy_w = plan.copy_w as usize;
    let copy_h = plan.copy_h as usize;
    let src_x0 = plan.src_x as usize;
    let src_y0 = plan.src_y as usize;
    let dst_x0 = plan.dst_x as usize;
    let dst_y0 = plan.dst_y as usize;

    for row in 0..copy_h {
        let src_row_start = ((src_y0 + row) * src_w + src_x0) * 4;
        let dst_row_start = ((dst_y0 + row) * base_w + dst_x0) * 4;
        let src_slice = &win_rgba[src_row_start..src_row_start + copy_w * 4];
        let dst_slice = &mut base.rgba[dst_row_start..dst_row_start + copy_w * 4];

        for (src_px, dst_px) in src_slice
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_slice.as_chunks_mut::<4>().0.iter_mut())
        {
            let sa = src_px[3];
            if sa == 255 {
                dst_px[0] = src_px[0];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[2];
                dst_px[3] = 255;
            } else if sa == 0 {
                if src_px[0] != 0 || src_px[1] != 0 || src_px[2] != 0 {
                    dst_px[0] = src_px[0];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[2];
                    dst_px[3] = 255;
                }
            } else {
                let inv_a = (255 - sa) as u32;
                dst_px[0] = (src_px[0] as u32 + ((dst_px[0] as u32 * inv_a + 127) / 255)).min(255) as u8;
                dst_px[1] = (src_px[1] as u32 + ((dst_px[1] as u32 * inv_a + 127) / 255)).min(255) as u8;
                dst_px[2] = (src_px[2] as u32 + ((dst_px[2] as u32 * inv_a + 127) / 255)).min(255) as u8;
                dst_px[3] = 255;
            }
        }
    }

    true
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::display::{
        ensure_dpi_aware, inspect_window_for_capture, monitor_geometry, primary_monitor_handle,
    };
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};
    use tracing::{debug, warn};
    use windows::core::Interface;
    use windows::Foundation::TypedEventHandler;
    use windows::Graphics::Capture::{
        Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::SizeInt32;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL,
        D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
        D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
    };
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HMONITOR, SRCCOPY,
    };
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

    enum CaptureCmd {
        Capture {
            prefer_wgc: bool,
            capture_cursor: bool,
            reply: mpsc::SyncSender<Result<CapturedFrame, VisionError>>,
        },
        CapturePrimaryUnobstructed {
            prefer_wgc: bool,
            capture_cursor: bool,
            foreground_hwnd_raw: isize,
            reply: mpsc::SyncSender<Result<CapturedFrame, VisionError>>,
        },
        Shutdown,
    }

    /// Dedicated MTA worker owning D3D11/WGC COM resources cleanly across arbitrary caller threads.
    pub struct NativeCaptureSession {
        tx: Mutex<Option<Sender<CaptureCmd>>>,
        join: Mutex<Option<std::thread::JoinHandle<()>>>,
    }

    struct CachedWgcDevice {
        hmon_raw: isize,
        d3d_device: ID3D11Device,
        d3d_context: ID3D11DeviceContext,
        winrt_device: IDirect3DDevice,
        item: GraphicsCaptureItem,
        staging: Option<(u32, u32, ID3D11Texture2D)>,
        window_staging: Option<(u32, u32, ID3D11Texture2D)>,
    }

    impl NativeCaptureSession {
        pub fn new() -> Self {
            let (tx, rx) = mpsc::channel::<CaptureCmd>();
            let join = std::thread::Builder::new()
                .name("skydive-vision-wgc".into())
                .spawn(move || worker_loop(rx))
                .ok();
            Self {
                tx: Mutex::new(if join.is_some() { Some(tx) } else { None }),
                join: Mutex::new(join),
            }
        }

        pub fn capture_primary(
            &self,
            prefer_wgc: bool,
            capture_cursor: bool,
        ) -> Result<CapturedFrame, VisionError> {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            let sent = {
                let guard = self.tx.lock().unwrap();
                if let Some(tx) = guard.as_ref() {
                    tx.send(CaptureCmd::Capture {
                        prefer_wgc,
                        capture_cursor,
                        reply: reply_tx,
                    })
                    .is_ok()
                } else {
                    false
                }
            };

            if sent {
                match reply_rx.recv_timeout(Duration::from_millis(1200)) {
                    Ok(res) => return res,
                    Err(_) => {
                        warn!("WGC capture worker timed out waiting for frame; falling back to GDI BitBlt");
                    }
                }
            }

            capture_gdi_primary()
        }

        /// Capture the primary monitor and, when `foreground_hwnd_raw != 0` refers to a valid
        /// non-shell user window, capture that window cleanly via WGC `CreateForWindow` (excluding
        /// always-on-top overlays such as Skye's orb/captions with zero flicker for screen recorders)
        /// and composite it onto the primary monitor frame at its exact physical coordinates.
        /// Falls back silently to the unmodified primary monitor frame on any mismatch or error.
        pub fn capture_primary_unobstructed(
            &self,
            prefer_wgc: bool,
            capture_cursor: bool,
            foreground_hwnd_raw: isize,
        ) -> Result<CapturedFrame, VisionError> {
            if !prefer_wgc || foreground_hwnd_raw == 0 {
                return self.capture_primary(prefer_wgc, capture_cursor);
            }
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            let sent = {
                let guard = self.tx.lock().unwrap();
                if let Some(tx) = guard.as_ref() {
                    tx.send(CaptureCmd::CapturePrimaryUnobstructed {
                        prefer_wgc,
                        capture_cursor,
                        foreground_hwnd_raw,
                        reply: reply_tx,
                    })
                    .is_ok()
                } else {
                    false
                }
            };

            if sent {
                match reply_rx.recv_timeout(Duration::from_millis(1500)) {
                    Ok(res) => return res,
                    Err(_) => {
                        warn!("WGC unobstructed capture worker timed out; falling back to GDI BitBlt");
                    }
                }
            }

            capture_gdi_primary()
        }
    }

    impl Default for NativeCaptureSession {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Drop for NativeCaptureSession {
        fn drop(&mut self) {
            if let Ok(mut guard) = self.tx.lock() {
                if let Some(tx) = guard.take() {
                    let _ = tx.send(CaptureCmd::Shutdown);
                }
            }
            if let Ok(mut guard) = self.join.lock() {
                if let Some(handle) = guard.take() {
                    let _ = handle.join();
                }
            }
        }
    }

    fn worker_loop(rx: Receiver<CaptureCmd>) {
        ensure_dpi_aware();
        let ro_inited = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
        let mut cached: Option<CachedWgcDevice> = None;

        while let Ok(cmd) = rx.recv() {
            match cmd {
                CaptureCmd::Shutdown => break,
                CaptureCmd::Capture {
                    prefer_wgc,
                    capture_cursor,
                    reply,
                } => {
                    let result = if prefer_wgc {
                        match capture_wgc_primary(&mut cached, capture_cursor) {
                            Ok(frame) => Ok(frame),
                            Err(err) => {
                                warn!("WGC capture failed ({err}); falling back to GDI BitBlt");
                                cached = None;
                                capture_gdi_primary()
                            }
                        }
                    } else {
                        capture_gdi_primary()
                    };
                    let _ = reply.send(result);
                }
                CaptureCmd::CapturePrimaryUnobstructed {
                    prefer_wgc,
                    capture_cursor,
                    foreground_hwnd_raw,
                    reply,
                } => {
                    let result = if prefer_wgc {
                        match capture_wgc_primary(&mut cached, capture_cursor) {
                            Ok(mut frame) => {
                                if foreground_hwnd_raw != 0 {
                                    if let Some(dev) = cached.as_mut() {
                                        try_composite_clean_window(
                                            dev,
                                            &mut frame,
                                            foreground_hwnd_raw,
                                            capture_cursor,
                                        );
                                    }
                                }
                                Ok(frame)
                            }
                            Err(err) => {
                                warn!("WGC capture failed ({err}); falling back to GDI BitBlt");
                                cached = None;
                                capture_gdi_primary()
                            }
                        }
                    } else {
                        capture_gdi_primary()
                    };
                    let _ = reply.send(result);
                }
            }
        }

        drop(cached);
        if ro_inited {
            unsafe { RoUninitialize() };
        }
    }

    /// Find the exact DXGI adapter owning `target_hmon` (critical on hybrid Intel Iris Xe + RTX laptops).
    fn find_adapter_for_monitor(target_hmon: HMONITOR) -> Option<IDXGIAdapter1> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                let mut out_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(out_idx) {
                    if let Ok(desc) = output.GetDesc() {
                        if desc.Monitor == target_hmon {
                            return Some(adapter);
                        }
                    }
                    out_idx += 1;
                }
                adapter_idx += 1;
            }
        }
        None
    }

    fn create_d3d11_for_monitor(
        hmon: HMONITOR,
    ) -> Result<(ID3D11Device, ID3D11DeviceContext), VisionError> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;

        // First attempt: bind directly to the GPU adapter driving `hmon` (avoids hybrid GPU mismatch).
        if let Some(adapter1) = find_adapter_for_monitor(hmon) {
            if let Ok(adapter) = adapter1.cast::<IDXGIAdapter>() {
                let mut device = None;
                let mut context = None;
                let mut fl = D3D_FEATURE_LEVEL::default();
                let hr = unsafe {
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        None,
                        flags,
                        Some(&levels),
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        Some(&mut fl),
                        Some(&mut context),
                    )
                };
                if hr.is_ok() {
                    if let (Some(d), Some(c)) = (device, context) {
                        debug!("WGC D3D11 device bound directly to monitor's native DXGI adapter");
                        return Ok((d, c));
                    }
                }
            }
        }

        // Fallback: default hardware adapter.
        let mut device = None;
        let mut context = None;
        let mut fl = D3D_FEATURE_LEVEL::default();
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut fl),
                Some(&mut context),
            )
            .map_err(|e| VisionError::CaptureFailed(format!("D3D11CreateDevice failed: {e}")))?;
        }
        match (device, context) {
            (Some(d), Some(c)) => Ok((d, c)),
            _ => Err(VisionError::CaptureFailed(
                "D3D11CreateDevice returned null device/context".into(),
            )),
        }
    }

    fn init_wgc_device(hmon: HMONITOR) -> Result<CachedWgcDevice, VisionError> {
        let (d3d_device, d3d_context) = create_d3d11_for_monitor(hmon)?;
        let dxgi_device: IDXGIDevice = d3d_device
            .cast()
            .map_err(|e| VisionError::CaptureFailed(format!("cast IDXGIDevice failed: {e}")))?;
        let inspectable = unsafe {
            CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device).map_err(|e| {
                VisionError::CaptureFailed(format!("CreateDirect3D11DeviceFromDXGIDevice: {e}"))
            })?
        };
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| VisionError::CaptureFailed(format!("cast IDirect3DDevice failed: {e}")))?;

        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| {
                VisionError::CaptureFailed(format!("IGraphicsCaptureItemInterop factory: {e}"))
            })?;
        let item: GraphicsCaptureItem = unsafe {
            interop.CreateForMonitor(hmon).map_err(|e| {
                VisionError::CaptureFailed(format!("CreateForMonitor failed: {e}"))
            })?
        };

        Ok(CachedWgcDevice {
            hmon_raw: hmon.0 as isize,
            d3d_device,
            d3d_context,
            winrt_device,
            item,
            staging: None,
            window_staging: None,
        })
    }

    fn ensure_staging_texture(
        d3d_device: &ID3D11Device,
        slot: &mut Option<(u32, u32, ID3D11Texture2D)>,
        src_desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<ID3D11Texture2D, VisionError> {
        if let Some((sw, sh, ref tex)) = *slot {
            if sw == src_desc.Width && sh == src_desc.Height {
                return Ok(tex.clone());
            }
        }

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: src_desc.Width,
            Height: src_desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: src_desc.Format,
            SampleDesc: src_desc.SampleDesc,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe {
            d3d_device
                .CreateTexture2D(&staging_desc, None, Some(&mut tex))
                .map_err(|e| {
                    VisionError::CaptureFailed(format!("CreateTexture2D staging failed: {e}"))
                })?;
        }
        let tex = tex.ok_or_else(|| {
            VisionError::CaptureFailed("CreateTexture2D returned empty staging texture".into())
        })?;
        *slot = Some((src_desc.Width, src_desc.Height, tex.clone()));
        Ok(tex)
    }

    fn capture_wgc_item_rgba(
        d3d_device: &ID3D11Device,
        d3d_context: &ID3D11DeviceContext,
        winrt_device: &IDirect3DDevice,
        item: &GraphicsCaptureItem,
        staging_slot: &mut Option<(u32, u32, ID3D11Texture2D)>,
        capture_cursor: bool,
        wait_ms: u64,
        preserve_alpha: bool,
    ) -> Result<(u32, u32, Vec<u8>), VisionError> {
        let item_size: SizeInt32 = item
            .Size()
            .map_err(|e| VisionError::CaptureFailed(format!("GraphicsCaptureItem::Size: {e}")))?;
        if item_size.Width <= 0 || item_size.Height <= 0 {
            return Err(VisionError::CaptureFailed(format!(
                "invalid WGC capture item size: {}x{}",
                item_size.Width, item_size.Height
            )));
        }

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            item_size,
        )
        .map_err(|e| VisionError::CaptureFailed(format!("CreateFreeThreaded failed: {e}")))?;

        let session: GraphicsCaptureSession = frame_pool
            .CreateCaptureSession(item)
            .map_err(|e| VisionError::CaptureFailed(format!("CreateCaptureSession failed: {e}")))?;

        // Disable Windows 11 yellow capture border so user desktop & recordings stay spotless.
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(capture_cursor);

        let frame_ready = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&frame_ready);
        let token = frame_pool
            .FrameArrived(&TypedEventHandler::new(move |_, _| {
                let (lock, cvar) = &*signal;
                if let Ok(mut ready) = lock.lock() {
                    *ready = true;
                    cvar.notify_all();
                }
                Ok(())
            }))
            .map_err(|e| VisionError::CaptureFailed(format!("FrameArrived subscribe failed: {e}")))?;

        session
            .StartCapture()
            .map_err(|e| VisionError::CaptureFailed(format!("StartCapture failed: {e}")))?;

        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        let got_signal = {
            let (lock, cvar) = &*frame_ready;
            let mut ready = lock.lock().unwrap();
            while !*ready {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let wait = deadline.saturating_duration_since(now);
                let (guard, timeout) = cvar.wait_timeout(ready, wait).unwrap();
                ready = guard;
                if timeout.timed_out() {
                    break;
                }
            }
            *ready
        };

        let capture_res = if got_signal {
            match frame_pool.TryGetNextFrame() {
                Ok(frame) => {
                    let content_size = frame.ContentSize().unwrap_or(item_size);
                    let res = (|| -> Result<(u32, u32, Vec<u8>), VisionError> {
                        let surface = frame.Surface().map_err(|e| {
                            VisionError::CaptureFailed(format!("frame.Surface(): {e}"))
                        })?;
                        let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| {
                            VisionError::CaptureFailed(format!(
                                "IDirect3DDxgiInterfaceAccess cast: {e}"
                            ))
                        })?;
                        let src_tex: ID3D11Texture2D = unsafe {
                            access.GetInterface().map_err(|e| {
                                VisionError::CaptureFailed(format!(
                                    "GetInterface<ID3D11Texture2D>: {e}"
                                ))
                            })?
                        };
                        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                        unsafe { src_tex.GetDesc(&mut src_desc) };

                        let staging = ensure_staging_texture(d3d_device, staging_slot, &src_desc)?;
                        unsafe {
                            d3d_context.CopyResource(&staging, &src_tex);
                            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                            d3d_context
                                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                                .map_err(|e| {
                                    VisionError::CaptureFailed(format!(
                                        "Map staging texture failed: {e}"
                                    ))
                                })?;

                            let w = (content_size.Width.max(1) as u32).min(src_desc.Width);
                            let h = (content_size.Height.max(1) as u32).min(src_desc.Height);
                            let row_pitch = mapped.RowPitch as usize;
                            let src_base = mapped.pData as *const u8;

                            let rgba = if preserve_alpha {
                                bgra_pitched_to_rgba_preserve_alpha(
                                    src_base,
                                    w as usize,
                                    h as usize,
                                    row_pitch,
                                )
                            } else {
                                bgra_pitched_to_rgba(src_base, w as usize, h as usize, row_pitch)
                            };
                            d3d_context.Unmap(&staging, 0);

                            Ok((w, h, rgba))
                        }
                    })();
                    let _ = frame.Close();
                    res
                }
                Err(e) => Err(VisionError::CaptureFailed(format!(
                    "TryGetNextFrame failed: {e}"
                ))),
            }
        } else {
            Err(VisionError::CaptureFailed(format!(
                "WGC did not deliver initial frame within {wait_ms}ms"
            )))
        };

        let _ = frame_pool.RemoveFrameArrived(token);
        let _ = session.Close();
        let _ = frame_pool.Close();

        capture_res
    }

    fn capture_wgc_primary(
        cached_slot: &mut Option<CachedWgcDevice>,
        capture_cursor: bool,
    ) -> Result<CapturedFrame, VisionError> {
        let hmon = primary_monitor_handle();
        let geom = monitor_geometry(hmon)?;

        let need_reinit = match cached_slot {
            Some(c) => c.hmon_raw != hmon.0 as isize,
            None => true,
        };
        if need_reinit {
            *cached_slot = Some(init_wgc_device(hmon)?);
        }
        let cached = cached_slot.as_mut().unwrap();

        let (w, h, rgba) = capture_wgc_item_rgba(
            &cached.d3d_device,
            &cached.d3d_context,
            &cached.winrt_device,
            &cached.item,
            &mut cached.staging,
            capture_cursor,
            350,
            false,
        )?;

        Ok(CapturedFrame {
            width: w,
            height: h,
            origin_x: geom.origin_x,
            origin_y: geom.origin_y,
            scale_factor: geom.scale_factor,
            rgba,
            captured_at_ms: now_ms(),
            backend: CaptureMethod::Wgc,
        })
    }

    fn rect_overlaps_monitor(monitor: ScreenRect, rect: ScreenRect) -> bool {
        let x0 = monitor.x.max(rect.x);
        let y0 = monitor.y.max(rect.y);
        let x1 = (monitor.x + monitor.width).min(rect.x + rect.width);
        let y1 = (monitor.y + monitor.height).min(rect.y + rect.height);
        (x1 - x0) >= 40 && (y1 - y0) >= 40
    }

    /// Capture the specific foreground user window via `IGraphicsCaptureItemInterop::CreateForWindow`
    /// and composite it cleanly onto `base` so always-on-top overlays (Skye's orb/caption) never
    /// occlude browser tabs or search bars in AI vision frames. Silently leaves `base` untouched
    /// if the window is minimized, shell, moving/resizing, off the primary monitor, or fails WGC.
    fn try_composite_clean_window(
        cached: &mut CachedWgcDevice,
        base: &mut CapturedFrame,
        hwnd_raw: isize,
        capture_cursor: bool,
    ) {
        let pre_bounds = inspect_window_for_capture(hwnd_raw);
        if !pre_bounds.is_capturable {
            return;
        }
        let monitor_rect = ScreenRect {
            x: base.origin_x,
            y: base.origin_y,
            width: base.width as i32,
            height: base.height as i32,
        };
        let approx_rect = match pre_bounds.extended_rect.or(pre_bounds.window_rect) {
            Some(r) => r,
            None => return,
        };
        if !rect_overlaps_monitor(monitor_rect, approx_rect) {
            return;
        }

        let interop = match windows::core::factory::<
            GraphicsCaptureItem,
            IGraphicsCaptureItemInterop,
        >() {
            Ok(i) => i,
            Err(e) => {
                debug!("WGC window capture interop unavailable: {e}");
                return;
            }
        };
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        let win_item: GraphicsCaptureItem = match unsafe { interop.CreateForWindow(hwnd) } {
            Ok(item) => item,
            Err(e) => {
                debug!("WGC CreateForWindow({hwnd_raw}) failed; keeping monitor frame: {e}");
                return;
            }
        };

        let (win_w, win_h, win_rgba) = match capture_wgc_item_rgba(
            &cached.d3d_device,
            &cached.d3d_context,
            &cached.winrt_device,
            &win_item,
            &mut cached.window_staging,
            capture_cursor,
            220,
            true,
        ) {
            Ok(res) => res,
            Err(e) => {
                debug!("WGC window frame capture failed; keeping monitor frame: {e}");
                return;
            }
        };

        // Re-verify bounds after capture so a window dragged/resized mid-capture never drifts.
        let post_bounds = inspect_window_for_capture(hwnd_raw);
        if !post_bounds.is_capturable || post_bounds != pre_bounds {
            debug!("foreground window moved/resized during WGC capture; keeping monitor frame");
            return;
        }

        let Some(plan) = plan_window_composite(
            monitor_rect,
            win_w,
            win_h,
            post_bounds.extended_rect,
            post_bounds.window_rect,
        ) else {
            debug!(
                win_w,
                win_h,
                ext = ?post_bounds.extended_rect,
                wr = ?post_bounds.window_rect,
                "WGC window texture size did not match DWM/window bounds; keeping monitor frame"
            );
            return;
        };

        if composite_window_rgba_onto_frame(base, &win_rgba, win_w, win_h, plan) {
            debug!(
                hwnd_raw,
                dst_x = plan.dst_x,
                dst_y = plan.dst_y,
                copy_w = plan.copy_w,
                copy_h = plan.copy_h,
                "composited unobstructed WGC foreground window frame"
            );
        }
    }

    unsafe fn bgra_pitched_to_rgba_preserve_alpha(
        src_base: *const u8,
        width: usize,
        height: usize,
        row_pitch: usize,
    ) -> Vec<u8> {
        let mut rgba = vec![0u8; width * height * 4];
        for y in 0..height {
            let src_row = std::slice::from_raw_parts(src_base.add(y * row_pitch), width * 4);
            let dst_row = &mut rgba[y * width * 4..(y + 1) * width * 4];
            for (src_px, dst_px) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                dst_px[0] = src_px[2]; // R
                dst_px[1] = src_px[1]; // G
                dst_px[2] = src_px[0]; // B
                dst_px[3] = src_px[3]; // Preserve DWM alpha for rounded corners
            }
        }
        rgba
    }

    unsafe fn bgra_pitched_to_rgba(
        src_base: *const u8,
        width: usize,
        height: usize,
        row_pitch: usize,
    ) -> Vec<u8> {
        let mut rgba = vec![0u8; width * height * 4];
        for y in 0..height {
            let src_row = std::slice::from_raw_parts(src_base.add(y * row_pitch), width * 4);
            let dst_row = &mut rgba[y * width * 4..(y + 1) * width * 4];
            for (src_px, dst_px) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                dst_px[0] = src_px[2]; // R
                dst_px[1] = src_px[1]; // G
                dst_px[2] = src_px[0]; // B
                dst_px[3] = 255; // Opaque desktop alpha
            }
        }
        rgba
    }

    /// Win32 GDI BitBlt capture of the primary monitor (respects WDA_EXCLUDEFROMCAPTURE on Win11).
    pub fn capture_gdi_primary() -> Result<CapturedFrame, VisionError> {
        ensure_dpi_aware();
        let hmon = primary_monitor_handle();
        let geom = monitor_geometry(hmon)?;
        let w = geom.width.max(1);
        let h = geom.height.max(1);

        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err(VisionError::CaptureFailed("GetDC(NULL) failed".into()));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
                return Err(VisionError::CaptureFailed(
                    "CreateCompatibleDC failed".into(),
                ));
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
            let dib = match CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) if !bmp.is_invalid() && !bits.is_null() => bmp,
                Ok(_) => {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(None, screen_dc);
                    return Err(VisionError::CaptureFailed(
                        "CreateDIBSection returned invalid bitmap".into(),
                    ));
                }
                Err(e) => {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(None, screen_dc);
                    return Err(VisionError::CaptureFailed(format!(
                        "CreateDIBSection failed: {e}"
                    )));
                }
            };

            let old_obj = SelectObject(mem_dc, dib);
            let blt_res = BitBlt(mem_dc, 0, 0, w, h, screen_dc, geom.origin_x, geom.origin_y, SRCCOPY);

            let frame_res = if blt_res.is_ok() {
                let rgba = bgra_pitched_to_rgba(
                    bits as *const u8,
                    w as usize,
                    h as usize,
                    (w as usize) * 4,
                );
                Ok(CapturedFrame {
                    width: w as u32,
                    height: h as u32,
                    origin_x: geom.origin_x,
                    origin_y: geom.origin_y,
                    scale_factor: geom.scale_factor,
                    rgba,
                    captured_at_ms: now_ms(),
                    backend: CaptureMethod::GdiFallback,
                })
            } else {
                Err(VisionError::CaptureFailed(
                    "Win32 GDI BitBlt failed".into(),
                ))
            };

            SelectObject(mem_dc, old_obj);
            let _ = DeleteObject(dib);
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);

            frame_res
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub struct NativeCaptureSession;

    impl Default for NativeCaptureSession {
        fn default() -> Self {
            Self::new()
        }
    }

    impl NativeCaptureSession {
        pub fn new() -> Self {
            Self
        }

        pub fn capture_primary(
            &self,
            _prefer_wgc: bool,
            _capture_cursor: bool,
        ) -> Result<CapturedFrame, VisionError> {
            Ok(CapturedFrame {
                width: 640,
                height: 360,
                origin_x: 0,
                origin_y: 0,
                scale_factor: 1.0,
                rgba: vec![32u8; 640 * 360 * 4],
                captured_at_ms: now_ms(),
                backend: CaptureMethod::Synthetic,
            })
        }

        pub fn capture_primary_unobstructed(
            &self,
            prefer_wgc: bool,
            capture_cursor: bool,
            _foreground_hwnd_raw: isize,
        ) -> Result<CapturedFrame, VisionError> {
            self.capture_primary(prefer_wgc, capture_cursor)
        }
    }

    pub fn capture_gdi_primary() -> Result<CapturedFrame, VisionError> {
        NativeCaptureSession::new().capture_primary(false, false)
    }
}

pub use imp::{capture_gdi_primary, NativeCaptureSession};

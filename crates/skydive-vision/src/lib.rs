//! `skydive-vision`: Hybrid-GPU Windows Graphics Capture (WGC) with GDI fallback,
//! lightweight frame-diff static-frame skipping, hard-80ms Windows UI Automation
//! foreground element extraction, and in-memory Set-of-Mark (SoM) `[1] [2] [3]`
//! annotation rendering.

pub mod capture;
pub mod display;
pub mod som;
pub mod uia;

pub use capture::{
    compute_frame_fingerprint, compute_local_patch_fingerprint, frames_differ,
    local_patches_differ, CaptureMethod, CapturedFrame, FrameFingerprint, LocalPatchFingerprint,
};
pub use som::{
    format_elements_compact, lookup_som_center, lookup_som_element, render_som_image,
    render_som_image_png, render_som_rgb_buffer, EncodedFrame,
};
pub use uia::{UiTreeSnapshot, UiaExtractionConfig};

use capture::NativeCaptureSession;
use display::primary_display_info;
use skydive_protocol::{now_ms, DisplayInfo, ScreenFrameSummary, ScreenPoint, UiElementNode};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use uia::NativeUiaWorker;

#[derive(Debug, Error)]
pub enum VisionError {
    #[error("vision provider not initialized: {0}")]
    NotReady(String),
    #[error("capture failed: {0}")]
    CaptureFailed(String),
    #[error("ui automation failed: {0}")]
    UiaFailed(String),
    #[error("image encoding failed: {0}")]
    EncodeFailed(String),
}

/// Core vision backend contract shared across Antigravity Skydive.
pub trait VisionBackend: Send + Sync {
    fn primary_display(&self) -> Result<DisplayInfo, VisionError>;
    fn capture_snapshot(&self, include_som_image: bool) -> Result<ScreenFrameSummary, VisionError>;
}

/// Runtime tuning for `WindowsVisionBackend`.
#[derive(Debug, Clone)]
pub struct VisionConfig {
    /// Maximum encoded image width in pixels (aspect ratio preserved, default: 1280).
    pub max_image_width: u32,
    /// JPEG compression quality 40..=98 (default: 78 for low-latency brain upload).
    pub jpeg_quality: u8,
    /// UI Automation extraction caps including hard 80ms wall-clock timeout.
    pub uia: UiaExtractionConfig,
    /// Normalized mean luminance change threshold (0.0..1.0) for `has_frame_changed`.
    pub frame_diff_threshold: f32,
    /// Prefer Windows Graphics Capture (WGC) over GDI BitBlt (default: true).
    pub prefer_wgc: bool,
    /// Include system cursor in WGC frames (default: false).
    pub capture_cursor: bool,
}

impl Default for VisionConfig {
    fn default() -> Self {
        Self {
            max_image_width: 960,
            jpeg_quality: 68,
            uia: UiaExtractionConfig::default(),
            frame_diff_threshold: 0.012,
            prefer_wgc: true,
            capture_cursor: false,
        }
    }
}

/// Production Windows 11 hybrid-GPU vision engine implementing `VisionBackend`.
///
/// Thread-safe (`Send + Sync`): safely share inside `Arc<WindowsVisionBackend>` across
/// Tauri commands, IPC handlers, and background observation loops.
pub struct WindowsVisionBackend {
    config: VisionConfig,
    capture: NativeCaptureSession,
    uia: NativeUiaWorker,
    last_fingerprint: Mutex<Option<(u64, FrameFingerprint)>>,
    last_frame: Mutex<Option<(Instant, Arc<CapturedFrame>)>>,
    last_elements: Mutex<Vec<UiElementNode>>,
}

impl Default for WindowsVisionBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsVisionBackend {
    /// Instantiate a ready-to-use Windows vision backend with production defaults
    /// (WGC hybrid-GPU capture, <=1280px JPEG Q78, 80ms hard-bounded UIA, in-memory SoM).
    pub fn new() -> Self {
        Self::with_config(VisionConfig::default())
    }

    pub fn with_config(config: VisionConfig) -> Self {
        display::ensure_dpi_aware();
        Self {
            config,
            capture: NativeCaptureSession::new(),
            uia: NativeUiaWorker::new(),
            last_fingerprint: Mutex::new(None),
            last_frame: Mutex::new(None),
            last_elements: Mutex::new(Vec::new()),
        }
    }

    pub fn config(&self) -> &VisionConfig {
        &self.config
    }

    fn cache_captured_frame(&self, frame: Arc<CapturedFrame>) {
        if let Ok(mut guard) = self.last_frame.lock() {
            *guard = Some((Instant::now(), frame));
        }
    }

    /// Captures a live primary-monitor frame wrapped in `Arc<CapturedFrame>` and updates
    /// the zero-copy recent-frame cache (fast path for lightweight fingerprint verification).
    fn capture_screen_frame_arc(&self) -> Result<Arc<CapturedFrame>, VisionError> {
        let frame = self
            .capture
            .capture_primary(self.config.prefer_wgc, self.config.capture_cursor)?;
        let arc = Arc::new(frame);
        self.cache_captured_frame(Arc::clone(&arc));
        Ok(arc)
    }

    /// Captures a recording-safe unobstructed primary-monitor frame for AI vision snapshots:
    /// captures the foreground user window cleanly via WGC `CreateForWindow` (excluding
    /// always-on-top overlays like Skye's orb/caption with zero flicker for screen recorders)
    /// and composites it at its exact physical rect, falling back silently on any mismatch.
    fn capture_screen_frame_unobstructed_arc(&self) -> Result<Arc<CapturedFrame>, VisionError> {
        let fg = display::foreground_window_meta();
        let frame = self.capture.capture_primary_unobstructed(
            self.config.prefer_wgc,
            self.config.capture_cursor,
            fg.hwnd_raw,
        )?;
        let arc = Arc::new(frame);
        self.cache_captured_frame(Arc::clone(&arc));
        Ok(arc)
    }

    /// Capture a live physical-pixel RGBA frame from the primary monitor
    /// (WGC with native monitor DXGI adapter binding, falling back automatically to GDI BitBlt).
    pub fn capture_screen_frame(&self) -> Result<CapturedFrame, VisionError> {
        let frame = self
            .capture
            .capture_primary(self.config.prefer_wgc, self.config.capture_cursor)?;
        self.cache_captured_frame(Arc::new(frame.clone()));
        Ok(frame)
    }

    /// Returns a zero-copy `Arc<CapturedFrame>` of the most recently captured primary monitor
    /// frame if it was captured within `max_age_ms` milliseconds, letting pre-action
    /// verification checkpoints compute both global and local-patch fingerprints in ~0.02ms
    /// without triggering a redundant WGC capture.
    pub fn recent_captured_frame_if_fresh(
        &self,
        max_age_ms: u64,
    ) -> Option<std::sync::Arc<CapturedFrame>> {
        let guard = self.last_frame.lock().ok()?;
        let (captured_at, frame) = guard.as_ref()?;
        if captured_at.elapsed() <= Duration::from_millis(max_age_ms) {
            Some(Arc::clone(frame))
        } else {
            None
        }
    }

    /// Extract visible interactive controls from the current foreground window within the
    /// configured hard timeout (default 80ms).
    pub fn extract_ui_elements(&self) -> Result<UiTreeSnapshot, VisionError> {
        let snap = self.uia.extract(&self.config.uia)?;
        if let Ok(mut guard) = self.last_elements.lock() {
            *guard = snap.elements.clone();
        }
        Ok(snap)
    }

    /// Extract foreground UI controls with a custom hard timeout in milliseconds.
    pub fn extract_ui_elements_with_timeout(
        &self,
        timeout_ms: u64,
    ) -> Result<UiTreeSnapshot, VisionError> {
        let mut cfg = self.config.uia.clone();
        cfg.timeout_ms = timeout_ms;
        let snap = self.uia.extract(&cfg)?;
        if let Ok(mut guard) = self.last_elements.lock() {
            *guard = snap.elements.clone();
        }
        Ok(snap)
    }

    /// Render an in-memory downscaled JPEG (<=1280px, Q78) with `[1] [2] [3]` SoM badges.
    pub fn render_som_image(
        &self,
        frame: &CapturedFrame,
        elements: &[UiElementNode],
    ) -> Result<EncodedFrame, VisionError> {
        som::render_som_image(
            frame,
            elements,
            self.config.max_image_width,
            self.config.jpeg_quality,
        )
    }

    /// Check whether `frame` differs significantly from the previously accepted frame,
    /// updating the internal reference fingerprint when a change is detected.
    pub fn has_frame_changed(&self, frame: &CapturedFrame) -> bool {
        let next = compute_frame_fingerprint(&frame.rgba, frame.width, frame.height);
        let mut guard = self.last_fingerprint.lock().unwrap();
        let changed = match guard.as_ref() {
            None => true,
            Some((_, prev)) => frames_differ(prev, &next, self.config.frame_diff_threshold),
        };
        if changed {
            *guard = Some((frame.captured_at_ms, next));
        } else if let Some((ts, _)) = guard.as_mut() {
            *ts = frame.captured_at_ms;
        }
        changed
    }

    /// Returns a cloned copy of the most recently captured `FrameFingerprint` when captured
    /// within `max_age_ms` milliseconds, letting pre-action verification checkpoints skip a
    /// redundant 25–30ms screen capture right after the brain already observed the screen!
    pub fn recent_fingerprint_if_fresh(&self, max_age_ms: u64) -> Option<FrameFingerprint> {
        let guard = self.last_fingerprint.lock().ok()?;
        let (ts, fp) = guard.as_ref()?;
        if now_ms().saturating_sub(*ts) <= max_age_ms {
            Some(fp.clone())
        } else {
            None
        }
    }

    /// Non-mutating frame-diff check against the last accepted frame.
    pub fn peek_frame_changed(&self, frame: &CapturedFrame) -> bool {
        let next = compute_frame_fingerprint(&frame.rgba, frame.width, frame.height);
        let guard = self.last_fingerprint.lock().unwrap();
        match guard.as_ref() {
            None => true,
            Some((_, prev)) => frames_differ(prev, &next, self.config.frame_diff_threshold),
        }
    }

    /// Upgrades an already-extracted UIA-only `ScreenFrameSummary` by capturing ONLY live
    /// screen pixels and drawing SoM badges onto the existing `base.elements` — completely
    /// eliminating duplicate UIA extraction when visual pixels are needed!
    pub fn attach_som_image_to_summary(
        &self,
        base: &ScreenFrameSummary,
    ) -> Result<ScreenFrameSummary, VisionError> {
        let frame = self.capture_screen_frame_unobstructed_arc()?;
        let _ = self.has_frame_changed(&frame);
        let encoded = self.render_som_image(&frame, &base.elements)?;
        Ok(ScreenFrameSummary {
            width: frame.width,
            height: frame.height,
            scale_factor: frame.scale_factor,
            foreground_title: base.foreground_title.clone(),
            foreground_elevated: base.foreground_elevated,
            elements: base.elements.clone(),
            image_base64: Some(encoded.base64),
            image_mime: Some(encoded.mime),
            image_width: Some(encoded.width),
            image_height: Some(encoded.height),
            captured_at_ms: frame.captured_at_ms,
        })
    }

    /// Assembles a `ScreenFrameSummary` from a pre-extracted `UiTreeSnapshot` (e.g. extracted
    /// speculatively in parallel with SenseVoice ASR), optionally capturing screen pixels.
    pub fn assemble_from_precaptured_ui(
        &self,
        ui: UiTreeSnapshot,
        include_som_image: bool,
    ) -> Result<ScreenFrameSummary, VisionError> {
        if include_som_image {
            let frame = self.capture_screen_frame_unobstructed_arc()?;
            let _ = self.has_frame_changed(&frame);
            self.assemble_summary(Some(&frame), ui, true)
        } else {
            self.assemble_summary(None, ui, false)
        }
    }

    /// Clear cached frame-diff fingerprint so the next frame is always treated as changed.
    pub fn reset_frame_diff(&self) {
        if let Ok(mut guard) = self.last_fingerprint.lock() {
            *guard = None;
        }
    }

    /// Capture screen pixels and foreground UI elements concurrently on independent native workers,
    /// eliminating sequential ~40-60ms capture + UIA latency on visual turns.
    fn capture_frame_and_ui_parallel(
        &self,
        unobstructed: bool,
    ) -> (
        Result<Arc<CapturedFrame>, VisionError>,
        Result<UiTreeSnapshot, VisionError>,
    ) {
        std::thread::scope(|s| {
            let ui_handle = s.spawn(|| self.extract_ui_elements());
            let frame_res = if unobstructed {
                self.capture_screen_frame_unobstructed_arc()
            } else {
                self.capture_screen_frame_arc()
            };
            let ui_res = ui_handle.join().unwrap_or_else(|_| {
                Err(VisionError::UiaFailed(
                    "UIA extraction thread panicked".into(),
                ))
            });
            (frame_res, ui_res)
        })
    }

    /// Capture a complete `ScreenFrameSummary` ONLY if the screen changed since the last frame;
    /// returns `Ok(None)` immediately on static frames to save bandwidth & inference tokens.
    pub fn capture_snapshot_if_changed(
        &self,
        include_som_image: bool,
    ) -> Result<Option<ScreenFrameSummary>, VisionError> {
        let (frame_res, ui_res) = self.capture_frame_and_ui_parallel(include_som_image);
        let frame = frame_res?;
        if !self.has_frame_changed(&frame) {
            return Ok(None);
        }
        let ui = ui_res?;
        let summary = self.assemble_summary(Some(&frame), ui, include_som_image)?;
        Ok(Some(summary))
    }

    /// Look up the physical screen center (`ScreenPoint`) of a 1-based `som_id`
    /// from the most recent snapshot cached by this backend.
    pub fn lookup_som_center(&self, som_id: u32) -> Option<ScreenPoint> {
        let guard = self.last_elements.lock().ok()?;
        som::lookup_som_center(&guard, som_id)
    }

    /// Look up the full `UiElementNode` of a 1-based `som_id` from the last snapshot.
    pub fn lookup_som_element(&self, som_id: u32) -> Option<UiElementNode> {
        let guard = self.last_elements.lock().ok()?;
        som::lookup_som_element(&guard, som_id).cloned()
    }

    /// Clone the most recently extracted interactive UI element list.
    pub fn last_elements(&self) -> Vec<UiElementNode> {
        self.last_elements
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn assemble_summary(
        &self,
        captured: Option<&CapturedFrame>,
        ui: UiTreeSnapshot,
        include_som_image: bool,
    ) -> Result<ScreenFrameSummary, VisionError> {
        let (
            width,
            height,
            scale_factor,
            captured_at_ms,
            image_base64,
            image_mime,
            image_width,
            image_height,
        ) = if include_som_image {
            let owned_frame;
            let frame = match captured {
                Some(f) => f,
                None => {
                    owned_frame = self.capture_screen_frame_unobstructed_arc()?;
                    &*owned_frame
                }
            };
            let encoded = self.render_som_image(frame, &ui.elements)?;
            (
                frame.width,
                frame.height,
                frame.scale_factor,
                frame.captured_at_ms,
                Some(encoded.base64),
                Some(encoded.mime),
                Some(encoded.width),
                Some(encoded.height),
            )
        } else if let Some(frame) = captured {
            (
                frame.width,
                frame.height,
                frame.scale_factor,
                frame.captured_at_ms,
                None,
                None,
                None,
                None,
            )
        } else {
            let disp = primary_display_info()?;
            (
                disp.width.max(1) as u32,
                disp.height.max(1) as u32,
                disp.scale_factor,
                now_ms(),
                None,
                None,
                None,
                None,
            )
        };

        Ok(ScreenFrameSummary {
            width,
            height,
            scale_factor,
            foreground_title: ui.foreground_title,
            foreground_elevated: ui.foreground_elevated,
            elements: ui.elements,
            image_base64,
            image_mime,
            image_width,
            image_height,
            captured_at_ms,
        })
    }
}

impl VisionBackend for WindowsVisionBackend {
    fn primary_display(&self) -> Result<DisplayInfo, VisionError> {
        primary_display_info()
    }

    fn capture_snapshot(&self, include_som_image: bool) -> Result<ScreenFrameSummary, VisionError> {
        if include_som_image {
            let (frame_res, ui_res) = self.capture_frame_and_ui_parallel(true);
            let ui = ui_res?;
            let frame = frame_res?;
            let _ = self.has_frame_changed(&frame);
            self.assemble_summary(Some(&frame), ui, true)
        } else {
            // Fast text-only UI tree turn (zero pixel capture overhead!).
            let ui = self.extract_ui_elements()?;
            self.assemble_summary(None, ui, false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skydive_protocol::ScreenRect;

    fn synthetic_frame(width: u32, height: u32, fill: [u8; 4]) -> CapturedFrame {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            rgba.extend_from_slice(&fill);
        }
        CapturedFrame {
            width,
            height,
            origin_x: 0,
            origin_y: 0,
            scale_factor: 1.25,
            rgba,
            captured_at_ms: now_ms(),
            backend: CaptureMethod::Synthetic,
        }
    }

    #[test]
    fn som_lookup_and_compact_manifest_work() {
        let elements = vec![
            UiElementNode {
                som_id: 1,
                name: "保存".into(),
                role: "Button".into(),
                rect: ScreenRect {
                    x: 100,
                    y: 200,
                    width: 120,
                    height: 40,
                },
                enabled: true,
                focused: false,
            },
            UiElementNode {
                som_id: 2,
                name: "搜索框".into(),
                role: "Edit".into(),
                rect: ScreenRect {
                    x: 400,
                    y: 60,
                    width: 300,
                    height: 36,
                },
                enabled: true,
                focused: true,
            },
        ];

        assert_eq!(
            lookup_som_center(&elements, 1),
            Some(ScreenPoint { x: 160, y: 220 })
        );
        assert_eq!(
            lookup_som_center(&elements, 2),
            Some(ScreenPoint { x: 550, y: 78 })
        );
        assert_eq!(lookup_som_center(&elements, 99), None);

        let text = format_elements_compact(&elements);
        assert!(text.contains("[1] Button \"保存\""));
        assert!(text.contains("[2] Edit \"搜索框\""));
        assert!(text.contains("*focused"));
    }

    #[test]
    fn frame_diff_skips_static_and_detects_localized_change() {
        let f1 = synthetic_frame(1920, 1080, [30, 34, 42, 255]);
        let f2 = synthetic_frame(1920, 1080, [30, 34, 42, 255]);

        let fp1 = compute_frame_fingerprint(&f1.rgba, f1.width, f1.height);
        let fp2 = compute_frame_fingerprint(&f2.rgba, f2.width, f2.height);
        assert!(!frames_differ(&fp1, &fp2, 0.012));

        // Paint a localized bright toast/dialog covering ~6% of the frame.
        let mut f3 = f1.clone();
        for y in 400..650 {
            for x in 700..1200 {
                let idx = (y * 1920 + x) * 4;
                f3.rgba[idx] = 245;
                f3.rgba[idx + 1] = 245;
                f3.rgba[idx + 2] = 245;
            }
        }
        let fp3 = compute_frame_fingerprint(&f3.rgba, f3.width, f3.height);
        assert!(frames_differ(&fp1, &fp3, 0.012));
    }

    #[test]
    fn som_renderer_downscales_draws_badges_and_encodes_jpeg() {
        let frame = synthetic_frame(1920, 1080, [24, 28, 36, 255]);
        let elements = vec![
            UiElementNode {
                som_id: 1,
                name: "按钮一".into(),
                role: "Button".into(),
                rect: ScreenRect {
                    x: 150,
                    y: 120,
                    width: 180,
                    height: 48,
                },
                enabled: true,
                focused: false,
            },
            UiElementNode {
                som_id: 2,
                name: "输入框".into(),
                role: "Edit".into(),
                rect: ScreenRect {
                    x: 165,
                    y: 130,
                    width: 240,
                    height: 44,
                },
                enabled: true,
                focused: true,
            },
        ];

        let (rgb, sx, sy) = render_som_rgb_buffer(&frame, &elements, 1280).unwrap();
        assert_eq!(rgb.width(), 1280);
        assert_eq!(rgb.height(), 720);
        assert!((sx - (1280.0 / 1920.0)).abs() < 1e-4);
        assert!((sy - (720.0 / 1080.0)).abs() < 1e-4);

        // Verify badge pixels were actually painted onto the in-memory image.
        let mut non_bg_pixels = 0usize;
        for px in rgb.pixels() {
            if px.0 != [24, 28, 36] {
                non_bg_pixels += 1;
            }
        }
        assert!(
            non_bg_pixels > 500,
            "expected SoM boxes and badges to modify >500 pixels, got {non_bg_pixels}"
        );

        let encoded = render_som_image(&frame, &elements, 1280, 78).unwrap();
        assert_eq!(encoded.mime, "image/jpeg");
        assert_eq!(encoded.width, 1280);
        assert_eq!(encoded.height, 720);
        assert!(encoded.bytes.starts_with(&[0xFF, 0xD8, 0xFF]));
        assert!(!encoded.base64.is_empty());
    }

    #[test]
    fn uia_finalize_prunes_dedups_sorts_and_assigns_1_based_som_ids() {
        use uia::{finalize_ui_elements, RawUiCandidate};

        let bounds = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let raw = vec![
            // Offscreen -> pruned
            RawUiCandidate {
                name: "Hidden".into(),
                role: "Button".into(),
                rect: ScreenRect {
                    x: 100,
                    y: 100,
                    width: 80,
                    height: 30,
                },
                enabled: true,
                focused: false,
                offscreen: true,
                allow_empty_name: false,
            },
            // Huge full-screen backdrop -> pruned
            RawUiCandidate {
                name: "Desktop".into(),
                role: "ListItem".into(),
                rect: ScreenRect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
                enabled: true,
                focused: false,
                offscreen: false,
                allow_empty_name: false,
            },
            // Lower item comes first in raw list -> should sort to som_id 2
            RawUiCandidate {
                name: "Bottom Action".into(),
                role: "Button".into(),
                rect: ScreenRect {
                    x: 300,
                    y: 500,
                    width: 120,
                    height: 40,
                },
                enabled: true,
                focused: false,
                offscreen: false,
                allow_empty_name: false,
            },
            // Upper item -> should sort to som_id 1
            RawUiCandidate {
                name: "Top Search".into(),
                role: "Edit".into(),
                rect: ScreenRect {
                    x: 200,
                    y: 50,
                    width: 300,
                    height: 36,
                },
                enabled: true,
                focused: true,
                offscreen: false,
                allow_empty_name: true,
            },
            // Duplicate of Top Search within 3px -> deduplicated
            RawUiCandidate {
                name: "".into(),
                role: "Edit".into(),
                rect: ScreenRect {
                    x: 201,
                    y: 51,
                    width: 299,
                    height: 36,
                },
                enabled: true,
                focused: false,
                offscreen: false,
                allow_empty_name: true,
            },
        ];

        let out = finalize_ui_elements(raw, Some(bounds), 80);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].som_id, 1);
        assert_eq!(out[0].name, "Top Search");
        assert_eq!(out[1].som_id, 2);
        assert_eq!(out[1].name, "Bottom Action");
    }

    #[test]
    fn uia_finalize_preserves_large_document_canvas_and_named_pane_custom_controls() {
        use uia::{finalize_ui_elements, RawUiCandidate};

        let bounds = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let raw = vec![
            // Large Paint drawing canvas Document (>92% of window) with empty name -> MUST be kept!
            RawUiCandidate {
                name: "".into(),
                role: "Document".into(),
                rect: ScreenRect {
                    x: 10,
                    y: 40,
                    width: 1900,
                    height: 1030,
                },
                enabled: true,
                focused: true,
                offscreen: false,
                allow_empty_name: true,
            },
            // Giant >92% Pane wrapper -> MUST still be filtered as backdrop!
            RawUiCandidate {
                name: "Root Window Pane".into(),
                role: "Pane".into(),
                rect: ScreenRect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
                enabled: true,
                focused: false,
                offscreen: false,
                allow_empty_name: false,
            },
            // Unnamed Pane -> pruned
            RawUiCandidate {
                name: "   ".into(),
                role: "Pane".into(),
                rect: ScreenRect {
                    x: 100,
                    y: 100,
                    width: 400,
                    height: 300,
                },
                enabled: true,
                focused: false,
                offscreen: false,
                allow_empty_name: false,
            },
            // Named Paint canvas Pane (<92%) -> kept
            RawUiCandidate {
                name: "使用鼠标画图".into(),
                role: "Pane".into(),
                rect: ScreenRect {
                    x: 120,
                    y: 180,
                    width: 1200,
                    height: 700,
                },
                enabled: true,
                focused: false,
                offscreen: false,
                allow_empty_name: false,
            },
            // Named QQMusic custom play button -> kept
            RawUiCandidate {
                name: "播放".into(),
                role: "Custom".into(),
                rect: ScreenRect {
                    x: 900,
                    y: 980,
                    width: 48,
                    height: 48,
                },
                enabled: true,
                focused: false,
                offscreen: false,
                allow_empty_name: false,
            },
            // Overlapping Custom + Button at same rect -> specific Button role wins!
            RawUiCandidate {
                name: "下一首".into(),
                role: "Custom".into(),
                rect: ScreenRect {
                    x: 960,
                    y: 980,
                    width: 44,
                    height: 44,
                },
                enabled: true,
                focused: false,
                offscreen: false,
                allow_empty_name: false,
            },
            RawUiCandidate {
                name: "下一首".into(),
                role: "Button".into(),
                rect: ScreenRect {
                    x: 960,
                    y: 980,
                    width: 44,
                    height: 44,
                },
                enabled: true,
                focused: false,
                offscreen: false,
                allow_empty_name: false,
            },
        ];

        let out = finalize_ui_elements(raw, Some(bounds), 80);
        assert_eq!(out.len(), 4);
        assert!(out.iter().any(|e| e.role == "Document"));
        assert!(out.iter().any(|e| e.role == "Pane" && e.name == "使用鼠标画图"));
        assert!(out.iter().any(|e| e.role == "Custom" && e.name == "播放"));
        assert!(out.iter().any(|e| e.role == "Button" && e.name == "下一首"));
    }

    #[test]
    fn assemble_summary_sets_image_dimensions_only_when_som_image_included() {
        let backend = WindowsVisionBackend::new();
        let frame = synthetic_frame(1920, 1080, [40, 44, 52, 255]);
        let ui = UiTreeSnapshot {
            foreground_title: "无标题 - 画图".into(),
            foreground_elevated: false,
            elements: vec![],
            elapsed_ms: 5,
            truncated: false,
        };

        let with_img = backend
            .assemble_summary(Some(&frame), ui.clone(), true)
            .unwrap();
        assert_eq!(with_img.width, 1920);
        assert_eq!(with_img.height, 1080);
        assert_eq!(with_img.image_width, Some(960));
        assert_eq!(with_img.image_height, Some(540));
        assert!(with_img.image_base64.is_some());

        let without_img = backend.assemble_summary(Some(&frame), ui, false).unwrap();
        assert_eq!(without_img.image_width, None);
        assert_eq!(without_img.image_height, None);
        assert!(without_img.image_base64.is_none());
    }

    #[test]
    fn backend_frame_diff_state_tracks_and_resets() {
        let backend = WindowsVisionBackend::new();
        let f1 = synthetic_frame(640, 360, [20, 20, 20, 255]);
        let f2 = synthetic_frame(640, 360, [20, 20, 20, 255]);
        let f3 = synthetic_frame(640, 360, [220, 220, 220, 255]);

        assert!(backend.peek_frame_changed(&f1));
        assert!(backend.has_frame_changed(&f1));
        assert!(!backend.peek_frame_changed(&f2));
        assert!(!backend.has_frame_changed(&f2));
        assert!(backend.peek_frame_changed(&f3));
        assert!(backend.has_frame_changed(&f3));

        backend.reset_frame_diff();
        assert!(backend.peek_frame_changed(&f3));
    }

    #[test]
    fn recent_captured_frame_cache_returns_zero_copy_arc_and_respects_ttl() {
        let backend = WindowsVisionBackend::new();
        assert!(backend.recent_captured_frame_if_fresh(1200).is_none());

        let f = Arc::new(synthetic_frame(640, 360, [10, 20, 30, 255]));
        backend.cache_captured_frame(Arc::clone(&f));

        let hit = backend
            .recent_captured_frame_if_fresh(1200)
            .expect("expected fresh cached frame");
        assert!(Arc::ptr_eq(&f, &hit));

        // Simulate expired timestamp
        if let Ok(mut guard) = backend.last_frame.lock() {
            *guard = Some((
                Instant::now() - Duration::from_millis(500),
                Arc::clone(&f),
            ));
        }
        assert!(backend.recent_captured_frame_if_fresh(100).is_none());
        assert!(backend.recent_captured_frame_if_fresh(2000).is_some());
    }

    #[test]
    fn uia_config_defaults_and_soft_deadline_margin_prevent_worker_thrashing() {
        let cfg = UiaExtractionConfig::default();
        assert_eq!(cfg.timeout_ms, 140);
        assert_eq!(cfg.max_depth, 16);
        assert_eq!(cfg.max_nodes_visited, 650);
        assert_eq!(uia::compute_uia_soft_deadline_ms(140), 122);
        assert_eq!(uia::compute_uia_soft_deadline_ms(80), 62);
        assert_eq!(uia::compute_uia_soft_deadline_ms(20), 10);
        assert_eq!(uia::compute_uia_soft_deadline_ms(10), 10);
    }

    #[test]
    fn window_composite_rect_math_prevents_drift_and_rejects_mismatches() {
        use capture::{
            composite_window_rgba_onto_frame, plan_window_composite, WindowCompositePlan,
        };

        let monitor = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let ext_max = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1032,
        };
        let wr_max = ScreenRect {
            x: -8,
            y: -8,
            width: 1936,
            height: 1048,
        };

        // 1) WGC texture matches DWMWA_EXTENDED_FRAME_BOUNDS directly.
        assert_eq!(
            plan_window_composite(monitor, 1920, 1032, Some(ext_max), Some(wr_max)),
            Some(WindowCompositePlan {
                src_x: 0,
                src_y: 0,
                dst_x: 0,
                dst_y: 0,
                copy_w: 1920,
                copy_h: 1032,
            })
        );

        // 2) WGC texture matches GetWindowRect (includes 8px invisible maximized border) ->
        //    automatically offsets src by (8, 8) and clips to extended bounds (0px drift!).
        assert_eq!(
            plan_window_composite(monitor, 1936, 1048, Some(ext_max), Some(wr_max)),
            Some(WindowCompositePlan {
                src_x: 8,
                src_y: 8,
                dst_x: 0,
                dst_y: 0,
                copy_w: 1920,
                copy_h: 1032,
            })
        );

        // 3) Floating window partially off the left edge of the monitor.
        let ext_float = ScreenRect {
            x: -100,
            y: 80,
            width: 900,
            height: 700,
        };
        let wr_float = ScreenRect {
            x: -107,
            y: 80,
            width: 914,
            height: 707,
        };
        assert_eq!(
            plan_window_composite(monitor, 914, 707, Some(ext_float), Some(wr_float)),
            Some(WindowCompositePlan {
                src_x: 107,
                src_y: 0,
                dst_x: 0,
                dst_y: 80,
                copy_w: 800,
                copy_h: 700,
            })
        );

        // 4) Size mismatch (window resized mid-capture) MUST return None instead of drifting.
        assert_eq!(
            plan_window_composite(monitor, 1280, 720, Some(ext_max), Some(wr_max)),
            None
        );

        // 5) Pixel compositing writes exact pixels at aligned coordinates, preserves transparent
        //    rounded corners, and rejects completely blank/transparent window buffers.
        let mut base = synthetic_frame(200, 120, [10, 10, 10, 255]);
        let plan = plan_window_composite(
            ScreenRect {
                x: 0,
                y: 0,
                width: 200,
                height: 120,
            },
            104,
            64,
            Some(ScreenRect {
                x: 50,
                y: 20,
                width: 100,
                height: 60,
            }),
            Some(ScreenRect {
                x: 48,
                y: 20,
                width: 104,
                height: 64,
            }),
        )
        .expect("expected aligned composite plan");
        assert_eq!(plan.src_x, 2);
        assert_eq!(plan.src_y, 0);
        assert_eq!(plan.dst_x, 50);
        assert_eq!(plan.dst_y, 20);
        assert_eq!(plan.copy_w, 100);
        assert_eq!(plan.copy_h, 60);

        // Completely empty transparent buffer is rejected without modifying base.
        let blank_win = vec![0u8; 104 * 64 * 4];
        assert!(!composite_window_rgba_onto_frame(
            &mut base, &blank_win, 104, 64, plan
        ));
        assert_eq!(&base.rgba[(20 * 200 + 50) * 4..(20 * 200 + 50) * 4 + 4], &[10, 10, 10, 255]);

        // Real opaque window content with transparent top-left corner at visible (0,0) -> (src 2,0).
        let mut win_rgba = vec![0u8; 104 * 64 * 4];
        for px in win_rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[200, 120, 40, 255]);
        }
        // Make visible corner pixel (src_x=2, src_y=0) transparent (rounded corner).
        let corner_idx = 2 * 4;
        win_rgba[corner_idx..corner_idx + 4].copy_from_slice(&[0, 0, 0, 0]);

        assert!(composite_window_rgba_onto_frame(
            &mut base, &win_rgba, 104, 64, plan
        ));
        // Rounded corner preserves underlying monitor pixel.
        let dst_corner = (20 * 200 + 50) * 4;
        assert_eq!(&base.rgba[dst_corner..dst_corner + 4], &[10, 10, 10, 255]);
        // Interior pixel receives clean window content at exact physical coordinate.
        let dst_inside = (25 * 200 + 60) * 4;
        assert_eq!(&base.rgba[dst_inside..dst_inside + 4], &[200, 120, 40, 255]);
        // Outside window rect remains untouched monitor content.
        let dst_outside = (10 * 200 + 10) * 4;
        assert_eq!(&base.rgba[dst_outside..dst_outside + 4], &[10, 10, 10, 255]);
    }

    #[test]
    fn uia_dual_lane_bfs_prioritizes_document_so_browser_tabs_never_starve_gmail() {
        use uia::DualLaneBfsQueue;

        // Simulate Edge with 10 tabs (each having 12 heavy chrome descendants = 120 nodes)
        // plus a deep Gmail Document subtree (depth 4..10) containing "Search mail" & "Compose".
        #[derive(Clone)]
        struct SimNode {
            id: &'static str,
            is_doc: bool,
            interactive: bool,
            children: Vec<usize>,
        }

        let mut nodes: Vec<SimNode> = Vec::new();
        // 0: Root Window -> [1 (TabStrip), 2 (ContentsContainer)]
        nodes.push(SimNode { id: "Window", is_doc: false, interactive: false, children: vec![1, 2] });
        // 1: TabStrip -> 10 tabs
        nodes.push(SimNode { id: "TabStrip", is_doc: false, interactive: false, children: Vec::new() });
        // 2: ContentsContainer -> 3 (Gmail Document)
        nodes.push(SimNode { id: "Contents", is_doc: false, interactive: false, children: vec![3] });
        // 3: Document -> nested wrappers -> 8 ("Search mail"), 9 ("Compose")
        nodes.push(SimNode { id: "GmailDoc", is_doc: true, interactive: true, children: vec![4] });
        nodes.push(SimNode { id: "DomDiv1", is_doc: false, interactive: false, children: vec![5] });
        nodes.push(SimNode { id: "DomDiv2", is_doc: false, interactive: false, children: vec![6] });
        nodes.push(SimNode { id: "DomDiv3", is_doc: false, interactive: false, children: vec![7] });
        nodes.push(SimNode { id: "DomHeader", is_doc: false, interactive: false, children: vec![8, 9] });
        nodes.push(SimNode { id: "Search mail", is_doc: false, interactive: true, children: vec![] });
        nodes.push(SimNode { id: "Compose", is_doc: false, interactive: true, children: vec![] });

        // Attach 10 heavy browser tabs with 12 chrome buttons each (130 chrome nodes total).
        for _tab in 0..10 {
            let tab_idx = nodes.len();
            nodes.push(SimNode { id: "TabItem", is_doc: false, interactive: true, children: Vec::new() });
            nodes[1].children.push(tab_idx);
            for _sub in 0..12 {
                let sub_idx = nodes.len();
                nodes.push(SimNode { id: "TabSubBtn", is_doc: false, interactive: true, children: vec![] });
                nodes[tab_idx].children.push(sub_idx);
            }
        }

        // Tight budget (max_visited=50) where naive FIFO BFS would be 100% starved by the 130 tab nodes!
        let mut q = DualLaneBfsQueue::new(50, 40);
        q.push(0usize, 0, false);
        let mut found: Vec<&'static str> = Vec::new();
        while let Some((idx, depth, in_doc)) = q.pop_next() {
            if depth >= 16 {
                continue;
            }
            for &ch in &nodes[idx].children {
                if q.budget_exhausted() {
                    break;
                }
                let child_in_doc = in_doc || nodes[ch].is_doc;
                q.record_visit(child_in_doc);
                if nodes[ch].interactive {
                    q.record_collect(child_in_doc);
                    found.push(nodes[ch].id);
                }
                q.push(ch, depth + 1, child_in_doc);
            }
        }

        assert!(
            found.contains(&"Search mail"),
            "Gmail 'Search mail' must not be starved by 10 browser tabs; found={found:?}"
        );
        assert!(
            found.contains(&"Compose"),
            "Gmail 'Compose' must not be starved by 10 browser tabs; found={found:?}"
        );
        assert!(
            found.contains(&"TabItem"),
            "Browser tabs should still be captured alongside Document controls; found={found:?}"
        );

        // Non-browser app (no Document nodes): chrome lane uses 100% of budget cleanly.
        let mut native_q = DualLaneBfsQueue::new(20, 20);
        native_q.push(0usize, 0, false);
        for i in 1..=10 {
            native_q.push(i, 1, false);
        }
        let mut popped = 0usize;
        while let Some((_, _, in_doc)) = native_q.pop_next() {
            assert!(!in_doc);
            native_q.record_visit(false);
            popped += 1;
        }
        assert_eq!(popped, 11);
    }

    #[cfg(windows)]
    #[test]
    fn live_windows_capture_uia_and_som_smoke_test() {
        let backend = WindowsVisionBackend::new();

        // 1. Live monitor geometry + DPI awareness check.
        let disp = backend.primary_display().expect("primary_display failed");
        assert!(disp.width >= 640 && disp.height >= 480);
        assert!(disp.scale_factor >= 0.5 && disp.scale_factor <= 4.0);

        // 2. Live WGC screen frame capture (cold + warm) — verify non-empty & real pixels.
        let t0 = std::time::Instant::now();
        let frame = backend
            .capture_screen_frame()
            .expect("live capture_screen_frame (cold) failed");
        let cold_cap_ms = t0.elapsed().as_millis();
        assert_eq!(frame.width as i32, disp.width);
        assert_eq!(frame.height as i32, disp.height);
        assert_eq!(frame.rgba.len(), (frame.width * frame.height * 4) as usize);

        let non_black = frame
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .step_by(64)
            .any(|px| px[0] > 0 || px[1] > 0 || px[2] > 0);
        assert!(
            non_black,
            "captured frame was completely black (backend={:?})",
            frame.backend
        );

        let t1 = std::time::Instant::now();
        let warm_frame = backend
            .capture_screen_frame()
            .expect("live capture_screen_frame (warm) failed");
        let warm_cap_ms = t1.elapsed().as_millis();
        assert_eq!(warm_frame.width, frame.width);
        assert_eq!(warm_frame.height, frame.height);

        // 2b. Verify GDI BitBlt fallback also produces valid non-black pixels on Windows 11.
        let gdi_frame = capture::capture_gdi_primary().expect("GDI fallback capture failed");
        assert_eq!(gdi_frame.backend, CaptureMethod::GdiFallback);
        assert_eq!(gdi_frame.width, frame.width);
        assert_eq!(gdi_frame.height, frame.height);
        assert!(gdi_frame
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .step_by(64)
            .any(|px| px[0] > 0 || px[1] > 0 || px[2] > 0));

        // 3. Hard 140ms-bounded foreground UIA extraction.
        let ui_t0 = std::time::Instant::now();
        let ui = backend
            .extract_ui_elements()
            .expect("live extract_ui_elements failed");
        let ui_wall_ms = ui_t0.elapsed().as_millis();
        assert!(
            ui_wall_ms <= 260,
            "UIA extraction exceeded bounded wall-clock guard: {ui_wall_ms}ms"
        );

        // 4. Fast text-only snapshot (no image payload).
        let text_snap = backend
            .capture_snapshot(false)
            .expect("capture_snapshot(false) failed");
        assert!(text_snap.image_base64.is_none());
        assert!(text_snap.image_mime.is_none());
        assert!(text_snap.image_width.is_none());
        assert!(text_snap.image_height.is_none());

        // 5. Full VisionBackend::capture_snapshot with SoM JPEG encoding.
        let snap = backend
            .capture_snapshot(true)
            .expect("capture_snapshot(true) failed");
        assert_eq!(snap.width, frame.width);
        assert_eq!(snap.height, frame.height);
        assert_eq!(snap.image_mime.as_deref(), Some("image/jpeg"));
        let img_w = snap.image_width.expect("missing image_width");
        let img_h = snap.image_height.expect("missing image_height");
        assert!(img_w > 0 && img_w <= backend.config().max_image_width);
        assert!(img_h > 0 && img_h <= frame.height);
        let b64 = snap.image_base64.as_ref().expect("missing SoM JPEG base64");
        assert!(b64.len() > 1000, "unexpectedly tiny JPEG base64: {}", b64.len());

        // If any UI elements were discovered on the live foreground window, verify SoM lookup matches.
        if let Some(first) = snap.elements.first() {
            assert_eq!(first.som_id, 1);
            assert_eq!(backend.lookup_som_center(1), Some(first.rect.center()));
            assert_eq!(
                backend.lookup_som_element(1).map(|e| e.name),
                Some(first.name.clone())
            );
        }

        eprintln!(
            "[smoke] fg={:?} elev={} display={}x{}@{:.2}x backend={:?} cold_cap={}ms warm_cap={}ms uia={}ms (nodes={}, truncated={}) som_b64={}B",
            ui.foreground_title,
            ui.foreground_elevated,
            disp.width,
            disp.height,
            disp.scale_factor,
            frame.backend,
            cold_cap_ms,
            warm_cap_ms,
            ui_wall_ms,
            ui.elements.len(),
            ui.truncated,
            b64.len()
        );
    }
}

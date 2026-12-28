//! Hard-bounded (default 80ms) Windows UI Automation interactive control extractor.
//!
//! Design safeguards so heavy apps (Chrome, Electron, VS Code, Excel) NEVER freeze:
//! 1. Uses single-shot `FindAllBuildCache(TreeScope_Descendants, interactive_and_onscreen, cache_req)`
//!    so Chromium/Electron's deep `Pane`/`Group` wrapper trees are filtered in-provider in one COM
//!    call with all 6 properties pre-cached (eliminating node-by-node cross-process COM round-trips).
//! 2. Caps scanned matches (`max_nodes_visited`) and returned interactive SoM elements (`max_elements`).
//! 3. Enforces BOTH a cooperative inner deadline AND an outer hard `recv_timeout(timeout_ms)` fuse
//!    with `detach_stuck_worker()` so giant Excel/DOM apps can NEVER block >80ms.

use crate::display::foreground_window_meta;
use crate::VisionError;
use skydive_protocol::{ScreenRect, UiElementNode};
use std::time::Instant;

/// Tuning limits for UI Automation foreground tree extraction.
#[derive(Debug, Clone)]
pub struct UiaExtractionConfig {
    /// Hard wall-clock timeout in milliseconds (default: 80ms).
    pub timeout_ms: u64,
    /// Maximum BFS tree depth from foreground window root (default: 10).
    pub max_depth: usize,
    /// Maximum total UIA nodes visited before cutting off (default: 600).
    pub max_nodes_visited: usize,
    /// Maximum interactive elements returned with SoM IDs (default: 80).
    pub max_elements: usize,
    /// Maximum siblings scanned under any single container (prevents 10k-row list starvation).
    pub max_children_per_node: usize,
}

impl Default for UiaExtractionConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 80,
            max_depth: 10,
            max_nodes_visited: 600,
            max_elements: 80,
            max_children_per_node: 60,
        }
    }
}

/// Output of a foreground UI Automation scan.
#[derive(Debug, Clone)]
pub struct UiTreeSnapshot {
    pub foreground_title: String,
    pub foreground_elevated: bool,
    pub elements: Vec<UiElementNode>,
    pub elapsed_ms: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct RawUiCandidate {
    pub name: String,
    pub role: String,
    pub rect: ScreenRect,
    pub enabled: bool,
    pub focused: bool,
    pub offscreen: bool,
    pub allow_empty_name: bool,
}

/// Pure-Rust pruning, deduplication, natural reading-order sorting, and 1-based `som_id` assignment.
pub(crate) fn finalize_ui_elements(
    candidates: Vec<RawUiCandidate>,
    clip_bounds: Option<ScreenRect>,
    max_elements: usize,
) -> Vec<UiElementNode> {
    let mut kept: Vec<RawUiCandidate> = Vec::with_capacity(candidates.len().min(max_elements));

    for mut cand in candidates {
        if cand.offscreen {
            continue;
        }
        if cand.rect.width < 4 || cand.rect.height < 4 {
            continue;
        }

        // Clip/filter against screen or foreground window bounds if known.
        if let Some(bounds) = clip_bounds {
            let x1 = cand.rect.x.max(bounds.x);
            let y1 = cand.rect.y.max(bounds.y);
            let x2 = (cand.rect.x + cand.rect.width).min(bounds.x + bounds.width);
            let y2 = (cand.rect.y + cand.rect.height).min(bounds.y + bounds.height);
            if x2 - x1 < 4 || y2 - y1 < 4 {
                continue;
            }
            // Skip giant backdrop wrappers covering >92% of the entire window (except Edit/Document canvases).
            let area = (cand.rect.width as i64) * (cand.rect.height as i64);
            let bound_area = (bounds.width.max(1) as i64) * (bounds.height.max(1) as i64);
            if cand.role != "Edit" && cand.role != "Document" && area * 100 > bound_area * 92 {
                continue;
            }
        }

        cand.name = normalize_label(&cand.name);
        if cand.name.is_empty() && !cand.allow_empty_name {
            continue;
        }

        // Deduplicate near-identical bounding boxes (tolerance 4px), preferring named entries
        // and specific interactive roles over generic `Pane`/`Custom` wrappers.
        let mut duplicate = false;
        for existing in &mut kept {
            if rects_nearly_equal(&existing.rect, &cand.rect, 4) {
                duplicate = true;
                let existing_generic = matches!(existing.role.as_str(), "Pane" | "Custom");
                let cand_generic = matches!(cand.role.as_str(), "Pane" | "Custom");
                if (existing.name.is_empty() && !cand.name.is_empty())
                    || (existing_generic && !cand_generic && !cand.name.is_empty())
                {
                    *existing = cand.clone();
                }
                break;
            }
        }
        if !duplicate {
            kept.push(cand);
        }
    }

    // Natural top-to-bottom (16px row band) then left-to-right reading order.
    kept.sort_by(|a, b| {
        let band_a = a.rect.y / 16;
        let band_b = b.rect.y / 16;
        band_a
            .cmp(&band_b)
            .then_with(|| a.rect.x.cmp(&b.rect.x))
            .then_with(|| a.rect.y.cmp(&b.rect.y))
    });

    kept.truncate(max_elements);

    kept.into_iter()
        .enumerate()
        .map(|(idx, c)| UiElementNode {
            som_id: (idx as u32) + 1,
            name: c.name,
            role: c.role,
            rect: c.rect,
            enabled: c.enabled,
            focused: c.focused,
        })
        .collect()
}

fn normalize_label(raw: &str) -> String {
    let trimmed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.chars().count() <= 80 {
        trimmed
    } else {
        let mut out: String = trimmed.chars().take(77).collect();
        out.push_str("...");
        out
    }
}

fn rects_nearly_equal(a: &ScreenRect, b: &ScreenRect, tol: i32) -> bool {
    (a.x - b.x).abs() <= tol
        && (a.y - b.y).abs() <= tol
        && (a.width - b.width).abs() <= tol
        && (a.height - b.height).abs() <= tol
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::display::{ensure_dpi_aware, primary_display_info};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex, OnceLock};
    use std::time::Duration;
    use tracing::{debug, warn};
    use windows::core::{Interface, VARIANT};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        AutomationElementMode_None, CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2,
        IUIAutomationCacheRequest, IUIAutomationCondition, IUIAutomationElement,
        TreeScope_Descendants, TreeScope_Element, UIA_BoundingRectanglePropertyId,
        UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId,
        UIA_ControlTypePropertyId, UIA_CustomControlTypeId, UIA_DataItemControlTypeId,
        UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_HasKeyboardFocusPropertyId,
        UIA_HyperlinkControlTypeId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
        UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId,
        UIA_PaneControlTypeId, UIA_RadioButtonControlTypeId, UIA_SliderControlTypeId,
        UIA_SplitButtonControlTypeId, UIA_TabItemControlTypeId, UIA_TreeItemControlTypeId,
        UIA_CONTROLTYPE_ID,
    };

    const INTERACTIVE_CONTROL_TYPES: &[UIA_CONTROLTYPE_ID] = &[
        UIA_ButtonControlTypeId,
        UIA_SplitButtonControlTypeId,
        UIA_EditControlTypeId,
        UIA_DocumentControlTypeId,
        UIA_HyperlinkControlTypeId,
        UIA_MenuItemControlTypeId,
        UIA_TabItemControlTypeId,
        UIA_CheckBoxControlTypeId,
        UIA_RadioButtonControlTypeId,
        UIA_ComboBoxControlTypeId,
        UIA_SliderControlTypeId,
        UIA_ListItemControlTypeId,
        UIA_TreeItemControlTypeId,
        UIA_DataItemControlTypeId,
    ];

    const NAMED_CONTAINER_CONTROL_TYPES: &[UIA_CONTROLTYPE_ID] = &[
        UIA_PaneControlTypeId,
        UIA_CustomControlTypeId,
    ];

    /// Limit stuck orphan threads if an external Win32 app permanently deadlocks UIA COM.
    static INFLIGHT_UIA_WORKERS: AtomicUsize = AtomicUsize::new(0);
    const MAX_INFLIGHT_UIA_WORKERS: usize = 4;

    /// Serialize `CUIAutomation8` COM creation and teardown so concurrent threads never trigger
    /// `UIAutomationCore.dll` `E_FAIL (0x80004005)` global manager races.
    static UIA_COM_LIFECYCLE: Mutex<()> = Mutex::new(());

    /// Process-shared warm UIA worker channel (with `detach_stuck_worker()` fuse on timeout).
    static SHARED_UIA_TX: OnceLock<Mutex<Option<mpsc::Sender<UiaJob>>>> = OnceLock::new();

    struct UiaJob {
        hwnd_raw: isize,
        config: UiaExtractionConfig,
        cancel: Arc<AtomicBool>,
        partial: Arc<Mutex<Vec<RawUiCandidate>>>,
        done: mpsc::SyncSender<bool>, // true = truncated
    }

    /// Persistent MTA UIA worker handle backed by a single process-wide warm COM worker
    /// (preventing `CUIAutomation8` concurrent init/teardown races while preserving the hard
    /// 80ms outer timeout + stuck-worker detach fuse).
    pub struct NativeUiaWorker;

    impl Default for NativeUiaWorker {
        fn default() -> Self {
            Self::new()
        }
    }

    impl NativeUiaWorker {
        pub fn new() -> Self {
            let worker = Self;
            // Pre-warm COM + CUIAutomation8 + condition objects in background so the first
            // 80ms extraction budget is spent purely on UIA querying, never on DLL startup.
            let _ = worker.ensure_sender();
            worker
        }

        fn shared_slot() -> &'static Mutex<Option<mpsc::Sender<UiaJob>>> {
            SHARED_UIA_TX.get_or_init(|| Mutex::new(None))
        }

        fn ensure_sender(&self) -> Option<mpsc::Sender<UiaJob>> {
            let mut guard = Self::shared_slot().lock().unwrap();
            if let Some(tx) = guard.as_ref() {
                return Some(tx.clone());
            }
            if INFLIGHT_UIA_WORKERS.load(Ordering::SeqCst) >= MAX_INFLIGHT_UIA_WORKERS {
                return None;
            }
            let (tx, rx) = mpsc::channel::<UiaJob>();
            let spawned = std::thread::Builder::new()
                .name("skydive-vision-uia".into())
                .spawn(move || uia_worker_thread(rx))
                .is_ok();
            if spawned {
                INFLIGHT_UIA_WORKERS.fetch_add(1, Ordering::SeqCst);
                *guard = Some(tx.clone());
                Some(tx)
            } else {
                None
            }
        }

        fn detach_stuck_worker(&self) {
            if let Ok(mut guard) = Self::shared_slot().lock() {
                *guard = None;
            }
        }

        pub fn extract(&self, config: &UiaExtractionConfig) -> Result<UiTreeSnapshot, VisionError> {
            ensure_dpi_aware();
            let started = Instant::now();
            let fg = foreground_window_meta();

            if fg.hwnd_raw == 0 {
                return Ok(UiTreeSnapshot {
                    foreground_title: fg.title,
                    foreground_elevated: fg.elevated,
                    elements: Vec::new(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    truncated: false,
                });
            }

            let clip_bounds = fg.rect.or_else(|| {
                primary_display_info().ok().map(|d| ScreenRect {
                    x: d.virtual_x,
                    y: d.virtual_y,
                    width: d.virtual_width,
                    height: d.virtual_height,
                })
            });

            let Some(tx) = self.ensure_sender() else {
                return Ok(UiTreeSnapshot {
                    foreground_title: fg.title,
                    foreground_elevated: fg.elevated,
                    elements: Vec::new(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    truncated: true,
                });
            };

            let cancel = Arc::new(AtomicBool::new(false));
            let partial = Arc::new(Mutex::new(Vec::<RawUiCandidate>::new()));
            let (done_tx, done_rx) = mpsc::sync_channel::<bool>(1);

            let job = UiaJob {
                hwnd_raw: fg.hwnd_raw,
                config: config.clone(),
                cancel: Arc::clone(&cancel),
                partial: Arc::clone(&partial),
                done: done_tx,
            };

            if tx.send(job).is_err() {
                self.detach_stuck_worker();
                return Ok(UiTreeSnapshot {
                    foreground_title: fg.title,
                    foreground_elevated: fg.elevated,
                    elements: Vec::new(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    truncated: true,
                });
            }

            // Hard wall-clock timeout guarantee (e.g. 80ms).
            let hard_budget = Duration::from_millis(config.timeout_ms.max(10));
            let truncated = match done_rx.recv_timeout(hard_budget) {
                Ok(t) => t,
                Err(_) => {
                    cancel.store(true, Ordering::SeqCst);
                    // Detach so subsequent calls don't queue behind a hung target app COM call.
                    self.detach_stuck_worker();
                    true
                }
            };

            let raw = partial.lock().map(|v| v.clone()).unwrap_or_default();
            let elements = finalize_ui_elements(raw, clip_bounds, config.max_elements);
            let elapsed_ms = started.elapsed().as_millis() as u64;
            debug!(
                fg_title = %fg.title,
                count = elements.len(),
                elapsed_ms,
                truncated,
                "UIA foreground extraction completed"
            );

            Ok(UiTreeSnapshot {
                foreground_title: fg.title,
                foreground_elevated: fg.elevated,
                elements,
                elapsed_ms,
                truncated,
            })
        }
    }

    fn uia_worker_thread(rx: mpsc::Receiver<UiaJob>) {
        ensure_dpi_aware();
        let com_inited = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };

        let setup = {
            let _lifecycle_guard = UIA_COM_LIFECYCLE.lock().unwrap();
            create_uia_instance().and_then(|uia| {
                let cache_req = build_cache_request(&uia)?;
                let core_cond = build_types_onscreen_condition(&uia, INTERACTIVE_CONTROL_TYPES)?;
                let extra_cond =
                    build_types_onscreen_condition(&uia, NAMED_CONTAINER_CONTROL_TYPES);
                Some((uia, cache_req, core_cond, extra_cond))
            })
        };

        if let Some((uia, cache_req, core_cond, extra_cond)) = setup {
            while let Ok(job) = rx.recv() {
                let truncated = extract_via_findall(
                    &uia,
                    &core_cond,
                    extra_cond.as_ref(),
                    &cache_req,
                    &job,
                );
                let _ = job.done.send(truncated);
            }
            // Drop all COM interfaces while COM is still initialized and under lifecycle lock.
            let _lifecycle_guard = UIA_COM_LIFECYCLE.lock().unwrap();
            drop(extra_cond);
            drop(core_cond);
            drop(cache_req);
            drop(uia);
        } else {
            warn!("UIA COM worker failed to initialize CUIAutomation8/CacheRequest");
            while let Ok(job) = rx.recv() {
                let _ = job.done.send(false);
            }
        }

        if com_inited {
            let _lifecycle_guard = UIA_COM_LIFECYCLE.lock().unwrap();
            unsafe { CoUninitialize() };
        }
        INFLIGHT_UIA_WORKERS.fetch_sub(1, Ordering::SeqCst);
    }

    fn create_uia_instance() -> Option<IUIAutomation> {
        unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
                .ok()?;
            // Bound OS-level COM provider timeouts so even a deadlocked external window
            // cannot hold a detached worker thread for the default 20s timeout.
            if let Ok(uia2) = uia.cast::<IUIAutomation2>() {
                let _ = uia2.SetConnectionTimeout(100);
                let _ = uia2.SetTransactionTimeout(150);
            }
            Some(uia)
        }
    }

    fn build_cache_request(uia: &IUIAutomation) -> Option<IUIAutomationCacheRequest> {
        unsafe {
            let req = uia.CreateCacheRequest().ok()?;
            let _ = req.SetTreeScope(TreeScope_Element);
            // AutomationElementMode_None returns pure local cached snapshots with zero
            // remote COM proxy overhead across 100+ matched Chromium/Electron nodes.
            let _ = req.SetAutomationElementMode(AutomationElementMode_None);
            let _ = req.AddProperty(UIA_ControlTypePropertyId);
            let _ = req.AddProperty(UIA_NamePropertyId);
            let _ = req.AddProperty(UIA_BoundingRectanglePropertyId);
            let _ = req.AddProperty(UIA_IsEnabledPropertyId);
            let _ = req.AddProperty(UIA_HasKeyboardFocusPropertyId);
            if let Ok(cond) = uia.ControlViewCondition() {
                let _ = req.SetTreeFilter(&cond);
            }
            Some(req)
        }
    }

    fn build_types_onscreen_condition(
        uia: &IUIAutomation,
        control_types: &[UIA_CONTROLTYPE_ID],
    ) -> Option<IUIAutomationCondition> {
        unsafe {
            let mut props: Vec<Option<IUIAutomationCondition>> =
                Vec::with_capacity(control_types.len());
            for &ct in control_types {
                let prop = uia
                    .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(ct.0))
                    .ok()?;
                props.push(Some(prop));
            }
            let types_or = uia.CreateOrConditionFromNativeArray(&props).ok()?;
            let onscreen = uia
                .CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))
                .ok()?;
            uia.CreateAndCondition(&types_or, &onscreen).ok()
        }
    }

    #[allow(non_upper_case_globals)]
    fn interactive_role(ctrl_type: UIA_CONTROLTYPE_ID) -> Option<(&'static str, bool)> {
        // Returns (role_label, allow_empty_name)
        match ctrl_type {
            UIA_ButtonControlTypeId => Some(("Button", false)),
            UIA_SplitButtonControlTypeId => Some(("SplitButton", false)),
            UIA_EditControlTypeId => Some(("Edit", true)),
            UIA_DocumentControlTypeId => Some(("Document", true)),
            UIA_HyperlinkControlTypeId => Some(("Hyperlink", false)),
            UIA_MenuItemControlTypeId => Some(("MenuItem", false)),
            UIA_TabItemControlTypeId => Some(("TabItem", false)),
            UIA_CheckBoxControlTypeId => Some(("CheckBox", false)),
            UIA_RadioButtonControlTypeId => Some(("RadioButton", false)),
            UIA_ComboBoxControlTypeId => Some(("ComboBox", true)),
            UIA_SliderControlTypeId => Some(("Slider", true)),
            UIA_ListItemControlTypeId => Some(("ListItem", false)),
            UIA_TreeItemControlTypeId => Some(("TreeItem", false)),
            UIA_DataItemControlTypeId => Some(("DataItem", false)),
            UIA_PaneControlTypeId => Some(("Pane", false)),
            UIA_CustomControlTypeId => Some(("Custom", false)),
            _ => None,
        }
    }

    fn collect_from_findall(
        root: &IUIAutomationElement,
        cond: &IUIAutomationCondition,
        cache_req: &IUIAutomationCacheRequest,
        job: &UiaJob,
        soft_deadline: Instant,
        collected: &mut usize,
    ) -> bool {
        let scan_cap = job.config.max_nodes_visited.max(job.config.max_elements * 2);
        let collect_cap = job.config.max_elements.saturating_mul(2).max(80);
        if job.cancel.load(Ordering::Relaxed)
            || Instant::now() >= soft_deadline
            || *collected >= collect_cap
        {
            return true;
        }

        let arr = match unsafe { root.FindAllBuildCache(TreeScope_Descendants, cond, cache_req) } {
            Ok(a) => a,
            Err(e) => {
                warn!("FindAllBuildCache failed: {e}");
                return false;
            }
        };

        let total = unsafe { arr.Length().unwrap_or(0) }.max(0) as usize;
        let mut truncated = total > scan_cap;
        let limit = total.min(scan_cap);

        let mut batch = Vec::with_capacity(limit.min(64));

        for i in 0..limit {
            if job.cancel.load(Ordering::Relaxed) || Instant::now() >= soft_deadline {
                truncated = true;
                break;
            }
            if *collected >= collect_cap {
                truncated = true;
                break;
            }
            let Ok(elem) = (unsafe { arr.GetElement(i as i32) }) else {
                continue;
            };
            if let Some(cand) = read_cached_candidate(&elem) {
                batch.push(cand);
                *collected += 1;
                if batch.len() >= 16 {
                    if let Ok(mut guard) = job.partial.lock() {
                        guard.append(&mut batch);
                    }
                }
            }
        }

        if !batch.is_empty() {
            if let Ok(mut guard) = job.partial.lock() {
                guard.append(&mut batch);
            }
        }

        truncated
    }

    fn extract_via_findall(
        uia: &IUIAutomation,
        core_cond: &IUIAutomationCondition,
        extra_cond: Option<&IUIAutomationCondition>,
        cache_req: &IUIAutomationCacheRequest,
        job: &UiaJob,
    ) -> bool {
        let soft_ms = job.config.timeout_ms.saturating_sub(6).max(8);
        let soft_deadline = Instant::now() + Duration::from_millis(soft_ms);

        let hwnd = HWND(job.hwnd_raw as *mut core::ffi::c_void);
        let root: IUIAutomationElement = match unsafe { uia.ElementFromHandle(hwnd) } {
            Ok(el) => el,
            Err(e) => {
                warn!("ElementFromHandle failed: {e}");
                return false;
            }
        };

        if job.cancel.load(Ordering::Relaxed) || Instant::now() >= soft_deadline {
            return true;
        }

        let collect_cap = job.config.max_elements.saturating_mul(2).max(80);
        let mut collected = 0usize;

        // Pass 1: Core interactive controls (including Document canvases) always take priority
        // so unnamed wrapper Panes in Chromium/Electron can never starve real buttons/inputs.
        let mut truncated = collect_from_findall(
            &root,
            core_cond,
            cache_req,
            job,
            soft_deadline,
            &mut collected,
        );

        // Pass 2: Named Pane/Custom controls (Paint canvas, custom media player controls) if
        // sufficient time budget and element capacity remain within the hard 80ms fuse.
        if let Some(extra) = extra_cond {
            let enough_time = soft_deadline
                .checked_duration_since(Instant::now())
                .map(|rem| rem >= Duration::from_millis(12))
                .unwrap_or(false);
            if enough_time && collected < collect_cap && !job.cancel.load(Ordering::Relaxed) {
                let extra_truncated = collect_from_findall(
                    &root,
                    extra,
                    cache_req,
                    job,
                    soft_deadline,
                    &mut collected,
                );
                truncated |= extra_truncated;
            }
        }

        truncated
    }

    fn read_cached_candidate(elem: &IUIAutomationElement) -> Option<RawUiCandidate> {
        unsafe {
            let ctrl_type = elem.CachedControlType().ok()?;
            let (role, allow_empty_name) = interactive_role(ctrl_type)?;

            let rc = elem.CachedBoundingRectangle().ok()?;
            let width = rc.right - rc.left;
            let height = rc.bottom - rc.top;
            if width < 4 || height < 4 {
                return None;
            }

            let name = elem
                .CachedName()
                .map(|b| b.to_string())
                .unwrap_or_default();
            if name.trim().is_empty() && !allow_empty_name {
                return None;
            }

            let enabled = elem.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
            let focused = elem
                .CachedHasKeyboardFocus()
                .map(|b| b.as_bool())
                .unwrap_or(false);

            Some(RawUiCandidate {
                name,
                role: role.to_string(),
                rect: ScreenRect {
                    x: rc.left,
                    y: rc.top,
                    width,
                    height,
                },
                enabled,
                focused,
                offscreen: false,
                allow_empty_name,
            })
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub struct NativeUiaWorker;

    impl Default for NativeUiaWorker {
        fn default() -> Self {
            Self::new()
        }
    }

    impl NativeUiaWorker {
        pub fn new() -> Self {
            Self
        }

        pub fn extract(&self, _config: &UiaExtractionConfig) -> Result<UiTreeSnapshot, VisionError> {
            let fg = foreground_window_meta();
            Ok(UiTreeSnapshot {
                foreground_title: fg.title,
                foreground_elevated: fg.elevated,
                elements: Vec::new(),
                elapsed_ms: 0,
                truncated: false,
            })
        }
    }
}

pub use imp::NativeUiaWorker;

//! Dedicated Win32 low-level mouse + keyboard hook (`WH_MOUSE_LL` & `WH_KEYBOARD_LL`).
//!
//! Why native `windows-rs` instead of `rdev`:
//! `rdev` does NOT expose `MSLLHOOKSTRUCT.flags` (`LLMHF_INJECTED`) or `dwExtraInfo`,
//! meaning any synthetic AI mouse movement immediately triggers its own emergency stop!
//! With native Win32 hooks we inspect both `LLMHF_INJECTED` and `SKYDIVE_MAGIC_TAG`,
//! achieving true 1ms hardware-only takeover detection with ZERO self-triggering.
//!
//! Push-to-Talk (v2.3):
//! - Completely removes Left Alt (`VK_LMENU = 0xA4`) and hardcoded `F2` (`VK_F2 = 0x71`).
//! - Defaults strictly to Right Alt (`PttHotkeySpec::right_alt()`, `VK_RMENU = 0xA5`).
//! - Supports dynamic live-rebindable `PttHotkeySpec` (single keyboard keys, modifier+key combos,
//!   and mouse side buttons `VK_XBUTTON1`/`VK_XBUTTON2`) with zero hook restart.
//! - Supports `recording_hotkey` mode so Settings can capture a new shortcut cleanly without firing PTT.

use crate::{make_stop_event, HookSignal, SafetyController, SKYDIVE_MAGIC_TAG};
use skydive_protocol::{HotkeyModifier, PttHotkeySpec, StopReason};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VK_CONTROL_CODE: u16 = 0x11;
const VK_MENU_CODE: u16 = 0x12;
const VK_PAUSE_CODE: u16 = 0x13;
const VK_LCONTROL_CODE: u16 = 0xA2;
const VK_RCONTROL_CODE: u16 = 0xA3;
const VK_LMENU_CODE: u16 = 0xA4;
const VK_RMENU_CODE: u16 = 0xA5;
const VK_XBUTTON1_CODE: u16 = 0x05;
const VK_XBUTTON2_CODE: u16 = 0x06;
const VK_NONAME_CODE: u16 = 0xFC;

/// Snapshot of physical modifier keys (`GetAsyncKeyState` across left/right pairs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PhysicalModifiers {
    lctrl: bool,
    rctrl: bool,
    lshift: bool,
    rshift: bool,
    lalt: bool,
    ralt: bool,
    lwin: bool,
    rwin: bool,
}

impl PhysicalModifiers {
    #[inline]
    fn ctrl(self) -> bool {
        self.lctrl || self.rctrl
    }

    #[inline]
    fn shift(self) -> bool {
        self.lshift || self.rshift
    }

    #[inline]
    fn alt(self) -> bool {
        self.lalt || self.ralt
    }

    #[inline]
    fn win(self) -> bool {
        self.lwin || self.rwin
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct PttEffect {
    emit_ptt: Option<bool>,
    swallow_key: bool,
    mask_alt_menu_async: bool,
    clean_alt_up_vk: Option<u16>,
}

/// Normalize generic `VK_MENU` (`0x12`) and `VK_CONTROL` (`0x11`) emitted by some laptop/USB/virtual
/// keyboard drivers into side-specific left/right virtual keys using `LLKHF_EXTENDED`.
/// Crucially, non-extended `VK_MENU` normalizes to `VK_LMENU` (`0xA4`) and NEVER triggers Right Alt!
fn normalize_key_vk(vk: u16, is_extended: bool) -> u16 {
    match vk {
        VK_MENU_CODE => {
            if is_extended {
                VK_RMENU_CODE
            } else {
                VK_LMENU_CODE
            }
        }
        VK_CONTROL_CODE => {
            if is_extended {
                VK_RCONTROL_CODE
            } else {
                VK_LCONTROL_CODE
            }
        }
        _ => vk,
    }
}

/// Whether pressing `spec` as a PTT binding should swallow the primary key/button event
/// so underlying apps do not execute side effects (Chrome Back/Forward, Explorer F2 rename,
/// IME toggle on Ctrl+Space, system menu on Alt+Space, CapsLock toggle, etc.).
///
/// Modifier-only primary keys (`VK_RMENU`, `VK_RCONTROL`) are NOT swallowed because swallowing
/// modifier events corrupts Windows' internal modifier state; Right Alt instead uses `VK_NONAME`
/// menu-bar suppression.
fn spec_should_swallow_primary(spec: &PttHotkeySpec) -> bool {
    if spec.is_mouse_side_button() {
        return true;
    }
    !matches!(spec.vk_code as u16, VK_RMENU_CODE | VK_RCONTROL_CODE)
}

/// Evaluate whether `mods` satisfies `spec.modifiers` when `spec.vk_code` goes down.
fn modifiers_match_for_press(spec: &PttHotkeySpec, mods: PhysicalModifiers) -> bool {
    if spec.modifiers.is_empty() {
        // Bare mouse side button: always activates (even while holding Shift/Ctrl in apps/games).
        if spec.is_mouse_side_button() {
            return true;
        }
        // Bare Right Alt: tolerate AltGr (which sets VK_LCONTROL alongside VK_RMENU);
        // reject unrelated modifiers (Left Alt, Right Ctrl, Shift, Win).
        if spec.vk_code == VK_RMENU_CODE as u32 {
            return !mods.lalt && !mods.rctrl && !mods.shift() && !mods.win();
        }
        // Bare Right Ctrl: only itself may be down, not Left Ctrl / Shift / Alt / Win.
        if spec.vk_code == VK_RCONTROL_CODE as u32 {
            return !mods.lctrl && !mods.shift() && !mods.alt() && !mods.win();
        }
        // Bare non-modifier keyboard key (F1..F24, CapsLock, Insert, Pause, etc.):
        // require NO modifier keys held so combos like Alt+F4 / Ctrl+F4 / Shift+Insert work natively!
        return !mods.ctrl() && !mods.shift() && !mods.alt() && !mods.win();
    }

    let req_ctrl = spec.modifiers.contains(&HotkeyModifier::Ctrl);
    let req_shift = spec.modifiers.contains(&HotkeyModifier::Shift);
    let req_alt = spec.modifiers.contains(&HotkeyModifier::Alt);
    let req_win = spec.modifiers.contains(&HotkeyModifier::Win);

    if req_ctrl && !mods.ctrl() {
        return false;
    }
    if req_shift && !mods.shift() {
        return false;
    }
    if req_alt && !mods.alt() {
        return false;
    }
    if req_win && !mods.win() {
        return false;
    }

    // Reject unrequested extra modifiers so e.g. `Ctrl+Shift+Space` does not hijack `Ctrl+Space`,
    // while tolerating AltGr (`lctrl` synthesized with `ralt`) and the primary key's own modifier class.
    let ctrl_ok = req_ctrl
        || !mods.ctrl()
        || (req_alt && mods.ralt && mods.lctrl && !mods.rctrl)
        || (spec.vk_code == VK_RCONTROL_CODE as u32 && mods.rctrl && !mods.lctrl);
    let shift_ok = req_shift || !mods.shift();
    let alt_ok = req_alt
        || !mods.alt()
        || (spec.vk_code == VK_RMENU_CODE as u32 && mods.ralt && !mods.lalt);
    let win_ok = req_win || !mods.win();

    ctrl_ok && shift_ok && alt_ok && win_ok
}

/// Pure, dynamic Push-to-Talk state machine driven by `PttHotkeySpec`.
///
/// - Zero hardcoded Left Alt (`0xA4`) or `F2` (`0x71`) logic.
/// - Defaults strictly to Right Alt (`PttHotkeySpec::right_alt()`, `0xA5`).
/// - Handles single keyboard keys, modifier+key combos, mouse side buttons (`0x05`/`0x06`),
///   selective `VK_NONAME` Alt menu-bar masking, live hotkey rebinding, and 25ms physical-key
///   reconciliation (both stuck-key self-healing and elevated-window backup activation).
#[derive(Debug)]
struct PttStateMachine {
    spec: PttHotkeySpec,
    active: bool,
    primary_down: bool,
    /// Set when the primary key went down without matching modifiers (or was already held across
    /// a live hotkey rebind / recording exit), suppressing activation until released.
    combo_suppressed: bool,
    alt_menu_masked: bool,
    /// True when the active PTT session was initiated by a swallowed low-level hook event
    /// (where Windows does not populate `GetAsyncKeyState(vk)`).
    active_was_swallowed: bool,
    /// Set if `GetAsyncKeyState(vk)` was observed `true` during a swallowed PTT hold.
    saw_phys_down_while_swallowed: bool,
}

impl Default for PttStateMachine {
    fn default() -> Self {
        Self::new(PttHotkeySpec::right_alt())
    }
}

impl PttStateMachine {
    fn new(spec: PttHotkeySpec) -> Self {
        Self {
            spec: spec.normalized(),
            active: false,
            primary_down: false,
            combo_suppressed: false,
            alt_menu_masked: false,
            active_was_swallowed: false,
            saw_phys_down_while_swallowed: false,
        }
    }

    fn is_active(&self) -> bool {
        self.active
    }

    fn is_alt_ptt_active(&self) -> bool {
        self.active && self.spec.involves_alt()
    }

    fn mark_alt_menu_masked(&mut self) {
        self.alt_menu_masked = true;
    }

    /// Update the active `PttHotkeySpec` live. If PTT was currently held, cleanly cancels it
    /// and returns `emit_ptt = Some(false)` so the app never gets stuck in Listening!
    fn set_spec(&mut self, new_spec: PttHotkeySpec, already_held: bool) -> PttEffect {
        let mut eff = PttEffect::default();
        if self.active {
            eff.emit_ptt = Some(false);
        }
        self.spec = new_spec.normalized();
        self.active = false;
        self.primary_down = already_held;
        self.combo_suppressed = already_held;
        self.alt_menu_masked = false;
        self.active_was_swallowed = false;
        self.saw_phys_down_while_swallowed = false;
        eff
    }

    /// Cleanly cancel any active PTT hold (e.g. when entering hotkey recording mode).
    fn cancel_active(&mut self) -> PttEffect {
        let mut eff = PttEffect::default();
        if self.active {
            eff.emit_ptt = Some(false);
        }
        self.active = false;
        self.primary_down = false;
        self.combo_suppressed = false;
        self.alt_menu_masked = false;
        self.active_was_swallowed = false;
        self.saw_phys_down_while_swallowed = false;
        eff
    }

    /// Suppress activation until the bound primary key is physically released (used when exiting
    /// hotkey recording mode while the user's finger is still lifting off the newly bound key).
    fn suppress_if_already_held(&mut self, already_held: bool) {
        if already_held && !self.active {
            self.primary_down = true;
            self.combo_suppressed = true;
        }
    }

    /// Handle a physical low-level keyboard or mouse side-button event for the bound `PttHotkeySpec`.
    fn on_trigger_event(
        &mut self,
        vk: u16,
        is_down: bool,
        is_up: bool,
        mods: PhysicalModifiers,
    ) -> PttEffect {
        let mut eff = PttEffect::default();

        if vk == VK_NONAME_CODE || vk as u32 != self.spec.vk_code {
            return eff;
        }

        let should_swallow = spec_should_swallow_primary(&self.spec);

        if is_down {
            if !self.primary_down {
                self.primary_down = true;
                if !self.active && modifiers_match_for_press(&self.spec, mods) {
                    self.combo_suppressed = false;
                    self.active = true;
                    self.alt_menu_masked = false;
                    self.active_was_swallowed = should_swallow;
                    self.saw_phys_down_while_swallowed = false;
                    eff.emit_ptt = Some(true);
                    eff.swallow_key = should_swallow;
                    if self.spec.involves_alt() {
                        eff.mask_alt_menu_async = true;
                    }
                } else {
                    self.combo_suppressed = true;
                }
            } else if self.active && should_swallow {
                // Swallow key auto-repeats while PTT is actively held.
                eff.swallow_key = true;
            }
        } else if is_up {
            let was_active = self.active;
            let was_masked = self.alt_menu_masked;
            let was_swallowed = self.active_was_swallowed;

            self.primary_down = false;
            self.combo_suppressed = false;
            self.active = false;
            self.alt_menu_masked = false;
            self.active_was_swallowed = false;
            self.saw_phys_down_while_swallowed = false;

            if was_active {
                eff.emit_ptt = Some(false);
                if was_swallowed {
                    eff.swallow_key = true;
                } else if self.spec.vk_code == VK_RMENU_CODE as u32 && !was_masked {
                    // Fallback when Right Alt was tapped/released faster than WM_APP_MASK_ALT_MENU:
                    // swallow the raw UP and inject VK_NONAME + Right Alt UP in strict order.
                    eff.swallow_key = true;
                    eff.clean_alt_up_vk = Some(VK_RMENU_CODE);
                }
            }
        }

        eff
    }

    /// Reconcile internal PTT state against physical key/button states (`GetAsyncKeyState`):
    /// 1. Instant stuck-key self-healing whenever Windows drops a `WM_KEYUP` / `WM_SYSKEYUP`.
    /// 2. Elevated / Admin-window backup activation when `WH_KEYBOARD_LL` / `WH_MOUSE_LL`
    ///    did not receive the press due to UIPI.
    fn reconcile_physical(&mut self, primary_phys: bool, mods: PhysicalModifiers) -> PttEffect {
        let mut eff = PttEffect::default();

        // Phase 1: Physical UP -> release/reset immediately so PTT can NEVER get stuck!
        if !primary_phys {
            if self.active || self.primary_down || self.combo_suppressed {
                let was_active = self.active;
                self.active = false;
                self.primary_down = false;
                self.combo_suppressed = false;
                self.alt_menu_masked = false;
                self.active_was_swallowed = false;
                self.saw_phys_down_while_swallowed = false;
                if was_active {
                    eff.emit_ptt = Some(false);
                }
            }
            return eff;
        }

        // Phase 2: Primary key/button is physically DOWN.
        if self.active || self.combo_suppressed {
            return eff;
        }

        if !self.primary_down {
            self.primary_down = true;
            if modifiers_match_for_press(&self.spec, mods) {
                self.active = true;
                self.alt_menu_masked = false;
                self.active_was_swallowed = false;
                self.saw_phys_down_while_swallowed = false;
                eff.emit_ptt = Some(true);
                if self.spec.involves_alt() {
                    eff.mask_alt_menu_async = true;
                }
            } else {
                self.combo_suppressed = true;
            }
        }

        eff
    }
}

/// Lock-free timestamp (`now_ms()`) of the most recent physical keyboard key press (excluding
/// the bound PTT trigger key) or mouse button click. Consumed by `skydive-voice` Hands-Free VAD
/// to arm a ~180ms acoustic anti-keystroke guard with zero locks and zero CPU overhead.
static LAST_PHYSICAL_INPUT_MS: AtomicU64 = AtomicU64::new(0);

/// Returns the timestamp (`skydive_protocol::now_ms()`) of the most recent physical non-PTT
/// keystroke or mouse click observed by the global 1ms hook (`0` if none yet).
pub fn last_physical_input_ms() -> u64 {
    LAST_PHYSICAL_INPUT_MS.load(Ordering::Relaxed)
}

#[inline]
#[cfg(windows)]
fn record_physical_input_activity() {
    LAST_PHYSICAL_INPUT_MS.store(skydive_protocol::now_ms(), Ordering::Relaxed);
}

/// Alias requested by v2.3 callers while remaining 100% compatible with [`HookGuard`].
pub type GlobalHookHandle = HookGuard;

/// Handle that keeps the dedicated Win32 low-level hook message pump alive and allows
/// live Push-to-Talk hotkey updates and recording-mode suppression with zero hook restart.
pub struct HookGuard {
    active_spec: Arc<Mutex<PttHotkeySpec>>,
    active_ptt_vk: Arc<AtomicU32>,
    recording_hotkey: Arc<AtomicBool>,
    #[cfg(windows)]
    thread_id: u32,
    #[cfg(windows)]
    join: Option<std::thread::JoinHandle<()>>,
}

impl HookGuard {
    /// Start the global Win32 low-level mouse + keyboard hooks using the default Push-to-Talk
    /// hotkey (`PttHotkeySpec::right_alt()`, Right Alt `0xA5` ONLY).
    pub fn start(
        controller: SafetyController,
        sender: Sender<HookSignal>,
    ) -> Result<Self, String> {
        Self::start_with_hotkey(controller, sender, PttHotkeySpec::right_alt())
    }

    /// Start the global Win32 low-level mouse + keyboard hooks with a custom validated hotkey.
    pub fn start_with_hotkey(
        controller: SafetyController,
        sender: Sender<HookSignal>,
        spec: PttHotkeySpec,
    ) -> Result<Self, String> {
        spawn_emergency_hook_with_hotkey(controller, sender, spec)
    }

    /// Validate, normalize, and apply a new Push-to-Talk hotkey live with ZERO hook restart.
    /// If PTT was currently held, cleanly cancels it and emits `HookSignal::PushToTalkChanged(false)`.
    pub fn update_ptt_hotkey(&self, spec: PttHotkeySpec) -> Result<PttHotkeySpec, String> {
        spec.validate()?;
        let normalized = spec.normalized();

        {
            let mut guard = self.active_spec.lock().unwrap_or_else(|e| e.into_inner());
            *guard = normalized.clone();
        }
        self.active_ptt_vk
            .store(normalized.vk_code, Ordering::SeqCst);

        imp::sync_live_hotkey(&normalized);
        Ok(normalized)
    }

    /// Return the currently active normalized Push-to-Talk hotkey binding.
    pub fn current_ptt_hotkey(&self) -> PttHotkeySpec {
        self.active_spec
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Enable or disable Settings hotkey-recording mode. While `true`, all PTT triggers and
    /// mouse side-button swallowing are paused (and any active PTT hold is cleanly released).
    pub fn set_recording_hotkey(&self, recording: bool) {
        self.recording_hotkey.store(recording, Ordering::SeqCst);
        let current_vk = self.active_ptt_vk.load(Ordering::SeqCst);
        imp::sync_recording_mode(recording, current_vk);
    }

    /// Returns `true` when the hook is currently paused for Settings hotkey recording.
    pub fn is_recording_hotkey(&self) -> bool {
        self.recording_hotkey.load(Ordering::SeqCst)
    }
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
            if self.thread_id != 0 {
                unsafe {
                    let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_ESCAPE, VK_LCONTROL, VK_LMENU,
        VK_LSHIFT, VK_LWIN, VK_NONAME, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_Y,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetMessageW, KillTimer, PostThreadMessageW, SetTimer, SetWindowsHookExW,
        UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLMHF_INJECTED, LLMHF_LOWER_IL_INJECTED,
        MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_KEYDOWN, WM_KEYUP,
        WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_SYSKEYUP,
        WM_TIMER, WM_XBUTTONDOWN, WM_XBUTTONUP,
    };

    const LLKHF_EXTENDED_FLAG: u32 = 0x0000_0001;
    const LLKHF_LOWER_IL_INJECTED_FLAG: u32 = 0x0000_0002;
    const LLKHF_INJECTED_FLAG: u32 = 0x0000_0010;
    const LLKHF_ALTDOWN_FLAG: u32 = 0x0000_0020;
    const XBUTTON1_WORD: u16 = 0x0001;
    const XBUTTON2_WORD: u16 = 0x0002;

    const DOUBLE_ESC_WINDOW: Duration = Duration::from_millis(450);
    const USER_MOUSE_THRESHOLD_PX: f64 = 18.0;
    const RECONCILE_INTERVAL_MS: u32 = 25;
    /// Tiny grace window covering the multi-core race between `WH_KEYBOARD_LL` returning
    /// to win32k's raw input thread and `GetAsyncKeyState` reflecting the newly pressed key.
    const HOOK_KEYSTATE_SETTLE: Duration = Duration::from_millis(15);
    /// Swallowed auto-repeating keyboard keys do not populate Windows' async key state table;
    /// while held in normal windows, Windows auto-repeats `WM_KEYDOWN` within <= 1000ms.
    /// If repeats stop for 1250ms and `GetAsyncKeyState` is UP, self-heal any dropped `WM_KEYUP`.
    const SWALLOWED_KEY_STALE_TIMEOUT: Duration = Duration::from_millis(1250);
    /// Non-repeating swallowed inputs (mouse side buttons, `VK_PAUSE`) rely on `WM_XBUTTONUP` /
    /// `WM_KEYUP` unless `GetAsyncKeyState` tracks them; this generous cap prevents infinite lock
    /// if the up event is dropped across a UAC switch.
    const SWALLOWED_NONREPEAT_MAX_HOLD: Duration = Duration::from_secs(90);

    const WM_APP_MASK_ALT_MENU: u32 = WM_APP + 1;
    const WM_APP_CLEAN_ALT_UP: u32 = WM_APP + 2;

    /// Dedicated mouse-takeover state, completely isolated from keyboard/PTT synchronization
    /// so 1000Hz `WM_MOUSEMOVE` events NEVER contend with `keyboard_hook_proc`.
    struct MouseHookState {
        controller: SafetyController,
        sender: Sender<HookSignal>,
        last_phys_mouse: Option<(i32, i32, Instant)>,
        accumulated_dist: f64,
    }

    /// Dedicated keyboard/PTT/emergency-shortcut state accessed with guaranteed `.lock()`.
    struct KeyboardHookState {
        controller: SafetyController,
        sender: Sender<HookSignal>,
        hook_thread_id: u32,
        last_esc: Option<Instant>,
        ptt: PttStateMachine,
        recording_hotkey: Arc<AtomicBool>,
        last_primary_hook_down: Option<Instant>,
        pending_clean_alt_up: Option<u16>,
    }

    static MOUSE_HOOK_STATE: OnceLock<Mutex<MouseHookState>> = OnceLock::new();
    static KEYBOARD_HOOK_STATE: OnceLock<Mutex<KeyboardHookState>> = OnceLock::new();
    /// Lock-free atomic mirrors for `mouse_hook_proc` so `WM_XBUTTONDOWN`/`WM_XBUTTONUP`
    /// pay zero lock contention when a mouse side button is NOT the bound PTT key.
    static LIVE_ACTIVE_PTT_VK: AtomicU32 = AtomicU32::new(VK_RMENU_CODE as u32);
    static LIVE_RECORDING_HOTKEY: AtomicBool = AtomicBool::new(false);
    static LIVE_PTT_ENGAGED: AtomicBool = AtomicBool::new(false);

    #[inline]
    fn sync_ptt_engaged_flag(ptt: &PttStateMachine) {
        LIVE_PTT_ENGAGED.store(
            ptt.active || ptt.primary_down || ptt.combo_suppressed,
            Ordering::Release,
        );
    }

    #[inline]
    unsafe fn is_vk_down(vk: i32) -> bool {
        (GetAsyncKeyState(vk) as u16 & 0x8000) != 0
    }

    #[inline]
    unsafe fn read_physical_modifiers() -> PhysicalModifiers {
        PhysicalModifiers {
            lctrl: is_vk_down(VK_LCONTROL.0 as i32),
            rctrl: is_vk_down(VK_RCONTROL.0 as i32),
            lshift: is_vk_down(VK_LSHIFT.0 as i32),
            rshift: is_vk_down(VK_RSHIFT.0 as i32),
            lalt: is_vk_down(VK_LMENU.0 as i32),
            ralt: is_vk_down(VK_RMENU.0 as i32),
            lwin: is_vk_down(VK_LWIN.0 as i32),
            rwin: is_vk_down(VK_RWIN.0 as i32),
        }
    }

    pub(super) fn sync_live_hotkey(spec: &PttHotkeySpec) {
        LIVE_ACTIVE_PTT_VK.store(spec.vk_code, Ordering::SeqCst);
        let already_held = unsafe { is_vk_down(spec.vk_code as i32) };
        if let Some(lock) = KEYBOARD_HOOK_STATE.get() {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            let eff = st.ptt.set_spec(spec.clone(), already_held);
            sync_ptt_engaged_flag(&st.ptt);
            st.last_primary_hook_down = None;
            st.pending_clean_alt_up = None;
            if let Some(active) = eff.emit_ptt {
                let _ = st.sender.send(HookSignal::PushToTalkChanged(active));
            }
        }
    }

    pub(super) fn sync_recording_mode(recording: bool, current_vk: u32) {
        LIVE_RECORDING_HOTKEY.store(recording, Ordering::SeqCst);
        if let Some(lock) = KEYBOARD_HOOK_STATE.get() {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            if recording {
                let eff = st.ptt.cancel_active();
                sync_ptt_engaged_flag(&st.ptt);
                st.last_primary_hook_down = None;
                st.pending_clean_alt_up = None;
                if let Some(active) = eff.emit_ptt {
                    let _ = st.sender.send(HookSignal::PushToTalkChanged(active));
                }
            } else {
                let already_held = unsafe { is_vk_down(current_vk as i32) };
                st.ptt.suppress_if_already_held(already_held);
                sync_ptt_engaged_flag(&st.ptt);
            }
        }
    }

    fn magic_key_input(vk: VIRTUAL_KEY, up: bool, extended: bool) -> INPUT {
        let mut flags = if up {
            KEYEVENTF_KEYUP
        } else {
            Default::default()
        };
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: SKYDIVE_MAGIC_TAG,
                },
            },
        }
    }

    /// Inject a magic-tagged dummy `VK_NONAME` (0xFC) down+up while Alt is held
    /// so releasing Alt does NOT activate the underlying app's menu bar (`SC_KEYMENU`).
    fn send_alt_menu_mask() {
        let inputs = [
            magic_key_input(VK_NONAME, false, false),
            magic_key_input(VK_NONAME, true, false),
        ];
        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    /// Fallback when Right Alt key-up arrived before `WM_APP_MASK_ALT_MENU` drained:
    /// inject `VK_NONAME` down+up followed by Right Alt key-up in strict order.
    fn send_clean_alt_up(vk_code: u16) {
        let vk = VIRTUAL_KEY(vk_code);
        let extended = vk == VK_RMENU;
        let inputs = [
            magic_key_input(VK_NONAME, false, false),
            magic_key_input(VK_NONAME, true, false),
            magic_key_input(vk, true, extended),
        ];
        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    unsafe fn apply_ptt_effect(st: &mut KeyboardHookState, eff: &PttEffect) {
        if let Some(active) = eff.emit_ptt {
            let _ = st.sender.send(HookSignal::PushToTalkChanged(active));
        }
        if eff.mask_alt_menu_async && st.hook_thread_id != 0 {
            let _ = PostThreadMessageW(
                st.hook_thread_id,
                WM_APP_MASK_ALT_MENU,
                WPARAM(0),
                LPARAM(0),
            );
        }
        if let Some(alt_vk) = eff.clean_alt_up_vk {
            st.pending_clean_alt_up = Some(alt_vk);
            if st.hook_thread_id != 0 {
                let _ = PostThreadMessageW(
                    st.hook_thread_id,
                    WM_APP_CLEAN_ALT_UP,
                    WPARAM(alt_vk as usize),
                    LPARAM(0),
                );
            }
        }
    }

    unsafe extern "system" fn mouse_hook_proc(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if code >= 0 {
            let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            let is_synthetic = (info.flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED)) != 0
                || info.dwExtraInfo == SKYDIVE_MAGIC_TAG;

            if !is_synthetic {
                let msg = wparam.0 as u32;
                if msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN || msg == WM_MBUTTONDOWN {
                    record_physical_input_activity();
                }

                // 1) Mouse side-button Push-to-Talk (`VK_XBUTTON1 = 0x05`, `VK_XBUTTON2 = 0x06`).
                //    Fast atomic short-circuit avoids touching KEYBOARD_HOOK_STATE on unrelated events!
                if msg == WM_XBUTTONDOWN || msg == WM_XBUTTONUP {
                    let xbtn = ((info.mouseData >> 16) & 0xFFFF) as u16;
                    let xbtn_vk = match xbtn {
                        XBUTTON1_WORD => Some(VK_XBUTTON1_CODE),
                        XBUTTON2_WORD => Some(VK_XBUTTON2_CODE),
                        _ => None,
                    };
                    if let Some(vk) = xbtn_vk {
                        if !LIVE_RECORDING_HOTKEY.load(Ordering::SeqCst)
                            && LIVE_ACTIVE_PTT_VK.load(Ordering::SeqCst) == vk as u32
                        {
                            if let Some(lock) = KEYBOARD_HOOK_STATE.get() {
                                let mods = read_physical_modifiers();
                                let now = Instant::now();
                                let is_down = msg == WM_XBUTTONDOWN;
                                let is_up = msg == WM_XBUTTONUP;

                                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                                if !st.recording_hotkey.load(Ordering::SeqCst)
                                    && st.ptt.spec.vk_code == vk as u32
                                {
                                    let eff = st.ptt.on_trigger_event(vk, is_down, is_up, mods);
                                    sync_ptt_engaged_flag(&st.ptt);
                                    if is_down && st.ptt.is_active() {
                                        st.last_primary_hook_down = Some(now);
                                    } else if is_up || !st.ptt.is_active() {
                                        st.last_primary_hook_down = None;
                                    }
                                    apply_ptt_effect(&mut st, &eff);
                                    if eff.swallow_key {
                                        return LRESULT(1);
                                    }
                                }
                            }
                        }
                    }
                } else if let Some(lock) = MOUSE_HOOK_STATE.get() {
                    // 2) 1ms physical mouse emergency stop (100% untouched hot path).
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if st.controller.is_armed() && st.controller.is_ai_acting() {
                        let mut should_stop = false;

                        if msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN {
                            should_stop = true;
                        } else if msg == WM_MOUSEMOVE {
                            let now = Instant::now();
                            if let Some((lx, ly, lt)) = st.last_phys_mouse {
                                if now.saturating_duration_since(lt) > Duration::from_millis(260) {
                                    st.accumulated_dist = 0.0;
                                }
                                let dx = (info.pt.x - lx) as f64;
                                let dy = (info.pt.y - ly) as f64;
                                st.accumulated_dist += (dx * dx + dy * dy).sqrt();
                                if st.accumulated_dist >= USER_MOUSE_THRESHOLD_PX {
                                    should_stop = true;
                                    st.accumulated_dist = 0.0;
                                }
                            }
                            st.last_phys_mouse = Some((info.pt.x, info.pt.y, now));
                        }

                        if should_stop {
                            st.controller.trigger_abort();
                            let _ = st.sender.send(HookSignal::EmergencyStop(make_stop_event(
                                StopReason::UserMouseTakeover,
                            )));
                        }
                    } else if msg == WM_MOUSEMOVE {
                        // Keep last physical mouse updated when idle so first jerk is accurate.
                        st.last_phys_mouse = Some((info.pt.x, info.pt.y, Instant::now()));
                        st.accumulated_dist = 0.0;
                    }
                }
            }
        }
        CallNextHookEx(HHOOK::default(), code, wparam, lparam)
    }

    unsafe extern "system" fn keyboard_hook_proc(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if code >= 0 {
            let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let is_synthetic = (info.flags.0
                & (LLKHF_INJECTED_FLAG | LLKHF_LOWER_IL_INJECTED_FLAG))
                != 0
                || info.dwExtraInfo == SKYDIVE_MAGIC_TAG;

            if !is_synthetic {
                let msg = wparam.0 as u32;
                let is_extended = (info.flags.0 & LLKHF_EXTENDED_FLAG) != 0;
                let vk = normalize_key_vk(info.vkCode as u16, is_extended);
                let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;

                if is_down && vk as u32 != LIVE_ACTIVE_PTT_VK.load(Ordering::Relaxed) {
                    record_physical_input_activity();
                }

                if let Some(lock) = KEYBOARD_HOOK_STATE.get() {
                    let mut mods = read_physical_modifiers();
                    // Guard against a 1ms race where LLKHF_ALTDOWN is already set on a combo key
                    // (e.g. Alt+Space) before GetAsyncKeyState reflects Alt.
                    if (info.flags.0 & LLKHF_ALTDOWN_FLAG) != 0
                        && !mods.alt()
                        && vk != VK_LMENU_CODE
                        && vk != VK_RMENU_CODE
                    {
                        mods.lalt = true;
                    }
                    let ctrl_held = mods.ctrl();
                    let shift_held = mods.shift();
                    let now = Instant::now();

                    // Guaranteed `.lock()` — ZERO dropped key-down/key-up events!
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());

                    // 1) Dynamic Push-to-Talk (skipped cleanly while Settings is recording a new hotkey).
                    if !st.recording_hotkey.load(Ordering::SeqCst)
                        && !st.ptt.spec.is_mouse_side_button()
                        && vk as u32 == st.ptt.spec.vk_code
                    {
                        let ptt_eff = st.ptt.on_trigger_event(vk, is_down, is_up, mods);
                        sync_ptt_engaged_flag(&st.ptt);

                        if is_down && (st.ptt.is_active() || st.ptt.primary_down) {
                            st.last_primary_hook_down = Some(now);
                        } else if is_up {
                            st.last_primary_hook_down = None;
                        }

                        apply_ptt_effect(&mut st, &ptt_eff);
                        if ptt_eff.swallow_key {
                            return LRESULT(1);
                        }
                    }

                    // 2) Danger confirmation safe shortcuts (NEVER bare Enter!).
                    if is_down && st.controller.is_awaiting_confirm() {
                        if vk == VK_ESCAPE.0 {
                            let _ = st.sender.send(HookSignal::ConfirmRejectShortcut);
                            return LRESULT(1); // swallow Esc so it doesn't hit underlying app
                        }
                        if vk == VK_Y.0 && ctrl_held && shift_held {
                            let _ = st.sender.send(HookSignal::ConfirmApproveShortcut);
                            return LRESULT(1);
                        }
                    }

                    // 3) Double-Esc 1ms hardware emergency stop (works ANYTIME when armed).
                    if is_down && vk == VK_ESCAPE.0 && st.controller.is_armed() {
                        if let Some(prev) = st.last_esc {
                            if now.saturating_duration_since(prev) <= DOUBLE_ESC_WINDOW {
                                st.last_esc = None;
                                st.controller.trigger_abort();
                                let _ = st.sender.send(HookSignal::EmergencyStop(
                                    make_stop_event(StopReason::DoubleEscape),
                                ));
                            } else {
                                st.last_esc = Some(now);
                            }
                        } else {
                            st.last_esc = Some(now);
                        }
                    }
                }
            }
        }
        CallNextHookEx(HHOOK::default(), code, wparam, lparam)
    }

    pub fn spawn_emergency_hook_with_hotkey(
        controller: SafetyController,
        sender: Sender<HookSignal>,
        spec: PttHotkeySpec,
    ) -> Result<HookGuard, String> {
        spec.validate()?;
        let normalized = spec.normalized();

        let active_spec = Arc::new(Mutex::new(normalized.clone()));
        let active_ptt_vk = Arc::new(AtomicU32::new(normalized.vk_code));
        let recording_hotkey = Arc::new(AtomicBool::new(false));
        LIVE_ACTIVE_PTT_VK.store(normalized.vk_code, Ordering::SeqCst);
        LIVE_RECORDING_HOTKEY.store(false, Ordering::SeqCst);

        let initial_mouse = MouseHookState {
            controller: controller.clone(),
            sender: sender.clone(),
            last_phys_mouse: None,
            accumulated_dist: 0.0,
        };
        if let Some(lock) = MOUSE_HOOK_STATE.get() {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            *st = initial_mouse;
        } else {
            let _ = MOUSE_HOOK_STATE.set(Mutex::new(initial_mouse));
        }

        let initial_keyboard = KeyboardHookState {
            controller,
            sender,
            hook_thread_id: 0,
            last_esc: None,
            ptt: PttStateMachine::new(normalized),
            recording_hotkey: Arc::clone(&recording_hotkey),
            last_primary_hook_down: None,
            pending_clean_alt_up: None,
        };
        if let Some(lock) = KEYBOARD_HOOK_STATE.get() {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            *st = initial_keyboard;
        } else {
            let _ = KEYBOARD_HOOK_STATE.set(Mutex::new(initial_keyboard));
        }

        let (tx_ready, rx_ready) = std::sync::mpsc::channel::<Result<u32, String>>();
        let join = std::thread::Builder::new()
            .name("skydive-1ms-hook".into())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                if let Some(lock) = KEYBOARD_HOOK_STATE.get() {
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    st.hook_thread_id = tid;
                }

                let mh = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), None, 0);
                let kh = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), None, 0);

                match (mh, kh) {
                    (Ok(mouse_h), Ok(key_h)) => {
                        let reconcile_timer_id =
                            SetTimer(HWND::default(), 0, RECONCILE_INTERVAL_MS, None);
                        if reconcile_timer_id == 0 {
                            tracing::warn!(
                                "Failed to arm 25ms physical-key reconcile timer on hook thread"
                            );
                        }

                        let _ = tx_ready.send(Ok(tid));
                        let mut msg = std::mem::zeroed();
                        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                            if msg.message == WM_TIMER
                                && reconcile_timer_id != 0
                                && msg.wParam.0 == reconcile_timer_id
                            {
                                let vk_code = LIVE_ACTIVE_PTT_VK.load(Ordering::Relaxed);
                                let raw_vk_down = is_vk_down(vk_code as i32);
                                // Ultra-fast zero-lock idle path: when PTT isn't engaged and the
                                // bound physical key isn't pressed, skip all 8 modifier syscalls
                                // and mutex locking completely!
                                if !raw_vk_down
                                    && !LIVE_PTT_ENGAGED.load(Ordering::Acquire)
                                    && !LIVE_RECORDING_HOTKEY.load(Ordering::Relaxed)
                                {
                                    continue;
                                }
                                let phys_mods = read_physical_modifiers();

                                let mut should_mask = false;
                                if let Some(lock) = KEYBOARD_HOOK_STATE.get() {
                                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                                    if st.recording_hotkey.load(Ordering::SeqCst) {
                                        let eff = st.ptt.cancel_active();
                                        sync_ptt_engaged_flag(&st.ptt);
                                        st.last_primary_hook_down = None;
                                        if let Some(active) = eff.emit_ptt {
                                            let _ = st
                                                .sender
                                                .send(HookSignal::PushToTalkChanged(active));
                                        }
                                    } else if st.ptt.spec.vk_code == vk_code {
                                        let now = Instant::now();
                                        let mut primary_phys = raw_vk_down;

                                        if st.pending_clean_alt_up == Some(vk_code as u16) {
                                            primary_phys = false;
                                        } else if raw_vk_down {
                                            if st.ptt.is_active() && st.ptt.active_was_swallowed {
                                                st.ptt.saw_phys_down_while_swallowed = true;
                                            }
                                        } else if st.ptt.is_active()
                                            && st.ptt.active_was_swallowed
                                        {
                                            let is_non_repeating = st.ptt.spec.is_mouse_side_button()
                                                || vk_code == VK_PAUSE_CODE as u32;
                                            if is_non_repeating {
                                                if st.ptt.saw_phys_down_while_swallowed {
                                                    primary_phys = false;
                                                } else if let Some(t) = st.last_primary_hook_down {
                                                    if now.saturating_duration_since(t)
                                                        <= SWALLOWED_NONREPEAT_MAX_HOLD
                                                    {
                                                        primary_phys = true;
                                                    }
                                                }
                                            } else if let Some(t) = st.last_primary_hook_down {
                                                if now.saturating_duration_since(t)
                                                    <= SWALLOWED_KEY_STALE_TIMEOUT
                                                {
                                                    primary_phys = true;
                                                }
                                            }
                                        } else if let Some(t) = st.last_primary_hook_down {
                                            if now.saturating_duration_since(t)
                                                < HOOK_KEYSTATE_SETTLE
                                            {
                                                primary_phys = true;
                                            }
                                        }

                                        let eff =
                                            st.ptt.reconcile_physical(primary_phys, phys_mods);
                                        sync_ptt_engaged_flag(&st.ptt);
                                        if !primary_phys {
                                            st.last_primary_hook_down = None;
                                        }

                                        if let Some(active) = eff.emit_ptt {
                                            let _ = st
                                                .sender
                                                .send(HookSignal::PushToTalkChanged(active));
                                        }
                                        if eff.mask_alt_menu_async {
                                            st.ptt.mark_alt_menu_masked();
                                            should_mask = true;
                                        }
                                    }
                                }
                                if should_mask {
                                    send_alt_menu_mask();
                                }
                            } else if msg.message == WM_APP_MASK_ALT_MENU {
                                let mut should_mask = false;
                                if let Some(lock) = KEYBOARD_HOOK_STATE.get() {
                                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                                    if st.ptt.is_alt_ptt_active() && !st.ptt.alt_menu_masked {
                                        st.ptt.mark_alt_menu_masked();
                                        should_mask = true;
                                    }
                                }
                                if should_mask {
                                    send_alt_menu_mask();
                                }
                            } else if msg.message == WM_APP_CLEAN_ALT_UP {
                                let vk_code = msg.wParam.0 as u16;
                                if let Some(lock) = KEYBOARD_HOOK_STATE.get() {
                                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                                    if st.pending_clean_alt_up == Some(vk_code) {
                                        st.pending_clean_alt_up = None;
                                    }
                                }
                                send_clean_alt_up(vk_code);
                            }
                        }

                        if reconcile_timer_id != 0 {
                            let _ = KillTimer(HWND::default(), reconcile_timer_id);
                        }
                        if let Some(lock) = KEYBOARD_HOOK_STATE.get() {
                            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                            st.hook_thread_id = 0;
                        }
                        let _ = UnhookWindowsHookEx(mouse_h);
                        let _ = UnhookWindowsHookEx(key_h);
                    }
                    (mh_res, kh_res) => {
                        if let Ok(h) = mh_res {
                            let _ = UnhookWindowsHookEx(h);
                        }
                        if let Ok(h) = kh_res {
                            let _ = UnhookWindowsHookEx(h);
                        }
                        let _ = tx_ready
                            .send(Err("Failed to register Win32 low-level hooks".into()));
                    }
                }
            })
            .map_err(|e| format!("spawn hook thread failed: {e}"))?;

        let thread_id = rx_ready
            .recv()
            .map_err(|e| format!("hook thread init channel closed: {e}"))??;

        Ok(HookGuard {
            active_spec,
            active_ptt_vk,
            recording_hotkey,
            thread_id,
            join: Some(join),
        })
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub(super) fn sync_live_hotkey(_spec: &PttHotkeySpec) {}

    pub(super) fn sync_recording_mode(_recording: bool, _current_vk: u32) {}

    pub fn spawn_emergency_hook_with_hotkey(
        _controller: SafetyController,
        _sender: Sender<HookSignal>,
        spec: PttHotkeySpec,
    ) -> Result<HookGuard, String> {
        spec.validate()?;
        let normalized = spec.normalized();
        Ok(HookGuard {
            active_ptt_vk: Arc::new(AtomicU32::new(normalized.vk_code)),
            active_spec: Arc::new(Mutex::new(normalized)),
            recording_hotkey: Arc::new(AtomicBool::new(false)),
        })
    }
}

/// Spawn the global low-level hook using the default Push-to-Talk hotkey (Right Alt `0xA5` ONLY).
pub fn spawn_emergency_hook(
    controller: SafetyController,
    sender: Sender<HookSignal>,
) -> Result<HookGuard, String> {
    imp::spawn_emergency_hook_with_hotkey(controller, sender, PttHotkeySpec::right_alt())
}

/// Spawn the global low-level hook with a custom validated `PttHotkeySpec`.
pub use imp::spawn_emergency_hook_with_hotkey;

#[cfg(test)]
mod tests {
    use super::*;

    const VK_F2_CODE: u16 = 0x71;
    const VK_F4_CODE: u16 = 0x73;
    const VK_SPACE_CODE: u16 = 0x20;
    const VK_A_CODE: u16 = 0x41;
    const VK_CAPSLOCK_CODE: u16 = 0x14;

    #[test]
    fn default_right_alt_only_and_left_alt_or_f2_never_trigger() {
        let mut sm = PttStateMachine::default();
        assert_eq!(sm.spec.vk_code, VK_RMENU_CODE as u32);
        assert!(sm.spec.modifiers.is_empty());

        // Left Alt MUST NEVER trigger PTT (down, repeat, reconcile, or up).
        let lalt_mods = PhysicalModifiers {
            lalt: true,
            ..Default::default()
        };
        let e_lalt = sm.on_trigger_event(VK_LMENU_CODE, true, false, lalt_mods);
        assert_eq!(e_lalt, PttEffect::default());
        assert!(!sm.is_active());
        let e_lalt_rec = sm.reconcile_physical(false, lalt_mods);
        assert_eq!(e_lalt_rec, PttEffect::default());

        // Hardcoded F2 MUST NEVER trigger PTT by default!
        let e_f2 = sm.on_trigger_event(VK_F2_CODE, true, false, PhysicalModifiers::default());
        assert_eq!(e_f2, PttEffect::default());
        assert!(!sm.is_active());

        // Generic VK_MENU without extended flag normalizes to VK_LMENU (0xA4) and NEVER triggers!
        let norm_lalt = normalize_key_vk(VK_MENU_CODE, false);
        assert_eq!(norm_lalt, VK_LMENU_CODE);
        assert_eq!(
            sm.on_trigger_event(norm_lalt, true, false, lalt_mods),
            PttEffect::default()
        );

        // Right Alt activates instantly (even if AltGr sets lctrl!) and masks Alt menu bar.
        let altgr_mods = PhysicalModifiers {
            ralt: true,
            lctrl: true,
            ..Default::default()
        };
        let e_down = sm.on_trigger_event(VK_RMENU_CODE, true, false, altgr_mods);
        assert_eq!(e_down.emit_ptt, Some(true));
        assert!(e_down.mask_alt_menu_async);
        assert!(!e_down.swallow_key);

        sm.mark_alt_menu_masked();

        // Repeat does not double-emit.
        let e_rep = sm.on_trigger_event(VK_RMENU_CODE, true, false, altgr_mods);
        assert_eq!(e_rep.emit_ptt, None);

        // Release emits false cleanly.
        let e_up = sm.on_trigger_event(VK_RMENU_CODE, false, true, PhysicalModifiers::default());
        assert_eq!(e_up.emit_ptt, Some(false));
        assert!(!e_up.swallow_key);
        assert_eq!(e_up.clean_alt_up_vk, None);
    }

    #[test]
    fn right_alt_unmasked_quick_release_uses_clean_alt_up_fallback() {
        let mut sm = PttStateMachine::default();
        let e_down = sm.on_trigger_event(
            VK_RMENU_CODE,
            true,
            false,
            PhysicalModifiers {
                ralt: true,
                ..Default::default()
            },
        );
        assert_eq!(e_down.emit_ptt, Some(true));
        assert!(e_down.mask_alt_menu_async);

        // Released before WM_APP_MASK_ALT_MENU ran -> swallows up and injects clean VK_NONAME + RMENU UP.
        let e_up = sm.on_trigger_event(VK_RMENU_CODE, false, true, PhysicalModifiers::default());
        assert_eq!(e_up.emit_ptt, Some(false));
        assert!(e_up.swallow_key);
        assert_eq!(e_up.clean_alt_up_vk, Some(VK_RMENU_CODE));
    }

    #[test]
    fn single_keyboard_key_f4_and_capslock_swallow_without_alt_mask_and_respect_combos() {
        let spec_f4 = PttHotkeySpec {
            vk_code: VK_F4_CODE as u32,
            modifiers: vec![],
            label: String::new(),
        };
        let mut sm = PttStateMachine::new(spec_f4);

        // Alt+F4 MUST NOT trigger PTT or get swallowed!
        let alt_mods = PhysicalModifiers {
            lalt: true,
            ..Default::default()
        };
        let e_alt_f4 = sm.on_trigger_event(VK_F4_CODE, true, false, alt_mods);
        assert_eq!(e_alt_f4.emit_ptt, None);
        assert!(!e_alt_f4.swallow_key);
        assert!(!e_alt_f4.mask_alt_menu_async);
        let _ = sm.on_trigger_event(VK_F4_CODE, false, true, PhysicalModifiers::default());

        // Bare F4 triggers instantly, swallows key, and NEVER injects VK_NONAME!
        let e_down = sm.on_trigger_event(VK_F4_CODE, true, false, PhysicalModifiers::default());
        assert_eq!(e_down.emit_ptt, Some(true));
        assert!(e_down.swallow_key);
        assert!(!e_down.mask_alt_menu_async);
        let e_up = sm.on_trigger_event(VK_F4_CODE, false, true, PhysicalModifiers::default());
        assert_eq!(e_up.emit_ptt, Some(false));
        assert!(e_up.swallow_key);
        assert_eq!(e_up.clean_alt_up_vk, None);

        // CapsLock single key also swallows cleanly and never masks Alt.
        let mut sm_caps = PttStateMachine::new(PttHotkeySpec {
            vk_code: VK_CAPSLOCK_CODE as u32,
            modifiers: vec![],
            label: String::new(),
        });
        let e_caps =
            sm_caps.on_trigger_event(VK_CAPSLOCK_CODE, true, false, PhysicalModifiers::default());
        assert_eq!(e_caps.emit_ptt, Some(true));
        assert!(e_caps.swallow_key);
        assert!(!e_caps.mask_alt_menu_async);
    }

    #[test]
    fn modifier_key_combos_require_modifiers_on_press_and_release_on_primary_up() {
        // 1) Ctrl + Space (no Alt mask!)
        let mut sm_ctrl_space = PttStateMachine::new(PttHotkeySpec {
            vk_code: VK_SPACE_CODE as u32,
            modifiers: vec![HotkeyModifier::Ctrl],
            label: String::new(),
        });

        // Bare Space does NOT trigger.
        let e_bare =
            sm_ctrl_space.on_trigger_event(VK_SPACE_CODE, true, false, PhysicalModifiers::default());
        assert_eq!(e_bare.emit_ptt, None);
        assert!(!e_bare.swallow_key);
        let _ = sm_ctrl_space.on_trigger_event(
            VK_SPACE_CODE,
            false,
            true,
            PhysicalModifiers::default(),
        );

        // Ctrl + Space triggers & swallows Space, with NO Alt menu mask!
        let ctrl_mods = PhysicalModifiers {
            lctrl: true,
            ..Default::default()
        };
        let e_on = sm_ctrl_space.on_trigger_event(VK_SPACE_CODE, true, false, ctrl_mods);
        assert_eq!(e_on.emit_ptt, Some(true));
        assert!(e_on.swallow_key);
        assert!(!e_on.mask_alt_menu_async);

        // Releasing Ctrl while Space is still down keeps PTT active!
        let e_still = sm_ctrl_space.reconcile_physical(true, PhysicalModifiers::default());
        assert_eq!(e_still.emit_ptt, None);
        assert!(sm_ctrl_space.is_active());

        // Releasing Space stops PTT cleanly.
        let e_off =
            sm_ctrl_space.on_trigger_event(VK_SPACE_CODE, false, true, PhysicalModifiers::default());
        assert_eq!(e_off.emit_ptt, Some(false));
        assert!(e_off.swallow_key);

        // 2) Ctrl + Shift + A
        let mut sm_csa = PttStateMachine::new(PttHotkeySpec {
            vk_code: VK_A_CODE as u32,
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            label: String::new(),
        });
        assert_eq!(
            sm_csa.on_trigger_event(VK_A_CODE, true, false, ctrl_mods).emit_ptt,
            None
        );
        let _ = sm_csa.on_trigger_event(VK_A_CODE, false, true, ctrl_mods);

        let cs_mods = PhysicalModifiers {
            rctrl: true,
            lshift: true,
            ..Default::default()
        };
        let e_csa = sm_csa.on_trigger_event(VK_A_CODE, true, false, cs_mods);
        assert_eq!(e_csa.emit_ptt, Some(true));
        assert!(e_csa.swallow_key);
        assert!(!e_csa.mask_alt_menu_async);

        // 3) Alt + Space (involves Alt -> DOES request Alt menu mask, NEVER triggers on bare Left Alt!)
        let mut sm_alt_space = PttStateMachine::new(PttHotkeySpec {
            vk_code: VK_SPACE_CODE as u32,
            modifiers: vec![HotkeyModifier::Alt],
            label: String::new(),
        });
        let lalt_mods = PhysicalModifiers {
            lalt: true,
            ..Default::default()
        };
        assert_eq!(
            sm_alt_space
                .on_trigger_event(VK_LMENU_CODE, true, false, lalt_mods)
                .emit_ptt,
            None
        );
        let e_as = sm_alt_space.on_trigger_event(VK_SPACE_CODE, true, false, lalt_mods);
        assert_eq!(e_as.emit_ptt, Some(true));
        assert!(e_as.swallow_key);
        assert!(e_as.mask_alt_menu_async);
    }

    #[test]
    fn mouse_side_buttons_swallow_only_when_bound_and_never_mask_alt() {
        let mut sm = PttStateMachine::new(PttHotkeySpec {
            vk_code: VK_XBUTTON1_CODE as u32,
            modifiers: vec![],
            label: String::new(),
        });

        // XButton2 is NOT bound -> ignored & not swallowed.
        let e_other = sm.on_trigger_event(
            VK_XBUTTON2_CODE,
            true,
            false,
            PhysicalModifiers::default(),
        );
        assert_eq!(e_other, PttEffect::default());

        // XButton1 IS bound -> activates, swallows down & up, NO Alt mask.
        let e_down = sm.on_trigger_event(
            VK_XBUTTON1_CODE,
            true,
            false,
            PhysicalModifiers::default(),
        );
        assert_eq!(e_down.emit_ptt, Some(true));
        assert!(e_down.swallow_key);
        assert!(!e_down.mask_alt_menu_async);

        let e_up = sm.on_trigger_event(
            VK_XBUTTON1_CODE,
            false,
            true,
            PhysicalModifiers::default(),
        );
        assert_eq!(e_up.emit_ptt, Some(false));
        assert!(e_up.swallow_key);
    }

    #[test]
    fn reconcile_self_heals_stuck_ptt_and_wakes_in_elevated_windows() {
        let mut sm = PttStateMachine::new(PttHotkeySpec {
            vk_code: VK_SPACE_CODE as u32,
            modifiers: vec![HotkeyModifier::Ctrl],
            label: String::new(),
        });

        // Elevated window backup activation: Ctrl+Space pressed while hook missed WM_KEYDOWN.
        let ctrl_mods = PhysicalModifiers {
            lctrl: true,
            ..Default::default()
        };
        let e_act = sm.reconcile_physical(true, ctrl_mods);
        assert_eq!(e_act.emit_ptt, Some(true));
        assert!(!e_act.mask_alt_menu_async);

        // Focus/UAC dropped WM_KEYUP -> reconciler sees Space UP and releases immediately!
        let e_rel = sm.reconcile_physical(false, PhysicalModifiers::default());
        assert_eq!(e_rel.emit_ptt, Some(false));
        assert!(!sm.is_active());
    }

    #[test]
    fn set_spec_cancels_active_ptt_and_emits_release() {
        let mut sm = PttStateMachine::default();
        let e_on = sm.on_trigger_event(
            VK_RMENU_CODE,
            true,
            false,
            PhysicalModifiers {
                ralt: true,
                ..Default::default()
            },
        );
        assert_eq!(e_on.emit_ptt, Some(true));
        assert!(sm.is_active());

        // Rebind while Right Alt is held -> cleanly emits false so app never sticks in Listening!
        let new_spec = PttHotkeySpec {
            vk_code: VK_XBUTTON1_CODE as u32,
            modifiers: vec![],
            label: String::new(),
        };
        let e_switch = sm.set_spec(new_spec, false);
        assert_eq!(e_switch.emit_ptt, Some(false));
        assert!(!sm.is_active());
        assert_eq!(sm.spec.vk_code, VK_XBUTTON1_CODE as u32);
    }

    #[cfg(windows)]
    #[test]
    fn live_hook_supports_live_rebind_validation_and_recording_flag() {
        let controller = SafetyController::new();
        let (tx, _rx) = std::sync::mpsc::channel();
        let handle: GlobalHookHandle =
            GlobalHookHandle::start(controller, tx).expect("spawn Win32 hooks");

        assert_eq!(handle.current_ptt_hotkey(), PttHotkeySpec::right_alt());

        // Left Alt MUST be rejected by update_ptt_hotkey!
        let bad = PttHotkeySpec {
            vk_code: VK_LMENU_CODE as u32,
            modifiers: vec![],
            label: String::new(),
        };
        assert!(handle.update_ptt_hotkey(bad).is_err());
        assert_eq!(handle.current_ptt_hotkey(), PttHotkeySpec::right_alt());

        // Live rebind to Mouse XButton1 without restarting hooks.
        let updated = handle
            .update_ptt_hotkey(PttHotkeySpec {
                vk_code: VK_XBUTTON1_CODE as u32,
                modifiers: vec![],
                label: String::new(),
            })
            .expect("rebind to XButton1");
        assert_eq!(updated.vk_code, VK_XBUTTON1_CODE as u32);
        assert_eq!(updated.label, "鼠标后退侧键");
        assert_eq!(handle.current_ptt_hotkey(), updated);

        // Toggle recording mode on and off cleanly.
        handle.set_recording_hotkey(true);
        assert!(handle.is_recording_hotkey());
        std::thread::sleep(Duration::from_millis(60));
        handle.set_recording_hotkey(false);
        assert!(!handle.is_recording_hotkey());

        // Restore Right Alt and let 25ms reconciler pump cleanly.
        let restored = handle
            .update_ptt_hotkey(PttHotkeySpec::right_alt())
            .expect("restore Right Alt");
        assert_eq!(restored, PttHotkeySpec::right_alt());
        std::thread::sleep(Duration::from_millis(60));
        drop(handle);

        // Also verify start_with_hotkey validates and normalizes custom combo bindings.
        let (tx2, _rx2) = std::sync::mpsc::channel();
        let bad_start = GlobalHookHandle::start_with_hotkey(
            SafetyController::new(),
            tx2.clone(),
            PttHotkeySpec {
                vk_code: VK_LMENU_CODE as u32,
                modifiers: vec![],
                label: String::new(),
            },
        );
        assert!(bad_start.is_err());

        let custom = GlobalHookHandle::start_with_hotkey(
            SafetyController::new(),
            tx2,
            PttHotkeySpec {
                vk_code: VK_SPACE_CODE as u32,
                modifiers: vec![HotkeyModifier::Shift, HotkeyModifier::Ctrl],
                label: String::new(),
            },
        )
        .expect("start_with_hotkey Ctrl+Shift+Space");
        assert_eq!(custom.current_ptt_hotkey().label, "Ctrl + Shift + 空格");
        drop(custom);
    }
}

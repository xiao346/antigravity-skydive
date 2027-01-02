//! Shared protocol types for Antigravity Skydive.
//!
//! Every crate (`skydive-vision`, `skydive-input`, `skydive-brain`, `skydive-voice`,
//! `skydive-mcp`, and the Tauri v2 `app`) communicates strictly through these contracts
//! so modules can be developed and tested independently without merge conflicts.

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// Helper returning current UNIX epoch timestamp in milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Physical screen coordinates (pixels in virtual desktop space).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenPoint {
    pub x: i32,
    pub y: i32,
}

/// Physical screen rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl ScreenRect {
    pub fn center(&self) -> ScreenPoint {
        ScreenPoint {
            x: self.x + self.width / 2,
            y: self.y + self.height / 2,
        }
    }
}

/// Monitor geometry and DPI scale information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub width: i32,
    pub height: i32,
    pub virtual_x: i32,
    pub virtual_y: i32,
    pub virtual_width: i32,
    pub virtual_height: i32,
    pub scale_factor: f64,
}

/// Semantic visual tone for overlay annotations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayTone {
    Info,
    Action,
    Guide,
    Danger,
}

/// Commands streamed from Rust to the 144Hz transparent click-through Canvas overlay.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OverlayCommand {
    HighlightBox {
        id: String,
        rect: ScreenRect,
        label: Option<String>,
        tone: OverlayTone,
        duration_ms: Option<u64>,
    },
    Arrow {
        id: String,
        from: ScreenPoint,
        to: ScreenPoint,
        label: Option<String>,
        tone: OverlayTone,
        duration_ms: Option<u64>,
    },
    Callout {
        id: String,
        anchor: ScreenPoint,
        title: String,
        body: Option<String>,
        step: Option<u32>,
        tone: OverlayTone,
        duration_ms: Option<u64>,
    },
    AiCursor {
        x: f64,
        y: f64,
        visible: bool,
        clicking: bool,
        label: Option<String>,
    },
    Clear {
        id: Option<String>,
    },
    EmergencyFlash {
        reason: String,
    },
}

/// Mouse button enum for simulated clicks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Risk level evaluated by the local two-tier safety guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Safe,
    Caution,
    HighRisk,
}

fn default_left_button() -> MouseButton {
    MouseButton::Left
}

fn default_drag_ms() -> u32 {
    320
}

fn default_draw_ms() -> u32 {
    600
}

/// System media transport & volume commands sent via SMTC or native hardware media keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaCommand {
    Play,
    Pause,
    PlayPause,
    Next,
    Previous,
    VolumeUp,
    VolumeDown,
    Mute,
}

/// Atomic desktop actions executed by `skydive-input`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum DesktopAction {
    MoveMouse {
        to: ScreenPoint,
        duration_ms: u32,
    },
    Click {
        at: ScreenPoint,
        button: MouseButton,
        double: bool,
    },
    Drag {
        from: ScreenPoint,
        to: ScreenPoint,
        #[serde(default = "default_left_button")]
        button: MouseButton,
        #[serde(default = "default_drag_ms")]
        duration_ms: u32,
    },
    DrawPath {
        points: Vec<ScreenPoint>,
        #[serde(default = "default_left_button")]
        button: MouseButton,
        #[serde(default = "default_draw_ms")]
        duration_ms: u32,
    },
    Scroll {
        at: Option<ScreenPoint>,
        delta_x: i32,
        delta_y: i32,
    },
    TypeText {
        text: String,
        press_enter: bool,
    },
    Hotkey {
        keys: Vec<String>,
    },
    Wait {
        ms: u64,
    },
    Annotate {
        command: OverlayCommand,
    },
    LaunchApp {
        name: String,
        #[serde(default)]
        args: Vec<String>,
    },
    FocusWindow {
        title_contains: String,
    },
    OpenUrl {
        url: String,
    },
    MediaControl {
        command: MediaCommand,
        #[serde(default)]
        target_app: Option<String>,
    },
}

/// Multi-step batched action plan for silky Skydive-like execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionBatch {
    pub batch_id: String,
    pub intent: String,
    pub target_window_title: Option<String>,
    pub actions: Vec<DesktopAction>,
    pub risk_hint: RiskLevel,
    #[serde(default)]
    pub continue_after: bool,
}

/// Why an immediate 1ms physical emergency stop was triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    UserMouseTakeover,
    DoubleEscape,
    CapsuleStopButton,
    VoiceInterrupt,
    ExternalCancel,
}

/// Event emitted when the low-level safety hook halts execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmergencyStopEvent {
    pub reason: StopReason,
    pub message: String,
    pub timestamp_ms: u64,
}

/// Request displayed inside the clickable top capsule (NEVER bare Enter on overlay!).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DangerConfirmationRequest {
    pub request_id: String,
    pub summary: String,
    pub matched_rule: String,
    pub target_rect: Option<ScreenRect>,
    pub timestamp_ms: u64,
}

/// User decision returned from the capsule confirmation controls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DangerConfirmationDecision {
    pub request_id: String,
    pub approved: bool,
}

/// Windows UIPI foreground elevation check so users never face silent click drops.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElevationStatus {
    pub foreground_title: String,
    pub foreground_elevated: bool,
    pub self_elevated: bool,
}

/// Interactive UI element discovered via Windows UI Automation with SoM tag.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiElementNode {
    pub som_id: u32,
    pub name: String,
    pub role: String,
    pub rect: ScreenRect,
    pub enabled: bool,
    pub focused: bool,
}

/// Combined visual + accessibility snapshot sent to brains.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenFrameSummary {
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    pub foreground_title: String,
    pub foreground_elevated: bool,
    pub elements: Vec<UiElementNode>,
    pub image_base64: Option<String>,
    pub image_mime: Option<String>,
    #[serde(default)]
    pub image_width: Option<u32>,
    #[serde(default)]
    pub image_height: Option<u32>,
    pub captured_at_ms: u64,
}

/// Operating mode of Antigravity Skydive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    /// Take real desktop actions (click, type, scroll) with safety guard.
    Act,
    /// Never move mouse/keyboard; draw highlights, arrows, and step callouts only.
    Guide,
}

/// High-level live state rendered in the top dynamic capsule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Idle,
    Listening,
    Thinking,
    Acting,
    Guiding,
    AwaitingConfirm,
    Stopped,
}

/// Pluggable multi-brain selector (all share the exact same desktop engine).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrainProvider {
    /// Default zero-key mode: local logged-in `agy acp` (native inline image/audio + 3ms model switch).
    AntigravityAcp,
    /// Official DeepSeek API (`deepseek-chat` / `deepseek-reasoner` / `deepseek-flash`, OpenAI-compatible SSE).
    #[serde(rename = "deepseek")]
    DeepSeek,
    /// Domestic real-time audio+video WebSocket (Alibaba Qwen-Omni-Realtime / Zhipu GLM-Realtime).
    DomesticRealtime,
    /// Google AI Studio Gemini Live API (free tier or paid API key).
    GoogleGeminiLive,
}

impl BrainProvider {
    /// Returns `true` for turn-based brains that use the local SenseVoice ASR + wake-word +
    /// local TTS + `<skydive_plan>` streaming execution pipeline.
    pub fn uses_local_voice_pipeline(self) -> bool {
        matches!(self, Self::AntigravityAcp | Self::DeepSeek)
    }

    /// Returns `true` for full-duplex WebSocket audio+video realtime brains.
    pub fn is_realtime_websocket(self) -> bool {
        matches!(self, Self::DomesticRealtime | Self::GoogleGeminiLive)
    }
}

/// Sub-provider for domestic realtime voice+video models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomesticVendor {
    QwenOmniRealtime,
    GlmRealtime,
}

/// Voice activation trigger mode (Push-to-Talk avoids speaker echo cleanly).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceTriggerMode {
    PushToTalkRightAlt,
    HandsFreeVad,
}

/// Modifier keys that can be combined with a primary key in [`PttHotkeySpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyModifier {
    Ctrl,
    Shift,
    Alt,
    Win,
}

/// Custom Push-to-Talk hotkey specification (Windows Virtual-Key code + optional modifiers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PttHotkeySpec {
    pub vk_code: u32,
    #[serde(default)]
    pub modifiers: Vec<HotkeyModifier>,
    #[serde(default)]
    pub label: String,
}

impl Default for PttHotkeySpec {
    fn default() -> Self {
        Self::right_alt()
    }
}

impl PttHotkeySpec {
    /// Default Push-to-Talk hotkey: Right Alt (`VK_RMENU`, `0xA5`) only.
    pub fn right_alt() -> Self {
        Self {
            vk_code: 0xA5,
            modifiers: Vec::new(),
            label: "右 Alt".to_string(),
        }
    }

    /// Returns `true` when the hotkey targets a mouse side button (`VK_XBUTTON1` / `VK_XBUTTON2`).
    pub fn is_mouse_side_button(&self) -> bool {
        matches!(self.vk_code, 0x05 | 0x06)
    }

    /// Returns `true` when the hotkey involves Alt (used to suppress Windows menu bar activation).
    pub fn involves_alt(&self) -> bool {
        self.vk_code == 0xA5
            || self.vk_code == 0x12
            || self.modifiers.contains(&HotkeyModifier::Alt)
    }

    /// Validates that the Push-to-Talk hotkey is safe and does not collide with core desktop input.
    pub fn validate(&self) -> Result<(), String> {
        let has_modifier = !self.modifiers.is_empty();
        match self.vk_code {
            0 => Err("按键码不能为空".to_string()),
            code if code > 0xFE => Err(format!("无效的虚拟按键码: 0x{code:02X}")),
            0x01 => Err("不能将鼠标左键设为按住说话快捷键".to_string()),
            0x02 => Err("不能将鼠标右键设为按住说话快捷键".to_string()),
            0x0D => Err("不能将 Enter 键设为按住说话快捷键".to_string()),
            0x1B => Err("不能将 Esc 键设为按住说话快捷键（保留用于紧急停止）".to_string()),
            0xA4 | 0x12 => {
                Err("不支持左 Alt 作为按住说话快捷键，请使用右 Alt 或其他按键".to_string())
            }
            0x5B | 0x5C => Err("不能将 Win 键设为主触发键，请将其作为修饰键与其他按键组合".to_string()),
            0x10 | 0x11 | 0xA0 | 0xA1 | 0xA2 if !has_modifier => {
                Err("不能单独使用左 Ctrl 或 Shift 作为按住说话快捷键，请使用右 Alt、右 Ctrl 或组合键".to_string())
            }
            0x08 | 0x09 | 0x2E if !has_modifier => {
                Err("不能单独使用退格/Tab/Delete 键，请配合修饰键使用".to_string())
            }
            0x20 | 0x30..=0x5A if !has_modifier => {
                Err("字母、数字和空格键不能单独作为快捷键，请配合 Ctrl/Alt/Shift/Win 使用".to_string())
            }
            _ => Ok(()),
        }
    }

    /// Generates a clean Chinese-friendly human label (e.g. `"右 Alt"`, `"鼠标后退侧键"`, `"Ctrl + 空格"`).
    pub fn canonical_label(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(self.modifiers.len() + 1);
        for (modifier, name) in [
            (HotkeyModifier::Ctrl, "Ctrl"),
            (HotkeyModifier::Shift, "Shift"),
            (HotkeyModifier::Alt, "Alt"),
            (HotkeyModifier::Win, "Win"),
        ] {
            if self.modifiers.contains(&modifier) {
                parts.push(name.to_string());
            }
        }
        parts.push(vk_code_label(self.vk_code));
        parts.join(" + ")
    }

    /// Returns a normalized copy with canonical modifier ordering, deduplicated modifiers, and canonical label.
    pub fn normalized(&self) -> Self {
        let mut modifiers = Vec::with_capacity(self.modifiers.len());
        for modifier in [
            HotkeyModifier::Ctrl,
            HotkeyModifier::Shift,
            HotkeyModifier::Alt,
            HotkeyModifier::Win,
        ] {
            if self.modifiers.contains(&modifier) {
                modifiers.push(modifier);
            }
        }
        let mut spec = Self {
            vk_code: self.vk_code,
            modifiers,
            label: String::new(),
        };
        spec.label = spec.canonical_label();
        spec
    }
}

fn vk_code_label(vk_code: u32) -> String {
    match vk_code {
        0x04 => "鼠标中键".to_string(),
        0x05 => "鼠标后退侧键".to_string(),
        0x06 => "鼠标前进侧键".to_string(),
        0x08 => "Backspace".to_string(),
        0x09 => "Tab".to_string(),
        0x0D => "Enter".to_string(),
        0x10 => "Shift".to_string(),
        0x11 => "Ctrl".to_string(),
        0x12 => "Alt".to_string(),
        0x13 => "Pause".to_string(),
        0x14 => "CapsLock".to_string(),
        0x1B => "Esc".to_string(),
        0x20 => "空格".to_string(),
        0x21 => "PageUp".to_string(),
        0x22 => "PageDown".to_string(),
        0x23 => "End".to_string(),
        0x24 => "Home".to_string(),
        0x25 => "Left".to_string(),
        0x26 => "Up".to_string(),
        0x27 => "Right".to_string(),
        0x28 => "Down".to_string(),
        0x2C => "PrintScreen".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x30..=0x39 | 0x41..=0x5A => ((vk_code as u8) as char).to_string(),
        0x5B => "左 Win".to_string(),
        0x5C => "右 Win".to_string(),
        0x5D => "Apps".to_string(),
        0x60..=0x69 => format!("Num{}", vk_code - 0x60),
        0x6A => "Num*".to_string(),
        0x6B => "Num+".to_string(),
        0x6D => "Num-".to_string(),
        0x6E => "Num.".to_string(),
        0x6F => "Num/".to_string(),
        0x70..=0x87 => format!("F{}", vk_code - 0x70 + 1),
        0x90 => "NumLock".to_string(),
        0x91 => "ScrollLock".to_string(),
        0xA0 => "左 Shift".to_string(),
        0xA1 => "右 Shift".to_string(),
        0xA2 => "左 Ctrl".to_string(),
        0xA3 => "右 Ctrl".to_string(),
        0xA4 => "左 Alt".to_string(),
        0xA5 => "右 Alt".to_string(),
        0xBA => ";".to_string(),
        0xBB => "=".to_string(),
        0xBC => ",".to_string(),
        0xBD => "-".to_string(),
        0xBE => ".".to_string(),
        0xBF => "/".to_string(),
        0xC0 => "`".to_string(),
        0xDB => "[".to_string(),
        0xDC => "\\".to_string(),
        0xDD => "]".to_string(),
        0xDE => "'".to_string(),
        other => format!("VK_0x{other:02X}"),
    }
}

/// Minimum allowed continuous follow-up window after wake word detection (seconds).
pub const WAKE_FOLLOWUP_MIN_SECS: u32 = 5;
/// Maximum allowed continuous follow-up window after wake word detection (seconds).
pub const WAKE_FOLLOWUP_MAX_SECS: u32 = 60;
/// Default continuous follow-up window after wake word detection (seconds).
pub const WAKE_FOLLOWUP_DEFAULT_SECS: u32 = 15;

fn default_true() -> bool {
    true
}

fn default_wake_word() -> String {
    "sky".to_string()
}

fn default_wake_followup_secs() -> u32 {
    WAKE_FOLLOWUP_DEFAULT_SECS
}

fn default_deepseek_model() -> String {
    "deepseek-flash".to_string()
}

/// Vision attachment strategy for the DeepSeek / OpenAI-compatible provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeepSeekVisionMode {
    /// Try attaching screenshots except for known text-only official IDs (`deepseek-chat` /
    /// `deepseek-reasoner`), automatically caching per `(endpoint, model)` fallback to text+UIA
    /// if an endpoint rejects `image_url` with HTTP 400/422.
    #[default]
    Auto,
    /// Always try attaching screenshots (bypassing cached auto-fallback; still retries text-only
    /// on a single HTTP 400/422 image rejection).
    ForceOn,
    /// Never attach screenshots; always send lightweight text + Windows UIA tree.
    TextOnly,
}

/// Wake-word conversation window state in Hands-Free mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WakeState {
    /// Wake word gating is inactive (Push-to-Talk mode or wake word disabled).
    #[default]
    Off,
    /// Hands-Free listening for the configured wake word while ignoring background chatter.
    Standby,
    /// Wake word heard; continuous follow-up conversation window is active.
    Active,
}

/// Category of foreground window protection that may limit desktop observation or input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForegroundProtectionKind {
    FullscreenExclusiveGame,
    ProtectedSecurityControl,
    ElevatedWindow,
}

/// Graceful user-facing notice when the foreground window is protected or exclusive fullscreen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundProtectionNotice {
    pub kind: ForegroundProtectionKind,
    pub window_title: String,
    pub message: String,
    #[serde(default)]
    pub blocked_action: bool,
}

/// Persistent user configuration for the pluggable brain & voice slots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkydiveConfig {
    pub mode: AgentMode,
    pub brain_provider: BrainProvider,
    pub agy_fast_model: String,
    pub agy_deep_model: String,
    #[serde(default)]
    pub deepseek_api_key: String,
    #[serde(default = "default_deepseek_model")]
    pub deepseek_model: String,
    #[serde(default)]
    pub deepseek_base_url: String,
    #[serde(default)]
    pub deepseek_vision_mode: DeepSeekVisionMode,
    pub domestic_vendor: DomesticVendor,
    pub domestic_api_key: String,
    pub domestic_endpoint: String,
    pub gemini_api_key: String,
    pub gemini_live_model: String,
    pub voice_trigger: VoiceTriggerMode,
    #[serde(default)]
    pub capture_protected: bool,
    #[serde(default)]
    pub ptt_hotkey: PttHotkeySpec,
    #[serde(default = "default_true")]
    pub wake_word_enabled: bool,
    #[serde(default = "default_wake_word")]
    pub wake_word: String,
    #[serde(default = "default_wake_followup_secs")]
    pub wake_followup_secs: u32,
    /// Optional preferred microphone device name (`None` = auto-follow Windows system default mic).
    #[serde(default)]
    pub preferred_input_device: Option<String>,
}

impl SkydiveConfig {
    /// Returns `wake_followup_secs` clamped to the safe supported range `5..=60`.
    pub fn clamped_wake_followup_secs(&self) -> u32 {
        self.wake_followup_secs
            .clamp(WAKE_FOLLOWUP_MIN_SECS, WAKE_FOLLOWUP_MAX_SECS)
    }

    /// Returns the trimmed wake word, falling back to `"sky"` when blank.
    pub fn effective_wake_word(&self) -> &str {
        let trimmed = self.wake_word.trim();
        if trimmed.is_empty() {
            "sky"
        } else {
            trimmed
        }
    }
}

impl Default for SkydiveConfig {
    fn default() -> Self {
        Self {
            mode: AgentMode::Guide,
            brain_provider: BrainProvider::AntigravityAcp,
            agy_fast_model: "gemini-4-hydrogen-low".to_string(),
            agy_deep_model: "gemini-4-neon-high".to_string(),
            deepseek_api_key: String::new(),
            deepseek_model: default_deepseek_model(),
            deepseek_base_url: String::new(),
            deepseek_vision_mode: DeepSeekVisionMode::Auto,
            domestic_vendor: DomesticVendor::QwenOmniRealtime,
            domestic_api_key: String::new(),
            domestic_endpoint: String::new(),
            gemini_api_key: String::new(),
            gemini_live_model: "gemini-live-1".to_string(),
            voice_trigger: VoiceTriggerMode::PushToTalkRightAlt,
            capture_protected: false,
            ptt_hotkey: PttHotkeySpec::default(),
            wake_word_enabled: default_true(),
            wake_word: default_wake_word(),
            wake_followup_secs: default_wake_followup_secs(),
            preferred_input_device: None,
        }
    }
}

/// Snapshot of runtime status pushed to the top dynamic capsule.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeSnapshot {
    pub state: AgentState,
    pub mode: AgentMode,
    pub brain_provider: BrainProvider,
    pub subtitle: String,
    #[serde(default)]
    pub capture_protected: bool,
    pub emergency_armed: bool,
    pub hook_active: bool,
    pub elevation: ElevationStatus,
    pub pending_confirmation: Option<DangerConfirmationRequest>,
    pub ipc_port: u16,
    #[serde(default)]
    pub mic_muted: bool,
    #[serde(default)]
    pub wake_state: WakeState,
    #[serde(default)]
    pub wake_window_remaining_secs: u32,
    #[serde(default)]
    pub foreground_protection: Option<ForegroundProtectionNotice>,
    #[serde(default)]
    pub asr_engine: String,
    /// Currently active OS microphone input device name opened by the voice capture engine.
    #[serde(default)]
    pub active_input_device: Option<String>,
}

/// Authenticated local IPC request from `skydive-mcp` thin proxy to the single Tauri engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum LocalIpcRequest {
    Ping,
    GetStatus,
    ObserveScreen {
        #[serde(default)]
        include_image: bool,
    },
    Overlay { command: OverlayCommand },
    ExecuteBatch { batch: ActionBatch },
    EmergencyStop { reason: StopReason },
}

/// Authenticated local IPC response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalIpcResponse {
    pub ok: bool,
    pub message: String,
    pub payload: Option<serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_command_roundtrips_json() {
        let cmd = OverlayCommand::HighlightBox {
            id: "box-1".into(),
            rect: ScreenRect {
                x: 100,
                y: 200,
                width: 300,
                height: 80,
            },
            label: Some("点击这里".into()),
            tone: OverlayTone::Guide,
            duration_ms: Some(3000),
        };
        let raw = serde_json::to_string(&cmd).unwrap();
        let parsed: OverlayCommand = serde_json::from_str(&raw).unwrap();
        match parsed {
            OverlayCommand::HighlightBox { id, rect, .. } => {
                assert_eq!(id, "box-1");
                assert_eq!(rect.center(), ScreenPoint { x: 250, y: 240 });
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn observe_screen_ipc_request_roundtrips_and_defaults() {
        let req = LocalIpcRequest::ObserveScreen {
            include_image: true,
        };
        let raw = serde_json::to_string(&req).unwrap();
        let parsed: LocalIpcRequest = serde_json::from_str(&raw).unwrap();
        assert!(matches!(
            parsed,
            LocalIpcRequest::ObserveScreen {
                include_image: true
            }
        ));

        let minimal: LocalIpcRequest =
            serde_json::from_str(r#"{"op":"observe_screen"}"#).unwrap();
        assert!(matches!(
            minimal,
            LocalIpcRequest::ObserveScreen {
                include_image: false
            }
        ));
    }

    #[test]
    fn new_desktop_actions_and_continue_after_roundtrip() {
        let batch = ActionBatch {
            batch_id: "b-sys".into(),
            intent: "打开QQ音乐并播放".into(),
            target_window_title: None,
            actions: vec![
                DesktopAction::LaunchApp {
                    name: "qqmusic".into(),
                    args: vec![],
                },
                DesktopAction::FocusWindow {
                    title_contains: "QQ音乐".into(),
                },
                DesktopAction::OpenUrl {
                    url: "https://example.com".into(),
                },
                DesktopAction::MediaControl {
                    command: MediaCommand::PlayPause,
                    target_app: None,
                },
                DesktopAction::MediaControl {
                    command: MediaCommand::Play,
                    target_app: Some("qqmusic".into()),
                },
                DesktopAction::MediaControl {
                    command: MediaCommand::Pause,
                    target_app: Some("msedge".into()),
                },
                DesktopAction::Drag {
                    from: ScreenPoint { x: 100, y: 120 },
                    to: ScreenPoint { x: 400, y: 360 },
                    button: MouseButton::Left,
                    duration_ms: 280,
                },
                DesktopAction::DrawPath {
                    points: vec![
                        ScreenPoint { x: 100, y: 100 },
                        ScreenPoint { x: 200, y: 150 },
                        ScreenPoint { x: 300, y: 100 },
                    ],
                    button: MouseButton::Left,
                    duration_ms: 500,
                },
            ],
            risk_hint: RiskLevel::Safe,
            continue_after: true,
        };
        let raw = serde_json::to_string(&batch).unwrap();
        let parsed: ActionBatch = serde_json::from_str(&raw).unwrap();
        assert!(parsed.continue_after);
        assert_eq!(parsed.actions.len(), 8);

        // Verify backward compatibility when `args`, `target_app`, `button`, `duration_ms`, and `continue_after` are omitted.
        let legacy_json = r#"{
            "batch_id": "legacy",
            "intent": "open app",
            "target_window_title": null,
            "actions": [
                {"action": "launch_app", "name": "notepad"},
                {"action": "media_control", "command": "volume_up"},
                {"action": "media_control", "command": "play", "target_app": "qqmusic"},
                {"action": "drag", "from": {"x": 10, "y": 20}, "to": {"x": 50, "y": 60}},
                {"action": "draw_path", "points": [{"x": 1, "y": 2}, {"x": 3, "y": 4}]}
            ],
            "risk_hint": "safe"
        }"#;
        let legacy: ActionBatch = serde_json::from_str(legacy_json).unwrap();
        assert!(!legacy.continue_after);
        assert!(matches!(
            &legacy.actions[0],
            DesktopAction::LaunchApp { name, args } if name == "notepad" && args.is_empty()
        ));
        assert!(matches!(
            &legacy.actions[1],
            DesktopAction::MediaControl {
                command: MediaCommand::VolumeUp,
                target_app: None,
            }
        ));
        assert!(matches!(
            &legacy.actions[2],
            DesktopAction::MediaControl {
                command: MediaCommand::Play,
                target_app: Some(app),
            } if app == "qqmusic"
        ));
        assert!(matches!(
            &legacy.actions[3],
            DesktopAction::Drag {
                button: MouseButton::Left,
                duration_ms: 320,
                ..
            }
        ));
        assert!(matches!(
            &legacy.actions[4],
            DesktopAction::DrawPath {
                button: MouseButton::Left,
                duration_ms: 600,
                ..
            }
        ));
    }

    #[test]
    fn screen_frame_summary_image_dimensions_default_and_roundtrip() {
        let legacy_json = r#"{
            "width": 2560,
            "height": 1600,
            "scale_factor": 1.5,
            "foreground_title": "Paint",
            "foreground_elevated": false,
            "elements": [],
            "image_base64": null,
            "image_mime": null,
            "captured_at_ms": 123456
        }"#;
        let parsed: ScreenFrameSummary = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.image_width, None);
        assert_eq!(parsed.image_height, None);

        let with_dims = ScreenFrameSummary {
            image_width: Some(1280),
            image_height: Some(800),
            ..parsed
        };
        let encoded = serde_json::to_string(&with_dims).unwrap();
        let decoded: ScreenFrameSummary = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.image_width, Some(1280));
        assert_eq!(decoded.image_height, Some(800));
    }

    #[test]
    fn skydive_config_default_uses_gemini_4_hydrogen_low_fast_model() {
        let cfg = SkydiveConfig::default();
        assert_eq!(cfg.agy_fast_model, "gemini-4-hydrogen-low");
        assert_eq!(cfg.agy_deep_model, "gemini-4-neon-high");
        assert_eq!(cfg.ptt_hotkey, PttHotkeySpec::right_alt());
        assert!(cfg.wake_word_enabled);
        assert_eq!(cfg.wake_word, "sky");
        assert_eq!(cfg.wake_followup_secs, 15);
        assert_eq!(cfg.preferred_input_device, None);
    }

    #[test]
    fn ptt_hotkey_default_is_right_alt_only() {
        let spec = PttHotkeySpec::default();
        assert_eq!(spec, PttHotkeySpec::right_alt());
        assert_eq!(spec.vk_code, 0xA5);
        assert!(spec.modifiers.is_empty());
        assert_eq!(spec.label, "右 Alt");
        assert_eq!(spec.canonical_label(), "右 Alt");
        assert!(spec.involves_alt());
        assert!(!spec.is_mouse_side_button());
        assert!(spec.validate().is_ok());
    }

    #[test]
    fn ptt_hotkey_validate_rejects_unsafe_and_left_alt() {
        let rejected_cases = [
            // Left Alt (bare & with modifier) and generic Alt
            (0xA4, vec![]),
            (0xA4, vec![HotkeyModifier::Ctrl]),
            (0x12, vec![]),
            // Esc, Enter, LButton, RButton, zero, out-of-range
            (0x1B, vec![]),
            (0x0D, vec![]),
            (0x0D, vec![HotkeyModifier::Ctrl]),
            (0x01, vec![]),
            (0x01, vec![HotkeyModifier::Ctrl]),
            (0x02, vec![]),
            (0x00, vec![]),
            (0x100, vec![]),
            // Bare letters, digits, space
            (0x20, vec![]),
            (0x30, vec![]),
            (0x39, vec![]),
            (0x41, vec![]),
            (0x5A, vec![]),
            // Bare left modifiers, Win, editing keys
            (0xA0, vec![]),
            (0xA2, vec![]),
            (0x5B, vec![]),
            (0x5C, vec![]),
            (0x08, vec![]),
            (0x09, vec![]),
        ];

        for (vk_code, modifiers) in rejected_cases {
            let spec = PttHotkeySpec {
                vk_code,
                modifiers,
                label: String::new(),
            };
            assert!(
                spec.validate().is_err(),
                "expected hotkey vk=0x{vk_code:02X} modifiers={:?} to be rejected",
                spec.modifiers
            );
        }
    }

    #[test]
    fn ptt_hotkey_validate_accepts_safe_keys_and_combos() {
        let allowed_bare = [
            0xA5, // Right Alt
            0xA3, // Right Ctrl
            0x14, // CapsLock
            0x2D, // Insert
            0x13, // Pause
            0x91, // ScrollLock
            0x5D, // Apps
            0x05, // Mouse XButton1
            0x06, // Mouse XButton2
        ];
        for vk_code in allowed_bare {
            let spec = PttHotkeySpec {
                vk_code,
                modifiers: vec![],
                label: String::new(),
            };
            assert!(
                spec.validate().is_ok(),
                "expected bare vk=0x{vk_code:02X} to be accepted"
            );
        }

        // All function keys F1..=F24
        for vk_code in 0x70..=0x87 {
            let spec = PttHotkeySpec {
                vk_code,
                modifiers: vec![],
                label: String::new(),
            };
            assert!(spec.validate().is_ok());
        }

        // Safe modifier + key combos
        let ctrl_space = PttHotkeySpec {
            vk_code: 0x20,
            modifiers: vec![HotkeyModifier::Ctrl],
            label: String::new(),
        };
        assert!(ctrl_space.validate().is_ok());
        assert!(!ctrl_space.involves_alt());

        let ctrl_shift_a = PttHotkeySpec {
            vk_code: 0x41,
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            label: String::new(),
        };
        assert!(ctrl_shift_a.validate().is_ok());

        let alt_space = PttHotkeySpec {
            vk_code: 0x20,
            modifiers: vec![HotkeyModifier::Alt],
            label: String::new(),
        };
        assert!(alt_space.validate().is_ok());
        assert!(alt_space.involves_alt());

        let x1 = PttHotkeySpec {
            vk_code: 0x05,
            modifiers: vec![],
            label: String::new(),
        };
        let x2 = PttHotkeySpec {
            vk_code: 0x06,
            modifiers: vec![],
            label: String::new(),
        };
        assert!(x1.is_mouse_side_button());
        assert!(x2.is_mouse_side_button());
        assert!(!x1.involves_alt());
    }

    #[test]
    fn ptt_hotkey_canonical_labels_and_normalization() {
        let cases = [
            (0xA5, vec![], "右 Alt"),
            (0xA3, vec![], "右 Ctrl"),
            (0x14, vec![], "CapsLock"),
            (0x71, vec![], "F2"),
            (0x87, vec![], "F24"),
            (0x05, vec![], "鼠标后退侧键"),
            (0x06, vec![], "鼠标前进侧键"),
            (0x20, vec![HotkeyModifier::Ctrl], "Ctrl + 空格"),
            (
                0x41,
                vec![
                    HotkeyModifier::Shift,
                    HotkeyModifier::Ctrl,
                    HotkeyModifier::Ctrl,
                ],
                "Ctrl + Shift + A",
            ),
        ];

        for (vk_code, modifiers, expected_label) in cases {
            let spec = PttHotkeySpec {
                vk_code,
                modifiers,
                label: String::new(),
            };
            assert_eq!(spec.canonical_label(), expected_label);
            let normalized = spec.normalized();
            assert_eq!(normalized.label, expected_label);
        }

        // Verify serde representation of HotkeyModifier is snake_case
        let raw = serde_json::to_string(&HotkeyModifier::Ctrl).unwrap();
        assert_eq!(raw, r#""ctrl""#);
    }

    #[test]
    fn skydive_config_legacy_json_deserializes_with_v23_defaults() {
        let legacy_json = r#"{
            "mode": "act",
            "brain_provider": "antigravity_acp",
            "agy_fast_model": "gemini-helium-low",
            "agy_deep_model": "gemini-4-neon-high",
            "domestic_vendor": "qwen_omni_realtime",
            "domestic_api_key": "",
            "domestic_endpoint": "",
            "gemini_api_key": "",
            "gemini_live_model": "gemini-live-1",
            "voice_trigger": "hands_free_vad",
            "capture_protected": true
        }"#;

        let mut cfg: SkydiveConfig = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(cfg.mode, AgentMode::Act);
        assert_eq!(cfg.voice_trigger, VoiceTriggerMode::HandsFreeVad);
        assert_eq!(cfg.agy_fast_model, "gemini-helium-low");
        assert_eq!(cfg.ptt_hotkey, PttHotkeySpec::right_alt());
        assert!(cfg.wake_word_enabled);
        assert_eq!(cfg.wake_word, "sky");
        assert_eq!(cfg.wake_followup_secs, 15);
        assert_eq!(cfg.preferred_input_device, None);
        assert_eq!(cfg.clamped_wake_followup_secs(), 15);
        assert_eq!(cfg.effective_wake_word(), "sky");

        cfg.wake_followup_secs = 2;
        assert_eq!(cfg.clamped_wake_followup_secs(), 5);
        cfg.wake_followup_secs = 120;
        assert_eq!(cfg.clamped_wake_followup_secs(), 60);

        cfg.wake_word = "   ".to_string();
        assert_eq!(cfg.effective_wake_word(), "sky");
        cfg.wake_word = " Sky ".to_string();
        assert_eq!(cfg.effective_wake_word(), "Sky");
    }

    #[test]
    fn runtime_snapshot_legacy_json_and_v23_fields_roundtrip() {
        let legacy_json = r#"{
            "state": "idle",
            "mode": "guide",
            "brain_provider": "antigravity_acp",
            "subtitle": "就绪",
            "capture_protected": true,
            "emergency_armed": true,
            "hook_active": true,
            "elevation": {
                "foreground_title": "Desktop",
                "foreground_elevated": false,
                "self_elevated": false
            },
            "pending_confirmation": null,
            "ipc_port": 49152
        }"#;

        let parsed: RuntimeSnapshot = serde_json::from_str(legacy_json).unwrap();
        assert!(!parsed.mic_muted);
        assert_eq!(parsed.wake_state, WakeState::Off);
        assert_eq!(parsed.wake_window_remaining_secs, 0);
        assert_eq!(parsed.foreground_protection, None);
        assert_eq!(parsed.asr_engine, "");
        assert_eq!(parsed.active_input_device, None);

        let updated = RuntimeSnapshot {
            mic_muted: true,
            wake_state: WakeState::Active,
            wake_window_remaining_secs: 12,
            foreground_protection: Some(ForegroundProtectionNotice {
                kind: ForegroundProtectionKind::FullscreenExclusiveGame,
                window_title: "Counter-Strike 2".to_string(),
                message: "检测到全屏独占游戏，已暂停画面叠加与自动点击".to_string(),
                blocked_action: true,
            }),
            asr_engine: "sensevoice-small-int8".to_string(),
            active_input_device: Some("HyperX Virtual Surround Sound".to_string()),
            ..parsed
        };
        let encoded = serde_json::to_string(&updated).unwrap();
        assert!(encoded.contains(r#""wake_state":"active""#));
        assert!(encoded.contains(r#""kind":"fullscreen_exclusive_game""#));

        let decoded: RuntimeSnapshot = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.mic_muted);
        assert_eq!(decoded.wake_state, WakeState::Active);
        assert_eq!(decoded.wake_window_remaining_secs, 12);
        assert_eq!(decoded.asr_engine, "sensevoice-small-int8");
        assert_eq!(
            decoded.active_input_device.as_deref(),
            Some("HyperX Virtual Surround Sound")
        );
        assert_eq!(decoded.foreground_protection, updated.foreground_protection);

        // Verify blocked_action defaults to false when omitted in JSON
        let minimal_notice: ForegroundProtectionNotice = serde_json::from_str(
            r#"{
                "kind": "protected_security_control",
                "window_title": "银行网银密码框",
                "message": "受保护的安全控件无法自动输入"
            }"#,
        )
        .unwrap();
        assert_eq!(
            minimal_notice.kind,
            ForegroundProtectionKind::ProtectedSecurityControl
        );
        assert!(!minimal_notice.blocked_action);
    }

    #[test]
    fn deepseek_provider_serde_routing_helpers_and_legacy_config_defaults() {
        let encoded = serde_json::to_string(&BrainProvider::DeepSeek).unwrap();
        assert_eq!(encoded, r#""deepseek""#);
        let decoded: BrainProvider = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, BrainProvider::DeepSeek);

        assert!(BrainProvider::AntigravityAcp.uses_local_voice_pipeline());
        assert!(BrainProvider::DeepSeek.uses_local_voice_pipeline());
        assert!(!BrainProvider::DomesticRealtime.uses_local_voice_pipeline());
        assert!(!BrainProvider::GoogleGeminiLive.uses_local_voice_pipeline());

        assert!(!BrainProvider::AntigravityAcp.is_realtime_websocket());
        assert!(!BrainProvider::DeepSeek.is_realtime_websocket());
        assert!(BrainProvider::DomesticRealtime.is_realtime_websocket());
        assert!(BrainProvider::GoogleGeminiLive.is_realtime_websocket());

        // Legacy config JSON without deepseek_* fields must deserialize cleanly with defaults
        let legacy_json = r#"{
            "mode": "act",
            "brain_provider": "antigravity_acp",
            "agy_fast_model": "gemini-4-hydrogen-low",
            "agy_deep_model": "gemini-4-neon-high",
            "domestic_vendor": "qwen_omni_realtime",
            "domestic_api_key": "",
            "domestic_endpoint": "",
            "gemini_api_key": "",
            "gemini_live_model": "gemini-live-1",
            "voice_trigger": "push_to_talk_right_alt",
            "capture_protected": true
        }"#;
        let parsed: SkydiveConfig = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.deepseek_api_key, "");
        assert_eq!(parsed.deepseek_model, "deepseek-flash");
        assert_eq!(parsed.deepseek_base_url, "");
        assert_eq!(parsed.deepseek_vision_mode, DeepSeekVisionMode::Auto);
        assert_eq!(parsed.preferred_input_device, None);

        for (mode, expected_json) in [
            (DeepSeekVisionMode::Auto, r#""auto""#),
            (DeepSeekVisionMode::ForceOn, r#""force_on""#),
            (DeepSeekVisionMode::TextOnly, r#""text_only""#),
        ] {
            let s = serde_json::to_string(&mode).unwrap();
            assert_eq!(s, expected_json);
            let d: DeepSeekVisionMode = serde_json::from_str(&s).unwrap();
            assert_eq!(d, mode);
        }
    }

    #[test]
    fn preferred_and_active_input_device_roundtrip_and_default_to_none() {
        // 1. SkydiveConfig default (`None`) round-trips cleanly.
        let default_cfg = SkydiveConfig::default();
        assert_eq!(default_cfg.preferred_input_device, None);
        let default_json = serde_json::to_string(&default_cfg).unwrap();
        let decoded_default: SkydiveConfig = serde_json::from_str(&default_json).unwrap();
        assert_eq!(decoded_default.preferred_input_device, None);

        // 2. Explicit `Some("HyperX Virtual Surround Sound")` round-trips cleanly.
        let custom_cfg = SkydiveConfig {
            preferred_input_device: Some("HyperX Virtual Surround Sound".to_string()),
            ..SkydiveConfig::default()
        };
        let custom_json = serde_json::to_string(&custom_cfg).unwrap();
        assert!(custom_json.contains(r#""preferred_input_device":"HyperX Virtual Surround Sound""#));
        let decoded_custom: SkydiveConfig = serde_json::from_str(&custom_json).unwrap();
        assert_eq!(
            decoded_custom.preferred_input_device.as_deref(),
            Some("HyperX Virtual Surround Sound")
        );

        // 3. RuntimeSnapshot `active_input_device` round-trips both `None` and `Some(...)`.
        let snap_none = RuntimeSnapshot {
            state: AgentState::Idle,
            mode: AgentMode::Act,
            brain_provider: BrainProvider::AntigravityAcp,
            subtitle: "就绪".to_string(),
            capture_protected: false,
            emergency_armed: true,
            hook_active: true,
            elevation: ElevationStatus {
                foreground_title: "Desktop".to_string(),
                foreground_elevated: false,
                self_elevated: false,
            },
            pending_confirmation: None,
            ipc_port: 49152,
            mic_muted: false,
            wake_state: WakeState::Off,
            wake_window_remaining_secs: 0,
            foreground_protection: None,
            asr_engine: String::new(),
            active_input_device: None,
        };
        let snap_none_json = serde_json::to_string(&snap_none).unwrap();
        let decoded_snap_none: RuntimeSnapshot = serde_json::from_str(&snap_none_json).unwrap();
        assert_eq!(decoded_snap_none.active_input_device, None);

        let snap_some = RuntimeSnapshot {
            active_input_device: Some("HyperX Virtual Surround Sound".to_string()),
            ..snap_none
        };
        let snap_some_json = serde_json::to_string(&snap_some).unwrap();
        assert!(snap_some_json.contains(r#""active_input_device":"HyperX Virtual Surround Sound""#));
        let decoded_snap_some: RuntimeSnapshot = serde_json::from_str(&snap_some_json).unwrap();
        assert_eq!(
            decoded_snap_some.active_input_device.as_deref(),
            Some("HyperX Virtual Surround Sound")
        );
    }
}

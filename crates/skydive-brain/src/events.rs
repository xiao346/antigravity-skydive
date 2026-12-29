//! Core event, input, and error types shared across all pluggable brains.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use skydive_protocol::{
    ActionBatch, AgentState, BrainProvider, DesktopAction, OverlayCommand, ScreenFrameSummary,
    SkydiveConfig,
};
use thiserror::Error;

/// Errors returned by `skydive-brain` backends and manager.
#[derive(Debug, Error)]
pub enum BrainError {
    #[error("brain provider {0:?} is not connected")]
    NotConnected(BrainProvider),
    #[error("configuration missing: {0}")]
    MissingConfig(String),
    #[error("local `agy` binary not found; install Antigravity CLI or check PATH")]
    AgyNotFound,
    #[error("process I/O error: {0}")]
    ProcessIo(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("websocket error: {0}")]
    WebSocket(String),
    #[error("request cancelled")]
    Cancelled,
    #[error("operation timed out: {0}")]
    Timeout(String),
}

/// Directive controlling the floating liquid-glass caption size beneath the Siri orb.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptionScaleDirective {
    Bigger,
    Smaller,
    SuperBig,
    Reset,
}

impl CaptionScaleDirective {
    /// Crisp, natural confirmation text shown in the caption.
    pub fn default_reply(&self) -> &'static str {
        match self {
            Self::Bigger => "字放大了一档。",
            Self::Smaller => "字调小了一档。",
            Self::SuperBig => "调到超大号了。",
            Self::Reset => "恢复默认字号了。",
        }
    }
}

/// Unified asynchronous events emitted by every brain backend to the desktop app.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrainEvent {
    /// Incremental streaming reply text for live liquid-glass captions.
    TextDelta(String),
    /// Completed speakable clause emitted during streaming so TTS begins immediately
    /// while the rest of the reply and `<skydive_plan>` are still arriving.
    SpeakClause(String),
    /// Completed clean natural-language reply text for the current turn.
    FinalReply(String),
    /// Transparent 144Hz canvas overlay instruction (HighlightBox, Arrow, Callout, Clear).
    Overlay(OverlayCommand),
    /// Multi-step desktop action batch ready for `skydive-input` (always passes local safety guard).
    ExecuteBatch(ActionBatch),
    /// Single safe desktop action emitted incrementally during `<skydive_plan>` streaming
    /// for confirmed multi-action batches so execution begins before the full JSON finishes.
    StreamedAction {
        batch_id: String,
        intent: String,
        target_window_title: Option<String>,
        action: DesktopAction,
        is_first: bool,
    },
    /// Sentinel signaling that all incrementally streamed actions for `batch_id` have been emitted.
    StreamedBatchEnd {
        batch_id: String,
        intent: String,
        continue_after: bool,
    },
    /// Automatic caption size adjustment directive ("字大一点 / 超大 / super big").
    ResizeCaption(CaptionScaleDirective),
    /// Agent lifecycle state update driving the Siri glass orb animation.
    Status(AgentState),
    /// Native 24kHz mono signed 16-bit PCM audio chunk from realtime voice models.
    AudioOutPcm24k(Vec<i16>),
    /// Request from a realtime voice model (Gemini Live / Domestic Realtime) to delegate
    /// heavy coding/file/terminal tasks to local Antigravity (`agy acp` deep model).
    DelegateToAntigravity {
        prompt: String,
        reason: Option<String>,
    },
    /// Non-fatal or turn-level error message suitable for user-friendly caption display.
    Error(String),
}

/// Input payload for a single multimodal turn (text, inline audio WAV, and/or screen snapshot).
#[derive(Debug, Clone, Default)]
pub struct BrainTurnInput {
    /// User text prompt (typed in capsule or already transcribed).
    pub text: Option<String>,
    /// Inline 16kHz mono WAV audio bytes (from Right Alt PTT or VAD utterance).
    pub audio_wav: Option<Vec<u8>>,
    /// Latest visual + UI Automation accessibility snapshot (with SoM elements & optional JPEG).
    pub screen: Option<ScreenFrameSummary>,
    /// Optional working directory for coding/file tasks routed to `agy acp`.
    pub cwd: Option<String>,
}

impl BrainTurnInput {
    pub fn text(prompt: impl Into<String>) -> Self {
        Self {
            text: Some(prompt.into()),
            ..Default::default()
        }
    }

    pub fn audio_wav(wav: Vec<u8>) -> Self {
        Self {
            audio_wav: Some(wav),
            ..Default::default()
        }
    }

    pub fn with_screen(mut self, screen: Option<ScreenFrameSummary>) -> Self {
        self.screen = screen;
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }
}

/// Common async interface implemented by all three pluggable brains.
#[async_trait]
pub trait BrainSession: Send + Sync {
    /// Which provider slot this session implements.
    fn provider(&self) -> BrainProvider;

    /// Whether the underlying process or WebSocket session is currently live.
    async fn is_connected(&self) -> bool;

    /// Submit a text and/or inline WAV turn accompanied by an optional screen snapshot.
    async fn send_turn(&self, input: BrainTurnInput) -> Result<(), BrainError>;

    /// Stream live 16kHz mono PCM audio chunks (used by realtime WebSocket brains).
    async fn push_audio_pcm16k(&self, samples: &[i16]) -> Result<(), BrainError>;

    /// Push a fresh screen snapshot (updates SoM lookup table and sends JPEG to realtime brains).
    async fn push_screen_frame(&self, frame: ScreenFrameSummary) -> Result<(), BrainError>;

    /// Immediately cancel an in-flight turn (wired to 1ms emergency stop and voice barge-in).
    async fn cancel(&self) -> Result<(), BrainError>;

    /// Apply updated configuration (model IDs, endpoints, API keys).
    async fn update_config(&self, cfg: SkydiveConfig) -> Result<(), BrainError>;

    /// Cleanly shut down child processes or WebSocket tasks.
    async fn shutdown(&self) -> Result<(), BrainError>;
}

/// Validates whether the selected brain slot has all required settings.
pub fn validate_brain_config(cfg: &SkydiveConfig) -> Result<(), BrainError> {
    match cfg.brain_provider {
        BrainProvider::AntigravityAcp => Ok(()),
        BrainProvider::DomesticRealtime => {
            if cfg.domestic_api_key.trim().is_empty() {
                Err(BrainError::MissingConfig(
                    "请填写国内实时语音模型的 API Key（阿里云百炼 / 智谱）".into(),
                ))
            } else {
                Ok(())
            }
        }
        BrainProvider::GoogleGeminiLive => {
            if cfg.gemini_api_key.trim().is_empty() {
                Err(BrainError::MissingConfig(
                    "请填写 Google AI Studio 的 Gemini API Key".into(),
                ))
            } else {
                Ok(())
            }
        }
    }
}

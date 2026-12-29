//! Unified pluggable 3-brain coordinator (`BrainManager`).
//!
//! Owns all three backends (`AntigravityAcpBrain`, `DomesticRealtimeBrain`,
//! `GoogleGeminiLiveBrain`), supports hot-switching at runtime without restarting
//! the app, exposes a single `UnboundedReceiver<BrainEvent>` stream, and
//! automatically bridges `delegate_to_antigravity` requests from realtime models
//! into the local `agy acp` deep model.
//!
//! Safe to construct from synchronous contexts (such as `fn main()` or Tauri `setup()`
//! outside a Tokio runtime): the internal realtime-event bridge spawns automatically
//! if a Tokio runtime is active at construction time, or lazily on the first async call.

use crate::acp::AntigravityAcpBrain;
use crate::deepseek::DeepSeekBrain;
use crate::domestic::DomesticRealtimeBrain;
use crate::events::{
    validate_brain_config, BrainError, BrainEvent, BrainSession, BrainTurnInput,
};
use crate::fast_path::{
    is_exact_fast_voice_command, try_fast_local_command_with_prefs, FastActionPlan,
};
use crate::gemini_live::GoogleGeminiLiveBrain;
use crate::memory::MemoryStore;
use crate::router::{IntentRoute, ModelTier, SuggestedIntent};
use skydive_protocol::{AgentState, BrainProvider, ScreenFrameSummary, SkydiveConfig};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::mpsc;
use tracing::{info, warn};

/// Cloneable thread-safe controller managing all 3 pluggable brains behind one event stream.
#[derive(Clone)]
pub struct BrainManager {
    inner: Arc<BrainManagerInner>,
}

struct BrainManagerInner {
    config: StdMutex<SkydiveConfig>,
    memory: MemoryStore,
    acp: Arc<AntigravityAcpBrain>,
    deepseek: Arc<DeepSeekBrain>,
    domestic: Arc<DomesticRealtimeBrain>,
    gemini: Arc<GoogleGeminiLiveBrain>,
    latest_screen: Arc<StdMutex<Option<ScreenFrameSummary>>>,
    events_tx: mpsc::UnboundedSender<BrainEvent>,
    /// Held until a Tokio runtime is available so `BrainManager::new` never panics in sync code.
    pending_bridge_rx: StdMutex<Option<mpsc::UnboundedReceiver<BrainEvent>>>,
}

impl BrainManager {
    /// Creates a new `BrainManager` using the current process working directory for `agy acp`.
    /// Safe to call from synchronous code outside a Tokio runtime.
    pub fn new(config: SkydiveConfig) -> (Self, mpsc::UnboundedReceiver<BrainEvent>) {
        let cwd = std::env::current_dir()
            .ok()
            .and_then(|p| p.to_str().map(ToString::to_string))
            .unwrap_or_else(|| ".".to_string());
        Self::with_cwd(config, cwd)
    }

    /// Creates a new `BrainManager` with an explicit default working directory for `agy acp`,
    /// automatically loading persistent multi-turn memory from `%LOCALAPPDATA%\AntigravitySkydive\memory.json`.
    /// Safe to call from synchronous code outside a Tokio runtime.
    pub fn with_cwd(
        config: SkydiveConfig,
        default_cwd: impl Into<String>,
    ) -> (Self, mpsc::UnboundedReceiver<BrainEvent>) {
        Self::with_cwd_and_memory(config, default_cwd, MemoryStore::load_default())
    }

    /// Creates a new `BrainManager` with an explicit default working directory and custom `MemoryStore`
    /// (ideal for isolated tests or portable profiles).
    pub fn with_cwd_and_memory(
        config: SkydiveConfig,
        default_cwd: impl Into<String>,
        memory: MemoryStore,
    ) -> (Self, mpsc::UnboundedReceiver<BrainEvent>) {
        let (public_tx, public_rx) = mpsc::unbounded_channel::<BrainEvent>();
        let (backend_tx, backend_rx) = mpsc::unbounded_channel::<BrainEvent>();

        let acp = Arc::new(
            AntigravityAcpBrain::new(config.clone(), default_cwd, public_tx.clone())
                .with_memory(memory.clone()),
        );
        let deepseek = Arc::new(
            DeepSeekBrain::new(config.clone(), public_tx.clone()).with_memory(memory.clone()),
        );
        let domestic = Arc::new(
            DomesticRealtimeBrain::new(config.clone(), backend_tx.clone())
                .with_memory(memory.clone()),
        );
        let gemini = Arc::new(
            GoogleGeminiLiveBrain::new(config.clone(), backend_tx).with_memory(memory.clone()),
        );
        let latest_screen = Arc::new(StdMutex::new(None));

        let inner = Arc::new(BrainManagerInner {
            config: StdMutex::new(config),
            memory,
            acp,
            deepseek,
            domestic,
            gemini,
            latest_screen,
            events_tx: public_tx,
            pending_bridge_rx: StdMutex::new(Some(backend_rx)),
        });

        let mgr = Self { inner };
        // If already inside a Tokio runtime, start the bridge right away; otherwise it starts
        // lazily on the first async call without dropping any buffered events.
        mgr.ensure_bridge_started();

        (mgr, public_rx)
    }

    /// Starts the realtime-brain event/delegation bridge task if a Tokio runtime is active
    /// and the bridge has not been started yet.
    pub fn ensure_bridge_started(&self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(mut backend_rx) = self.inner.pending_bridge_rx.lock().unwrap().take() else {
            return;
        };

        let bridge_inner = Arc::clone(&self.inner);
        handle.spawn(async move {
            while let Some(ev) = backend_rx.recv().await {
                let maybe_delegate = match &ev {
                    BrainEvent::DelegateToAntigravity { prompt, reason } => {
                        Some((prompt.clone(), reason.clone()))
                    }
                    _ => None,
                };

                let _ = bridge_inner.events_tx.send(ev);

                if let Some((prompt, reason)) = maybe_delegate {
                    let acp_clone = Arc::clone(&bridge_inner.acp);
                    let cfg_snapshot = bridge_inner.config.lock().unwrap().clone();
                    let screen_snapshot = bridge_inner.latest_screen.lock().unwrap().clone();
                    let ev_tx = bridge_inner.events_tx.clone();

                    tokio::spawn(async move {
                        if let Some(r) = reason.filter(|s| !s.is_empty()) {
                            let _ = ev_tx.send(BrainEvent::TextDelta(format!(
                                "正在交由反重力深度处理：{r}\n"
                            )));
                        }
                        let deep_model = if cfg_snapshot.agy_deep_model.trim().is_empty() {
                            "gemini-4-neon-high".to_string()
                        } else {
                            cfg_snapshot.agy_deep_model.clone()
                        };
                        let route = IntentRoute {
                            intent: SuggestedIntent::CodeOrDeep,
                            model_tier: ModelTier::Deep,
                            target_model_id: deep_model,
                            attach_image: false,
                            caption_scale: None,
                            pure_caption_scale: false,
                        };
                        let input = BrainTurnInput::text(prompt).with_screen(screen_snapshot);
                        if let Err(e) = acp_clone.send_turn_with_route(input, route).await {
                            warn!("Delegated Antigravity ACP task failed: {e}");
                            let _ = ev_tx.send(BrainEvent::Error(e.friendly_zh_message()));
                            let _ = ev_tx.send(BrainEvent::Status(AgentState::Idle));
                        }
                    });
                }
            }
        });
    }

    /// Returns the currently selected brain provider slot.
    pub fn active_provider(&self) -> BrainProvider {
        self.inner.config.lock().unwrap().brain_provider
    }

    /// Returns a clone of the current configuration.
    pub fn config(&self) -> SkydiveConfig {
        self.inner.config.lock().unwrap().clone()
    }

    /// Validates current configuration for the active brain provider.
    pub fn validate_active_config(&self) -> Result<(), BrainError> {
        let cfg = self.config();
        validate_brain_config(&cfg)
    }

    /// Returns whether the currently active provider session is connected.
    pub async fn is_connected(&self) -> bool {
        self.ensure_bridge_started();
        match self.active_provider() {
            BrainProvider::AntigravityAcp => self.inner.acp.is_connected().await,
            BrainProvider::DeepSeek => self.inner.deepseek.is_connected().await,
            BrainProvider::DomesticRealtime => self.inner.domestic.is_connected().await,
            BrainProvider::GoogleGeminiLive => self.inner.gemini.is_connected().await,
        }
    }

    /// Submits a multimodal turn (text and/or inline WAV + optional screen snapshot) to the active brain.
    pub async fn submit_turn(&self, input: BrainTurnInput) -> Result<(), BrainError> {
        self.ensure_bridge_started();
        if let Some(frame) = &input.screen {
            *self.inner.latest_screen.lock().unwrap() = Some(frame.clone());
        }

        let cfg = self.config();
        validate_brain_config(&cfg)?;

        match cfg.brain_provider {
            BrainProvider::AntigravityAcp => self.inner.acp.send_turn(input).await,
            BrainProvider::DeepSeek => self.inner.deepseek.send_turn(input).await,
            BrainProvider::DomesticRealtime => self.inner.domestic.send_turn(input).await,
            BrainProvider::GoogleGeminiLive => self.inner.gemini.send_turn(input).await,
        }
    }

    /// Convenience helper for text-only or text+screen prompts typed in the orb capsule.
    pub async fn submit_text(
        &self,
        text: impl Into<String>,
        screen: Option<ScreenFrameSummary>,
    ) -> Result<(), BrainError> {
        self.submit_turn(BrainTurnInput::text(text).with_screen(screen))
            .await
    }

    /// Convenience helper for complete 16kHz WAV voice utterances (Right Alt PTT / VAD).
    pub async fn submit_audio_wav(
        &self,
        wav_bytes: Vec<u8>,
        screen: Option<ScreenFrameSummary>,
    ) -> Result<(), BrainError> {
        self.submit_turn(BrainTurnInput::audio_wav(wav_bytes).with_screen(screen))
            .await
    }

    /// Streams live 16kHz mono PCM audio chunks to the active realtime WebSocket brain.
    pub async fn push_audio_pcm16k(&self, samples: &[i16]) -> Result<(), BrainError> {
        self.ensure_bridge_started();
        match self.active_provider() {
            BrainProvider::AntigravityAcp => self.inner.acp.push_audio_pcm16k(samples).await,
            BrainProvider::DeepSeek => self.inner.deepseek.push_audio_pcm16k(samples).await,
            BrainProvider::DomesticRealtime => self.inner.domestic.push_audio_pcm16k(samples).await,
            BrainProvider::GoogleGeminiLive => self.inner.gemini.push_audio_pcm16k(samples).await,
        }
    }

    /// Pushes a fresh screen snapshot (updates SoM lookup table and feeds realtime WebSocket video).
    pub async fn push_screen_frame(&self, frame: ScreenFrameSummary) -> Result<(), BrainError> {
        self.ensure_bridge_started();
        *self.inner.latest_screen.lock().unwrap() = Some(frame.clone());
        match self.active_provider() {
            BrainProvider::AntigravityAcp => self.inner.acp.push_screen_frame(frame).await,
            BrainProvider::DeepSeek => self.inner.deepseek.push_screen_frame(frame).await,
            BrainProvider::DomesticRealtime => self.inner.domestic.push_screen_frame(frame).await,
            BrainProvider::GoogleGeminiLive => self.inner.gemini.push_screen_frame(frame).await,
        }
    }

    /// Immediately cancels any in-flight turn across the active brain (async version).
    pub async fn cancel(&self) -> Result<(), BrainError> {
        self.cancel_now();
        Ok(())
    }

    /// Synchronous lock-free cancellation suitable for calling directly from the 1ms Win32 hook thread!
    pub fn cancel_now(&self) {
        self.inner.acp.cancel_now();
        self.inner.deepseek.cancel_now();
        self.inner.domestic.cancel_now();
        self.inner.gemini.cancel_now();
    }

    /// Hot-swaps configuration and switches brain providers cleanly without restarting the app.
    pub async fn update_config(&self, next: SkydiveConfig) -> Result<(), BrainError> {
        self.ensure_bridge_started();
        let prev_provider = {
            let mut cur = self.inner.config.lock().unwrap();
            let prev = cur.brain_provider;
            *cur = next.clone();
            prev
        };

        if prev_provider != next.brain_provider {
            info!(from = ?prev_provider, to = ?next.brain_provider, "Hot-switching active brain provider");
            match prev_provider {
                BrainProvider::DeepSeek => {
                    self.inner.deepseek.cancel_now();
                }
                BrainProvider::DomesticRealtime => {
                    let _ = self.inner.domestic.shutdown().await;
                }
                BrainProvider::GoogleGeminiLive => {
                    let _ = self.inner.gemini.shutdown().await;
                }
                BrainProvider::AntigravityAcp => {
                    // Keep `agy acp` warm in case realtime brains delegate coding tasks,
                    // just cancel any in-flight turn cleanly.
                    self.inner.acp.cancel_now();
                }
            }
        }

        self.inner.acp.update_config(next.clone()).await?;
        self.inner.deepseek.update_config(next.clone()).await?;
        self.inner.domestic.update_config(next.clone()).await?;
        self.inner.gemini.update_config(next).await?;
        Ok(())
    }

    /// Cleanly terminates persistent child processes and WebSocket sessions on app exit.
    pub async fn shutdown(&self) {
        let _ = self.inner.acp.shutdown().await;
        let _ = self.inner.deepseek.shutdown().await;
        let _ = self.inner.domestic.shutdown().await;
        let _ = self.inner.gemini.shutdown().await;
    }

    /// Pre-warms the active brain session silently in the background (no UI events emitted).
    /// - `AntigravityAcp`: connects `agy acp`, completes `initialize` + `session/new`,
    ///   and selects `agy_fast_model` so the very first user turn is already hot.
    /// - `DomesticRealtime` / `GoogleGeminiLive`: when a non-demo real API key is configured,
    ///   silently initiates the WebSocket TLS handshake + session setup in the background
    ///   (suppressing prewarm connection errors so no spurious UI alerts fire).
    pub async fn prewarm(&self) -> Result<(), BrainError> {
        self.ensure_bridge_started();
        let cfg = self.config();
        match cfg.brain_provider {
            BrainProvider::AntigravityAcp => self.inner.acp.prewarm().await,
            BrainProvider::DeepSeek => Ok(()),
            BrainProvider::DomesticRealtime => {
                if is_likely_real_api_key(&cfg.domestic_api_key)
                    && !self.inner.domestic.is_connected().await
                {
                    let domestic = Arc::clone(&self.inner.domestic);
                    tokio::spawn(async move {
                        let silence = [0i16; 160];
                        let _ = domestic.push_audio_pcm16k(&silence).await;
                    });
                }
                Ok(())
            }
            BrainProvider::GoogleGeminiLive => {
                if is_likely_real_api_key(&cfg.gemini_api_key)
                    && !self.inner.gemini.is_connected().await
                {
                    let gemini = Arc::clone(&self.inner.gemini);
                    tokio::spawn(async move {
                        let silence = [0i16; 160];
                        let _ = gemini.push_audio_pcm16k(&silence).await;
                    });
                }
                Ok(())
            }
        }
    }

    /// Direct access to the local `AntigravityAcpBrain` (e.g., for pre-warming at startup).
    pub fn acp_brain(&self) -> &Arc<AntigravityAcpBrain> {
        &self.inner.acp
    }

    /// Records a local fast-path turn (e.g. `"打开画板"`, `"搜周杰伦"`) into persistent memory
    /// with `synced_to_acp = false` so the very next LLM turn automatically sees it!
    pub fn record_local_turn(
        &self,
        user_text: &str,
        reply: &str,
        actions_summary: Option<&str>,
        active_window: Option<&str>,
    ) {
        self.inner.memory.record_turn(
            user_text,
            reply,
            actions_summary.map(ToString::to_string),
            active_window.map(ToString::to_string),
            false,
        );
    }

    /// Saves a deduplicated long-term user preference (preserved across conversation resets).
    pub fn remember_preference(&self, pref: impl Into<String>) -> bool {
        self.inner.memory.remember_preference(pref)
    }

    /// Clears recent conversation turns and resets live `agy acp` / realtime brain sessions so old
    /// context is truly gone, while preserving all long-term user `preferences`.
    pub async fn reset_conversation(&self) {
        self.inner.memory.reset_conversation();
        let _ = self.inner.acp.reset_session().await;
        let _ = self.inner.deepseek.shutdown().await;
        let _ = self.inner.domestic.shutdown().await;
        let _ = self.inner.gemini.shutdown().await;
    }

    /// Returns the number of recent turns currently stored in rolling conversation memory.
    pub fn memory_turn_count(&self) -> usize {
        self.inner.memory.turn_count()
    }

    /// Returns all persisted long-term user preferences.
    pub fn memory_preferences(&self) -> Vec<String> {
        self.inner.memory.preferences()
    }

    /// Direct access to the shared persistent `MemoryStore`.
    pub fn memory(&self) -> &MemoryStore {
        &self.inner.memory
    }

    /// Resolves everyday local fast-path commands while honoring remembered user preferences
    /// (such as defaulting generic music play to NetEase Cloud Music).
    pub fn try_fast_local_command(&self, text: &str) -> Option<FastActionPlan> {
        let prefs = self.memory_preferences();
        try_fast_local_command_with_prefs(text, &prefs)
    }

    /// Strict gate returning `true` ONLY when `text` is a 100% exact memory command, pure
    /// caption-scale directive, or local fast-path command (honoring remembered preferences).
    /// Ensures local voice STT never hijacks free-form speech away from raw WAV submission.
    pub fn is_exact_fast_voice_command(&self, text: &str) -> bool {
        let prefs = self.memory_preferences();
        is_exact_fast_voice_command(text, &prefs)
    }
}

/// Heuristic filter so silent background WS prewarm only opens real network connections
/// when the user configured a genuine API key (skipping empty or synthetic test/demo keys).
fn is_likely_real_api_key(key: &str) -> bool {
    let trimmed = key.trim();
    if trimmed.len() < 16 {
        return false;
    }
    let lower = trimmed.to_lowercase();
    !["demo", "test", "fake", "dummy", "placeholder", "example"]
        .iter()
        .any(|marker| lower.contains(marker))
}

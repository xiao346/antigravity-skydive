//! Google AI Studio Gemini Live (`BidiGenerateContent`) WebSocket brain (`GoogleGeminiLiveBrain`).
//!
//! Supports `gemini-live-1` / `gemini-live-duplex-1` with:
//! - Bidirectional 16kHz PCM audio input & 24kHz PCM audio output
//! - Real-time JPEG screen frame injection (`realtimeInput.video`)
//! - `START_OF_ACTIVITY_INTERRUPTS` voice barge-in
//! - Live output audio transcription streamed into glass captions
//! - Tool call/response loop (`draw_overlay`, `execute_batch`, `resize_caption`, `delegate_to_antigravity`)

use crate::events::{BrainError, BrainEvent, BrainSession, BrainTurnInput};
use crate::memory::{compose_instructions_with_memory, MemoryStore};
use crate::parser::{format_screen_context, parse_structured_response, SKYDIVE_SYSTEM_INSTRUCTION};
use crate::router::{detect_caption_scale, is_pure_caption_scale_request};
use crate::tools::{dispatch_tool_call, gemini_live_tool_definitions};
use crate::util::{base64_to_pcm16, pcm16_to_base64};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use skydive_protocol::{AgentState, BrainProvider, ScreenFrameSummary, SkydiveConfig};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

/// Google AI Studio BidiGenerateContent v1beta WebSocket base URL.
pub const GEMINI_LIVE_WS_BASE: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

/// Normalizes a Gemini Live model name into the `models/<name>` format expected by `setup.model`.
pub fn normalize_gemini_model_name(model: &str) -> String {
    let trimmed = model.trim();
    let effective = if trimmed.is_empty() {
        "gemini-live-1"
    } else {
        trimmed
    };
    if effective.starts_with("models/") {
        effective.to_string()
    } else {
        format!("models/{effective}")
    }
}

/// Builds the Gemini Live WebSocket URL carrying the Google AI Studio API key.
pub fn build_gemini_live_url(api_key: &str) -> String {
    format!("{GEMINI_LIVE_WS_BASE}?key={}", api_key.trim())
}

/// Builds the initial `BidiGenerateContent` `setup` handshake message with
/// `START_OF_ACTIVITY_INTERRUPTS`, live output transcription, and all 4 Skydive tools.
pub fn build_gemini_setup(model: &str, system_instruction: &str) -> Value {
    json!({
        "setup": {
            "model": normalize_gemini_model_name(model),
            "generationConfig": {
                "responseModalities": ["AUDIO"],
                "speechConfig": {
                    "voiceConfig": {
                        "prebuiltVoiceConfig": {
                            "voiceName": "Aoede"
                        }
                    }
                }
            },
            "systemInstruction": {
                "parts": [
                    { "text": system_instruction }
                ]
            },
            "outputAudioTranscription": {},
            "realtimeInputConfig": {
                "automaticActivityDetection": {
                    "disabled": false
                },
                "activityHandling": "START_OF_ACTIVITY_INTERRUPTS"
            },
            "tools": gemini_live_tool_definitions()
        }
    })
}

/// Builds a `realtimeInput` audio chunk carrying 16kHz mono PCM16 LE samples.
pub fn build_gemini_audio_chunk(pcm16k: &[i16]) -> Value {
    json!({
        "realtimeInput": {
            "audio": {
                "mimeType": "audio/pcm;rate=16000",
                "data": pcm16_to_base64(pcm16k)
            }
        }
    })
}

/// Builds a `realtimeInput` video/screen frame message carrying base64 JPEG/PNG bytes.
pub fn build_gemini_image_frame(image_b64: &str, mime_type: &str) -> Value {
    let mime = if mime_type.trim().is_empty() {
        "image/jpeg"
    } else {
        mime_type.trim()
    };
    json!({
        "realtimeInput": {
            "video": {
                "mimeType": mime,
                "data": image_b64
            }
        }
    })
}

/// Builds a `clientContent` user turn carrying text (and optional UI context).
pub fn build_gemini_client_content(text: &str) -> Value {
    json!({
        "clientContent": {
            "turns": [
                {
                    "role": "user",
                    "parts": [
                        { "text": text }
                    ]
                }
            ],
            "turnComplete": true
        }
    })
}

/// Builds a `toolResponse` message returning function execution results to Gemini Live.
pub fn build_gemini_tool_response(responses: Vec<(String, String, Value)>) -> Value {
    let fn_responses: Vec<Value> = responses
        .into_iter()
        .map(|(id, name, response)| {
            json!({
                "id": id,
                "name": name,
                "response": response
            })
        })
        .collect();

    json!({
        "toolResponse": {
            "functionResponses": fn_responses
        }
    })
}

/// Builds a client interruption signal (`activityStart`) triggering `START_OF_ACTIVITY_INTERRUPTS`.
pub fn build_gemini_interrupt() -> Value {
    json!({
        "realtimeInput": {
            "activityStart": {}
        }
    })
}

/// Parsed server frame from Gemini Live `BidiGenerateContent`.
#[derive(Debug, Clone)]
pub struct GeminiParsedServerEvent {
    pub events: Vec<BrainEvent>,
    pub replies: Vec<Value>,
}

/// Parses a single server JSON frame from Gemini Live into `BrainEvent`s and optional `toolResponse`.
pub fn parse_gemini_server_message(
    msg: &Value,
    screen: Option<&ScreenFrameSummary>,
    transcript_buf: &mut String,
) -> GeminiParsedServerEvent {
    let mut events = Vec::new();
    let mut replies = Vec::new();

    if msg.get("setupComplete").is_some() {
        events.push(BrainEvent::Status(AgentState::Idle));
        return GeminiParsedServerEvent { events, replies };
    }

    if let Some(sc) = msg.get("serverContent") {
        if sc.get("interrupted").and_then(Value::as_bool) == Some(true) {
            transcript_buf.clear();
            events.push(BrainEvent::Status(AgentState::Listening));
        }

        if let Some(out_tx) = sc
            .get("outputTranscription")
            .and_then(|t| t.get("text"))
            .and_then(Value::as_str)
        {
            if !out_tx.is_empty() {
                transcript_buf.push_str(out_tx);
                events.push(BrainEvent::TextDelta(out_tx.to_string()));
            }
        }

        if let Some(parts) = sc
            .get("modelTurn")
            .and_then(|mt| mt.get("parts"))
            .and_then(Value::as_array)
        {
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        transcript_buf.push_str(text);
                        events.push(BrainEvent::TextDelta(text.to_string()));
                    }
                }
                if let Some(inline) = part.get("inlineData") {
                    let mime = inline
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if mime.starts_with("audio/pcm") {
                        if let Some(data) = inline.get("data").and_then(Value::as_str) {
                            if let Ok(samples) = base64_to_pcm16(data) {
                                if !samples.is_empty() {
                                    events.push(BrainEvent::AudioOutPcm24k(samples));
                                }
                            }
                        }
                    }
                }
            }
        }

        if sc.get("turnComplete").and_then(Value::as_bool) == Some(true) {
            let completed = std::mem::take(transcript_buf);
            if !completed.trim().is_empty() {
                let parsed = parse_structured_response(&completed, screen);
                if let Some(scale) = parsed.caption_scale {
                    events.push(BrainEvent::ResizeCaption(scale));
                }
                if !parsed.reply.is_empty() {
                    events.push(BrainEvent::FinalReply(parsed.reply));
                }
                for cmd in parsed.overlay_commands {
                    events.push(BrainEvent::Overlay(cmd));
                }
                if let Some(batch) = parsed.action_batch {
                    events.push(BrainEvent::ExecuteBatch(batch));
                }
            }
            events.push(BrainEvent::Status(AgentState::Idle));
        }
    }

    if let Some(calls) = msg
        .get("toolCall")
        .and_then(|tc| tc.get("functionCalls"))
        .and_then(Value::as_array)
    {
        let mut tool_responses = Vec::new();
        for call in calls {
            let id = call.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            let name = call.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));

            let outcome = dispatch_tool_call(&name, &args, screen);
            events.extend(outcome.events);
            tool_responses.push((id, name, outcome.response_json));
        }
        if !tool_responses.is_empty() {
            replies.push(build_gemini_tool_response(tool_responses));
        }
    }

    if let Some(err) = msg.get("error") {
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Gemini Live 返回错误")
            .to_string();
        events.push(BrainEvent::Error(message));
        events.push(BrainEvent::Status(AgentState::Idle));
    }

    GeminiParsedServerEvent { events, replies }
}

struct GeminiWsConnection {
    outbound_tx: mpsc::UnboundedSender<String>,
    alive: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

/// Live WebSocket brain for Google AI Studio Gemini Live (`gemini-live-1` / `gemini-live-duplex-1`).
pub struct GoogleGeminiLiveBrain {
    config: Arc<StdMutex<SkydiveConfig>>,
    events_tx: mpsc::UnboundedSender<BrainEvent>,
    memory: MemoryStore,
    last_user_text: Arc<StdMutex<Option<String>>>,
    latest_screen: Arc<StdMutex<Option<ScreenFrameSummary>>>,
    ws: Mutex<Option<GeminiWsConnection>>,
    quick_tx: Arc<StdMutex<Option<mpsc::UnboundedSender<String>>>>,
}

impl GoogleGeminiLiveBrain {
    pub fn new(config: SkydiveConfig, events_tx: mpsc::UnboundedSender<BrainEvent>) -> Self {
        Self {
            config: Arc::new(StdMutex::new(config)),
            events_tx,
            memory: MemoryStore::in_memory(),
            last_user_text: Arc::new(StdMutex::new(None)),
            latest_screen: Arc::new(StdMutex::new(None)),
            ws: Mutex::new(None),
            quick_tx: Arc::new(StdMutex::new(None)),
        }
    }

    /// Attaches a shared persistent `MemoryStore` injected into setup instructions on connect
    /// and updated whenever a Gemini Live turn finishes.
    pub fn with_memory(mut self, memory: MemoryStore) -> Self {
        self.memory = memory;
        self
    }

    fn emit(&self, ev: BrainEvent) {
        let _ = self.events_tx.send(ev);
    }

    async fn ensure_connected(&self) -> Result<mpsc::UnboundedSender<String>, BrainError> {
        let mut guard = self.ws.lock().await;
        if let Some(existing) = guard.as_ref() {
            if existing.alive.load(Ordering::Relaxed) {
                return Ok(existing.outbound_tx.clone());
            }
        }

        if let Some(old) = guard.take() {
            old.task.abort();
        }
        *self.quick_tx.lock().unwrap() = None;

        let cfg = self.config.lock().unwrap().clone();
        if cfg.gemini_api_key.trim().is_empty() {
            return Err(BrainError::MissingConfig(
                "请先在设置中填写 Google AI Studio 的 Gemini API Key".into(),
            ));
        }

        let ws_url = build_gemini_live_url(&cfg.gemini_api_key);
        info!(model = %cfg.gemini_live_model, "Connecting GoogleGeminiLiveBrain WebSocket");

        let (ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .map_err(|e| BrainError::WebSocket(format!("Gemini Live connect failed: {e}")))?;

        let (mut write, mut read) = ws_stream.split();
        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<String>();
        let alive = Arc::new(AtomicBool::new(true));

        let instructions =
            compose_instructions_with_memory(SKYDIVE_SYSTEM_INSTRUCTION, &self.memory);
        let setup_msg = build_gemini_setup(&cfg.gemini_live_model, &instructions);
        if let Ok(s) = serde_json::to_string(&setup_msg) {
            let _ = outbound_tx.send(s);
        }

        let alive_task = Arc::clone(&alive);
        let events_tx = self.events_tx.clone();
        let screen_ref = Arc::clone(&self.latest_screen);
        let memory_ref = self.memory.clone();
        let last_user_ref = Arc::clone(&self.last_user_text);
        let reply_tx = outbound_tx.clone();

        let task = tokio::spawn(async move {
            let mut transcript_buf = String::new();
            let mut pending_action_intent: Option<String> = None;
            loop {
                tokio::select! {
                    maybe_out = outbound_rx.recv() => {
                        match maybe_out {
                            Some(payload) => {
                                if let Err(e) = write.send(Message::Text(payload.into())).await {
                                    warn!("GoogleGeminiLiveBrain send failed: {e}");
                                    let _ = events_tx.send(BrainEvent::Error(format!("Gemini Live 发送失败：{e}")));
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    maybe_in = read.next() => {
                        match maybe_in {
                            Some(Ok(Message::Text(txt))) => {
                                let raw: &str = txt.as_ref();
                                handle_gemini_json_bytes(
                                    raw.as_bytes(),
                                    &screen_ref,
                                    &memory_ref,
                                    &last_user_ref,
                                    &mut pending_action_intent,
                                    &mut transcript_buf,
                                    &events_tx,
                                    &reply_tx,
                                );
                            }
                            Some(Ok(Message::Binary(bin))) => {
                                // Gemini Live may deliver JSON frames inside binary WebSocket messages.
                                handle_gemini_json_bytes(
                                    &bin,
                                    &screen_ref,
                                    &memory_ref,
                                    &last_user_ref,
                                    &mut pending_action_intent,
                                    &mut transcript_buf,
                                    &events_tx,
                                    &reply_tx,
                                );
                            }
                            Some(Ok(Message::Ping(data))) => {
                                let _ = write.send(Message::Pong(data)).await;
                            }
                            Some(Ok(Message::Close(_))) | None => {
                                debug!("GoogleGeminiLiveBrain WebSocket closed");
                                break;
                            }
                            Some(Err(e)) => {
                                warn!("GoogleGeminiLiveBrain read error: {e}");
                                let _ = events_tx.send(BrainEvent::Error(format!("Gemini Live 连接中断：{e}")));
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }

            alive_task.store(false, Ordering::Relaxed);
            let _ = events_tx.send(BrainEvent::Status(AgentState::Idle));
        });

        *self.quick_tx.lock().unwrap() = Some(outbound_tx.clone());
        *guard = Some(GeminiWsConnection {
            outbound_tx: outbound_tx.clone(),
            alive,
            task,
        });

        Ok(outbound_tx)
    }

    fn send_json(tx: &mpsc::UnboundedSender<String>, val: &Value) -> Result<(), BrainError> {
        let s = serde_json::to_string(val)
            .map_err(|e| BrainError::Protocol(format!("serialize failed: {e}")))?;
        tx.send(s)
            .map_err(|_| BrainError::NotConnected(BrainProvider::GoogleGeminiLive))
    }

    /// Synchronous non-blocking interrupt signal for 1ms emergency stop hooks.
    pub fn cancel_now(&self) {
        let tx_opt = self.quick_tx.lock().unwrap().clone();
        if let Some(tx) = tx_opt {
            let _ = Self::send_json(&tx, &build_gemini_interrupt());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_gemini_json_bytes(
    bytes: &[u8],
    screen_ref: &Arc<StdMutex<Option<ScreenFrameSummary>>>,
    memory_ref: &MemoryStore,
    last_user_ref: &Arc<StdMutex<Option<String>>>,
    pending_action_intent: &mut Option<String>,
    transcript_buf: &mut String,
    events_tx: &mpsc::UnboundedSender<BrainEvent>,
    reply_tx: &mpsc::UnboundedSender<String>,
) {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(val) => {
            let snap = screen_ref.lock().unwrap().clone();
            let parsed = parse_gemini_server_message(&val, snap.as_ref(), transcript_buf);
            for ev in parsed.events {
                match &ev {
                    BrainEvent::ExecuteBatch(b) => {
                        *pending_action_intent = Some(b.intent.clone());
                    }
                    BrainEvent::FinalReply(reply) => {
                        let user_text = last_user_ref
                            .lock()
                            .unwrap()
                            .take()
                            .unwrap_or_else(|| "(实时语音)".to_string());
                        let active_win = snap
                            .as_ref()
                            .map(|s| s.foreground_title.trim().to_string())
                            .filter(|s| !s.is_empty());
                        memory_ref.record_turn(
                            user_text,
                            reply.clone(),
                            pending_action_intent.take(),
                            active_win,
                            false,
                        );
                    }
                    _ => {}
                }
                let _ = events_tx.send(ev);
            }
            for reply in parsed.replies {
                if let Ok(s) = serde_json::to_string(&reply) {
                    let _ = reply_tx.send(s);
                }
            }
        }
        Err(e) => {
            debug!("GoogleGeminiLiveBrain ignored non-JSON frame: {e}");
        }
    }
}

#[async_trait]
impl BrainSession for GoogleGeminiLiveBrain {
    fn provider(&self) -> BrainProvider {
        BrainProvider::GoogleGeminiLive
    }

    async fn is_connected(&self) -> bool {
        self.ws
            .lock()
            .await
            .as_ref()
            .map(|c| c.alive.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    async fn send_turn(&self, input: BrainTurnInput) -> Result<(), BrainError> {
        if let Some(text) = input.text.as_deref() {
            if let Some(scale) = detect_caption_scale(text) {
                self.emit(BrainEvent::ResizeCaption(scale));
                if input.audio_wav.is_none() && is_pure_caption_scale_request(text).is_some() {
                    self.emit(BrainEvent::FinalReply(scale.default_reply().to_string()));
                    self.emit(BrainEvent::Status(AgentState::Idle));
                    return Ok(());
                }
            }
        }

        let tx = self.ensure_connected().await?;
        self.emit(BrainEvent::Status(AgentState::Thinking));

        if let Some(frame) = input.screen.clone() {
            *self.latest_screen.lock().unwrap() = Some(frame.clone());
            if let Some(b64) = frame.image_base64.as_deref().filter(|s| !s.trim().is_empty()) {
                let mime = frame.image_mime.as_deref().unwrap_or("image/jpeg");
                Self::send_json(&tx, &build_gemini_image_frame(b64, mime))?;
            }
        }

        // If caller passed a complete 16kHz WAV clip (Push-to-Talk), push PCM16 into realtimeInput.
        if let Some(wav) = input.audio_wav.as_deref().filter(|b| b.len() > 44) {
            *self.last_user_text.lock().unwrap() = Some("(语音指令)".to_string());
            let pcm_bytes = &wav[44..];
            let mut samples = Vec::with_capacity(pcm_bytes.len() / 2);
            for &c in pcm_bytes.as_chunks::<2>().0 {
                samples.push(i16::from_le_bytes(c));
            }
            Self::send_json(&tx, &build_gemini_audio_chunk(&samples))?;
            Self::send_json(&tx, &json!({ "realtimeInput": { "audioStreamEnd": true } }))?;
            return Ok(());
        }

        let user_summary = input
            .text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| "(观察屏幕)".to_string());
        *self.last_user_text.lock().unwrap() = Some(user_summary);

        let mut prompt = String::new();
        if let Some(frame) = input.screen.as_ref() {
            prompt.push_str(&format_screen_context(frame, frame.image_base64.is_some()));
            prompt.push_str("\n\n");
        }
        if let Some(t) = input.text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            prompt.push_str(t);
        } else {
            prompt.push_str("请观察当前屏幕并简短回应用户。");
        }

        Self::send_json(&tx, &build_gemini_client_content(&prompt))?;
        Ok(())
    }

    async fn push_audio_pcm16k(&self, samples: &[i16]) -> Result<(), BrainError> {
        if samples.is_empty() {
            return Ok(());
        }
        let tx = self.ensure_connected().await?;
        Self::send_json(&tx, &build_gemini_audio_chunk(samples))
    }

    async fn push_screen_frame(&self, frame: ScreenFrameSummary) -> Result<(), BrainError> {
        *self.latest_screen.lock().unwrap() = Some(frame.clone());
        if let Some(b64) = frame.image_base64.as_deref().filter(|s| !s.trim().is_empty()) {
            let mime = frame.image_mime.as_deref().unwrap_or("image/jpeg");
            let tx_opt = self.quick_tx.lock().unwrap().clone();
            if let Some(tx) = tx_opt {
                let _ = Self::send_json(&tx, &build_gemini_image_frame(b64, mime));
            }
        }
        Ok(())
    }

    async fn cancel(&self) -> Result<(), BrainError> {
        let tx_opt = self.quick_tx.lock().unwrap().clone();
        if let Some(tx) = tx_opt {
            let _ = Self::send_json(&tx, &build_gemini_interrupt());
        }
        Ok(())
    }

    async fn update_config(&self, cfg: SkydiveConfig) -> Result<(), BrainError> {
        let should_reconnect = {
            let mut cur = self.config.lock().unwrap();
            let changed = cur.gemini_api_key != cfg.gemini_api_key
                || cur.gemini_live_model != cfg.gemini_live_model;
            *cur = cfg;
            changed
        };
        if should_reconnect {
            self.shutdown().await?;
        }
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), BrainError> {
        let mut guard = self.ws.lock().await;
        if let Some(conn) = guard.take() {
            conn.alive.store(false, Ordering::Relaxed);
            conn.task.abort();
        }
        *self.quick_tx.lock().unwrap() = None;
        Ok(())
    }
}

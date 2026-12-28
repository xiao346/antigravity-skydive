//! Domestic realtime full-duplex WebSocket brain (`DomesticRealtimeBrain`).
//!
//! Supports BOTH:
//! - Alibaba Bailian `Qwen-Omni-Realtime` (`qwen3.8-omni-flash-realtime`)
//! - Zhipu AI `GLM-Realtime`
//!
//! Features bidirectional 16kHz PCM audio input, 24kHz PCM audio output,
//! live screen frame injection (`input_image_buffer.append`), text turns,
//! SoM-aware function calling (`draw_overlay`, `execute_batch`, `resize_caption`,
//! `delegate_to_antigravity`), and instant `response.cancel` barge-in.

use crate::events::{BrainError, BrainEvent, BrainSession, BrainTurnInput};
use crate::memory::{compose_instructions_with_memory, MemoryStore};
use crate::parser::{format_screen_context, parse_structured_response, SKYDIVE_SYSTEM_INSTRUCTION};
use crate::router::{detect_caption_scale, is_pure_caption_scale_request};
use crate::tools::{dispatch_tool_call, openai_realtime_tool_definitions};
use crate::util::{base64_to_pcm16, pcm16_to_base64};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use skydive_protocol::{
    AgentState, BrainProvider, DomesticVendor, ScreenFrameSummary, SkydiveConfig,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

/// Default Alibaba Bailian Qwen-Omni-Realtime WebSocket endpoint.
pub const DEFAULT_QWEN_OMNI_ENDPOINT: &str =
    "wss://dashscope.aliyuncs.com/api-ws/v1/realtime?model=qwen3.8-omni-flash-realtime";

/// Default Zhipu GLM-Realtime WebSocket endpoint.
pub const DEFAULT_GLM_REALTIME_ENDPOINT: &str = "wss://open.bigmodel.cn/api/paas/v4/realtime";

/// Resolves the target WebSocket URL for the configured domestic vendor.
pub fn resolve_domestic_endpoint(cfg: &SkydiveConfig) -> String {
    let custom = cfg.domestic_endpoint.trim();
    if !custom.is_empty() {
        return custom.to_string();
    }
    match cfg.domestic_vendor {
        DomesticVendor::QwenOmniRealtime => DEFAULT_QWEN_OMNI_ENDPOINT.to_string(),
        DomesticVendor::GlmRealtime => DEFAULT_GLM_REALTIME_ENDPOINT.to_string(),
    }
}

/// Builds the initial `session.update` WebSocket message configuring modalities,
/// audio PCM16, system instructions, VAD, and Skydive function tools.
pub fn build_domestic_session_update(vendor: DomesticVendor, instructions: &str) -> Value {
    match vendor {
        DomesticVendor::QwenOmniRealtime => json!({
            "type": "session.update",
            "session": {
                "modalities": ["text", "audio"],
                "instructions": instructions,
                "voice": "Chelsie",
                "input_audio_format": "pcm16",
                "output_audio_format": "pcm16",
                "turn_detection": {
                    "type": "server_vad",
                    "threshold": 0.5,
                    "prefix_padding_ms": 300,
                    "silence_duration_ms": 500
                },
                "tools": openai_realtime_tool_definitions(),
                "tool_choice": "auto"
            }
        }),
        DomesticVendor::GlmRealtime => json!({
            "type": "session.update",
            "session": {
                "modalities": ["text", "audio"],
                "instructions": instructions,
                "input_audio_format": "pcm16",
                "output_audio_format": "pcm16",
                "turn_detection": {
                    "type": "server_vad"
                },
                "beta_fields": {
                    "chat_mode": "video_passive",
                    "tts_source": "e2e",
                    "auto_search": false
                },
                "tools": openai_realtime_tool_definitions(),
                "tool_choice": "auto"
            }
        }),
    }
}

/// Builds an `input_audio_buffer.append` event carrying base64 16kHz PCM16 LE audio.
pub fn build_domestic_audio_append(pcm16k: &[i16]) -> Value {
    json!({
        "type": "input_audio_buffer.append",
        "audio": pcm16_to_base64(pcm16k)
    })
}

/// Builds an `input_audio_buffer.commit` event signaling end of push-to-talk audio.
pub fn build_domestic_audio_commit() -> Value {
    json!({ "type": "input_audio_buffer.commit" })
}

/// Builds a screen frame injection message (`input_image_buffer.append` for Qwen-Omni,
/// or `input_audio_buffer.append_video_frame` for GLM-Realtime).
pub fn build_domestic_image_append(vendor: DomesticVendor, jpeg_b64: &str) -> Value {
    match vendor {
        DomesticVendor::QwenOmniRealtime => json!({
            "type": "input_image_buffer.append",
            "image": jpeg_b64
        }),
        DomesticVendor::GlmRealtime => json!({
            "type": "input_audio_buffer.append_video_frame",
            "video_frame": jpeg_b64
        }),
    }
}

/// Builds a user text message (`conversation.item.create`) + `response.create` pair.
pub fn build_domestic_text_turn(text: &str) -> [Value; 2] {
    [
        json!({
            "type": "conversation.item.create",
            "item": {
                "type": "message",
                "role": "user",
                "content": [
                    {
                        "type": "input_text",
                        "text": text
                    }
                ]
            }
        }),
        json!({ "type": "response.create" }),
    ]
}

/// Builds a `function_call_output` item + `response.create` follow-up after tool execution.
pub fn build_domestic_tool_output(call_id: &str, output_json: &Value) -> [Value; 2] {
    let output_str = serde_json::to_string(output_json).unwrap_or_else(|_| "{}".to_string());
    [
        json!({
            "type": "conversation.item.create",
            "item": {
                "type": "function_call_output",
                "call_id": call_id,
                "output": output_str
            }
        }),
        json!({ "type": "response.create" }),
    ]
}

/// Builds a `response.cancel` event for immediate 1ms stop / voice barge-in.
pub fn build_domestic_cancel() -> Value {
    json!({ "type": "response.cancel" })
}

/// Parsed server event action for `DomesticRealtimeBrain`.
#[derive(Debug, Clone)]
pub struct DomesticParsedServerEvent {
    pub events: Vec<BrainEvent>,
    /// Outbound WebSocket JSON messages to reply (e.g., `function_call_output`).
    pub replies: Vec<Value>,
}

/// Parses a single server JSON event from Qwen-Omni-Realtime or GLM-Realtime.
pub fn parse_domestic_server_event(
    msg: &Value,
    screen: Option<&ScreenFrameSummary>,
    transcript_buf: &mut String,
) -> DomesticParsedServerEvent {
    let mut events = Vec::new();
    let mut replies = Vec::new();

    let ev_type = msg.get("type").and_then(Value::as_str).unwrap_or("");
    match ev_type {
        "session.created" | "session.updated" => {
            events.push(BrainEvent::Status(AgentState::Idle));
        }
        "input_audio_buffer.speech_started" => {
            events.push(BrainEvent::Status(AgentState::Listening));
        }
        "input_audio_buffer.speech_stopped" => {
            events.push(BrainEvent::Status(AgentState::Thinking));
        }
        "response.audio_transcript.delta" | "response.text.delta" => {
            if let Some(delta) = msg.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    transcript_buf.push_str(delta);
                    events.push(BrainEvent::TextDelta(delta.to_string()));
                }
            }
        }
        "response.audio_transcript.done" | "response.text.done" => {
            let final_text = msg
                .get("transcript")
                .or_else(|| msg.get("text"))
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| std::mem::take(transcript_buf));
            transcript_buf.clear();

            if !final_text.trim().is_empty() {
                let parsed = parse_structured_response(&final_text, screen);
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
        }
        "response.audio.delta" => {
            if let Some(delta) = msg.get("delta").and_then(Value::as_str) {
                if let Ok(samples) = base64_to_pcm16(delta) {
                    if !samples.is_empty() {
                        events.push(BrainEvent::AudioOutPcm24k(samples));
                    }
                }
            }
        }
        "response.function_call_arguments.done" => {
            let name = msg.get("name").and_then(Value::as_str).unwrap_or("");
            let call_id = msg.get("call_id").and_then(Value::as_str).unwrap_or("");
            let args_val = match msg.get("arguments") {
                Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or(json!({})),
                Some(v) => v.clone(),
                None => json!({}),
            };
            let outcome = dispatch_tool_call(name, &args_val, screen);
            events.extend(outcome.events);
            if !call_id.is_empty() {
                replies.extend(build_domestic_tool_output(call_id, &outcome.response_json));
            }
        }
        "response.output_item.done" => {
            if let Some(item) = msg.get("item") {
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    // Only handle if not already dispatched via function_call_arguments.done
                    // (some GLM builds only emit output_item.done).
                    if msg.get("_handled").is_none() {
                        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                        let call_id = item.get("call_id").and_then(Value::as_str).unwrap_or("");
                        let args_val = match item.get("arguments") {
                            Some(Value::String(s)) => {
                                serde_json::from_str::<Value>(s).unwrap_or(json!({}))
                            }
                            Some(v) => v.clone(),
                            None => json!({}),
                        };
                        if !name.is_empty() && !call_id.is_empty() {
                            let outcome = dispatch_tool_call(name, &args_val, screen);
                            events.extend(outcome.events);
                            replies.extend(build_domestic_tool_output(
                                call_id,
                                &outcome.response_json,
                            ));
                        }
                    }
                }
            }
        }
        "response.done" => {
            if !transcript_buf.trim().is_empty() {
                let text = std::mem::take(transcript_buf);
                events.push(BrainEvent::FinalReply(text.trim().to_string()));
            }
            events.push(BrainEvent::Status(AgentState::Idle));
        }
        "error" => {
            let err_msg = msg
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("国内实时模型返回错误")
                .to_string();
            events.push(BrainEvent::Error(err_msg));
            events.push(BrainEvent::Status(AgentState::Idle));
        }
        _ => {}
    }

    DomesticParsedServerEvent { events, replies }
}

struct WsConnection {
    outbound_tx: mpsc::UnboundedSender<String>,
    alive: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

/// Real-time bidirectional audio + screen + tool-calling client for Qwen-Omni-Realtime & GLM-Realtime.
pub struct DomesticRealtimeBrain {
    config: Arc<StdMutex<SkydiveConfig>>,
    events_tx: mpsc::UnboundedSender<BrainEvent>,
    memory: MemoryStore,
    last_user_text: Arc<StdMutex<Option<String>>>,
    latest_screen: Arc<StdMutex<Option<ScreenFrameSummary>>>,
    ws: Mutex<Option<WsConnection>>,
    /// Lock-free sender mirror for instant 1ms `response.cancel`.
    quick_tx: Arc<StdMutex<Option<mpsc::UnboundedSender<String>>>>,
}

impl DomesticRealtimeBrain {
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

    /// Attaches a shared persistent `MemoryStore` injected into session instructions on connect
    /// and updated whenever a realtime turn finishes.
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
        if cfg.domestic_api_key.trim().is_empty() {
            return Err(BrainError::MissingConfig(
                "请先在设置中填写国内实时语音模型的 API Key（阿里云百炼 / 智谱）".into(),
            ));
        }

        let endpoint = resolve_domestic_endpoint(&cfg);
        let mut request = endpoint
            .as_str()
            .into_client_request()
            .map_err(|e| BrainError::WebSocket(format!("invalid endpoint URL {endpoint}: {e}")))?;

        let auth_value = HeaderValue::from_str(&format!("Bearer {}", cfg.domestic_api_key.trim()))
            .map_err(|e| BrainError::WebSocket(format!("invalid API key header: {e}")))?;
        request.headers_mut().insert("Authorization", auth_value);

        info!(vendor = ?cfg.domestic_vendor, endpoint = %endpoint, "Connecting DomesticRealtimeBrain WebSocket");

        let (ws_stream, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|e| BrainError::WebSocket(format!("WebSocket handshake failed: {e}")))?;

        let (mut write, mut read) = ws_stream.split();
        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<String>();
        let alive = Arc::new(AtomicBool::new(true));

        // Queue initial session.update immediately with persisted memory + preferences injected.
        let instructions =
            compose_instructions_with_memory(SKYDIVE_SYSTEM_INSTRUCTION, &self.memory);
        let init_msg = build_domestic_session_update(cfg.domestic_vendor, &instructions);
        if let Ok(s) = serde_json::to_string(&init_msg) {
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
            let mut seen_function_call_ids = std::collections::HashSet::<String>::new();
            let mut pending_action_intent: Option<String> = None;

            loop {
                tokio::select! {
                    maybe_out = outbound_rx.recv() => {
                        match maybe_out {
                            Some(payload) => {
                                if let Err(e) = write.send(Message::Text(payload.into())).await {
                                    warn!("DomesticRealtimeBrain send error: {e}");
                                    let _ = events_tx.send(BrainEvent::Error(format!("国内实时连接发送失败：{e}")));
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
                                match serde_json::from_str::<Value>(raw) {
                                    Ok(mut val) => {
                                        // Deduplicate tool call if server emits both
                                        // `response.function_call_arguments.done` and `response.output_item.done`.
                                        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
                                        if ev_type == "response.function_call_arguments.done" {
                                            if let Some(cid) = val.get("call_id").and_then(Value::as_str) {
                                                seen_function_call_ids.insert(cid.to_string());
                                            }
                                        } else if ev_type == "response.output_item.done" {
                                            if let Some(cid) = val
                                                .get("item")
                                                .and_then(|i| i.get("call_id"))
                                                .and_then(Value::as_str)
                                            {
                                                if seen_function_call_ids.remove(cid) {
                                                    val["_handled"] = Value::Bool(true);
                                                }
                                            }
                                        }

                                        let snap = screen_ref.lock().unwrap().clone();
                                        let parsed = parse_domestic_server_event(
                                            &val,
                                            snap.as_ref(),
                                            &mut transcript_buf,
                                        );
                                        for ev in parsed.events {
                                            match &ev {
                                                BrainEvent::ExecuteBatch(b) => {
                                                    pending_action_intent = Some(b.intent.clone());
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
                                        debug!("DomesticRealtimeBrain ignored non-JSON frame: {e}");
                                    }
                                }
                            }
                            Some(Ok(Message::Ping(data))) => {
                                let _ = write.send(Message::Pong(data)).await;
                            }
                            Some(Ok(Message::Close(_))) | None => {
                                debug!("DomesticRealtimeBrain WebSocket closed");
                                break;
                            }
                            Some(Err(e)) => {
                                warn!("DomesticRealtimeBrain read error: {e}");
                                let _ = events_tx.send(BrainEvent::Error(format!("国内实时连接中断：{e}")));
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
        *guard = Some(WsConnection {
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
            .map_err(|_| BrainError::NotConnected(BrainProvider::DomesticRealtime))
    }

    /// Synchronous non-blocking `response.cancel` for 1ms emergency stop hooks.
    pub fn cancel_now(&self) {
        let tx_opt = self.quick_tx.lock().unwrap().clone();
        if let Some(tx) = tx_opt {
            let _ = Self::send_json(&tx, &build_domestic_cancel());
        }
    }
}

#[async_trait]
impl BrainSession for DomesticRealtimeBrain {
    fn provider(&self) -> BrainProvider {
        BrainProvider::DomesticRealtime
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

        let vendor = self.config.lock().unwrap().domestic_vendor;
        let tx = self.ensure_connected().await?;
        self.emit(BrainEvent::Status(AgentState::Thinking));

        if let Some(frame) = input.screen.clone() {
            *self.latest_screen.lock().unwrap() = Some(frame.clone());
            if let Some(b64) = frame.image_base64.as_deref().filter(|s| !s.trim().is_empty()) {
                let img_msg = build_domestic_image_append(vendor, b64);
                Self::send_json(&tx, &img_msg)?;
            }
        }

        // If caller passed a complete 16kHz WAV utterance (e.g. Right Alt PTT), strip 44-byte WAV header
        // and append PCM16 chunks + commit.
        if let Some(wav) = input.audio_wav.as_deref().filter(|b| b.len() > 44) {
            *self.last_user_text.lock().unwrap() = Some("(语音指令)".to_string());
            let pcm_bytes = &wav[44..];
            let mut samples = Vec::with_capacity(pcm_bytes.len() / 2);
            for &c in pcm_bytes.as_chunks::<2>().0 {
                samples.push(i16::from_le_bytes(c));
            }
            Self::send_json(&tx, &build_domestic_audio_append(&samples))?;
            Self::send_json(&tx, &build_domestic_audio_commit())?;
            Self::send_json(&tx, &json!({ "type": "response.create" }))?;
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
            prompt.push_str("请查看当前屏幕并回应用户。");
        }

        for msg in build_domestic_text_turn(&prompt) {
            Self::send_json(&tx, &msg)?;
        }
        Ok(())
    }

    async fn push_audio_pcm16k(&self, samples: &[i16]) -> Result<(), BrainError> {
        if samples.is_empty() {
            return Ok(());
        }
        let tx = self.ensure_connected().await?;
        Self::send_json(&tx, &build_domestic_audio_append(samples))
    }

    async fn push_screen_frame(&self, frame: ScreenFrameSummary) -> Result<(), BrainError> {
        *self.latest_screen.lock().unwrap() = Some(frame.clone());
        let vendor = self.config.lock().unwrap().domestic_vendor;
        if let Some(b64) = frame.image_base64.as_deref().filter(|s| !s.trim().is_empty()) {
            let tx_opt = self.quick_tx.lock().unwrap().clone();
            if let Some(tx) = tx_opt {
                let _ = Self::send_json(&tx, &build_domestic_image_append(vendor, b64));
            }
        }
        Ok(())
    }

    async fn cancel(&self) -> Result<(), BrainError> {
        let tx_opt = self.quick_tx.lock().unwrap().clone();
        if let Some(tx) = tx_opt {
            let _ = Self::send_json(&tx, &build_domestic_cancel());
        }
        Ok(())
    }

    async fn update_config(&self, cfg: SkydiveConfig) -> Result<(), BrainError> {
        let should_reconnect = {
            let mut cur = self.config.lock().unwrap();
            let changed = cur.domestic_vendor != cfg.domestic_vendor
                || cur.domestic_api_key != cfg.domestic_api_key
                || cur.domestic_endpoint != cfg.domestic_endpoint;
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

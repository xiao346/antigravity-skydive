//! Official DeepSeek OpenAI-compatible SSE streaming brain (`DeepSeekBrain`).
//!
//! Enables any Windows user with a DeepSeek API key (no Antigravity CLI required!) to enjoy
//! the exact same local SenseVoice voice wake, 0ms homophone + screen correction, streaming
//! step-by-step desktop execution, clause-by-clause TTS, 144Hz overlay guidance, and 1ms
//! physical emergency stop.
//!
//! Model & Vision strategy:
//! - `deepseek-chat` and `deepseek-reasoner` are text/reasoning models: Skye sends the rich
//!   Windows UI Automation accessibility tree (`[som_id]` buttons/inputs/lists + physical rects)
//!   without raw JPEG blocks, avoiding HTTP 400 image-rejection errors and keeping latency low.
//! - Vision-capable models (e.g. `deepseek-flash` / `deepseek-v4-flash` or custom multimodal
//!   endpoints) receive inline OpenAI `image_url` data URIs when `should_attach_image` requests
//!   pixels — and automatically fall back cleanly to text+UIA if an endpoint rejects `image_url`.

use crate::acp::{dispatch_plan_events, record_completed_acp_turn, ClauseSplitter};
use crate::events::{BrainError, BrainEvent, BrainSession, BrainTurnInput};
use crate::memory::{ConversationTurn, MemoryStore};
use crate::parser::{
    format_screen_context, parse_structured_response, IncrementalPlanActionScanner,
    StreamingReplyFilter, SKYDIVE_SYSTEM_INSTRUCTION,
};
use crate::router::{route_turn, SuggestedIntent};
use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{json, Value};
use skydive_protocol::{
    AgentState, BrainProvider, DeepSeekVisionMode, ScreenFrameSummary, SkydiveConfig,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};
use tracing::{debug, info, warn};

/// Official DeepSeek API base URL.
pub const DEFAULT_DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com";
/// Default (and sole built-in) DeepSeek multimodal Flash model.
pub const DEFAULT_DEEPSEEK_MODEL: &str = "deepseek-flash";

const MAX_HISTORY_TURNS: usize = 6;
const CONNECT_TIMEOUT_SECS: u64 = 15;
const REQUEST_TIMEOUT_SECS: u64 = 120;

/// Resolves the full `/chat/completions` URL from optional user `deepseek_base_url`.
pub fn resolve_deepseek_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return format!("{DEFAULT_DEEPSEEK_BASE_URL}/chat/completions");
    }
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

/// Resolves the active DeepSeek / OpenAI-compatible model name, falling back to
/// `deepseek-flash` only when blank so custom gateway aliases (e.g. `group/ds1214`) are preserved.
pub fn resolve_deepseek_model(model: &str) -> String {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        DEFAULT_DEEPSEEK_MODEL.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Returns `true` for official DeepSeek model IDs known to reject `image_url` blocks.
pub fn is_known_text_only_deepseek_model(model: &str) -> bool {
    matches!(
        model.trim().to_ascii_lowercase().as_str(),
        "deepseek-chat" | "deepseek-reasoner"
    )
}

/// Returns `true` when the configured model should be treated as vision-capable by default.
///
/// Known text-only official IDs (`deepseek-chat`, `deepseek-reasoner`) return `false`; custom
/// gateway model names are assumed vision-capable so they work out of the box and fall back
/// cleanly to text + UIA if the endpoint returns HTTP 400/422 rejecting `image_url`.
pub fn deepseek_model_supports_vision(model: &str) -> bool {
    !model.trim().is_empty() && !is_known_text_only_deepseek_model(model)
}

/// Decides whether to attach an inline `image_url` screenshot for the current turn.
pub fn should_attempt_deepseek_vision(
    model: &str,
    mode: DeepSeekVisionMode,
    cached_text_only: bool,
) -> bool {
    match mode {
        DeepSeekVisionMode::TextOnly => false,
        DeepSeekVisionMode::ForceOn => !model.trim().is_empty(),
        DeepSeekVisionMode::Auto => !cached_text_only && deepseek_model_supports_vision(model),
    }
}

/// Returns `true` for reasoning models (`deepseek-reasoner` / `r1`) where `temperature` should be omitted.
fn is_reasoning_model(model: &str) -> bool {
    let lower = model.trim().to_lowercase();
    lower.contains("reasoner") || lower.contains("-r1")
}

/// Returns `true` if an HTTP 400 error body indicates the endpoint/model rejected `image_url`.
pub fn is_image_unsupported_error(status: u16, body: &str) -> bool {
    if status != 400 && status != 422 {
        return false;
    }
    let lower = body.to_lowercase();
    lower.contains("image_url")
        || lower.contains("does not support image")
        || lower.contains("not support image")
        || lower.contains("multimodal")
        || lower.contains("unknown variant `image")
}

/// Parses a single SSE `data: ...` payload line into:
/// - `Ok(Some(text))`: content token delta (`reasoning_content` is intentionally skipped)
/// - `Ok(None)`: non-content event or `[DONE]` (flagged via `is_done`)
pub fn parse_deepseek_sse_line(line: &str) -> (Option<String>, bool) {
    let trimmed = line.trim();
    let Some(payload) = trimmed.strip_prefix("data:") else {
        return (None, false);
    };
    let payload = payload.trim();
    if payload.is_empty() {
        return (None, false);
    }
    if payload == "[DONE]" {
        return (None, true);
    }
    let Ok(val) = serde_json::from_str::<Value>(payload) else {
        return (None, false);
    };
    let content = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("delta"))
        .and_then(|d| d.get("content"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    (content, false)
}

/// Formats a single [`ConversationTurn`] into a concise DeepSeek `role: "assistant"` content string
/// combining spoken `assistant_reply`, `actions_summary`, and `active_window` so turns with empty
/// prose (e.g. plan-only `<skydive_plan>` outputs) are never silently dropped from history.
pub fn format_deepseek_assistant_turn(turn: &ConversationTurn) -> String {
    let reply = turn.assistant_reply.trim();
    let actions = turn
        .actions_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let window = turn
        .active_window
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let meta = match (actions, window) {
        (Some(act), Some(win)) => Some(format!("[已执行: {act} | 窗口: {win}]")),
        (Some(act), None) => Some(format!("[已执行: {act}]")),
        (None, Some(win)) => Some(format!("[窗口: {win}]")),
        (None, None) => None,
    };

    match (reply.is_empty(), meta) {
        (false, Some(m)) => format!("{reply} {m}"),
        (false, None) => reply.to_string(),
        (true, Some(m)) => m,
        (true, None) => "[已处理，无文字回复]".to_string(),
    }
}

/// Converts rolling [`ConversationTurn`] memory records into `(user, assistant)` pairs for
/// [`build_deepseek_request_body`], preserving `actions_summary` and `active_window` and
/// guaranteeing every retained turn has both a user and an assistant message.
pub fn format_deepseek_history(turns: &[ConversationTurn]) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = turns
        .iter()
        .rev()
        .filter_map(|t| {
            let u = t.user_text.trim();
            let has_actions = t
                .actions_summary
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            if u.is_empty() && t.assistant_reply.trim().is_empty() && !has_actions {
                return None;
            }
            let user_msg = if u.is_empty() {
                "(继续)".to_string()
            } else {
                u.to_string()
            };
            Some((user_msg, format_deepseek_assistant_turn(t)))
        })
        .take(MAX_HISTORY_TURNS)
        .collect();
    pairs.reverse();
    pairs
}

/// Builds the OpenAI-compatible DeepSeek Chat Completions JSON request payload.
///
/// Guarantees well-formed alternating `user` / `assistant` history turns so DeepSeek never
/// receives consecutive `role: "user"` messages even when an earlier assistant turn had empty
/// spoken prose.
pub fn build_deepseek_request_body(
    model: &str,
    system_prompt: &str,
    history: &[(String, String)],
    user_text: &str,
    screen: Option<&ScreenFrameSummary>,
    attach_image: bool,
) -> Value {
    let mut messages: Vec<Value> = Vec::with_capacity(2 + history.len() * 2);
    messages.push(json!({
        "role": "system",
        "content": system_prompt,
    }));

    for (u, a) in history.iter().rev().take(MAX_HISTORY_TURNS).rev() {
        let u_clean = u.trim();
        let a_clean = a.trim();
        if u_clean.is_empty() && a_clean.is_empty() {
            continue;
        }
        let user_msg = if u_clean.is_empty() {
            "(继续)"
        } else {
            u_clean
        };
        let assistant_msg = if a_clean.is_empty() {
            "[已处理，无文字回复]"
        } else {
            a_clean
        };
        messages.push(json!({ "role": "user", "content": user_msg }));
        messages.push(json!({ "role": "assistant", "content": assistant_msg }));
    }

    let mut prompt_sections = Vec::new();
    if let Some(s) = screen {
        let ctx = format_screen_context(s, attach_image);
        if !ctx.trim().is_empty() {
            prompt_sections.push(ctx);
        }
    }
    prompt_sections.push(format!("用户指令：{user_text}"));
    let full_user_text = prompt_sections.join("\n\n");

    let user_content = if attach_image {
        if let Some(b64) = screen
            .and_then(|s| s.image_base64.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mime = screen
                .and_then(|s| s.image_mime.as_deref())
                .unwrap_or("image/jpeg");
            json!([
                { "type": "text", "text": full_user_text },
                {
                    "type": "image_url",
                    "image_url": {
                        "url": format!("data:{mime};base64,{b64}"),
                        "detail": "auto"
                    }
                }
            ])
        } else {
            json!(full_user_text)
        }
    } else {
        json!(full_user_text)
    };

    messages.push(json!({
        "role": "user",
        "content": user_content,
    }));

    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": true,
    });
    if !is_reasoning_model(model) {
        body["temperature"] = json!(0.2);
    }
    body
}

fn friendly_http_error(status: u16, body: &str) -> String {
    match status {
        401 => "DeepSeek API Key 无效或已过期，请点击光球打开设置检查密钥。".to_string(),
        402 => "DeepSeek 账户余额不足，请前往 DeepSeek 开放平台充值后重试。".to_string(),
        404 => "DeepSeek 模型名称或接口地址无效，请检查设置中的模型名称与接口地址。".to_string(),
        429 => "DeepSeek 请求过于频繁或额度受限，请稍后再试。".to_string(),
        500..=599 => format!("DeepSeek 服务暂时繁忙（HTTP {status}），请稍后再试。"),
        _ => {
            let snippet: String = body.trim().chars().take(120).collect();
            if snippet.is_empty() {
                format!("DeepSeek 接口返回异常（HTTP {status}）。")
            } else {
                format!("DeepSeek 接口返回异常（HTTP {status}）：{snippet}")
            }
        }
    }
}

struct ActiveCancel {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

/// Official DeepSeek HTTP SSE streaming brain implementing [`BrainSession`].
pub struct DeepSeekBrain {
    config: StdMutex<SkydiveConfig>,
    memory: MemoryStore,
    events_tx: mpsc::UnboundedSender<BrainEvent>,
    client: Client,
    active_cancel: StdMutex<Option<ActiveCancel>>,
    latest_screen: StdMutex<Option<ScreenFrameSummary>>,
    vision_rejected_targets: StdMutex<HashSet<(String, String)>>,
}

impl DeepSeekBrain {
    pub fn new(config: SkydiveConfig, events_tx: mpsc::UnboundedSender<BrainEvent>) -> Self {
        Self::new_with_memory(config, events_tx, MemoryStore::in_memory())
    }

    pub fn with_memory(mut self, memory: MemoryStore) -> Self {
        self.memory = memory;
        self
    }

    pub fn new_with_memory(
        config: SkydiveConfig,
        events_tx: mpsc::UnboundedSender<BrainEvent>,
        memory: MemoryStore,
    ) -> Self {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
            .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            config: StdMutex::new(config),
            memory,
            events_tx,
            client,
            active_cancel: StdMutex::new(None),
            latest_screen: StdMutex::new(None),
            vision_rejected_targets: StdMutex::new(HashSet::new()),
        }
    }

    fn emit(&self, ev: BrainEvent) {
        let _ = self.events_tx.send(ev);
    }

    /// Synchronous lock-free cancellation for 1ms Win32 emergency stop hooks.
    pub fn cancel_now(&self) {
        if let Some(handle) = self.active_cancel.lock().unwrap().as_ref() {
            handle.cancelled.store(true, Ordering::Release);
            handle.notify.notify_waiters();
        }
    }

    async fn stream_once(
        &self,
        endpoint: &str,
        api_key: &str,
        body: &Value,
        screen_ref: Option<&ScreenFrameSummary>,
        route_caption_scale: Option<crate::events::CaptionScaleDirective>,
        cancel: &ActiveCancel,
    ) -> Result<String, (Option<u16>, String, BrainError)> {
        let send_fut = self
            .client
            .post(endpoint)
            .bearer_auth(api_key)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .json(body)
            .send();

        let resp = tokio::select! {
            _ = cancel.notify.notified() => {
                return Err((None, String::new(), BrainError::Cancelled));
            }
            res = send_fut => {
                res.map_err(|e| {
                    let msg = if e.is_timeout() {
                        "连接 DeepSeek 超时，请检查网络连接后重试。".to_string()
                    } else {
                        format!("无法连接 DeepSeek 接口：{e}")
                    };
                    (None, msg.clone(), BrainError::Protocol(msg))
                })?
            }
        };

        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            let friendly = friendly_http_error(status, &err_body);
            return Err((Some(status), err_body, BrainError::Protocol(friendly)));
        }

        let mut filter = StreamingReplyFilter::new();
        let mut clause_splitter = ClauseSplitter::new();
        let mut plan_scanner = IncrementalPlanActionScanner::new();
        let mut accumulated = String::new();
        let mut plan_dispatched = false;
        let mut sse_buf = String::new();
        let mut stream = resp.bytes_stream();

        loop {
            if cancel.cancelled.load(Ordering::Acquire) {
                return Err((None, String::new(), BrainError::Cancelled));
            }
            let next_chunk = tokio::select! {
                _ = cancel.notify.notified() => {
                    return Err((None, String::new(), BrainError::Cancelled));
                }
                chunk = stream.next() => chunk,
            };

            let Some(chunk_res) = next_chunk else {
                break;
            };
            let bytes = chunk_res.map_err(|e| {
                let msg = format!("DeepSeek 流式读取中断：{e}");
                (None, msg.clone(), BrainError::Protocol(msg))
            })?;
            let text_piece = String::from_utf8_lossy(&bytes);
            sse_buf.push_str(&text_piece);

            while let Some(nl_idx) = sse_buf.find('\n') {
                let line = sse_buf[..nl_idx].to_string();
                sse_buf.drain(..=nl_idx);
                let (maybe_delta, is_done) = parse_deepseek_sse_line(&line);
                if let Some(delta) = maybe_delta {
                    accumulated.push_str(&delta);
                    if let Some(clean_delta) = filter.push(&delta) {
                        self.emit(BrainEvent::TextDelta(clean_delta.clone()));
                        for clause in clause_splitter.push(&clean_delta) {
                            self.emit(BrainEvent::SpeakClause(clause));
                        }
                    }
                    if filter.is_suppressing() {
                        if let Some(rem) = clause_splitter.finish() {
                            self.emit(BrainEvent::SpeakClause(rem));
                        }
                    }

                    let scan_out = plan_scanner.scan(&accumulated, screen_ref);
                    for sa in scan_out.actions {
                        if sa.is_first {
                            self.emit(BrainEvent::Status(AgentState::Acting));
                        }
                        self.emit(BrainEvent::StreamedAction {
                            batch_id: sa.batch_id,
                            intent: sa.intent,
                            target_window_title: sa.target_window_title,
                            action: sa.action,
                            is_first: sa.is_first,
                        });
                    }

                    if !plan_dispatched && accumulated.contains("</skydive_plan>") {
                        let parsed = parse_structured_response(&accumulated, screen_ref);
                        plan_dispatched = dispatch_plan_events(
                            parsed.caption_scale,
                            parsed.overlay_commands,
                            parsed.action_batch,
                            &plan_scanner,
                            route_caption_scale,
                            false,
                            &mut |ev| self.emit(ev),
                        );
                    }
                }
                if is_done {
                    break;
                }
            }
        }

        if !sse_buf.trim().is_empty() && !cancel.cancelled.load(Ordering::Acquire) {
            let (maybe_delta, _) = parse_deepseek_sse_line(&sse_buf);
            if let Some(delta) = maybe_delta {
                accumulated.push_str(&delta);
                if let Some(clean_delta) = filter.push(&delta) {
                    self.emit(BrainEvent::TextDelta(clean_delta.clone()));
                    for clause in clause_splitter.push(&clean_delta) {
                        self.emit(BrainEvent::SpeakClause(clause));
                    }
                }
            }
        }

        if cancel.cancelled.load(Ordering::Acquire) {
            return Err((None, String::new(), BrainError::Cancelled));
        }

        if let Some(tail) = filter.finish() {
            self.emit(BrainEvent::TextDelta(tail.clone()));
            for clause in clause_splitter.push(&tail) {
                self.emit(BrainEvent::SpeakClause(clause));
            }
        }
        if let Some(rem) = clause_splitter.finish() {
            self.emit(BrainEvent::SpeakClause(rem));
        }

        let parsed = parse_structured_response(&accumulated, screen_ref);
        if !plan_dispatched {
            if let Some(scale) = parsed.caption_scale {
                if route_caption_scale != Some(scale) {
                    self.emit(BrainEvent::ResizeCaption(scale));
                }
            }
        }
        if !parsed.reply.is_empty() {
            self.emit(BrainEvent::FinalReply(parsed.reply.clone()));
        }
        if !plan_dispatched {
            let _ = dispatch_plan_events(
                None,
                parsed.overlay_commands,
                parsed.action_batch,
                &plan_scanner,
                route_caption_scale,
                true,
                &mut |ev| self.emit(ev),
            );
        }

        Ok(accumulated)
    }
}

#[async_trait]
impl BrainSession for DeepSeekBrain {
    fn provider(&self) -> BrainProvider {
        BrainProvider::DeepSeek
    }

    async fn is_connected(&self) -> bool {
        !self.config.lock().unwrap().deepseek_api_key.trim().is_empty()
    }

    async fn send_turn(&self, input: BrainTurnInput) -> Result<(), BrainError> {
        let cfg = self.config.lock().unwrap().clone();
        let api_key = cfg.deepseek_api_key.trim().to_string();
        if api_key.is_empty() {
            return Err(BrainError::MissingConfig(
                "请点击光球打开设置，填写 DeepSeek API Key（sk-...）".into(),
            ));
        }

        let user_text = input
            .text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        if user_text.is_empty() {
            return Err(BrainError::Protocol(
                "未识别到语音文字，请靠近麦克风再说一遍或直接打字。".into(),
            ));
        }

        let route = route_turn(&input, &cfg);
        if route.pure_caption_scale {
            if let Some(dir) = route.caption_scale {
                self.emit(BrainEvent::ResizeCaption(dir));
                self.emit(BrainEvent::FinalReply(dir.default_reply().to_string()));
                self.emit(BrainEvent::Status(AgentState::Idle));
                return Ok(());
            }
        }
        if let Some(dir) = route.caption_scale {
            self.emit(BrainEvent::ResizeCaption(dir));
        }

        if let Some(frame) = &input.screen {
            *self.latest_screen.lock().unwrap() = Some(frame.clone());
        }
        let screen_ref = input.screen.as_ref();

        let model = resolve_deepseek_model(&cfg.deepseek_model);
        let endpoint = resolve_deepseek_endpoint(&cfg.deepseek_base_url);
        let vision_mode = cfg.deepseek_vision_mode;
        let cache_key = (endpoint.clone(), model.to_lowercase());
        let cached_text_only = self
            .vision_rejected_targets
            .lock()
            .unwrap()
            .contains(&cache_key);
        let wants_vision = route.attach_image
            && should_attempt_deepseek_vision(&model, vision_mode, cached_text_only);

        let prefs = self.memory.preferences();
        let mut system_prompt = SKYDIVE_SYSTEM_INSTRUCTION.to_string();
        if !prefs.is_empty() {
            system_prompt.push_str("\n\n[长期用户偏好]\n");
            for pref in &prefs {
                system_prompt.push_str("- ");
                system_prompt.push_str(pref);
                system_prompt.push('\n');
            }
        }
        if route.intent == SuggestedIntent::Guide {
            system_prompt.push_str("\n\n当前用户希望你以引导演示为主，请优先使用 overlay_commands 标出位置，不要擅自执行点击。");
        }
        if !wants_vision {
            system_prompt.push_str("\n\n提示：当前模式提供实时窗口标题与完整 UI 控件树（som_id 与物理坐标），请直接优先使用 som_id、launch_app、focus_window、open_url、hotkey 与 type_text 高效完成操作。");
        }

        let history = format_deepseek_history(&self.memory.turns());

        // Arm fresh cancellation handle for this turn
        self.cancel_now();
        let cancel_handle = ActiveCancel {
            cancelled: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        };
        *self.active_cancel.lock().unwrap() = Some(ActiveCancel {
            cancelled: Arc::clone(&cancel_handle.cancelled),
            notify: Arc::clone(&cancel_handle.notify),
        });

        self.emit(BrainEvent::Status(AgentState::Thinking));
        info!(
            model = %model,
            endpoint = %endpoint,
            attach_image = wants_vision,
            history_turns = history.len(),
            "Sending DeepSeek streaming turn"
        );

        let body = build_deepseek_request_body(
            &model,
            &system_prompt,
            &history,
            &user_text,
            screen_ref,
            wants_vision,
        );

        let result = self
            .stream_once(
                &endpoint,
                &api_key,
                &body,
                screen_ref,
                route.caption_scale,
                &cancel_handle,
            )
            .await;

        let final_accumulated = match result {
            Ok(acc) => acc,
            Err((Some(status), raw_err, _orig_err))
                if wants_vision && is_image_unsupported_error(status, &raw_err) =>
            {
                if vision_mode == DeepSeekVisionMode::Auto {
                    self.vision_rejected_targets
                        .lock()
                        .unwrap()
                        .insert(cache_key.clone());
                    warn!(
                        model = %model,
                        endpoint = %endpoint,
                        status,
                        "DeepSeek endpoint rejected image_url; caching text+UIA fallback for this session and retrying"
                    );
                } else {
                    warn!(
                        model = %model,
                        endpoint = %endpoint,
                        status,
                        "DeepSeek endpoint rejected image_url under force_on; retrying this turn with text + UIA tree"
                    );
                }
                let fallback_body = build_deepseek_request_body(
                    &model,
                    &system_prompt,
                    &history,
                    &user_text,
                    screen_ref,
                    false,
                );
                match self
                    .stream_once(
                        &endpoint,
                        &api_key,
                        &fallback_body,
                        screen_ref,
                        route.caption_scale,
                        &cancel_handle,
                    )
                    .await
                {
                    Ok(acc) => acc,
                    Err((_, _, err)) => {
                        if matches!(err, BrainError::Cancelled) {
                            self.emit(BrainEvent::Status(AgentState::Stopped));
                        }
                        return Err(err);
                    }
                }
            }
            Err((_, _, err)) => {
                if matches!(err, BrainError::Cancelled) {
                    self.emit(BrainEvent::Status(AgentState::Stopped));
                }
                return Err(err);
            }
        };

        let parsed = parse_structured_response(&final_accumulated, screen_ref);
        record_completed_acp_turn(
            &self.memory,
            Some(&user_text),
            false,
            &parsed,
            screen_ref,
        );
        debug!(reply_len = parsed.reply.len(), "DeepSeek turn completed");
        Ok(())
    }

    async fn push_audio_pcm16k(&self, _samples: &[i16]) -> Result<(), BrainError> {
        // DeepSeek uses local SenseVoice ASR -> send_turn(text).
        Ok(())
    }

    async fn push_screen_frame(&self, frame: ScreenFrameSummary) -> Result<(), BrainError> {
        *self.latest_screen.lock().unwrap() = Some(frame);
        Ok(())
    }

    async fn cancel(&self) -> Result<(), BrainError> {
        self.cancel_now();
        Ok(())
    }

    async fn update_config(&self, cfg: SkydiveConfig) -> Result<(), BrainError> {
        let should_clear_cache = {
            let mut guard = self.config.lock().unwrap();
            let prev_endpoint = resolve_deepseek_endpoint(&guard.deepseek_base_url);
            let next_endpoint = resolve_deepseek_endpoint(&cfg.deepseek_base_url);
            let prev_model = resolve_deepseek_model(&guard.deepseek_model).to_lowercase();
            let next_model = resolve_deepseek_model(&cfg.deepseek_model).to_lowercase();
            let changed = prev_endpoint != next_endpoint
                || prev_model != next_model
                || guard.deepseek_vision_mode != cfg.deepseek_vision_mode;
            *guard = cfg;
            changed
        };
        if should_clear_cache {
            self.vision_rejected_targets.lock().unwrap().clear();
        }
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), BrainError> {
        self.cancel_now();
        Ok(())
    }
}

//! Spec-compliant JSON-RPC 2.0 MCP stdio server for Antigravity Skydive.
//!
//! Speaks newline-delimited JSON-RPC 2.0 over stdin/stdout (MCP 2024-11-05 & 2025-03-26),
//! exposing six focused desktop tools that forward over authenticated localhost IPC to
//! the single running Tauri desktop engine.

use crate::ipc_client::{IpcClientError, LocalIpcClient};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use skydive_protocol::{
    ActionBatch, DesktopAction, LocalIpcRequest, LocalIpcResponse, OverlayCommand, RiskLevel,
    ScreenFrameSummary, StopReason,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tracing::debug;

const SERVER_NAME: &str = "skydive-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";

/// Async transport seam so MCP request handling can be tested both with mock
/// responses and against a live localhost TCP IPC server.
pub trait IpcBridge: Send + Sync {
    fn send(
        &self,
        request: LocalIpcRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LocalIpcResponse, IpcClientError>> + Send + '_>>;
}

impl IpcBridge for LocalIpcClient {
    fn send(
        &self,
        request: LocalIpcRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LocalIpcResponse, IpcClientError>> + Send + '_>> {
        Box::pin(async move { LocalIpcClient::send(self, request).await })
    }
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

impl JsonRpcResponse {
    fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    fn err(id: Value, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

/// Complete MCP tool definitions advertised via `tools/list`.
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "skydive_get_status",
            "description": "Get live status of the Antigravity Skydive desktop engine (agent state, active brain provider, 1ms emergency hook status, capture protection, UIPI foreground elevation status, pending danger confirmation, and IPC port).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "skydive_observe_screen",
            "description": "Capture a live Windows desktop snapshot containing screen dimensions, DPI scale, foreground window title, UIPI elevation status, interactive UI Automation elements with 1-based Set-of-Mark (SoM) IDs and coordinates, and optionally a compressed SoM-annotated JPEG screenshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_image": {
                        "type": "boolean",
                        "description": "Attach a compressed Set-of-Mark (SoM) annotated screenshot image. Set false for fastest UI-tree-only observation.",
                        "default": true
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "skydive_draw_overlay",
            "description": "Draw a non-intrusive, click-through, capture-protected annotation on the 144Hz desktop overlay without stealing focus. Supports highlight_box, arrow, and callout.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["highlight_box", "arrow", "callout"],
                        "description": "Annotation type to draw on the transparent overlay."
                    },
                    "id": {
                        "type": "string",
                        "description": "Stable identifier for updating or clearing this annotation later."
                    },
                    "rect": {
                        "type": "object",
                        "description": "Physical pixel rectangle (required for highlight_box).",
                        "properties": {
                            "x": { "type": "integer" },
                            "y": { "type": "integer" },
                            "width": { "type": "integer" },
                            "height": { "type": "integer" }
                        },
                        "required": ["x", "y", "width", "height"]
                    },
                    "from": {
                        "type": "object",
                        "description": "Start screen point in physical pixels (required for arrow).",
                        "properties": {
                            "x": { "type": "integer" },
                            "y": { "type": "integer" }
                        },
                        "required": ["x", "y"]
                    },
                    "to": {
                        "type": "object",
                        "description": "End screen point in physical pixels (required for arrow).",
                        "properties": {
                            "x": { "type": "integer" },
                            "y": { "type": "integer" }
                        },
                        "required": ["x", "y"]
                    },
                    "anchor": {
                        "type": "object",
                        "description": "Anchor point in physical pixels (required for callout).",
                        "properties": {
                            "x": { "type": "integer" },
                            "y": { "type": "integer" }
                        },
                        "required": ["x", "y"]
                    },
                    "title": {
                        "type": "string",
                        "description": "Title text (required for callout)."
                    },
                    "body": {
                        "type": "string",
                        "description": "Optional secondary description for callout."
                    },
                    "label": {
                        "type": "string",
                        "description": "Optional short label pill for highlight_box or arrow."
                    },
                    "step": {
                        "type": "integer",
                        "description": "Optional step badge number for callout."
                    },
                    "tone": {
                        "type": "string",
                        "enum": ["info", "action", "guide", "danger"],
                        "default": "guide"
                    },
                    "duration_ms": {
                        "type": "integer",
                        "description": "Optional auto-fade timeout in milliseconds (e.g. 6000)."
                    },
                    "command": {
                        "type": "object",
                        "description": "Alternative nested OverlayCommand object."
                    }
                }
            }
        },
        {
            "name": "skydive_execute_batch",
            "description": "Execute a smooth multi-step desktop action batch (move_mouse, click, drag, draw_path, scroll, type_text, hotkey, wait, annotate, launch_app, focus_window, open_url, media_control) with Bezier cursor glide, smooth multi-point drawing, targeted SMTC media control, lossless Unicode/Chinese paste, 1ms physical emergency stop, UIPI elevation check, and high-risk safety confirmation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "batch_id": {
                        "type": "string",
                        "description": "Optional unique ID for this action batch."
                    },
                    "intent": {
                        "type": "string",
                        "description": "Clear human-readable description of the user goal (checked by local safety rules)."
                    },
                    "target_window_title": {
                        "type": "string",
                        "description": "Optional expected foreground window title substring; aborts safely if focus switches mid-batch."
                    },
                    "risk_hint": {
                        "type": "string",
                        "enum": ["safe", "caution", "high_risk"],
                        "default": "safe"
                    },
                    "continue_after": {
                        "type": "boolean",
                        "description": "Optional flag indicating the engine should observe the updated screen and continue a multi-step flow after this batch completes.",
                        "default": false
                    },
                    "actions": {
                        "type": "array",
                        "description": "Ordered list of DesktopAction items (recommended 1-8 steps per batch).",
                        "items": {
                            "type": "object",
                            "properties": {
                                "action": {
                                    "type": "string",
                                    "enum": [
                                        "move_mouse",
                                        "click",
                                        "drag",
                                        "draw_path",
                                        "scroll",
                                        "type_text",
                                        "hotkey",
                                        "wait",
                                        "annotate",
                                        "launch_app",
                                        "focus_window",
                                        "open_url",
                                        "media_control"
                                    ]
                                },
                                "from": {
                                    "type": "object",
                                    "description": "Start screen point in physical pixels (for drag).",
                                    "properties": {
                                        "x": { "type": "integer" },
                                        "y": { "type": "integer" }
                                    },
                                    "required": ["x", "y"]
                                },
                                "to": {
                                    "type": "object",
                                    "description": "End screen point in physical pixels (for move_mouse / drag).",
                                    "properties": {
                                        "x": { "type": "integer" },
                                        "y": { "type": "integer" }
                                    },
                                    "required": ["x", "y"]
                                },
                                "points": {
                                    "type": "array",
                                    "description": "Ordered polyline points in physical pixels (for draw_path).",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "x": { "type": "integer" },
                                            "y": { "type": "integer" }
                                        },
                                        "required": ["x", "y"]
                                    }
                                },
                                "button": {
                                    "type": "string",
                                    "enum": ["left", "right", "middle"],
                                    "default": "left",
                                    "description": "Mouse button (for click / drag / draw_path)."
                                },
                                "duration_ms": {
                                    "type": "integer",
                                    "description": "Smooth glide or stroke duration in milliseconds (for move_mouse / drag / draw_path)."
                                },
                                "command": {
                                    "description": "For media_control: one of play, pause, play_pause, next, previous, volume_up, volume_down, mute. For annotate: an OverlayCommand object."
                                },
                                "target_app": {
                                    "type": "string",
                                    "description": "Optional target media app hint for media_control (e.g. 'qqmusic', 'cloudmusic', 'music', 'msedge')."
                                }
                            },
                            "required": ["action"]
                        }
                    }
                },
                "required": ["intent", "actions"]
            }
        },
        {
            "name": "skydive_clear_overlay",
            "description": "Clear a specific overlay annotation by ID, or clear all active annotations on the desktop overlay when id is omitted.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Optional annotation ID to remove. Omit to clear all annotations."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "skydive_emergency_stop",
            "description": "Immediately trigger a 1ms emergency stop on the desktop engine, halting any in-flight mouse/keyboard batch and flashing the overlay border.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "reason": {
                        "type": "string",
                        "enum": [
                            "external_cancel",
                            "capsule_stop_button",
                            "voice_interrupt",
                            "user_mouse_takeover",
                            "double_escape"
                        ],
                        "default": "external_cancel"
                    }
                },
                "additionalProperties": false
            }
        }
    ])
}

/// Process a single JSON-RPC 2.0 request line and return an optional JSON response string.
/// Notifications (messages without an `id`) return `None`.
pub async fn handle_jsonrpc_line(line: &str, bridge: &dyn IpcBridge) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
        Ok(r) => r,
        Err(e) => {
            let resp = JsonRpcResponse::err(Value::Null, -32700, format!("Parse error: {e}"));
            return serde_json::to_string(&resp).ok();
        }
    };

    // JSON-RPC notifications omit `id` and MUST NOT receive a response.
    let id = match req.id {
        Some(id) => id,
        None => {
            debug!("Received MCP notification: {}", req.method);
            return None;
        }
    };

    let resp = match req.method.as_str() {
        "initialize" => {
            let version = req
                .params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|v| matches!(*v, "2024-11-05" | "2025-03-26" | "2025-06-18"))
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);

            JsonRpcResponse::ok(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": SERVER_VERSION
                    },
                    "instructions": "Antigravity Skydive desktop bridge. Always call skydive_observe_screen before drawing overlays or clicking. Use skydive_draw_overlay to guide visually, or skydive_execute_batch to act safely with 1ms physical emergency stop."
                }),
            )
        }
        "ping" => JsonRpcResponse::ok(id, json!({})),
        "tools/list" => JsonRpcResponse::ok(id, json!({ "tools": tool_definitions() })),
        "resources/list" => JsonRpcResponse::ok(id, json!({ "resources": [] })),
        "prompts/list" => JsonRpcResponse::ok(id, json!({ "prompts": [] })),
        "tools/call" => handle_tool_call(id, &req.params, bridge).await,
        other => JsonRpcResponse::err(id, -32601, format!("Method not found: {other}")),
    };

    serde_json::to_string(&resp).ok()
}

async fn handle_tool_call(id: Value, params: &Value, bridge: &dyn IpcBridge) -> JsonRpcResponse {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return JsonRpcResponse::err(id, -32602, "Missing required string parameter 'name'");
    };
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

    let ipc_request = match build_ipc_request(name, args) {
        Ok(req) => req,
        Err(msg) => {
            return JsonRpcResponse::ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": msg }],
                    "isError": true
                }),
            );
        }
    };

    match bridge.send(ipc_request).await {
        Ok(resp) => JsonRpcResponse::ok(id, format_tool_result(name, resp)),
        Err(e) => JsonRpcResponse::ok(
            id,
            json!({
                "content": [{ "type": "text", "text": format!("Skydive IPC error: {e}") }],
                "isError": true
            }),
        ),
    }
}

fn build_ipc_request(tool_name: &str, args: Value) -> Result<LocalIpcRequest, String> {
    match tool_name {
        "skydive_get_status" => Ok(LocalIpcRequest::GetStatus),
        "skydive_observe_screen" => {
            let include_image = args
                .get("include_image")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            Ok(LocalIpcRequest::ObserveScreen { include_image })
        }
        "skydive_draw_overlay" => {
            let raw_cmd = if let Some(nested) = args.get("command") {
                nested.clone()
            } else {
                args
            };
            let mut normalized = raw_cmd;
            if let Some(obj) = normalized.as_object_mut() {
                if !obj.contains_key("id") {
                    obj.insert(
                        "id".into(),
                        Value::String(format!("mcp-ov-{}", skydive_protocol::now_ms())),
                    );
                }
                if !obj.contains_key("tone") {
                    obj.insert("tone".into(), Value::String("guide".into()));
                }
            }
            let command: OverlayCommand = serde_json::from_value(normalized)
                .map_err(|e| format!("Invalid overlay command arguments: {e}"))?;
            Ok(LocalIpcRequest::Overlay { command })
        }
        "skydive_execute_batch" => {
            let intent = args
                .get("intent")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Missing required non-empty 'intent' string".to_string())?
                .to_string();

            let mut actions_val = args
                .get("actions")
                .cloned()
                .ok_or_else(|| "Missing required 'actions' array".to_string())?;
            normalize_action_points(&mut actions_val);
            let actions: Vec<DesktopAction> = serde_json::from_value(actions_val)
                .map_err(|e| format!("Invalid 'actions' array: {e}"))?;
            if actions.is_empty() {
                return Err("'actions' array must contain at least one DesktopAction".into());
            }

            let batch_id = args
                .get("batch_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("mcp-batch-{}", skydive_protocol::now_ms()));

            let target_window_title = args
                .get("target_window_title")
                .and_then(Value::as_str)
                .map(ToString::to_string);

            let risk_hint: RiskLevel = match args.get("risk_hint") {
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| format!("Invalid 'risk_hint': {e}"))?,
                None => RiskLevel::Safe,
            };

            let continue_after = args
                .get("continue_after")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            Ok(LocalIpcRequest::ExecuteBatch {
                batch: ActionBatch {
                    batch_id,
                    intent,
                    target_window_title,
                    actions,
                    risk_hint,
                    continue_after,
                },
            })
        }
        "skydive_clear_overlay" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            Ok(LocalIpcRequest::Overlay {
                command: OverlayCommand::Clear { id },
            })
        }
        "skydive_emergency_stop" => {
            let reason: StopReason = match args.get("reason") {
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| format!("Invalid 'reason': {e}"))?,
                None => StopReason::ExternalCancel,
            };
            Ok(LocalIpcRequest::EmergencyStop { reason })
        }
        unknown => Err(format!("Unknown MCP tool: {unknown}")),
    }
}

fn format_tool_result(tool_name: &str, resp: LocalIpcResponse) -> Value {
    if !resp.ok {
        let mut msg = resp.message;
        if let Some(payload) = resp.payload {
            if let Ok(extra) = serde_json::to_string_pretty(&payload) {
                msg.push('\n');
                msg.push_str(&extra);
            }
        }
        return json!({
            "content": [{ "type": "text", "text": msg }],
            "isError": true
        });
    }

    // For `skydive_observe_screen`, emit structured JSON summary as a text block and
    // attach the screenshot (when present) as a native MCP `image` content block so
    // Antigravity can view it directly without burning text tokens on base64.
    if tool_name == "skydive_observe_screen" {
        if let Some(payload) = resp.payload.clone() {
            if let Ok(mut frame) = serde_json::from_value::<ScreenFrameSummary>(payload) {
                let image_b64 = frame.image_base64.take();
                let image_mime = frame.image_mime.take();
                let summary_json = json!({
                    "ok": true,
                    "message": resp.message,
                    "width": frame.width,
                    "height": frame.height,
                    "scale_factor": frame.scale_factor,
                    "foreground_title": frame.foreground_title,
                    "foreground_elevated": frame.foreground_elevated,
                    "captured_at_ms": frame.captured_at_ms,
                    "element_count": frame.elements.len(),
                    "elements": frame.elements,
                    "image_attached": image_b64.is_some(),
                    "image_width": frame.image_width,
                    "image_height": frame.image_height
                });
                let mut content = vec![json!({
                    "type": "text",
                    "text": serde_json::to_string_pretty(&summary_json).unwrap_or_default()
                })];
                if let Some(data) = image_b64 {
                    content.push(json!({
                        "type": "image",
                        "data": data,
                        "mimeType": image_mime.unwrap_or_else(|| "image/jpeg".into())
                    }));
                }
                return json!({
                    "content": content,
                    "isError": false
                });
            }
        }
    }

    let text = match resp.payload {
        Some(payload) => serde_json::to_string_pretty(&json!({
            "ok": true,
            "message": resp.message,
            "data": payload
        }))
        .unwrap_or(resp.message),
        None => resp.message,
    };

    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn normalize_point_value(val: &mut Value) {
    if let Some(arr) = val.as_array() {
        if arr.len() == 2 {
            if let (Some(x), Some(y)) = (arr[0].as_i64(), arr[1].as_i64()) {
                *val = json!({ "x": x, "y": y });
            }
        }
    }
}

/// Accept both `{"x": 10, "y": 20}` and `[10, 20]` point encodings inside MCP action arrays.
fn normalize_action_points(actions_val: &mut Value) {
    let Some(items) = actions_val.as_array_mut() else {
        return;
    };
    for item in items {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        for key in ["at", "from", "to"] {
            if let Some(v) = obj.get_mut(key) {
                normalize_point_value(v);
            }
        }
        if let Some(pts) = obj.get_mut("points").and_then(Value::as_array_mut) {
            for pt in pts {
                normalize_point_value(pt);
            }
        }
    }
}

/// Run the JSON-RPC 2.0 MCP stdio read/write loop until EOF.
pub async fn run_stdio_loop<R, W>(
    reader: R,
    mut writer: W,
    bridge: Arc<dyn IpcBridge>,
) -> std::io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await? {
        if let Some(reply) = handle_jsonrpc_line(&line, bridge.as_ref()).await {
            writer.write_all(reply.as_bytes()).await?;
            writer.write_all(b"\n").await?;
            writer.flush().await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use skydive_protocol::{ScreenRect, UiElementNode};
    use std::sync::Mutex;

    struct MockBridge {
        recorded: Mutex<Vec<LocalIpcRequest>>,
        response: LocalIpcResponse,
    }

    impl MockBridge {
        fn ok(message: &str, payload: Option<Value>) -> Self {
            Self {
                recorded: Mutex::new(Vec::new()),
                response: LocalIpcResponse {
                    ok: true,
                    message: message.into(),
                    payload,
                },
            }
        }
    }

    impl IpcBridge for MockBridge {
        fn send(
            &self,
            request: LocalIpcRequest,
        ) -> Pin<Box<dyn Future<Output = Result<LocalIpcResponse, IpcClientError>> + Send + '_>>
        {
            self.recorded.lock().unwrap().push(request);
            let resp = self.response.clone();
            Box::pin(async move { Ok(resp) })
        }
    }

    #[tokio::test]
    async fn initialize_and_tools_list_return_all_six_skydive_tools() {
        let bridge = MockBridge::ok("ok", None);

        let init_req = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;
        let init_out = handle_jsonrpc_line(init_req, &bridge).await.unwrap();
        let init_json: Value = serde_json::from_str(&init_out).unwrap();
        assert_eq!(init_json["id"], 1);
        assert_eq!(init_json["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init_json["result"]["serverInfo"]["name"], "skydive-mcp");

        // Notification produces no output
        let notif = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        assert!(handle_jsonrpc_line(notif, &bridge).await.is_none());

        // tools/list advertises all 6 required tools
        let list_req = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;
        let list_out = handle_jsonrpc_line(list_req, &bridge).await.unwrap();
        let list_json: Value = serde_json::from_str(&list_out).unwrap();
        let tools = list_json["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            names,
            vec![
                "skydive_get_status",
                "skydive_observe_screen",
                "skydive_draw_overlay",
                "skydive_execute_batch",
                "skydive_clear_overlay",
                "skydive_emergency_stop"
            ]
        );
    }

    #[tokio::test]
    async fn observe_screen_emits_structured_text_and_mcp_image_block() {
        let frame = ScreenFrameSummary {
            width: 1920,
            height: 1080,
            scale_factor: 1.25,
            foreground_title: "Visual Studio Code".into(),
            foreground_elevated: false,
            elements: vec![UiElementNode {
                som_id: 1,
                name: "Run".into(),
                role: "Button".into(),
                rect: ScreenRect {
                    x: 100,
                    y: 40,
                    width: 60,
                    height: 28,
                },
                enabled: true,
                focused: false,
            }],
            image_base64: Some("QUJDRA==".into()),
            image_mime: Some("image/jpeg".into()),
            image_width: Some(1280),
            image_height: Some(720),
            captured_at_ms: 123456,
        };
        let bridge = MockBridge::ok("captured", serde_json::to_value(frame).ok());

        let req = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"skydive_observe_screen","arguments":{"include_image":true}}}"#;
        let out = handle_jsonrpc_line(req, &bridge).await.unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["result"]["isError"], false);
        let content = parsed["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "text");
        assert!(content[0]["text"]
            .as_str()
            .unwrap()
            .contains("Visual Studio Code"));
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["data"], "QUJDRA==");
        assert_eq!(content[1]["mimeType"], "image/jpeg");

        let recorded = bridge.recorded.lock().unwrap();
        assert!(matches!(
            recorded.first(),
            Some(LocalIpcRequest::ObserveScreen {
                include_image: true
            })
        ));
    }

    #[tokio::test]
    async fn draw_overlay_and_execute_batch_translate_to_ipc_requests() {
        let bridge = MockBridge::ok("ok", None);

        let ov_req = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"skydive_draw_overlay","arguments":{"kind":"highlight_box","id":"btn-1","rect":{"x":10,"y":20,"width":100,"height":40},"label":"Click","tone":"guide","duration_ms":4000}}}"#;
        let ov_out = handle_jsonrpc_line(ov_req, &bridge).await.unwrap();
        let ov_json: Value = serde_json::from_str(&ov_out).unwrap();
        assert_eq!(ov_json["result"]["isError"], false);

        let batch_req = r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"skydive_execute_batch","arguments":{"intent":"Open search","actions":[{"action":"hotkey","keys":["ctrl","k"]}]}}}"#;
        let batch_out = handle_jsonrpc_line(batch_req, &bridge).await.unwrap();
        let batch_json: Value = serde_json::from_str(&batch_out).unwrap();
        assert_eq!(batch_json["result"]["isError"], false);

        let recorded = bridge.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert!(matches!(recorded[0], LocalIpcRequest::Overlay { .. }));
        assert!(matches!(recorded[1], LocalIpcRequest::ExecuteBatch { .. }));
    }

    #[tokio::test]
    async fn execute_batch_supports_system_actions_and_continue_after() {
        let bridge = MockBridge::ok("ok", None);
        let batch_req = r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"skydive_execute_batch","arguments":{"intent":"Open browser and play","continue_after":true,"actions":[{"action":"launch_app","name":"chrome"},{"action":"media_control","command":"play_pause"}]}}}"#;
        let out = handle_jsonrpc_line(batch_req, &bridge).await.unwrap();
        let json_out: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(json_out["result"]["isError"], false);

        let recorded = bridge.recorded.lock().unwrap();
        match &recorded[0] {
            LocalIpcRequest::ExecuteBatch { batch } => {
                assert!(batch.continue_after);
                assert_eq!(batch.actions.len(), 2);
            }
            other => panic!("expected ExecuteBatch, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn execute_batch_supports_drag_draw_path_and_targeted_media_control() {
        let tools = tool_definitions();
        let exec_tool = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "skydive_execute_batch")
            .unwrap();
        let action_enum = exec_tool["inputSchema"]["properties"]["actions"]["items"]["properties"]
            ["action"]["enum"]
            .as_array()
            .unwrap();
        assert!(action_enum.iter().any(|v| v == "drag"));
        assert!(action_enum.iter().any(|v| v == "draw_path"));
        assert!(action_enum.iter().any(|v| v == "media_control"));

        let bridge = MockBridge::ok("ok", None);
        let req = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"skydive_execute_batch","arguments":{"intent":"Draw stroke and play QQMusic","actions":[{"action":"drag","from":{"x":100,"y":120},"to":{"x":340,"y":280},"duration_ms":260},{"action":"draw_path","points":[[200,200],[260,240],[320,200]],"button":"left","duration_ms":480},{"action":"media_control","command":"play","target_app":"qqmusic"},{"action":"media_control","command":"pause"}]}}}"#;
        let out = handle_jsonrpc_line(req, &bridge).await.unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["result"]["isError"], false);

        let recorded = bridge.recorded.lock().unwrap();
        match &recorded[0] {
            LocalIpcRequest::ExecuteBatch { batch } => {
                assert_eq!(batch.actions.len(), 4);
                assert!(matches!(
                    &batch.actions[0],
                    DesktopAction::Drag { from, to, duration_ms: 260, .. }
                        if from.x == 100 && from.y == 120 && to.x == 340 && to.y == 280
                ));
                assert!(matches!(
                    &batch.actions[1],
                    DesktopAction::DrawPath { points, duration_ms: 480, .. }
                        if points.len() == 3 && points[1].x == 260 && points[1].y == 240
                ));
                assert!(matches!(
                    &batch.actions[2],
                    DesktopAction::MediaControl {
                        command: skydive_protocol::MediaCommand::Play,
                        target_app: Some(app),
                    } if app == "qqmusic"
                ));
                assert!(matches!(
                    &batch.actions[3],
                    DesktopAction::MediaControl {
                        command: skydive_protocol::MediaCommand::Pause,
                        target_app: None,
                    }
                ));
            }
            other => panic!("expected ExecuteBatch, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn stdio_loop_handles_multiple_requests_cleanly() {
        let bridge: Arc<dyn IpcBridge> = Arc::new(MockBridge::ok("pong", None));
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":10,"method":"ping"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"skydive_clear_overlay","arguments":{}}}"#,
            "\n"
        );
        let reader = tokio::io::BufReader::new(input.as_bytes());
        let mut output = Vec::new();
        run_stdio_loop(reader, &mut output, bridge).await.unwrap();

        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let r1: Value = serde_json::from_str(lines[0]).unwrap();
        let r2: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(r1["id"], 10);
        assert_eq!(r2["id"], 11);
        assert_eq!(r2["result"]["isError"], false);
    }
}

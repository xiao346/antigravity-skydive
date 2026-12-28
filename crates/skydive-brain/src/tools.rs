//! Shared realtime function-calling schemas & SoM-aware tool call executor
//! used by both `DomesticRealtimeBrain` (Qwen-Omni / GLM-Realtime) and `GoogleGeminiLiveBrain`.

use crate::events::BrainEvent;
use crate::parser::{parse_action_batch, parse_caption_scale_value, parse_overlay_command};
use serde_json::{json, Value};
use skydive_protocol::ScreenFrameSummary;

/// Tool names exposed to realtime multimodal models.
pub const TOOL_DRAW_OVERLAY: &str = "draw_overlay";
pub const TOOL_EXECUTE_BATCH: &str = "execute_batch";
pub const TOOL_RESIZE_CAPTION: &str = "resize_caption";
pub const TOOL_DELEGATE_ANTIGRAVITY: &str = "delegate_to_antigravity";

/// Outcome of executing a realtime tool call locally into `BrainEvent`s + tool response JSON.
#[derive(Debug, Clone)]
pub struct ToolExecutionOutcome {
    pub events: Vec<BrainEvent>,
    pub response_json: Value,
}

/// Returns OpenAI-Realtime-compatible `tools` array (used by Qwen-Omni-Realtime & GLM-Realtime).
pub fn openai_realtime_tool_definitions() -> Value {
    json!([
        {
            "type": "function",
            "name": TOOL_DRAW_OVERLAY,
            "description": "在透明画板上绘制高亮框、箭头或步骤提示卡（教学/指引模式，不移动用户鼠标）。优先提供 som_id，系统会自动换算屏幕坐标。",
            "parameters": draw_overlay_schema()
        },
        {
            "type": "function",
            "name": TOOL_EXECUTE_BATCH,
            "description": "在 Windows 桌面上连续执行 1~8 步丝滑操作（移动鼠标、点击、拖拽 drag、连笔绘图 draw_path、输入文字、快捷键、滚轮、打开应用、定向媒体控制 media_control）。优先用 som_id 定位控件，画布/视觉坐标可用 norm: true (0..1000)；高危操作需标注 risk_hint 为 high_risk。",
            "parameters": execute_batch_schema()
        },
        {
            "type": "function",
            "name": TOOL_RESIZE_CAPTION,
            "description": "当用户说“字大一点 / 超大 / 字小一点 / 恢复默认大小 / super big”时，立即调整水晶球下方流光字幕字号。",
            "parameters": resize_caption_schema()
        },
        {
            "type": "function",
            "name": TOOL_DELEGATE_ANTIGRAVITY,
            "description": "当用户要求写代码、修报错、重构文件、跑终端命令或深入分析项目时，将任务委派给本机 Antigravity 深度模型执行。",
            "parameters": delegate_antigravity_schema()
        }
    ])
}

/// Returns Gemini Live `BidiGenerateContent` `tools` array (`functionDeclarations`).
pub fn gemini_live_tool_definitions() -> Value {
    json!([
        {
            "functionDeclarations": [
                {
                    "name": TOOL_DRAW_OVERLAY,
                    "description": "Draw non-intrusive visual annotations (highlight_box, arrow, callout, clear) on the 144Hz transparent desktop overlay. Prefer som_id from UI context when available.",
                    "parameters": draw_overlay_schema()
                },
                {
                    "name": TOOL_EXECUTE_BATCH,
                    "description": "Execute a smooth batch of 1-8 Windows desktop actions (move_mouse, click, drag, draw_path, scroll, type_text, hotkey, wait, launch_app, focus_window, open_url, media_control). Prefer som_id for UI controls or norm=true (0..1000 relative coordinates) for visual/canvas actions; mark risky actions with risk_hint='high_risk'.",
                    "parameters": execute_batch_schema()
                },
                {
                    "name": TOOL_RESIZE_CAPTION,
                    "description": "Resize the floating liquid-glass caption beneath the orb when the user asks for bigger, smaller, super_big, or reset text size.",
                    "parameters": resize_caption_schema()
                },
                {
                    "name": TOOL_DELEGATE_ANTIGRAVITY,
                    "description": "Delegate heavy coding, debugging, file editing, or terminal tasks to the local Antigravity deep model (`agy acp`).",
                    "parameters": delegate_antigravity_schema()
                }
            ]
        }
    ])
}

fn draw_overlay_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "commands": {
                "type": "array",
                "description": "One or more overlay annotations to render simultaneously.",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": {
                            "type": "string",
                            "enum": ["highlight_box", "arrow", "callout", "clear"]
                        },
                        "id": { "type": "string" },
                        "som_id": { "type": "integer" },
                        "from_som_id": { "type": "integer" },
                        "to_som_id": { "type": "integer" },
                        "rect": {
                            "type": "object",
                            "properties": {
                                "x": { "type": "integer" },
                                "y": { "type": "integer" },
                                "width": { "type": "integer" },
                                "height": { "type": "integer" }
                            }
                        },
                        "from": {
                            "type": "object",
                            "properties": { "x": { "type": "integer" }, "y": { "type": "integer" } }
                        },
                        "to": {
                            "type": "object",
                            "properties": { "x": { "type": "integer" }, "y": { "type": "integer" } }
                        },
                        "anchor": {
                            "type": "object",
                            "properties": { "x": { "type": "integer" }, "y": { "type": "integer" } }
                        },
                        "label": { "type": "string" },
                        "title": { "type": "string" },
                        "body": { "type": "string" },
                        "step": { "type": "integer" },
                        "norm": {
                            "type": "boolean",
                            "description": "Set true when coordinates are normalized 0..1000 relative to screen width/height."
                        },
                        "tone": {
                            "type": "string",
                            "enum": ["info", "action", "guide", "danger"]
                        },
                        "duration_ms": { "type": "integer" }
                    },
                    "required": ["kind"]
                }
            }
        }
    })
}

fn action_item_schema() -> Value {
    let point_schema = json!({
        "type": "object",
        "properties": { "x": { "type": "number" }, "y": { "type": "number" } }
    });
    json!({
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
                    "launch_app",
                    "focus_window",
                    "open_url",
                    "media_control"
                ]
            },
            "som_id": { "type": "integer" },
            "from_som_id": { "type": "integer" },
            "to_som_id": { "type": "integer" },
            "norm": {
                "type": "boolean",
                "description": "Set true when this action's coordinates are normalized 0..1000."
            },
            "at": point_schema,
            "from": point_schema,
            "to": point_schema,
            "points": {
                "type": "array",
                "description": "Ordered path points for draw_path (each point as {x, y} or [x, y]).",
                "items": point_schema
            },
            "button": { "type": "string", "enum": ["left", "right", "middle"] },
            "double": { "type": "boolean" },
            "duration_ms": { "type": "integer" },
            "delta_x": { "type": "integer" },
            "delta_y": { "type": "integer" },
            "text": { "type": "string" },
            "press_enter": { "type": "boolean" },
            "keys": { "type": "array", "items": { "type": "string" } },
            "ms": { "type": "integer" },
            "name": { "type": "string" },
            "args": { "type": "array", "items": { "type": "string" } },
            "title_contains": { "type": "string" },
            "url": { "type": "string" },
            "command": {
                "type": "string",
                "enum": ["play", "pause", "play_pause", "next", "previous", "volume_up", "volume_down", "mute"]
            },
            "target_app": {
                "type": "string",
                "description": "Optional target player for media_control (e.g. 'qqmusic', 'cloudmusic', 'music')."
            }
        },
        "required": ["action"]
    })
}

fn execute_batch_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "intent": { "type": "string" },
            "target_window_title": { "type": "string" },
            "continue_after": {
                "type": "boolean",
                "description": "Set true when opening/switching an app or dialog requires inspecting the newly revealed screen in a follow-up step."
            },
            "norm": {
                "type": "boolean",
                "description": "Set true when coordinates in actions are normalized 0..1000 relative to desktop width/height."
            },
            "risk_hint": {
                "type": "string",
                "enum": ["safe", "caution", "high_risk"]
            },
            "actions": {
                "type": "array",
                "items": action_item_schema()
            }
        },
        "required": ["intent", "actions"]
    })
}

fn resize_caption_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "scale": {
                "type": "string",
                "enum": ["bigger", "smaller", "super_big", "reset"]
            }
        },
        "required": ["scale"]
    })
}

fn delegate_antigravity_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "prompt": { "type": "string", "description": "Detailed engineering task to run on Antigravity deep model." },
            "reason": { "type": "string", "description": "Short human-friendly reason for delegating." }
        },
        "required": ["prompt"]
    })
}

/// Converts a realtime model function call into concrete `BrainEvent`s and an acknowledgment payload.
pub fn dispatch_tool_call(
    name: &str,
    args: &Value,
    screen: Option<&ScreenFrameSummary>,
) -> ToolExecutionOutcome {
    match name {
        TOOL_DRAW_OVERLAY => {
            let mut events = Vec::new();
            if let Some(arr) = args.get("commands").and_then(Value::as_array) {
                for (idx, item) in arr.iter().enumerate() {
                    if let Some(cmd) = parse_overlay_command(item, screen, idx + 1) {
                        events.push(BrainEvent::Overlay(cmd));
                    }
                }
            } else if let Some(cmd) = parse_overlay_command(args, screen, 1) {
                // Also tolerate flat single-command tool calls.
                events.push(BrainEvent::Overlay(cmd));
            }

            if events.is_empty() {
                ToolExecutionOutcome {
                    events,
                    response_json: json!({
                        "ok": false,
                        "error": "No valid overlay commands or som_id could be resolved."
                    }),
                }
            } else {
                let count = events.len();
                ToolExecutionOutcome {
                    events,
                    response_json: json!({
                        "ok": true,
                        "drawn": count
                    }),
                }
            }
        }
        TOOL_EXECUTE_BATCH => match parse_action_batch(args, screen) {
            Some(batch) => {
                let count = batch.actions.len();
                let batch_id = batch.batch_id.clone();
                ToolExecutionOutcome {
                    events: vec![BrainEvent::ExecuteBatch(batch)],
                    response_json: json!({
                        "ok": true,
                        "batch_id": batch_id,
                        "dispatched_actions": count
                    }),
                }
            }
            None => ToolExecutionOutcome {
                events: Vec::new(),
                response_json: json!({
                    "ok": false,
                    "error": "No valid actions could be resolved from action_batch."
                }),
            },
        },
        TOOL_RESIZE_CAPTION => {
            let dir = args
                .get("scale")
                .or_else(|| args.get("directive"))
                .and_then(parse_caption_scale_value);
            match dir {
                Some(d) => ToolExecutionOutcome {
                    events: vec![BrainEvent::ResizeCaption(d)],
                    response_json: json!({ "ok": true, "scale": d }),
                },
                None => ToolExecutionOutcome {
                    events: Vec::new(),
                    response_json: json!({ "ok": false, "error": "Invalid caption scale directive." }),
                },
            }
        }
        TOOL_DELEGATE_ANTIGRAVITY => {
            let prompt = args
                .get("prompt")
                .or_else(|| args.get("task"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            match prompt {
                Some(p) => ToolExecutionOutcome {
                    events: vec![BrainEvent::DelegateToAntigravity {
                        prompt: p,
                        reason,
                    }],
                    response_json: json!({
                        "ok": true,
                        "status": "delegated_to_local_antigravity_deep_model"
                    }),
                },
                None => ToolExecutionOutcome {
                    events: Vec::new(),
                    response_json: json!({ "ok": false, "error": "Missing prompt for delegation." }),
                },
            }
        }
        other => ToolExecutionOutcome {
            events: Vec::new(),
            response_json: json!({
                "ok": false,
                "error": format!("Unknown tool: {other}")
            }),
        },
    }
}

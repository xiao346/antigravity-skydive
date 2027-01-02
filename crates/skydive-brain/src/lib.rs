//! `skydive-brain`: Pluggable 3-brain multimodal engine for Antigravity Skydive.
//!
//! Unified behind [`BrainManager`], [`BrainSession`], and [`BrainEvent`]:
//! - [`AntigravityAcpBrain`] (`BrainProvider::AntigravityAcp`): default zero-key local `agy acp`
//!   with hidden `CREATE_NO_WINDOW` persistent session, 3ms fast/deep model switching, native
//!   inline SoM JPEG + 16kHz WAV audio blocks, streaming `TextDelta` captions, and instant
//!   `session/cancel`.
//! - [`DomesticRealtimeBrain`] (`BrainProvider::DomesticRealtime`): WebSocket real-time
//!   bidirectional audio + screen + function-calling client supporting Alibaba Bailian
//!   `Qwen-Omni-Realtime` (`qwen3.8-omni-flash-realtime`) and Zhipu `GLM-Realtime`.
//! - [`GoogleGeminiLiveBrain`] (`BrainProvider::GoogleGeminiLive`): Google AI Studio
//!   `BidiGenerateContent` WebSocket client (`gemini-live-1` / `gemini-live-duplex-1`) with
//!   `START_OF_ACTIVITY_INTERRUPTS`, live audio/video streaming, and tool call/response loop.

pub mod acp;
pub mod deepseek;
pub mod domestic;
pub mod events;
pub mod fast_path;
pub mod gemini_live;
pub mod manager;
pub mod memory;
pub mod parser;
pub mod router;
pub mod tools;
pub mod util;

pub use acp::{
    build_session_close_request, discover_agy_binary, AntigravityAcpBrain, ClauseSplitter,
};
pub use deepseek::{
    build_deepseek_request_body, deepseek_model_supports_vision, format_deepseek_assistant_turn,
    format_deepseek_history, is_image_unsupported_error, is_known_text_only_deepseek_model,
    parse_deepseek_sse_line, resolve_deepseek_endpoint, resolve_deepseek_model,
    should_attempt_deepseek_vision, DeepSeekBrain, DEFAULT_DEEPSEEK_BASE_URL,
    DEFAULT_DEEPSEEK_MODEL,
};
pub use domestic::DomesticRealtimeBrain;
pub use events::{
    is_auth_error_text, validate_brain_config, BrainError, BrainEvent, BrainSession,
    BrainTurnInput, CaptionScaleDirective,
};
pub use fast_path::{
    generate_instant_ack, is_exact_fast_voice_command, try_fast_local_command,
    try_fast_local_command_with_prefs, FastActionPlan,
};
pub use gemini_live::GoogleGeminiLiveBrain;
pub use manager::BrainManager;
pub use memory::{
    compose_instructions_with_memory, detect_memory_command, preferred_music_app_from_prefs,
    ConversationTurn, MemoryCommand, MemoryData, MemoryStore, SyncWatermark,
    MAX_MEMORY_PREFERENCES, MAX_MEMORY_TURNS,
};
pub use parser::{
    format_screen_context, parse_structured_response, resolve_som_point, resolve_som_rect,
    IncrementalPlanActionScanner, IncrementalScanOutput, ParsedBrainResponse, StreamedActionEvent,
    StreamingReplyFilter, SKYDIVE_SYSTEM_INSTRUCTION,
};
pub use router::{
    detect_caption_scale, has_drawing_intent, is_act_request, is_browser_or_rich_ui_window,
    is_deep_coding_task, is_guide_request, is_pixel_free_action_prompt,
    is_pure_caption_scale_request, needs_visual_inspection, route_turn, should_attach_image,
    IntentRoute, ModelTier, SuggestedIntent,
};
pub use tools::{
    dispatch_tool_call, gemini_live_tool_definitions, openai_realtime_tool_definitions,
    ToolExecutionOutcome, TOOL_DELEGATE_ANTIGRAVITY, TOOL_DRAW_OVERLAY, TOOL_EXECUTE_BATCH,
    TOOL_RESIZE_CAPTION,
};
pub use util::{base64_to_pcm16, bytes_to_base64, pcm16_to_base64, pcm16_to_wav};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{
        build_acp_prompt_blocks, build_cancel_notification, build_initialize_request,
        build_prompt_request, build_session_close_request, build_session_new_request,
        build_set_model_request, dispatch_plan_events, expand_windows_env_vars,
        extract_acp_message_chunk, extract_install_dir_from_registry_value,
        is_continuation_or_verify_prompt, probe_agy_in_dirs, session_new_models_empty,
    };
    use crate::domestic::{
        build_domestic_audio_append, build_domestic_cancel, build_domestic_image_append,
        build_domestic_session_update, build_domestic_text_turn, build_domestic_tool_output,
        parse_domestic_server_event, resolve_domestic_endpoint, DEFAULT_GLM_REALTIME_ENDPOINT,
        DEFAULT_QWEN_OMNI_ENDPOINT,
    };
    use crate::gemini_live::{
        build_gemini_audio_chunk, build_gemini_client_content, build_gemini_image_frame,
        build_gemini_interrupt, build_gemini_live_url, build_gemini_setup,
        build_gemini_tool_response, normalize_gemini_model_name, parse_gemini_server_message,
    };
    use serde_json::json;
    use skydive_protocol::{
        AgentState, BrainProvider, DesktopAction, DomesticVendor, MediaCommand, MouseButton,
        OverlayCommand, OverlayTone, RiskLevel, ScreenFrameSummary, ScreenPoint, ScreenRect,
        SkydiveConfig, UiElementNode,
    };
    use tokio::sync::mpsc;

    fn sample_screen(num_elements: usize, with_image: bool) -> ScreenFrameSummary {
        let mut elements = Vec::new();
        let presets = [
            (1, "设置", "Button", ScreenRect { x: 100, y: 40, width: 80, height: 32 }),
            (2, "搜索框", "Edit", ScreenRect { x: 300, y: 40, width: 320, height: 34 }),
            (3, "发送", "Button", ScreenRect { x: 820, y: 640, width: 90, height: 36 }),
            (4, "显示", "ListItem", ScreenRect { x: 120, y: 180, width: 200, height: 42 }),
            (5, "确认支付 ¥99.00", "Button", ScreenRect { x: 700, y: 500, width: 160, height: 48 }),
            (6, "声音", "ListItem", ScreenRect { x: 120, y: 230, width: 200, height: 42 }),
            (7, "网络", "ListItem", ScreenRect { x: 120, y: 280, width: 200, height: 42 }),
            (8, "蓝牙", "ListItem", ScreenRect { x: 120, y: 330, width: 200, height: 42 }),
        ];
        for (id, name, role, rect) in presets.into_iter().take(num_elements) {
            elements.push(UiElementNode {
                som_id: id,
                name: name.into(),
                role: role.into(),
                rect,
                enabled: true,
                focused: id == 2,
            });
        }
        ScreenFrameSummary {
            width: 1920,
            height: 1080,
            scale_factor: 1.25,
            foreground_title: "Windows 设置".into(),
            foreground_elevated: false,
            elements,
            image_base64: if with_image {
                Some("fake_jpeg_base64_data".into())
            } else {
                None
            },
            image_mime: if with_image {
                Some("image/jpeg".into())
            } else {
                None
            },
            image_width: if with_image { Some(1280) } else { None },
            image_height: if with_image { Some(720) } else { None },
            captured_at_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn caption_scale_intent_detection_zh_and_en() {
        assert_eq!(
            detect_caption_scale("字大一点"),
            Some(CaptionScaleDirective::Bigger)
        );
        assert_eq!(
            detect_caption_scale("把字调到超大"),
            Some(CaptionScaleDirective::SuperBig)
        );
        assert_eq!(
            detect_caption_scale("make it super big please"),
            Some(CaptionScaleDirective::SuperBig)
        );
        assert_eq!(
            detect_caption_scale("字小一点"),
            Some(CaptionScaleDirective::Smaller)
        );
        assert_eq!(
            detect_caption_scale("恢复默认大小"),
            Some(CaptionScaleDirective::Reset)
        );
        assert_eq!(
            detect_caption_scale("reset caption size"),
            Some(CaptionScaleDirective::Reset)
        );
        assert_eq!(detect_caption_scale("帮我打开设置"), None);

        // Pure vs compound caption scale requests
        assert_eq!(
            is_pure_caption_scale_request("超大"),
            Some(CaptionScaleDirective::SuperBig)
        );
        assert_eq!(
            is_pure_caption_scale_request("字大一点，顺便帮我打开设置"),
            None
        );
    }

    #[test]
    fn model_routing_and_zero_key_image_optimization() {
        let cfg = SkydiveConfig::default();

        // Coding / debugging -> 3ms hot switch to deep model (`gemini-4-neon-high`), no image needed
        let code_screen = sample_screen(8, true);
        let code_route = route_turn(
            &BrainTurnInput::text("帮我修一下这个 Rust 编译报错").with_screen(Some(code_screen)),
            &cfg,
        );
        assert_eq!(code_route.model_tier, ModelTier::Deep);
        assert_eq!(code_route.target_model_id, "gemini-4-neon-high");
        assert_eq!(code_route.intent, SuggestedIntent::CodeOrDeep);
        assert!(!code_route.attach_image);

        // Straightforward GUI action with rich UIA tree -> fast model (`gemini-4-hydrogen-low`), text-only UI tree!
        let rich_screen = sample_screen(8, true);
        let gui_route = route_turn(
            &BrainTurnInput::text("帮我点开设置里的显示").with_screen(Some(rich_screen)),
            &cfg,
        );
        assert_eq!(gui_route.model_tier, ModelTier::Fast);
        assert_eq!(gui_route.target_model_id, "gemini-4-hydrogen-low");
        assert_eq!(gui_route.intent, SuggestedIntent::Act);
        assert!(!gui_route.attach_image);

        // Sparse UI tree (<5 controls) -> attaches SoM JPEG image!
        let sparse_screen = sample_screen(2, true);
        let sparse_route = route_turn(
            &BrainTurnInput::text("帮我点开这个图标").with_screen(Some(sparse_screen)),
            &cfg,
        );
        assert_eq!(sparse_route.model_tier, ModelTier::Fast);
        assert!(sparse_route.attach_image);

        // Visual query even with rich UI tree -> attaches SoM JPEG image!
        let rich_screen2 = sample_screen(8, true);
        let visual_route = route_turn(
            &BrainTurnInput::text("右上角那个蓝色图标是什么").with_screen(Some(rich_screen2)),
            &cfg,
        );
        assert!(visual_route.attach_image);

        // Guide request -> fast model + Guide hint
        let guide_route = route_turn(
            &BrainTurnInput::text("教我显示设置在哪里点").with_screen(Some(sample_screen(8, true))),
            &cfg,
        );
        assert_eq!(guide_route.intent, SuggestedIntent::Guide);
        assert_eq!(guide_route.model_tier, ModelTier::Fast);
        assert!(!guide_route.attach_image);
    }

    #[test]
    fn structured_parser_resolves_som_ids_for_actions_and_overlays() {
        let screen = sample_screen(6, true);
        let raw = r#"好的，我先帮你点开搜索框并输入“显示”。
<skydive_plan>
{
  "caption_scale": "bigger",
  "overlay_commands": [
    {"kind": "highlight_box", "som_id": 2, "label": "搜索框", "tone": "guide"},
    {"kind": "arrow", "from_som_id": 1, "to_som_id": 2, "tone": "action"},
    {"kind": "callout", "som_id": 4, "title": "显示设置", "step": 2}
  ],
  "action_batch": {
    "intent": "搜索显示设置",
    "risk_hint": "safe",
    "actions": [
      {"action": "move_mouse", "som_id": 2, "duration_ms": 240},
      {"action": "click", "som_id": 2, "button": "left", "double": false},
      {"action": "wait", "ms": 150},
      {"action": "type_text", "text": "显示", "press_enter": true},
      {"action": "click", "at": {"x": 150, "y": 200}, "button": "right"}
    ]
  }
}
</skydive_plan>"#;

        let parsed = parse_structured_response(raw, Some(&screen));
        assert_eq!(parsed.reply, "好的，我先帮你点开搜索框并输入“显示”。");
        assert_eq!(parsed.caption_scale, Some(CaptionScaleDirective::Bigger));
        assert_eq!(parsed.overlay_commands.len(), 3);

        // Verify HighlightBox resolved som_id 2 -> exact ScreenRect
        match &parsed.overlay_commands[0] {
            OverlayCommand::HighlightBox { rect, label, tone, .. } => {
                assert_eq!(
                    *rect,
                    ScreenRect {
                        x: 300,
                        y: 40,
                        width: 320,
                        height: 34
                    }
                );
                assert_eq!(label.as_deref(), Some("搜索框"));
                assert_eq!(*tone, OverlayTone::Guide);
            }
            other => panic!("expected HighlightBox, got {other:?}"),
        }

        // Verify Arrow resolved from_som_id 1 & to_som_id 2 -> exact centers
        match &parsed.overlay_commands[1] {
            OverlayCommand::Arrow { from, to, .. } => {
                assert_eq!(*from, ScreenPoint { x: 140, y: 56 });
                assert_eq!(*to, ScreenPoint { x: 460, y: 57 });
            }
            other => panic!("expected Arrow, got {other:?}"),
        }

        // Verify Callout resolved som_id 4 -> center
        match &parsed.overlay_commands[2] {
            OverlayCommand::Callout { anchor, step, .. } => {
                assert_eq!(*anchor, ScreenPoint { x: 220, y: 201 });
                assert_eq!(*step, Some(2));
            }
            other => panic!("expected Callout, got {other:?}"),
        }

        // Verify ActionBatch resolved som_id 2 center + explicit point
        let batch = parsed.action_batch.expect("expected action_batch");
        assert_eq!(batch.intent, "搜索显示设置");
        // Omitted `target_window_title` must NEVER be auto-filled from old `screen.foreground_title`.
        assert_eq!(batch.target_window_title, None);
        assert!(!batch.continue_after);
        assert_eq!(batch.risk_hint, RiskLevel::Safe);
        assert_eq!(batch.actions.len(), 5);

        match &batch.actions[0] {
            DesktopAction::MoveMouse { to, duration_ms } => {
                assert_eq!(*to, ScreenPoint { x: 460, y: 57 });
                assert_eq!(*duration_ms, 240);
            }
            other => panic!("expected MoveMouse, got {other:?}"),
        }
        match &batch.actions[1] {
            DesktopAction::Click { at, button, double } => {
                assert_eq!(*at, ScreenPoint { x: 460, y: 57 });
                assert_eq!(*button, MouseButton::Left);
                assert!(!*double);
            }
            other => panic!("expected Click, got {other:?}"),
        }
        match &batch.actions[4] {
            DesktopAction::Click { at, button, .. } => {
                assert_eq!(*at, ScreenPoint { x: 150, y: 200 });
                assert_eq!(*button, MouseButton::Right);
            }
            other => panic!("expected explicit right Click, got {other:?}"),
        }
    }

    #[test]
    fn structured_parser_supports_pure_json_and_fenced_fallback() {
        let screen = sample_screen(5, false);
        let fenced = "```json\n{\"reply\":\"已为你标出支付按钮\",\"overlay_commands\":[{\"kind\":\"highlight_box\",\"som_id\":\"[5]\",\"tone\":\"danger\"}]}\n```";
        let parsed = parse_structured_response(fenced, Some(&screen));
        assert_eq!(parsed.reply, "已为你标出支付按钮");
        assert_eq!(parsed.overlay_commands.len(), 1);
        match &parsed.overlay_commands[0] {
            OverlayCommand::HighlightBox { rect, tone, .. } => {
                assert_eq!(rect.x, 700);
                assert_eq!(*tone, OverlayTone::Danger);
            }
            other => panic!("unexpected overlay {other:?}"),
        }
    }

    #[test]
    fn streaming_reply_filter_never_leaks_plan_tag_across_chunk_splits() {
        let mut filter = StreamingReplyFilter::new();
        let chunks = [
            "好的，",
            "正在帮你点开设置。\n<sky",
            "dive_plan>\n{\"action_batch\":",
            "null}\n</skydive_plan>",
        ];
        let mut streamed = String::new();
        for c in chunks {
            if let Some(d) = filter.push(c) {
                streamed.push_str(&d);
            }
        }
        if let Some(tail) = filter.finish() {
            streamed.push_str(&tail);
        }
        assert_eq!(streamed, "好的，正在帮你点开设置。");
        assert!(!streamed.contains("<skydive_plan"));
    }

    #[test]
    fn acp_jsonrpc_message_builders_and_chunk_extractor() {
        let init = build_initialize_request(1);
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["params"]["protocolVersion"], 1);

        let new_sess = build_session_new_request(2, r"C:\work");
        assert_eq!(new_sess["method"], "session/new");
        assert_eq!(new_sess["params"]["cwd"], r"C:\work");

        let set_model = build_set_model_request(3, "sid-1", "gemini-helium-low");
        assert_eq!(set_model["method"], "session/set_model");
        assert_eq!(set_model["params"]["modelId"], "gemini-helium-low");

        let screen = sample_screen(4, true);
        let wav = pcm16_to_wav(&[0, 1200, -1200, 300], 16000);
        let blocks = build_acp_prompt_blocks("点一下设置", Some(&screen), true, Some(&wav));
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/jpeg");
        assert_eq!(blocks[2]["type"], "audio");
        assert_eq!(blocks[2]["mimeType"], "audio/wav");

        let prompt_req = build_prompt_request(4, "sid-1", "hello", Some(&screen), false, None);
        assert_eq!(prompt_req["params"]["prompt"].as_array().unwrap().len(), 1);

        let cancel = build_cancel_notification("sid-1");
        assert_eq!(cancel["method"], "session/cancel");
        assert!(cancel.get("id").is_none());

        let notif = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sid-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "你好" }
                }
            }
        });
        assert_eq!(extract_acp_message_chunk(&notif), Some("你好"));
    }

    #[test]
    fn domestic_realtime_protocol_builders_and_parser() {
        let mut cfg = SkydiveConfig {
            brain_provider: BrainProvider::DomesticRealtime,
            domestic_vendor: DomesticVendor::QwenOmniRealtime,
            ..Default::default()
        };
        assert_eq!(resolve_domestic_endpoint(&cfg), DEFAULT_QWEN_OMNI_ENDPOINT);

        cfg.domestic_vendor = DomesticVendor::GlmRealtime;
        assert_eq!(resolve_domestic_endpoint(&cfg), DEFAULT_GLM_REALTIME_ENDPOINT);

        cfg.domestic_endpoint = "wss://custom.example/ws".into();
        assert_eq!(resolve_domestic_endpoint(&cfg), "wss://custom.example/ws");

        let qwen_setup =
            build_domestic_session_update(DomesticVendor::QwenOmniRealtime, SKYDIVE_SYSTEM_INSTRUCTION);
        assert_eq!(qwen_setup["type"], "session.update");
        assert_eq!(qwen_setup["session"]["tools"].as_array().unwrap().len(), 4);

        let glm_setup =
            build_domestic_session_update(DomesticVendor::GlmRealtime, SKYDIVE_SYSTEM_INSTRUCTION);
        assert_eq!(glm_setup["session"]["beta_fields"]["chat_mode"], "video_passive");

        let img_qwen = build_domestic_image_append(DomesticVendor::QwenOmniRealtime, "abc123");
        assert_eq!(img_qwen["type"], "input_image_buffer.append");
        assert_eq!(img_qwen["image"], "abc123");

        let img_glm = build_domestic_image_append(DomesticVendor::GlmRealtime, "abc123");
        assert_eq!(img_glm["type"], "input_audio_buffer.append_video_frame");

        let audio_msg = build_domestic_audio_append(&[100, -200, 300]);
        assert_eq!(audio_msg["type"], "input_audio_buffer.append");
        assert_eq!(
            base64_to_pcm16(audio_msg["audio"].as_str().unwrap()).unwrap(),
            vec![100, -200, 300]
        );

        let turn_msgs = build_domestic_text_turn("帮我打开设置");
        assert_eq!(turn_msgs[0]["type"], "conversation.item.create");
        assert_eq!(turn_msgs[1]["type"], "response.create");
        assert_eq!(build_domestic_cancel()["type"], "response.cancel");

        // Parse server tool call & audio delta
        let screen = sample_screen(4, false);
        let mut buf = String::new();
        let fc_event = json!({
            "type": "response.function_call_arguments.done",
            "call_id": "call-42",
            "name": "resize_caption",
            "arguments": "{\"scale\":\"super_big\"}"
        });
        let parsed = parse_domestic_server_event(&fc_event, Some(&screen), &mut buf);
        assert_eq!(parsed.replies.len(), 2);
        assert!(matches!(
            parsed.events.first(),
            Some(BrainEvent::ResizeCaption(CaptionScaleDirective::SuperBig))
        ));

        let tool_out = build_domestic_tool_output("call-42", &json!({"ok": true}));
        assert_eq!(tool_out[0]["item"]["type"], "function_call_output");

        let audio_in = json!({
            "type": "response.audio.delta",
            "delta": pcm16_to_base64(&[11, 22, -33])
        });
        let parsed_audio = parse_domestic_server_event(&audio_in, Some(&screen), &mut buf);
        match parsed_audio.events.first() {
            Some(BrainEvent::AudioOutPcm24k(samples)) => assert_eq!(samples, &vec![11, 22, -33]),
            other => panic!("expected AudioOutPcm24k, got {other:?}"),
        }
    }

    #[test]
    fn gemini_live_protocol_builders_and_tool_loop() {
        assert_eq!(normalize_gemini_model_name("gemini-live-1"), "models/gemini-live-1");
        assert_eq!(
            normalize_gemini_model_name("models/gemini-live-duplex-1"),
            "models/gemini-live-duplex-1"
        );
        assert!(build_gemini_live_url("TEST_KEY").contains("BidiGenerateContent?key=TEST_KEY"));

        let setup = build_gemini_setup("gemini-live-duplex-1", SKYDIVE_SYSTEM_INSTRUCTION);
        assert_eq!(setup["setup"]["model"], "models/gemini-live-duplex-1");
        assert_eq!(
            setup["setup"]["realtimeInputConfig"]["activityHandling"],
            "START_OF_ACTIVITY_INTERRUPTS"
        );
        assert_eq!(
            setup["setup"]["tools"][0]["functionDeclarations"]
                .as_array()
                .unwrap()
                .len(),
            4
        );

        let audio = build_gemini_audio_chunk(&[500, -500]);
        assert_eq!(
            audio["realtimeInput"]["audio"]["mimeType"],
            "audio/pcm;rate=16000"
        );
        let frame = build_gemini_image_frame("jpeg_b64", "image/jpeg");
        assert_eq!(frame["realtimeInput"]["video"]["data"], "jpeg_b64");
        let content = build_gemini_client_content("你好");
        assert_eq!(content["clientContent"]["turnComplete"], true);
        assert!(build_gemini_interrupt()["realtimeInput"]["activityStart"].is_object());

        // Test tool call loop (draw_overlay with som_id + delegate_to_antigravity)
        let screen = sample_screen(4, false);
        let mut buf = String::new();
        let tool_msg = json!({
            "toolCall": {
                "functionCalls": [
                    {
                        "id": "fc-1",
                        "name": "draw_overlay",
                        "args": {
                            "commands": [
                                {"kind": "highlight_box", "som_id": 1, "label": "设置"}
                            ]
                        }
                    },
                    {
                        "id": "fc-2",
                        "name": "delegate_to_antigravity",
                        "args": {
                            "prompt": "修复 main.rs 里的编译错误",
                            "reason": "需要修改本地源码"
                        }
                    }
                ]
            }
        });
        let parsed = parse_gemini_server_message(&tool_msg, Some(&screen), &mut buf);
        assert_eq!(parsed.events.len(), 2);
        assert!(matches!(
            &parsed.events[0],
            BrainEvent::Overlay(OverlayCommand::HighlightBox { rect, .. }) if rect.x == 100
        ));
        assert!(matches!(
            &parsed.events[1],
            BrainEvent::DelegateToAntigravity { prompt, .. } if prompt.contains("main.rs")
        ));
        assert_eq!(parsed.replies.len(), 1);
        assert_eq!(
            parsed.replies[0]["toolResponse"]["functionResponses"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        let resp_msg = build_gemini_tool_response(vec![(
            "fc-1".into(),
            "draw_overlay".into(),
            json!({"ok": true}),
        )]);
        assert_eq!(resp_msg["toolResponse"]["functionResponses"][0]["id"], "fc-1");
    }

    #[tokio::test]
    async fn brain_manager_handles_pure_caption_resize_instantly_without_network() {
        let cfg = SkydiveConfig::default();
        let (mgr, mut rx) = BrainManager::new(cfg);

        mgr.submit_text("字调到超大", None).await.unwrap();

        let ev1 = rx.recv().await.unwrap();
        let ev2 = rx.recv().await.unwrap();
        let ev3 = rx.recv().await.unwrap();

        assert!(matches!(
            ev1,
            BrainEvent::ResizeCaption(CaptionScaleDirective::SuperBig)
        ));
        assert!(matches!(ev2, BrainEvent::FinalReply(ref s) if s.contains("超大")));
        assert!(matches!(ev3, BrainEvent::Status(AgentState::Idle)));
    }

    #[test]
    fn streaming_reply_filter_suppresses_raw_json_start() {
        let mut filter = StreamingReplyFilter::new();
        assert_eq!(filter.push("  {\"reply\":"), None);
        assert_eq!(filter.push("\"你好\"}"), None);
        assert_eq!(filter.finish(), None);
    }

    #[test]
    fn structured_parser_skips_unknown_som_id_safely() {
        let screen = sample_screen(2, false);
        let raw = r#"尝试点击按钮。
<skydive_plan>
{
  "action_batch": {
    "intent": "点击有效按钮并忽略无效ID",
    "actions": [
      {"action": "click", "som_id": 999},
      {"action": "move_mouse", "som_id": 1},
      {"action": "click", "som_id": 1}
    ]
  }
}
</skydive_plan>"#;
        let parsed = parse_structured_response(raw, Some(&screen));
        let batch = parsed.action_batch.expect("expected valid actions to remain");
        assert_eq!(batch.actions.len(), 2);
    }

    #[test]
    fn wav_encoder_builds_valid_16khz_mono_riff_header() {
        let wav = pcm16_to_wav(&[0, 1000, -1000, 500], 16000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + 8);
    }

    #[tokio::test]
    async fn brain_manager_hot_switches_providers_cleanly() {
        let cfg = SkydiveConfig::default();
        let (mgr, _rx) = BrainManager::new(cfg.clone());
        assert_eq!(mgr.active_provider(), BrainProvider::AntigravityAcp);

        let mut next = cfg.clone();
        next.brain_provider = BrainProvider::DomesticRealtime;
        next.domestic_api_key = "sk-demo".into();
        mgr.update_config(next.clone()).await.unwrap();
        assert_eq!(mgr.active_provider(), BrainProvider::DomesticRealtime);
        assert!(mgr.validate_active_config().is_ok());

        next.brain_provider = BrainProvider::GoogleGeminiLive;
        next.gemini_api_key = "AIza-demo".into();
        mgr.update_config(next).await.unwrap();
        assert_eq!(mgr.active_provider(), BrainProvider::GoogleGeminiLive);
        assert!(mgr.validate_active_config().is_ok());

        mgr.cancel_now();
        mgr.shutdown().await;
    }
    #[test]
    fn brain_manager_constructible_outside_tokio_runtime() {
        // Must NOT panic when called synchronously from `fn main()` or Tauri `setup()`.
        let cfg = SkydiveConfig {
            brain_provider: BrainProvider::DomesticRealtime,
            domestic_api_key: "sk-sync-test".into(),
            ..Default::default()
        };
        let (mgr, mut rx) = BrainManager::new(cfg);
        assert_eq!(mgr.active_provider(), BrainProvider::DomesticRealtime);
        mgr.cancel_now();

        // Once entered into a Tokio runtime later, the lazy bridge starts cleanly and forwards events.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            mgr.submit_text("字大一点", None).await.unwrap();
            let ev1 = rx.recv().await.unwrap();
            assert!(matches!(
                ev1,
                BrainEvent::ResizeCaption(CaptionScaleDirective::Bigger)
            ));
            let ev2 = rx.recv().await.unwrap();
            assert!(matches!(ev2, BrainEvent::FinalReply(_)));
        });
    }

    #[test]
    fn acp_permission_request_reply_fails_safe_without_auto_approve() {
        let with_reject = json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "session/request_permission",
            "params": {
                "options": [
                    { "optionId": "opt-allow", "kind": "allow_once" },
                    { "optionId": "opt-reject", "kind": "reject_once" }
                ]
            }
        });
        let reply = crate::acp::build_server_request_reply(99, "session/request_permission", &with_reject);
        assert_eq!(reply["result"]["outcome"]["outcome"], "selected");
        assert_eq!(reply["result"]["outcome"]["optionId"], "opt-reject");

        // When only allow options exist, cancel rather than auto-approving!
        let allow_only = json!({
            "jsonrpc": "2.0",
            "id": 100,
            "method": "session/request_permission",
            "params": {
                "options": [
                    { "optionId": "opt-allow", "kind": "allow_once" }
                ]
            }
        });
        let reply2 = crate::acp::build_server_request_reply(100, "session/request_permission", &allow_only);
        assert_eq!(reply2["result"]["outcome"]["outcome"], "cancelled");
    }

    #[test]
    fn config_validation_rejects_missing_keys_and_allows_zero_key_acp() {
        let mut cfg = SkydiveConfig::default();
        assert!(validate_brain_config(&cfg).is_ok());

        cfg.brain_provider = BrainProvider::DomesticRealtime;
        assert!(validate_brain_config(&cfg).is_err());
        cfg.domestic_api_key = "sk-test".into();
        assert!(validate_brain_config(&cfg).is_ok());

        cfg.brain_provider = BrainProvider::GoogleGeminiLive;
        assert!(validate_brain_config(&cfg).is_err());
        cfg.gemini_api_key = "AIza-test".into();
        assert!(validate_brain_config(&cfg).is_ok());
    }

    #[test]
    fn parser_fixes_focus_change_self_destruct_and_parses_new_actions() {
        let screen = sample_screen(4, false);

        // 1. Explicit target_window_title: null stays None (never overwritten with old screen foreground)
        let null_target = r#"好的，我帮您打开浏览器。
<skydive_plan>
{
  "action_batch": {
    "intent": "打开浏览器并继续",
    "target_window_title": null,
    "continue_after": true,
    "risk_hint": "safe",
    "actions": [
      {"action": "launch_app", "name": "chrome", "args": ["--new-window"]},
      {"action": "focus_window", "title_contains": "QQ音乐"},
      {"action": "open_url", "url": "https://www.bilibili.com"},
      {"action": "media_control", "command": "play_pause"}
    ]
  }
}
</skydive_plan>"#;
        let parsed = parse_structured_response(null_target, Some(&screen));
        let batch = parsed.action_batch.expect("expected action_batch");
        assert_eq!(batch.target_window_title, None);
        assert!(batch.continue_after);
        assert_eq!(batch.actions.len(), 4);
        assert!(matches!(
            &batch.actions[0],
            DesktopAction::LaunchApp { name, args } if name == "chrome" && args == &vec!["--new-window".to_string()]
        ));
        assert!(matches!(
            &batch.actions[1],
            DesktopAction::FocusWindow { title_contains } if title_contains == "QQ音乐"
        ));
        assert!(matches!(
            &batch.actions[2],
            DesktopAction::OpenUrl { url } if url == "https://www.bilibili.com"
        ));
        assert!(matches!(
            &batch.actions[3],
            DesktopAction::MediaControl {
                command: MediaCommand::PlayPause,
                target_app: None
            }
        ));

        // 2. Explicit non-empty target_window_title IS preserved for non-focus-changing clicks
        let explicit_safe = r#"点击搜索框。
<skydive_plan>
{
  "action_batch": {
    "intent": "点击搜索框",
    "target_window_title": "Windows 设置",
    "actions": [
      {"action": "click", "som_id": 2}
    ]
  }
}
</skydive_plan>"#;
        let parsed2 = parse_structured_response(explicit_safe, Some(&screen));
        let batch2 = parsed2.action_batch.expect("expected batch2");
        assert_eq!(batch2.target_window_title.as_deref(), Some("Windows 设置"));
        assert!(!batch2.continue_after);

        // 3. Even if LLM explicitly sets target_window_title, focus-changing actions force it to None!
        let focus_hotkey = r#"切换窗口。
<skydive_plan>
{
  "action_batch": {
    "intent": "Win+R 运行",
    "target_window_title": "Windows 设置",
    "actions": [
      {"action": "hotkey", "keys": ["win", "r"]}
    ]
  }
}
</skydive_plan>"#;
        let parsed3 = parse_structured_response(focus_hotkey, Some(&screen));
        assert_eq!(parsed3.action_batch.unwrap().target_window_title, None);

        let alt_hotkey = r#"切到上个窗口。
<skydive_plan>
{
  "action_batch": {
    "intent": "Alt+Tab",
    "target_window_title": "Windows 设置",
    "actions": [
      {"action": "hotkey", "keys": ["Alt", "Tab"]}
    ]
  }
}
</skydive_plan>"#;
        let parsed4 = parse_structured_response(alt_hotkey, Some(&screen));
        assert_eq!(parsed4.action_batch.unwrap().target_window_title, None);

        let explicit_with_launch = r#"打开微信。
<skydive_plan>
{
  "action_batch": {
    "intent": "打开微信",
    "target_window_title": "Windows 设置",
    "actions": [
      {"action": "launch_app", "name": "weixin"}
    ]
  }
}
</skydive_plan>"#;
        let parsed5 = parse_structured_response(explicit_with_launch, Some(&screen));
        assert_eq!(parsed5.action_batch.unwrap().target_window_title, None);

        // 4. Reject unsafe URL schemes in open_url
        let unsafe_url = r#"打开。
<skydive_plan>
{
  "action_batch": {
    "intent": "unsafe",
    "actions": [
      {"action": "open_url", "url": "file:///C:/Windows/System32/cmd.exe"}
    ]
  }
}
</skydive_plan>"#;
        let parsed6 = parse_structured_response(unsafe_url, Some(&screen));
        assert!(parsed6.action_batch.is_none());
    }

    #[test]
    fn fast_path_handles_browsers_music_media_apps_and_search_instantly() {
        // Browser commands
        for phrase in [
            "打开浏览器",
            "打开谷歌浏览器",
            "打开Chrome",
            "帮我开个浏览器",
            "可以帮我打开浏览器吗？",
        ] {
            let plan = try_fast_local_command(phrase)
                .unwrap_or_else(|| panic!("expected fast path for '{phrase}'"));
            assert_eq!(plan.instant_reply, "浏览器开了。");
            assert_eq!(plan.batch.target_window_title, None);
            assert!(!plan.batch.continue_after);
            assert!(matches!(
                plan.batch.actions.as_slice(),
                [DesktopAction::LaunchApp { name, .. }] if name == "chrome"
            ));
        }

        let edge_plan = try_fast_local_command("打开Edge").expect("edge fast path");
        assert_eq!(edge_plan.instant_reply, "浏览器开了。");
        assert!(matches!(
            edge_plan.batch.actions.as_slice(),
            [DesktopAction::LaunchApp { name, .. }] if name == "edge"
        ));

        // Generic music playback -> LaunchApp("qqmusic") + targeted MediaCommand::Play
        for phrase in ["放首歌", "播放音乐", "来首歌", "听首歌", "放点音乐", "play music"] {
            let plan = try_fast_local_command(phrase)
                .unwrap_or_else(|| panic!("expected fast path for '{phrase}'"));
            assert_eq!(plan.instant_reply, "放歌了。");
            assert!(!plan.batch.continue_after);
            assert!(matches!(
                plan.batch.actions.as_slice(),
                [
                    DesktopAction::LaunchApp { name, .. },
                    DesktopAction::Wait { .. },
                    DesktopAction::MediaControl {
                        command: MediaCommand::Play,
                        target_app: Some(target),
                    }
                ] if name == "qqmusic" && target == "qqmusic"
            ));
        }

        // Generic music playback honoring remembered NetEase preference!
        let netease_prefs = vec!["默认用网易云音乐听歌".to_string()];
        let pref_plan = try_fast_local_command_with_prefs("放首歌", &netease_prefs)
            .expect("netease preferred play");
        assert_eq!(pref_plan.instant_reply, "放歌了。");
        assert!(matches!(
            pref_plan.batch.actions.as_slice(),
            [
                DesktopAction::LaunchApp { name, .. },
                DesktopAction::Wait { .. },
                DesktopAction::MediaControl {
                    command: MediaCommand::Play,
                    target_app: Some(target),
                }
            ] if name == "cloudmusic" && target == "cloudmusic"
        ));

        // Resume playback -> explicit Play targeting music
        let resume_plan = try_fast_local_command("继续播放").expect("resume fast path");
        assert_eq!(resume_plan.instant_reply, "继续放了。");
        assert!(matches!(
            resume_plan.batch.actions.as_slice(),
            [DesktopAction::MediaControl {
                command: MediaCommand::Play,
                target_app: Some(t),
            }] if t == "music"
        ));

        // Specific song/artist -> NEVER blindly Play; opens music app with continue_after = true!
        for phrase in ["放一首晴天", "在QQ音乐搜周杰伦", "听周杰伦的歌"] {
            let plan = try_fast_local_command(phrase)
                .unwrap_or_else(|| panic!("expected music handoff for '{phrase}'"));
            assert_eq!(plan.instant_reply, "打开QQ音乐找歌。");
            assert!(plan.batch.continue_after);
            assert!(matches!(
                plan.batch.actions.as_slice(),
                [DesktopAction::LaunchApp { name, .. }] if name == "qqmusic"
            ));
        }

        // Paint / 画板 standalone open vs open + draw multi-step handoff
        for phrase in ["打开画板", "打开画图", "open paint"] {
            let p = try_fast_local_command(phrase)
                .unwrap_or_else(|| panic!("expected paint open for '{phrase}'"));
            assert_eq!(p.instant_reply, "画图开了。");
            assert!(!p.batch.continue_after);
            assert!(matches!(
                p.batch.actions.as_slice(),
                [DesktopAction::LaunchApp { name, .. }] if name == "mspaint"
            ));
        }

        for phrase in [
            "打开画板画个笑脸",
            "打开画图帮我画太阳",
            "帮我用画板画只猫",
            "在画板里画个圆",
        ] {
            let p = try_fast_local_command(phrase)
                .unwrap_or_else(|| panic!("expected paint+draw for '{phrase}'"));
            assert_eq!(p.instant_reply, "打开画图，这就画。");
            assert!(p.batch.continue_after);
            assert!(matches!(
                p.batch.actions.as_slice(),
                [DesktopAction::LaunchApp { name, .. }] if name == "mspaint"
            ));
        }

        // Media transport & volume controls
        for phrase in ["暂停", "停一下", "暂停音乐", "停止播放"] {
            let pause_plan = try_fast_local_command(phrase)
                .unwrap_or_else(|| panic!("expected pause for '{phrase}'"));
            assert_eq!(pause_plan.instant_reply, "停了。");
            assert!(matches!(
                pause_plan.batch.actions.as_slice(),
                [DesktopAction::MediaControl {
                    command: MediaCommand::Pause,
                    target_app: None,
                }]
            ));
        }

        for phrase in ["下一首", "切歌"] {
            let p = try_fast_local_command(phrase).expect("next");
            assert_eq!(p.instant_reply, "下一首。");
            assert!(matches!(
                p.batch.actions.as_slice(),
                [DesktopAction::MediaControl {
                    command: MediaCommand::Next,
                    target_app: Some(t),
                }] if t == "music"
            ));
        }

        let prev_plan = try_fast_local_command("上一首").expect("prev");
        assert_eq!(prev_plan.instant_reply, "上一首。");
        assert!(matches!(
            prev_plan.batch.actions.as_slice(),
            [DesktopAction::MediaControl {
                command: MediaCommand::Previous,
                target_app: Some(t),
            }] if t == "music"
        ));

        for phrase in ["音量大一点", "调大音量"] {
            // Volume commands must NEVER be hijacked as caption font resize!
            assert_eq!(detect_caption_scale(phrase), None);
            assert_eq!(is_pure_caption_scale_request(phrase), None);
            let p = try_fast_local_command(phrase).expect("vol up");
            assert_eq!(p.instant_reply, "声音大了。");
            assert_eq!(p.batch.actions.len(), 3);
            assert!(p.batch.actions.iter().all(|a| matches!(
                a,
                DesktopAction::MediaControl {
                    command: MediaCommand::VolumeUp,
                    target_app: None,
                }
            )));
        }

        assert_eq!(detect_caption_scale("音量小一点"), None);
        let vol_down = try_fast_local_command("音量小一点").expect("vol down");
        assert_eq!(vol_down.instant_reply, "声音小了。");
        assert_eq!(vol_down.batch.actions.len(), 3);
        assert!(vol_down.batch.actions.iter().all(|a| matches!(
            a,
            DesktopAction::MediaControl {
                command: MediaCommand::VolumeDown,
                target_app: None,
            }
        )));

        let mute_plan = try_fast_local_command("静音").expect("mute");
        assert_eq!(mute_plan.instant_reply, "静音了。");
        assert!(matches!(
            mute_plan.batch.actions.as_slice(),
            [DesktopAction::MediaControl {
                command: MediaCommand::Mute,
                target_app: None,
            }]
        ));

        // Everyday Windows apps
        let app_cases = [
            ("打开微信", "weixin", "微信开了。"),
            ("打开QQ音乐", "qqmusic", "QQ音乐开了。"),
            ("打开网易云", "cloudmusic", "网易云开了。"),
            ("打开设置", "settings", "设置开了。"),
            ("打开记事本", "notepad", "记事本开了。"),
            ("打开计算器", "calc", "计算器开了。"),
            ("打开文件管理器", "explorer", "文件管理器开了。"),
        ];
        for (phrase, expected_app, expected_reply) in app_cases {
            let p = try_fast_local_command(phrase)
                .unwrap_or_else(|| panic!("expected fast path for '{phrase}'"));
            assert_eq!(p.instant_reply, expected_reply);
            assert!(!p.batch.continue_after);
            assert!(matches!(
                p.batch.actions.as_slice(),
                [DesktopAction::LaunchApp { name, .. }] if name == expected_app
            ));
        }

        // Direct sites & search
        let site_cases = [
            ("打开B站", "https://www.bilibili.com", "B站开了。"),
            ("打开百度", "https://www.baidu.com", "百度开了。"),
            ("打开YouTube", "https://www.youtube.com", "YouTube开了。"),
            ("打开GitHub", "https://github.com", "GitHub开了。"),
        ];
        for (phrase, expected_url, expected_reply) in site_cases {
            let p = try_fast_local_command(phrase)
                .unwrap_or_else(|| panic!("expected fast path for '{phrase}'"));
            assert_eq!(p.instant_reply, expected_reply);
            assert!(!p.instant_reply.contains("已经为您"));
            assert!(matches!(
                p.batch.actions.as_slice(),
                [DesktopAction::OpenUrl { url }] if url == expected_url
            ));
        }

        let bili_search = try_fast_local_command("B站搜 周杰伦").expect("bili search");
        assert_eq!(bili_search.instant_reply, "B站搜“周杰伦”。");

        let bing_search = try_fast_local_command("搜一下 北京天气").expect("bing search");
        assert_eq!(bing_search.instant_reply, "搜“北京天气”。");
        assert!(matches!(
            bing_search.batch.actions.as_slice(),
            [DesktopAction::OpenUrl { url }] if url.starts_with("https://www.bing.com/search?q=")
        ));

        let baidu_search = try_fast_local_command("百度一下 Rust教程").expect("baidu search");
        assert!(matches!(
            baidu_search.batch.actions.as_slice(),
            [DesktopAction::OpenUrl { url }] if url.starts_with("https://www.baidu.com/s?wd=Rust")
        ));

        // Compound multi-step app command -> opens app immediately with continue_after = true
        let compound = try_fast_local_command("帮我打开微信给张三发消息").expect("compound");
        assert!(compound.batch.continue_after);
        assert_eq!(compound.instant_reply, "打开微信，这就弄。");
        assert!(!compound.instant_reply.contains("为您"));
        assert!(matches!(
            compound.batch.actions.as_slice(),
            [DesktopAction::LaunchApp { name, .. }] if name == "weixin"
        ));

        // Guards: must NOT fire fast-path for guides, negations, coding bugs, or pure caption resize
        for ignored in [
            "教我怎么打开浏览器",
            "浏览器在哪里",
            "不要打开浏览器",
            "关闭微信",
            "帮我修一下打开浏览器那段代码的报错",
            "播放这个视频",
            "字大一点",
        ] {
            assert!(
                try_fast_local_command(ignored).is_none(),
                "expected None for '{ignored}'"
            );
        }
    }

    #[test]
    fn instant_ack_always_returns_none_to_eliminate_double_speaking() {
        for (text, has_audio) in [
            (None, true),
            (None, false),
            (Some("   "), true),
            (Some("帮我画个笑脸"), false),
            (Some("放一首周杰伦的新歌"), false),
            (Some("教我设置按钮在哪"), false),
            (Some("帮我修一下这个编译报错"), false),
            (Some("查一下明天北京天气"), false),
            (Some("帮我打开邮箱看看有没有新邮件"), false),
            (Some("给张三回复一下消息"), false),
            (Some("帮我看一下屏幕上写了什么"), false),
            (Some("今天天气怎么样"), false),
        ] {
            assert_eq!(
                generate_instant_ack(text, has_audio),
                None,
                "generate_instant_ack must return None for ({text:?}, {has_audio}) to prevent robotic double-speaking"
            );
        }
    }

    #[test]
    fn strict_fast_voice_command_gate_accepts_exact_commands_and_rejects_freeform_or_gibberish() {
        let prefs: Vec<String> = vec![];

        // Exact fast-path, caption-scale, and memory commands MUST pass.
        for exact in [
            "打开浏览器",
            "打开谷歌浏览器",
            "打开画板",
            "打开画图",
            "打开微信",
            "打开QQ音乐",
            "打开网易云",
            "打开设置",
            "打开记事本",
            "打开计算器",
            "打开文件管理器",
            "打开B站",
            "打开百度",
            "放首歌",
            "放一首歌",
            "播放音乐",
            "放音乐",
            "听首歌",
            "继续播放",
            "暂停",
            "暂停播放",
            "暂停音乐",
            "停一下",
            "下一首",
            "切歌",
            "换一首",
            "上一首",
            "声音大一点",
            "音量大一点",
            "声音小一点",
            "音量小一点",
            "静音",
            "取消静音",
            "字大一点",
            "字小一点",
            "超大",
            "恢复默认大小",
            "开启新对话",
            "记住我默认用网易云音乐听歌",
        ] {
            assert!(
                is_exact_fast_voice_command(exact, &prefs),
                "expected exact fast voice command for '{exact}'"
            );
        }

        // Free-form sentences, SAPI5 gibberish, questions, and empty inputs MUST be rejected
        // so raw 16kHz WAV goes straight to Gemini!
        for rejected in [
            "",
            "   ",
            "爆发后这种",
            "而来的仍然不乏偶感",
            "今天天气真不错帮我画一只小猫",
            "帮我看看屏幕上这个报错怎么修",
            "教我怎么打开浏览器",
            "不要打开浏览器",
            "关闭微信",
            "你好呀在吗",
            "现在几点了",
            "帮我把这段话翻译成英文",
        ] {
            assert!(
                !is_exact_fast_voice_command(rejected, &prefs),
                "expected gate to REJECT non-fast/gibberish transcript '{rejected}'"
            );
        }

        // Verify BrainManager wrapper matches the standalone helper & honors preferences.
        let (mgr, _rx) = BrainManager::with_cwd_and_memory(
            SkydiveConfig::default(),
            ".",
            MemoryStore::in_memory(),
        );
        mgr.remember_preference("默认用网易云音乐听歌");
        assert!(mgr.is_exact_fast_voice_command("放首歌"));
        assert!(mgr.is_exact_fast_voice_command("开启新对话"));
        assert!(mgr.is_exact_fast_voice_command("超大"));
        assert!(!mgr.is_exact_fast_voice_command("爆发后这种"));
        assert!(!mgr.is_exact_fast_voice_command("帮我画一只小猫"));
    }

    #[test]
    fn parsed_heard_updates_audio_turn_memory_cleanly() {
        let screen = sample_screen(4, false);
        let raw_with_heard = r#"打开画图，这就画。
<skydive_plan>
{
  "heard": "帮我打开画图画个太阳",
  "action_batch": {
    "intent": "打开画图准备画太阳",
    "continue_after": true,
    "actions": [
      {"action": "launch_app", "name": "mspaint"}
    ]
  }
}
</skydive_plan>"#;
        let parsed = parse_structured_response(raw_with_heard, Some(&screen));
        assert_eq!(parsed.reply, "打开画图，这就画。");
        assert_eq!(parsed.heard.as_deref(), Some("帮我打开画图画个太阳"));

        // Audio-only turn with `heard` stores the heard transcript instead of `"(语音指令)"`.
        let store = MemoryStore::in_memory();
        crate::acp::record_completed_acp_turn(&store, None, true, &parsed, Some(&screen));
        let turns = store.turns();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].user_text, "帮我打开画图画个太阳");
        assert_eq!(turns[0].assistant_reply, "打开画图，这就画。");
        assert_eq!(turns[0].actions_summary.as_deref(), Some("打开画图准备画太阳"));
        assert!(turns[0].synced_to_acp);

        // Audio-only turn without `heard` gracefully falls back to `"(语音指令)"`.
        let raw_no_heard = "没听清，再说一遍？";
        let parsed_plain = parse_structured_response(raw_no_heard, Some(&screen));
        assert_eq!(parsed_plain.heard, None);
        crate::acp::record_completed_acp_turn(&store, None, true, &parsed_plain, Some(&screen));
        assert_eq!(store.turns().last().unwrap().user_text, "(语音指令)");

        // Explicit typed text always takes precedence over `heard`.
        crate::acp::record_completed_acp_turn(
            &store,
            Some("手动输入的文字"),
            true,
            &parsed,
            Some(&screen),
        );
        assert_eq!(store.turns().last().unwrap().user_text, "手动输入的文字");

        // Audio-turn ACP prompt explicitly instructs model to include `"heard"` and stay concise.
        let cfg = SkydiveConfig::default();
        let route = route_turn(&BrainTurnInput::audio_wav(vec![1, 2, 3]), &cfg);
        let prompt = crate::parser::build_acp_turn_text(None, None, &route, false, true, None);
        assert!(prompt.contains("\"heard\""));
        assert!(prompt.contains("没听清，再说一遍？"));
        assert!(prompt.contains("6~18"));
    }

    #[test]
    fn parser_supports_drag_draw_path_norm_coords_and_targeted_media_control() {
        let mut screen = sample_screen(4, true);
        screen.width = 2560;
        screen.height = 1440;
        screen.image_width = Some(1280);
        screen.image_height = Some(720);

        let raw = r#"行，这就给你画个笑脸再把歌放上。
<skydive_plan>
{
  "overlay_commands": [
    {
      "kind": "highlight_box",
      "norm": true,
      "rect": {"x": 250, "y": 500, "width": 500, "height": 250},
      "label": "画布区域"
    },
    {
      "kind": "arrow",
      "norm": true,
      "from": [100, 100],
      "to": [500, 500]
    },
    {
      "kind": "callout",
      "norm": true,
      "anchor": {"x": 500, "y": 250},
      "title": "中心上方"
    }
  ],
  "action_batch": {
    "intent": "画图并播放音乐",
    "norm": true,
    "actions": [
      {"action": "drag", "from": [250, 500], "to": {"x": 750, "y": 500}, "button": "left", "duration_ms": 400},
      {
        "action": "draw_path",
        "points": [[500, 250], {"x": 750, "y": 500}, [500, 750]],
        "button": "left",
        "duration_ms": 650
      },
      {"action": "click", "at": [500, 500]},
      {"action": "move_mouse", "to": [1000, 0]},
      {"action": "scroll", "at": [500, 500], "delta_y": -240},
      {"action": "click", "norm": false, "at": {"x": 123, "y": 456}},
      {"action": "media_control", "command": "play", "target_app": "qqmusic"},
      {"action": "media_control", "command": "pause"}
    ]
  }
}
</skydive_plan>"#;

        let parsed = parse_structured_response(raw, Some(&screen));
        assert_eq!(parsed.reply, "行，这就给你画个笑脸再把歌放上。");
        assert_eq!(parsed.overlay_commands.len(), 3);

        // Overlay norm: true -> exact mapping onto 2560x1440
        match &parsed.overlay_commands[0] {
            OverlayCommand::HighlightBox { rect, .. } => {
                assert_eq!(
                    *rect,
                    ScreenRect {
                        x: 640,
                        y: 720,
                        width: 1280,
                        height: 360,
                    }
                );
            }
            other => panic!("expected HighlightBox, got {other:?}"),
        }
        match &parsed.overlay_commands[1] {
            OverlayCommand::Arrow { from, to, .. } => {
                assert_eq!(*from, ScreenPoint { x: 256, y: 144 });
                assert_eq!(*to, ScreenPoint { x: 1280, y: 720 });
            }
            other => panic!("expected Arrow, got {other:?}"),
        }
        match &parsed.overlay_commands[2] {
            OverlayCommand::Callout { anchor, .. } => {
                assert_eq!(*anchor, ScreenPoint { x: 1280, y: 360 });
            }
            other => panic!("expected Callout, got {other:?}"),
        }

        let batch = parsed.action_batch.expect("expected action_batch");
        assert_eq!(batch.actions.len(), 8);

        // Drag with norm: true
        assert!(matches!(
            &batch.actions[0],
            DesktopAction::Drag {
                from: ScreenPoint { x: 640, y: 720 },
                to: ScreenPoint { x: 1920, y: 720 },
                button: MouseButton::Left,
                duration_ms: 400,
            }
        ));

        // DrawPath with mixed [x,y] and {x,y} + norm: true
        match &batch.actions[1] {
            DesktopAction::DrawPath {
                points,
                button,
                duration_ms,
            } => {
                assert_eq!(
                    points,
                    &vec![
                        ScreenPoint { x: 1280, y: 360 },
                        ScreenPoint { x: 1920, y: 720 },
                        ScreenPoint { x: 1280, y: 1080 },
                    ]
                );
                assert_eq!(*button, MouseButton::Left);
                assert_eq!(*duration_ms, 650);
            }
            other => panic!("expected DrawPath, got {other:?}"),
        }

        // Click / MoveMouse / Scroll with norm: true
        assert!(matches!(
            &batch.actions[2],
            DesktopAction::Click {
                at: ScreenPoint { x: 1280, y: 720 },
                ..
            }
        ));
        assert!(matches!(
            &batch.actions[3],
            DesktopAction::MoveMouse {
                to: ScreenPoint { x: 2560, y: 0 },
                ..
            }
        ));
        assert!(matches!(
            &batch.actions[4],
            DesktopAction::Scroll {
                at: Some(ScreenPoint { x: 1280, y: 720 }),
                delta_y: -240,
                ..
            }
        ));

        // Explicit norm: false overrides batch norm and keeps physical pixels even when image_width/image_height exist!
        assert!(matches!(
            &batch.actions[5],
            DesktopAction::Click {
                at: ScreenPoint { x: 123, y: 456 },
                ..
            }
        ));

        // Targeted MediaControl Play & Pause
        assert!(matches!(
            &batch.actions[6],
            DesktopAction::MediaControl {
                command: MediaCommand::Play,
                target_app: Some(app),
            } if app == "qqmusic"
        ));
        assert!(matches!(
            &batch.actions[7],
            DesktopAction::MediaControl {
                command: MediaCommand::Pause,
                target_app: None,
            }
        ));

        // Also verify format_screen_context mentions image_width x image_height & norm: true guidance.
        let ctx = format_screen_context(&screen, true);
        assert!(ctx.contains("1280x720"));
        assert!(ctx.contains("\"norm\": true"));
    }

    #[test]
    fn router_always_attaches_image_for_drawing_and_music_ui_prompts() {
        let cfg = SkydiveConfig::default();
        let rich = sample_screen(8, true);

        for prompt in [
            "帮我画个笑脸",
            "打开画板画太阳",
            "用画图画只猫",
            "在画布上画条直线",
            "播放周杰伦的晴天",
            "点播一首稻香",
            "找一下这首歌曲",
        ] {
            assert!(
                needs_visual_inspection(prompt),
                "needs_visual_inspection should be true for '{prompt}'"
            );
            let route = route_turn(
                &BrainTurnInput::text(prompt).with_screen(Some(rich.clone())),
                &cfg,
            );
            assert!(
                route.attach_image,
                "attach_image should be true for '{prompt}'"
            );
        }

        // Non-drawing "规划" in a coding task must NOT falsely trigger drawing visual inspection.
        assert!(!has_drawing_intent("帮我规划一下 Rust 重构"));
        let plan_code_route = route_turn(
            &BrainTurnInput::text("帮我规划一下 Rust 编译重构").with_screen(Some(rich)),
            &cfg,
        );
        assert_eq!(plan_code_route.model_tier, ModelTier::Deep);
        assert!(!plan_code_route.attach_image);

        // Pixel-free scroll/refresh/tab/shortcut/app intents MUST skip slow +2.5s screenshot upload
        // even on sparse UIA windows while still running through the real AI brain!
        let sparse = sample_screen(1, true);
        for pixel_free in [
            "把当前页面往下滑一点",
            "刷新一下页面",
            "帮我关闭当前标签页",
            "回到桌面",
            "复制一下",
            "撤销刚才的操作",
            "浏览器退回最小化",
        ] {
            assert!(
                is_pixel_free_action_prompt(pixel_free),
                "expected pixel-free action for '{pixel_free}'"
            );
            assert!(
                !should_attach_image(Some(pixel_free), Some(&sparse), false),
                "pixel-free prompt '{pixel_free}' should skip screenshot even when UIA is sparse"
            );
        }
        // Visual click/inspect/draw, multi-step compound prompts (e.g. WeChat/Taobao), and
        // autonomous continuation steps MUST ALWAYS attach the screenshot on sparse UIA windows!
        for needs_pixels in [
            "点击右上角关闭按钮",
            "帮我点一下中间那个按钮",
            "看看屏幕上写了什么",
            "在画图里画个太阳",
            "打开微信给置顶联系人发一个你好",
            "上一步已完成，请观察当前最新屏幕继续完成任务：打开微信给自顶联系人发一个你。",
            "刚执行「点击不保存」后屏幕几乎没有变化",
            "不保存。",
        ] {
            assert!(
                should_attach_image(Some(needs_pixels), Some(&sparse), false),
                "visual/continuation prompt '{needs_pixels}' MUST attach screenshot"
            );
        }
    }

    #[test]
    fn memory_command_detector_recognizes_reset_and_preferences() {
        for phrase in [
            "开启新对话",
            "新对话",
            "忘掉刚才的",
            "清空对话记忆",
            "重新开始聊",
            "帮我清空对话记忆吧",
            "new chat",
            "reset memory",
        ] {
            assert_eq!(
                detect_memory_command(phrase),
                Some(MemoryCommand::ResetConversation),
                "expected ResetConversation for '{phrase}'"
            );
        }

        assert_eq!(
            detect_memory_command("记住我默认用网易云音乐听歌"),
            Some(MemoryCommand::RememberPreference(
                "默认用网易云音乐听歌".into()
            ))
        );
        assert_eq!(
            detect_memory_command("以后默认用网易云听歌"),
            Some(MemoryCommand::RememberPreference("默认用网易云听歌".into()))
        );
        assert_eq!(
            detect_memory_command("记住以后回话简短自然。"),
            Some(MemoryCommand::RememberPreference("回话简短自然".into()))
        );
        assert_eq!(
            detect_memory_command("remember that I prefer short replies"),
            Some(MemoryCommand::RememberPreference(
                "I prefer short replies".into()
            ))
        );

        // Guards: must NOT misclassify password/question/browser chat commands.
        assert_eq!(detect_memory_command("在浏览器里开启新对话"), None);
        assert_eq!(detect_memory_command("不要记住密码"), None);
        assert_eq!(detect_memory_command("你还记住我吗"), None);
    }

    #[tokio::test]
    async fn memory_store_persists_rolls_syncs_and_resets_cleanly() {
        let dir = std::env::temp_dir().join(format!("skydive-mem-test-{}", uuid::Uuid::new_v4()));
        let path = dir.join("memory.json");

        // 1. Corrupt file falls back gracefully without panicking.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "{not-valid-json").unwrap();
        let store = MemoryStore::load_or_default(&path);
        assert_eq!(store.turn_count(), 0);
        assert!(store.preferences().is_empty());

        // 2. Preferences deduplicate & cap at MAX_MEMORY_PREFERENCES (20).
        store.remember_preference("默认用网易云音乐听歌");
        store.remember_preference("回话简短自然");
        store.remember_preference("默认用网易云音乐听歌"); // duplicate
        assert_eq!(store.preferences().len(), 2);
        assert_eq!(store.preferred_music_app(), Some("cloudmusic"));

        for i in 0..25 {
            store.remember_preference(format!("偏好-{i}"));
        }
        assert_eq!(store.preferences().len(), MAX_MEMORY_PREFERENCES);

        // 3. Rolling window caps at MAX_MEMORY_TURNS (16) and tracks unsynced ACP turns!
        for i in 0..20 {
            store.record_turn(
                format!("第{i}轮问题"),
                format!("第{i}轮回复"),
                Some(format!("动作{i}")),
                Some("画图".into()),
                i < 18, // last 2 turns unsynced!
            );
        }
        assert_eq!(store.turn_count(), MAX_MEMORY_TURNS);
        assert_eq!(store.turns().first().unwrap().user_text, "第4轮问题");
        assert_eq!(store.turns().last().unwrap().user_text, "第19轮问题");

        // Incremental ACP sync only includes the 2 unsynced turns!
        let (unsynced_ctx, wm) = store.format_unsynced_for_acp();
        let unsynced_str = unsynced_ctx.expect("expected unsynced context");
        assert!(unsynced_str.contains("第18轮问题"));
        assert!(unsynced_str.contains("第19轮问题"));
        assert!(!unsynced_str.contains("第17轮问题"));

        // Mark synced -> subsequent incremental check returns None!
        store.mark_synced_to_acp(wm);
        let (after_sync, _) = store.format_unsynced_for_acp();
        assert!(after_sync.is_none());

        // Reload from disk -> persisted turns, synced flags & preferences survive restart!
        let reloaded = MemoryStore::load_or_default(&path);
        assert_eq!(reloaded.turn_count(), MAX_MEMORY_TURNS);
        assert_eq!(reloaded.preferences().len(), MAX_MEMORY_PREFERENCES);
        assert!(reloaded.turns().iter().all(|t| t.synced_to_acp));

        // 4. BrainManager wires memory end-to-end (record_local_turn, remember_preference, reset_conversation).
        let (mgr, _rx) = BrainManager::with_cwd_and_memory(
            SkydiveConfig::default(),
            ".",
            reloaded.clone(),
        );
        mgr.record_local_turn("打开画板", "画图打开了。", Some("打开画图"), Some("桌面"));
        assert_eq!(mgr.memory_turn_count(), MAX_MEMORY_TURNS);
        let (local_delta, _) = mgr.memory().format_unsynced_for_acp();
        assert!(local_delta.unwrap().contains("打开画板"));

        // Realtime brain instruction builder includes both preferences and rolling turns.
        let rt_inst = compose_instructions_with_memory(SKYDIVE_SYSTEM_INSTRUCTION, mgr.memory());
        assert!(rt_inst.contains("[长期用户偏好]"));
        assert!(rt_inst.contains("[最近多轮对话记忆]"));
        assert!(rt_inst.contains("打开画板"));

        // Reset conversation clears turns while preserving preferences!
        mgr.remember_preference("默认用网易云音乐听歌");
        mgr.reset_conversation().await;
        assert_eq!(mgr.memory_turn_count(), 0);
        assert!(mgr
            .memory_preferences()
            .contains(&"默认用网易云音乐听歌".to_string()));
        assert!(mgr.try_fast_local_command("放首歌").is_some_and(|p| {
            matches!(
                p.batch.actions.first(),
                Some(DesktopAction::LaunchApp { name, .. }) if name == "cloudmusic"
            )
        }));

        // Verify disk reflects reset too!
        let after_reset_disk = MemoryStore::load_or_default(&path);
        assert_eq!(after_reset_disk.turn_count(), 0);
        assert!(after_reset_disk
            .preferences()
            .contains(&"默认用网易云音乐听歌".to_string()));

        // Verify ACP prompt builder embeds fresh full context vs warm incremental context cleanly.
        let cfg = SkydiveConfig::default();
        let route = route_turn(&BrainTurnInput::text("帮我画个太阳"), &cfg);
        let (full_ctx, _) = after_reset_disk.format_full_context();
        let fresh_prompt = crate::parser::build_acp_turn_text(
            Some("帮我画个太阳"),
            None,
            &route,
            true,
            false,
            full_ctx.as_deref(),
        );
        assert!(fresh_prompt.contains("[长期用户偏好]"));
        assert!(fresh_prompt.contains("默认用网易云音乐听歌"));

        after_reset_disk.record_turn(
            "打开画板",
            "画图打开了。",
            Some("打开画图".into()),
            Some("画图".into()),
            false,
        );
        let (inc_ctx, _) = after_reset_disk.format_unsynced_for_acp();
        let warm_prompt = crate::parser::build_acp_turn_text(
            Some("画个笑脸"),
            None,
            &route,
            false,
            false,
            inc_ctx.as_deref(),
        );
        assert!(warm_prompt.contains("[刚发生的本地/跨大脑对话补充]"));
        assert!(warm_prompt.contains("打开画板"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clause_splitter_and_streaming_filter_emit_clauses_without_leaking_plan() {
        let mut filter = StreamingReplyFilter::new();
        let mut splitter = ClauseSplitter::new();

        let chunks = [
            "浏览器开了！",
            "接下来我在页面里找一下目标按钮，",
            "然后直接点开。\n<sky",
            "dive_plan>\n{\"action_batch\":null}\n</skydive_plan>",
        ];

        let mut clauses = Vec::new();
        for c in chunks {
            if let Some(delta) = filter.push(c) {
                clauses.extend(splitter.push(&delta));
            }
        }
        if let Some(tail) = filter.finish() {
            clauses.extend(splitter.push(&tail));
        }
        if let Some(rem) = splitter.finish() {
            clauses.push(rem);
        }

        assert_eq!(
            clauses,
            vec![
                "浏览器开了！",
                "接下来我在页面里找一下目标按钮，",
                "然后直接点开。"
            ]
        );
        assert!(clauses.iter().all(|c| !c.contains("skydive_plan")));
    }

    #[test]
    fn system_instruction_documents_new_actions_and_forbids_tool_stalls() {
        for required in [
            "launch_app",
            "focus_window",
            "open_url",
            "media_control",
            "drag",
            "draw_path",
            "\"norm\": true",
            "target_app",
            "continue_after",
            "严禁调用你内置的",
            "严禁说",
            "彻底去人机感",
            "6~18",
            "没听清，再说一遍？",
            "\"heard\"",
        ] {
            assert!(
                SKYDIVE_SYSTEM_INSTRUCTION.contains(required),
                "SKYDIVE_SYSTEM_INSTRUCTION missing '{required}'"
            );
        }
    }

    #[test]
    fn system_instruction_and_warm_header_include_lean_homophone_screen_correction() {
        let rule_line = SKYDIVE_SYSTEM_INSTRUCTION
            .lines()
            .find(|line| line.contains("语音转写纠偏"))
            .expect("SKYDIVE_SYSTEM_INSTRUCTION missing homophone self-correction rule line");
        for required in ["同音", "自顶→置顶", "读音", "屏幕", "勿照字面"] {
            assert!(
                rule_line.contains(required),
                "homophone self-correction line missing '{required}': {rule_line}"
            );
        }
        assert!(
            rule_line.chars().count() <= 65,
            "homophone self-correction line too long ({} chars): {rule_line}",
            rule_line.chars().count()
        );
        let sys_chars = SKYDIVE_SYSTEM_INSTRUCTION.chars().count();
        assert!(
            sys_chars <= 2700,
            "SKYDIVE_SYSTEM_INSTRUCTION bloated to {sys_chars} chars (must stay <= 2700)"
        );

        let cfg = SkydiveConfig::default();
        let route = route_turn(&BrainTurnInput::text("打开微信给自顶联系人发你好"), &cfg);
        let warm_prompt = crate::parser::build_acp_turn_text(
            Some("打开微信给自顶联系人发你好"),
            None,
            &route,
            false,
            false,
            None,
        );
        let header_line = warm_prompt
            .lines()
            .next()
            .expect("warm prompt should start with [Skydive] header");
        assert!(header_line.starts_with("[Skydive]"));
        assert!(header_line.contains("同音误听按屏幕纠偏"));
        assert!(
            header_line.chars().count() <= 140,
            "warm [Skydive] header bloated to {} chars",
            header_line.chars().count()
        );
    }

    #[tokio::test]
    async fn brain_manager_prewarm_for_non_acp_is_silent_noop() {
        let cfg = SkydiveConfig {
            brain_provider: BrainProvider::DomesticRealtime,
            domestic_api_key: "sk-demo".into(),
            ..Default::default()
        };
        let (mgr, mut rx) = BrainManager::new(cfg);
        mgr.prewarm().await.unwrap();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn default_agy_fast_model_is_gemini_4_hydrogen_low() {
        let cfg = SkydiveConfig::default();
        assert_eq!(cfg.agy_fast_model, "gemini-4-hydrogen-low");

        let mut empty_fast = cfg.clone();
        empty_fast.agy_fast_model = "   ".into();
        let route = route_turn(&BrainTurnInput::text("你好"), &empty_fast);
        assert_eq!(route.model_tier, ModelTier::Fast);
        assert_eq!(route.target_model_id, "gemini-4-hydrogen-low");
    }

    #[test]
    fn acp_session_close_builder_avail_check_and_rotation_guards() {
        let close = build_session_close_request(7, "sid-42");
        assert_eq!(close["jsonrpc"], "2.0");
        assert_eq!(close["id"], 7);
        assert_eq!(close["method"], "session/close");
        assert_eq!(close["params"]["sessionId"], "sid-42");

        // Cold `avail=0` detection
        assert!(session_new_models_empty(&json!({
            "sessionId": "sid-1",
            "models": { "currentModelId": "gemini-4-neon-high", "availableModels": [] }
        })));
        assert!(session_new_models_empty(&json!({ "sessionId": "sid-1" })));
        assert!(!session_new_models_empty(&json!({
            "sessionId": "sid-1",
            "models": {
                "currentModelId": "gemini-4-neon-high",
                "availableModels": [{ "modelId": "gemini-4-hydrogen-low" }]
            }
        })));

        // Continuation & verification turns must never trigger mid-flow context rotation
        assert!(is_continuation_or_verify_prompt(Some(
            "上一步已完成，请观察当前最新屏幕继续完成任务"
        )));
        assert!(is_continuation_or_verify_prompt(Some(
            "刚执行「点击按钮」后屏幕几乎没有变化"
        )));
        assert!(!is_continuation_or_verify_prompt(Some("帮我画个笑脸")));
        assert!(!is_continuation_or_verify_prompt(None));
    }

    #[test]
    fn clause_splitter_flushes_unpunctuated_reply_when_plan_tag_starts() {
        let mut filter = StreamingReplyFilter::new();
        let mut splitter = ClauseSplitter::new();
        let mut emitted = Vec::new();

        for chunk in ["刷好了", "\n<skydive_plan>\n{\"action_batch\":null}"] {
            let was_sup = filter.is_suppressing();
            if let Some(delta) = filter.push(chunk) {
                emitted.extend(splitter.push(&delta));
            }
            if !was_sup && filter.is_suppressing() {
                if let Some(rem) = splitter.finish() {
                    emitted.push(rem);
                }
            }
        }

        // Unpunctuated short reply was flushed immediately on `<skydive_plan` start (NOT held until `</skydive_plan>`!)
        assert_eq!(emitted, vec!["刷好了"]);
        assert_eq!(splitter.finish(), None);
    }

    #[test]
    fn dispatch_plan_events_handles_streamed_non_streamed_and_mid_stream_abort() {
        let screen = sample_screen(6, false);

        // 1. Multi-action streamed batch -> StreamedAction(s) + StreamedBatchEnd, NO double ExecuteBatch!
        let mut scanner = IncrementalPlanActionScanner::new();
        let raw = "好的。\n<skydive_plan>{\"action_batch\":{\"intent\":\"搜索显示\",\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"click\",\"som_id\":2},{\"action\":\"type_text\",\"text\":\"显示\",\"press_enter\":true}],\"continue_after\":true}}</skydive_plan>";
        let scan = scanner.scan(raw, Some(&screen));
        assert_eq!(scan.actions.len(), 2);
        let streamed_bid = scan.actions[0].batch_id.clone();

        let parsed = parse_structured_response(raw, Some(&screen));
        let mut events = Vec::new();
        let dispatched = dispatch_plan_events(
            parsed.caption_scale,
            parsed.overlay_commands,
            parsed.action_batch,
            &scanner,
            None,
            false,
            &mut |ev| events.push(ev),
        );
        assert!(dispatched);
        assert!(events
            .iter()
            .all(|e| !matches!(e, BrainEvent::ExecuteBatch(_))));
        assert!(matches!(
            events.as_slice(),
            [BrainEvent::StreamedBatchEnd {
                batch_id,
                intent,
                continue_after: true,
            }] if batch_id == &streamed_bid && intent == "搜索显示"
        ));

        // 2. Single-action batch -> normal ExecuteBatch, NO StreamedBatchEnd!
        let mut single_scanner = IncrementalPlanActionScanner::new();
        let raw_single = "点一下。\n<skydive_plan>{\"action_batch\":{\"intent\":\"点搜索\",\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"click\",\"som_id\":2}]}}</skydive_plan>";
        assert!(single_scanner.scan(raw_single, Some(&screen)).actions.is_empty());
        let parsed_single = parse_structured_response(raw_single, Some(&screen));
        let mut single_events = Vec::new();
        dispatch_plan_events(
            parsed_single.caption_scale,
            parsed_single.overlay_commands,
            parsed_single.action_batch,
            &single_scanner,
            None,
            false,
            &mut |ev| single_events.push(ev),
        );
        assert!(single_events
            .iter()
            .any(|e| matches!(e, BrainEvent::ExecuteBatch(_))));
        assert!(single_events
            .iter()
            .all(|e| !matches!(e, BrainEvent::StreamedBatchEnd { .. })));

        // 3. Mid-stream dangerous action abort (2-chunk arrival) -> omits StreamedBatchEnd &
        //    Status(Acting) so ExecuteBatch cancels/replaces the stream directly without racing
        //    AwaitingConfirm, and escalates to HighRisk even if batch.risk_hint was Caution!
        let mut abort_scanner = IncrementalPlanActionScanner::new();
        let mut abort_acc = String::from(
            "删除。\n<skydive_plan>{\"action_batch\":{\"intent\":\"整理\",\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"click\",\"som_id\":2},",
        );
        let abort_c1 = abort_scanner.scan(&abort_acc, Some(&screen));
        assert_eq!(abort_c1.actions.len(), 1);
        abort_acc.push_str(
            "{\"action\":\"hotkey\",\"keys\":[\"Shift\",\"Delete\"]}]}}</skydive_plan>",
        );
        let abort_c2 = abort_scanner.scan(&abort_acc, Some(&screen));
        assert!(abort_c2.actions.is_empty());
        assert!(abort_c2.aborted_mid_stream);
        let mut parsed_abort = parse_structured_response(&abort_acc, Some(&screen));
        // Even if batch.risk_hint were Caution, aborted_mid_stream MUST escalate to HighRisk!
        parsed_abort.action_batch.as_mut().unwrap().risk_hint = RiskLevel::Caution;
        let mut abort_events = Vec::new();
        dispatch_plan_events(
            parsed_abort.caption_scale,
            parsed_abort.overlay_commands,
            parsed_abort.action_batch,
            &abort_scanner,
            None,
            false,
            &mut |ev| abort_events.push(ev),
        );
        assert!(abort_events
            .iter()
            .all(|e| !matches!(e, BrainEvent::StreamedBatchEnd { .. })));
        assert!(abort_events
            .iter()
            .all(|e| !matches!(e, BrainEvent::Status(AgentState::Acting))));
        let confirm_batch = abort_events.iter().find_map(|e| match e {
            BrainEvent::ExecuteBatch(b) => Some(b),
            _ => None,
        });
        let confirm_batch = confirm_batch.expect("expected ExecuteBatch for remaining high-risk action");
        assert_eq!(confirm_batch.actions.len(), 1);
        assert_eq!(confirm_batch.risk_hint, RiskLevel::HighRisk);

        // 4. When post_risk_unsafe fires with NO remaining actions -> emits StreamedBatchEnd(continue_after=false)
        let mut empty_rem_events = Vec::new();
        let mut parsed_done = parse_structured_response(raw, Some(&screen));
        parsed_done.action_batch.as_mut().unwrap().risk_hint = RiskLevel::HighRisk;
        dispatch_plan_events(
            parsed_done.caption_scale,
            parsed_done.overlay_commands,
            parsed_done.action_batch,
            &scanner,
            None,
            false,
            &mut |ev| empty_rem_events.push(ev),
        );
        assert!(matches!(
            empty_rem_events.as_slice(),
            [BrainEvent::StreamedBatchEnd {
                continue_after: false,
                ..
            }]
        ));
    }

    #[test]
    fn forgiving_parser_handles_window_control_unwrapped_actions_and_string_hotkeys() {
        // 1) Bare window_control JSON without action_batch wrapper
        let raw1 = "收起浏览器。\n<skydive_plan>{\"action\":\"window_control\",\"command\":\"minimize\"}</skydive_plan>";
        let p1 = parse_structured_response(raw1, None);
        let b1 = p1.action_batch.expect("expected unwrapped window_control batch");
        assert_eq!(b1.actions.len(), 1);
        match &b1.actions[0] {
            DesktopAction::Hotkey { keys } => assert_eq!(keys, &vec!["WindowMinimize".to_string()]),
            other => panic!("expected WindowMinimize hotkey, got {other:?}"),
        }

        // 2) `steps` + string `shortcut` + `enter` alias
        let raw2 = "好了。\n<skydive_plan>{\"steps\":[{\"action\":\"shortcut\",\"shortcut\":\"Ctrl+L\"},{\"action\":\"type\",\"text\":\"hello\",\"enter\":true}]}</skydive_plan>";
        let p2 = parse_structured_response(raw2, None);
        let b2 = p2.action_batch.expect("expected steps batch");
        assert_eq!(b2.actions.len(), 2);
        match &b2.actions[0] {
            DesktopAction::Hotkey { keys } => {
                assert_eq!(keys, &vec!["Ctrl".to_string(), "L".to_string()])
            }
            other => panic!("expected Ctrl+L hotkey, got {other:?}"),
        }
        match &b2.actions[1] {
            DesktopAction::TypeText { text, press_enter } => {
                assert_eq!(text, "hello");
                assert!(*press_enter);
            }
            other => panic!("expected TypeText, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn acp_cancellable_rpc_enforces_post_cancel_grace_and_cleans_pending() {
        use crate::acp::{
            send_rpc_cancellable, CancelWatch, CancellableRpcOutcome, PendingRpcMap,
            POST_CANCEL_GRACE_TIMEOUT,
        };
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex as StdMutex};
        use std::time::{Duration, Instant};
        use tokio::sync::Notify;

        assert_eq!(POST_CANCEL_GRACE_TIMEOUT, Duration::from_millis(2500));

        // Case 1: Stalled RPC after cancel -> times out right at grace window (NOT 120s) & removes pending entry.
        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
        let pending = Arc::new(StdMutex::new(HashMap::new()));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(Notify::new());

        let flag_c = Arc::clone(&cancel_flag);
        let notify_c = Arc::clone(&cancel_notify);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            flag_c.store(true, Ordering::Release);
            notify_c.notify_one();
        });

        let started = Instant::now();
        let outcome = send_rpc_cancellable(
            &stdin_tx,
            &pending,
            42,
            &json!({"jsonrpc": "2.0", "id": 42, "method": "session/prompt"}),
            Duration::from_secs(120),
            CancelWatch {
                flag: &cancel_flag,
                notify: &cancel_notify,
                grace: Duration::from_millis(80),
            },
        )
        .await;
        let elapsed = started.elapsed();

        assert!(stdin_rx.try_recv().is_ok());
        assert!(matches!(outcome, CancellableRpcOutcome::CancelGraceTimedOut));
        assert!(
            elapsed < Duration::from_secs(2),
            "expected snappy post-cancel recovery, took {elapsed:?}"
        );
        assert!(
            pending.lock().unwrap().is_empty(),
            "stale pending waiter should be removed on grace timeout"
        );

        // Case 2: Cooperative cancel returns within grace window -> returns Response cleanly without recycling!
        let (stdin_tx2, _stdin_rx2) = mpsc::unbounded_channel::<String>();
        let pending2: PendingRpcMap = Arc::new(StdMutex::new(HashMap::new()));
        let cancel_flag2 = Arc::new(AtomicBool::new(false));
        let cancel_notify2 = Arc::new(Notify::new());

        let pending2_c = Arc::clone(&pending2);
        let flag2_c = Arc::clone(&cancel_flag2);
        let notify2_c = Arc::clone(&cancel_notify2);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            flag2_c.store(true, Ordering::Release);
            notify2_c.notify_one();
            tokio::time::sleep(Duration::from_millis(20)).await;
            if let Some(tx) = pending2_c.lock().unwrap().remove(&43) {
                let _ = tx.send(Ok(json!({"stopReason": "cancelled"})));
            }
        });

        let outcome2 = send_rpc_cancellable(
            &stdin_tx2,
            &pending2,
            43,
            &json!({"jsonrpc": "2.0", "id": 43, "method": "session/prompt"}),
            Duration::from_secs(120),
            CancelWatch {
                flag: &cancel_flag2,
                notify: &cancel_notify2,
                grace: Duration::from_millis(250),
            },
        )
        .await;

        match outcome2 {
            CancellableRpcOutcome::Response(Ok(v)) => {
                assert_eq!(v["stopReason"], "cancelled");
            }
            other => panic!("expected cooperative cancelled Response, got {other:?}"),
        }
    }

    #[test]
    fn universal_agy_discovery_helpers_and_friendly_errors() {
        let root = std::env::temp_dir().join(format!(
            "skydive-agy-discover-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let dir_shim = root.join("shim");
        let dir_native = root.join("native");
        std::fs::create_dir_all(&dir_shim).unwrap();
        std::fs::create_dir_all(&dir_native).unwrap();

        let shim_file = dir_shim.join("agy.cmd");
        std::fs::write(&shim_file, "@echo off\r\n").unwrap();
        assert_eq!(probe_agy_in_dirs([&dir_shim]).as_deref(), Some(shim_file.as_path()));

        // Native agy.exe must win over earlier agy.cmd shim on Windows
        let native_file = dir_native.join("agy.exe");
        std::fs::write(&native_file, b"MZ").unwrap();
        let resolved = probe_agy_in_dirs([&dir_shim, &dir_native]);
        assert_eq!(resolved.as_deref(), Some(native_file.as_path()));
        let _ = std::fs::remove_dir_all(&root);

        // Registry value parsing: DisplayIcon, UninstallString, InstallLocation
        let icon_dir = extract_install_dir_from_registry_value(
            r"C:\Users\Alice\AppData\Local\Programs\antigravity\Antigravity.exe,0",
        )
        .expect("DisplayIcon dir");
        assert_eq!(
            icon_dir,
            std::path::PathBuf::from(r"C:\Users\Alice\AppData\Local\Programs\antigravity")
        );

        let uninst_dir = extract_install_dir_from_registry_value(
            r#""C:\Program Files\Antigravity\Uninstall Antigravity.exe" /currentuser"#,
        )
        .expect("UninstallString dir");
        assert_eq!(
            uninst_dir,
            std::path::PathBuf::from(r"C:\Program Files\Antigravity")
        );

        let loc_dir = extract_install_dir_from_registry_value(r"C:\Tools\Antigravity")
            .expect("InstallLocation dir");
        assert_eq!(loc_dir, std::path::PathBuf::from(r"C:\Tools\Antigravity"));

        // Env var expansion leaves unknown tokens untouched and expands real vars
        let expanded = expand_windows_env_vars("%LOCALAPPDATA%\\Programs\\Antigravity");
        if let Ok(lad) = std::env::var("LOCALAPPDATA") {
            assert!(expanded.starts_with(&lad));
        }

        // Auth error classification and friendly Chinese onboarding copy
        assert!(is_auth_error_text("Error: User is not logged in. Please run agy login."));
        assert!(is_auth_error_text("401 Unauthorized: token expired"));
        assert!(!is_auth_error_text("normal network glitch"));

        let not_found_zh = BrainError::AgyNotFound.friendly_zh_message();
        assert!(not_found_zh.contains("Antigravity") && not_found_zh.contains("DeepSeek"));
        let not_signed_zh = BrainError::AgyNotSignedIn("unauthenticated".into()).friendly_zh_message();
        assert!(not_signed_zh.contains("登录") && not_signed_zh.contains("agy login"));
    }

    #[test]
    fn deepseek_endpoint_model_vision_sse_and_request_builder() {
        assert_eq!(
            resolve_deepseek_endpoint(""),
            "https://api.deepseek.com/chat/completions"
        );
        assert_eq!(
            resolve_deepseek_endpoint("https://api.deepseek.com/v1/"),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert_eq!(
            resolve_deepseek_endpoint("https://proxy.example/v1/chat/completions"),
            "https://proxy.example/v1/chat/completions"
        );

        assert_eq!(resolve_deepseek_model(""), "deepseek-flash");
        assert_eq!(resolve_deepseek_model("   "), "deepseek-flash");
        assert_eq!(resolve_deepseek_model("deepseek-chat"), "deepseek-chat");
        assert_eq!(
            resolve_deepseek_model("deepseek-reasoner"),
            "deepseek-reasoner"
        );
        assert_eq!(resolve_deepseek_model(" deepseek-flash "), "deepseek-flash");
        assert_eq!(resolve_deepseek_model(" group/ds1214 "), "group/ds1214");
        assert_eq!(resolve_deepseek_model("group/kimi32"), "group/kimi32");

        // Official text-only vs custom/multimodal vision detection
        assert!(is_known_text_only_deepseek_model("deepseek-chat"));
        assert!(is_known_text_only_deepseek_model("DeepSeek-Reasoner"));
        assert!(!is_known_text_only_deepseek_model("group/ds1214"));
        assert!(!deepseek_model_supports_vision("deepseek-chat"));
        assert!(!deepseek_model_supports_vision("deepseek-reasoner"));
        assert!(!deepseek_model_supports_vision(""));
        assert!(deepseek_model_supports_vision("deepseek-flash"));
        assert!(deepseek_model_supports_vision("deepseek-v4-flash"));
        assert!(deepseek_model_supports_vision("group/ds1214"));
        assert!(deepseek_model_supports_vision("group/kimi32"));

        // Vision mode matrix
        use skydive_protocol::DeepSeekVisionMode;
        assert!(should_attempt_deepseek_vision(
            "group/ds1214",
            DeepSeekVisionMode::Auto,
            false
        ));
        assert!(!should_attempt_deepseek_vision(
            "group/ds1214",
            DeepSeekVisionMode::Auto,
            true
        ));
        assert!(!should_attempt_deepseek_vision(
            "deepseek-chat",
            DeepSeekVisionMode::Auto,
            false
        ));
        assert!(should_attempt_deepseek_vision(
            "group/ds1214",
            DeepSeekVisionMode::ForceOn,
            true
        ));
        assert!(should_attempt_deepseek_vision(
            "deepseek-chat",
            DeepSeekVisionMode::ForceOn,
            false
        ));
        assert!(!should_attempt_deepseek_vision(
            "deepseek-flash",
            DeepSeekVisionMode::TextOnly,
            false
        ));

        // Image rejection error classification
        assert!(is_image_unsupported_error(
            400,
            r#"{"error":{"message":"This model does not support image input"}}"#
        ));
        assert!(!is_image_unsupported_error(401, "invalid api key"));
        assert!(!is_image_unsupported_error(400, "invalid json"));

        // SSE delta parser skips reasoning_content and stops cleanly at [DONE]
        assert_eq!(
            parse_deepseek_sse_line(
                r#"data: {"choices":[{"delta":{"reasoning_content":"先想想"}}]}"#
            ),
            (None, false)
        );
        assert_eq!(
            parse_deepseek_sse_line(
                r#"data: {"choices":[{"delta":{"content":"好的，马上打开。"}}]}"#
            ),
            (Some("好的，马上打开。".to_string()), false)
        );
        assert_eq!(parse_deepseek_sse_line("data: [DONE]"), (None, true));
        assert_eq!(parse_deepseek_sse_line(": keep-alive"), (None, false));

        // Request builder: text+UIA for deepseek-chat, omits temperature for deepseek-reasoner,
        // and includes image_url when attach_image=true on vision models
        let screen = sample_screen(4, true);
        let history = vec![("你好".to_string(), "你好，有什么可以帮你？".to_string())];
        let chat_body = build_deepseek_request_body(
            "deepseek-chat",
            SKYDIVE_SYSTEM_INSTRUCTION,
            &history,
            "打开设置",
            Some(&screen),
            false,
        );
        assert_eq!(chat_body["model"], "deepseek-chat");
        assert_eq!(chat_body["stream"], true);
        assert!(chat_body.get("temperature").is_some());
        let msgs = chat_body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 4);
        assert!(msgs[3]["content"].is_string());
        assert!(msgs[3]["content"].as_str().unwrap().contains("Windows 设置"));

        let reasoner_body = build_deepseek_request_body(
            "deepseek-reasoner",
            SKYDIVE_SYSTEM_INSTRUCTION,
            &[],
            "帮我分析原因",
            Some(&screen),
            false,
        );
        assert!(reasoner_body.get("temperature").is_none());

        let vision_body = build_deepseek_request_body(
            "deepseek-flash",
            SKYDIVE_SYSTEM_INSTRUCTION,
            &[],
            "右上角是什么图标",
            Some(&screen),
            true,
        );
        let parts = vision_body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1]["type"], "image_url");
        assert!(parts[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/jpeg;base64,"));
    }

    #[tokio::test]
    async fn brain_manager_supports_deepseek_config_and_hot_switch() {
        let mut cfg = SkydiveConfig {
            brain_provider: BrainProvider::DeepSeek,
            ..Default::default()
        };
        assert!(validate_brain_config(&cfg).is_err());

        cfg.deepseek_api_key = "sk-deepseek-demo".into();
        cfg.deepseek_model = "deepseek-flash".into();
        assert!(validate_brain_config(&cfg).is_ok());

        let (mgr, mut rx) = BrainManager::new(SkydiveConfig::default());
        mgr.update_config(cfg).await.unwrap();
        assert_eq!(mgr.active_provider(), BrainProvider::DeepSeek);
        assert!(mgr.is_connected().await);
        assert!(mgr.validate_active_config().is_ok());

        // Pure caption scale command resolves locally in <1ms even under DeepSeek
        mgr.submit_text("字大一点", None).await.unwrap();
        let ev1 = rx.recv().await.unwrap();
        let ev2 = rx.recv().await.unwrap();
        assert!(matches!(
            ev1,
            BrainEvent::ResizeCaption(CaptionScaleDirective::Bigger)
        ));
        assert!(matches!(ev2, BrainEvent::FinalReply(_)));

        mgr.cancel_now();
        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn deepseek_custom_model_vision_auto_fallback_cache_force_on_and_text_only() {
        use skydive_protocol::DeepSeekVisionMode;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_srv = Arc::clone(&recorded);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let recorded_req = Arc::clone(&recorded_srv);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let n = socket.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let headers = String::from_utf8_lossy(&buf[..header_end]);
                    let content_len = headers
                        .lines()
                        .find_map(|l| {
                            let lower = l.to_ascii_lowercase();
                            lower
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let n = socket.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body_str = String::from_utf8_lossy(&buf[header_end..]);
                    let body_json: serde_json::Value =
                        serde_json::from_str(&body_str).unwrap_or_default();
                    let model = body_json["model"].as_str().unwrap_or("").to_string();
                    let has_image = body_str.contains(r#""type":"image_url""#);
                    recorded_req.lock().unwrap().push((model, has_image));

                    let resp = if has_image {
                        let err = r#"{"error":{"message":"model does not support image_url"}}"#;
                        format!(
                            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err}",
                            err.len()
                        )
                    } else {
                        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"收到。\"}}]}\n\ndata: [DONE]\n\n";
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                            sse.len()
                        )
                    };
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });

        let base_cfg = SkydiveConfig {
            brain_provider: BrainProvider::DeepSeek,
            deepseek_api_key: "sk-test-local".into(),
            deepseek_model: "group/ds1214".into(),
            deepseek_base_url: format!("http://{addr}/v1"),
            deepseek_vision_mode: DeepSeekVisionMode::Auto,
            ..Default::default()
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let brain = DeepSeekBrain::new(base_cfg.clone(), tx);

        let screen = sample_screen(2, true);
        let turn_input = || {
            BrainTurnInput::text("看看右上角是什么").with_screen(Some(screen.clone()))
        };

        // Turn 1 (Auto): first tries image_url, gets 400, caches fallback, retries text-only.
        brain.send_turn(turn_input()).await.unwrap();
        assert_eq!(
            *recorded.lock().unwrap(),
            vec![
                ("group/ds1214".to_string(), true),
                ("group/ds1214".to_string(), false),
            ]
        );

        // Turn 2 (Auto): cache hit -> skips image_url directly without repeating 400.
        brain.send_turn(turn_input()).await.unwrap();
        assert_eq!(
            *recorded.lock().unwrap(),
            vec![
                ("group/ds1214".to_string(), true),
                ("group/ds1214".to_string(), false),
                ("group/ds1214".to_string(), false),
            ]
        );

        // Turn 3 (ForceOn): bypasses fallback cache and attempts image_url again (retries text on 400).
        let mut force_cfg = base_cfg.clone();
        force_cfg.deepseek_vision_mode = DeepSeekVisionMode::ForceOn;
        brain.update_config(force_cfg).await.unwrap();
        brain.send_turn(turn_input()).await.unwrap();
        assert_eq!(
            *recorded.lock().unwrap(),
            vec![
                ("group/ds1214".to_string(), true),
                ("group/ds1214".to_string(), false),
                ("group/ds1214".to_string(), false),
                ("group/ds1214".to_string(), true),
                ("group/ds1214".to_string(), false),
            ]
        );

        // Turn 4 (TextOnly): never sends image_url.
        let mut text_cfg = base_cfg;
        text_cfg.deepseek_vision_mode = DeepSeekVisionMode::TextOnly;
        brain.update_config(text_cfg).await.unwrap();
        brain.send_turn(turn_input()).await.unwrap();
        assert_eq!(
            *recorded.lock().unwrap(),
            vec![
                ("group/ds1214".to_string(), true),
                ("group/ds1214".to_string(), false),
                ("group/ds1214".to_string(), false),
                ("group/ds1214".to_string(), true),
                ("group/ds1214".to_string(), false),
                ("group/ds1214".to_string(), false),
            ]
        );

        server.abort();
    }

    #[test]
    fn deepseek_history_preserves_empty_prose_turns_with_actions_and_window_and_strict_alternation() {
        let store = MemoryStore::in_memory();
        // Turn 1: plan-only turn with empty assistant_reply + actions_summary + active_window
        store.record_turn(
            "打开谷歌邮箱",
            "",
            Some("打开 Gmail 收件箱".into()),
            Some("收件箱 - Gmail - Microsoft Edge".into()),
            true,
        );
        // Turn 2: both spoken reply and actions_summary + active_window
        store.record_turn(
            "筛选未读邮件",
            "这就筛选。",
            Some("筛选未读邮件".into()),
            Some("Gmail - Microsoft Edge".into()),
            true,
        );
        // Turn 3: empty reply, actions_summary only (no active_window)
        store.record_turn("点击刷新", "", Some("刷新当前页面".into()), None, true);
        // Turn 4: empty reply, active_window only
        store.record_turn("看看微信", "", None, Some("微信".into()), true);
        // Turn 5: completely empty assistant metadata
        store.record_turn("再试一次", "", None, None, true);

        let turns = store.turns();
        assert_eq!(
            format_deepseek_assistant_turn(&turns[0]),
            "[已执行: 打开 Gmail 收件箱 | 窗口: 收件箱 - Gmail - Microsoft Edge]"
        );
        assert_eq!(
            format_deepseek_assistant_turn(&turns[1]),
            "这就筛选。 [已执行: 筛选未读邮件 | 窗口: Gmail - Microsoft Edge]"
        );
        assert_eq!(
            format_deepseek_assistant_turn(&turns[2]),
            "[已执行: 刷新当前页面]"
        );
        assert_eq!(format_deepseek_assistant_turn(&turns[3]), "[窗口: 微信]");
        assert_eq!(
            format_deepseek_assistant_turn(&turns[4]),
            "[已处理，无文字回复]"
        );

        let history = format_deepseek_history(&turns);
        assert_eq!(history.len(), 5);

        let screen = sample_screen(4, true);
        let body = build_deepseek_request_body(
            "deepseek-flash",
            SKYDIVE_SYSTEM_INSTRUCTION,
            &history,
            "点开第一封未读邮件",
            Some(&screen),
            true,
        );
        let msgs = body["messages"].as_array().unwrap();
        // 1 system + 5*(user + assistant) + 1 current user = 12 messages
        assert_eq!(msgs.len(), 12);
        assert_eq!(msgs[0]["role"], "system");
        for i in 0..5 {
            assert_eq!(msgs[1 + i * 2]["role"], "user");
            assert_eq!(msgs[2 + i * 2]["role"], "assistant");
            assert!(
                !msgs[2 + i * 2]["content"].as_str().unwrap().trim().is_empty(),
                "assistant message at turn {i} must never be empty"
            );
        }
        assert_eq!(msgs[11]["role"], "user");
        assert!(msgs[2]["content"]
            .as_str()
            .unwrap()
            .contains("打开 Gmail 收件箱"));
        assert!(msgs[2]["content"]
            .as_str()
            .unwrap()
            .contains("收件箱 - Gmail - Microsoft Edge"));
        assert!(msgs[4]["content"].as_str().unwrap().contains("这就筛选。"));
        assert!(msgs[4]["content"].as_str().unwrap().contains("筛选未读邮件"));

        // Direct caller passing an empty assistant string also gets strictly alternating roles.
        let raw_history = vec![
            ("第一步".to_string(), "".to_string()),
            ("第二步".to_string(), "完成了。".to_string()),
        ];
        let raw_body = build_deepseek_request_body(
            "deepseek-flash",
            SKYDIVE_SYSTEM_INSTRUCTION,
            &raw_history,
            "第三步",
            None,
            false,
        );
        let raw_msgs = raw_body["messages"].as_array().unwrap();
        assert_eq!(raw_msgs.len(), 6);
        assert_eq!(raw_msgs[1]["role"], "user");
        assert_eq!(raw_msgs[2]["role"], "assistant");
        assert_eq!(raw_msgs[3]["role"], "user");
        assert_eq!(raw_msgs[4]["role"], "assistant");
        assert_eq!(raw_msgs[5]["role"], "user");
    }

    #[test]
    fn router_attaches_image_for_browsers_and_rich_ui_apps_even_with_many_elements() {
        let make_rich_screen = |title: &str, count: usize| -> ScreenFrameSummary {
            let mut s = sample_screen(8, true);
            s.foreground_title = title.into();
            for id in 9..=(count as u32) {
                s.elements.push(UiElementNode {
                    som_id: id,
                    name: format!("标签按钮{id}"),
                    role: "Button".into(),
                    rect: ScreenRect {
                        x: (id as i32) * 20,
                        y: 12,
                        width: 40,
                        height: 24,
                    },
                    enabled: true,
                    focused: false,
                });
            }
            s
        };

        for rich_title in [
            "收件箱 - Gmail - Microsoft Edge",
            "Google Chrome",
            "Mozilla Firefox",
            "Brave",
            "微信",
            "WeChat",
            "QQ",
            "飞书",
            "钉钉",
            "网易云音乐",
            "QQ音乐",
            "YouTube",
            "哔哩哔哩 (B站)",
            "Home / X",
            "X",
            "淘宝网 - 淘！我喜欢",
            "京东(JD.COM)",
        ] {
            assert!(
                is_browser_or_rich_ui_window(rich_title),
                "expected rich-UI detection for '{rich_title}'"
            );
            let screen = make_rich_screen(rich_title, 25);
            assert!(
                should_attach_image(Some("筛选未读邮件"), Some(&screen), false),
                "expected screenshot attached for '{rich_title}' even with 25 UIA elements"
            );
            assert!(
                should_attach_image(Some("帮我点开设置里的显示"), Some(&screen), false),
                "expected screenshot attached for browser/rich app '{rich_title}' even if chrome matches an element name"
            );
            // Pure pixel-free shortcuts still skip screenshot!
            for pixel_free in ["刷新", "往下滚", "关闭当前标签", "复制"] {
                assert!(
                    !should_attach_image(Some(pixel_free), Some(&screen), false),
                    "expected pixel-free '{pixel_free}' to skip screenshot in '{rich_title}'"
                );
            }
            // Deep coding tasks still skip screenshot!
            assert!(
                !should_attach_image(Some("帮我修一下这个 Rust 编译报错"), Some(&screen), false),
                "expected deep coding task to skip screenshot in '{rich_title}'"
            );
        }

        // Simple native desktop apps must NOT be misclassified as browsers/rich UI
        // (including names containing 'x' like Explorer/Excel).
        for native_title in [
            "Windows 设置",
            "无标题 - 记事本",
            "计算器",
            "File Explorer",
            "Book1 - Excel",
            "Knowledge Base",
            "File Operation",
        ] {
            assert!(
                !is_browser_or_rich_ui_window(native_title),
                "native window '{native_title}' must not match browser/rich-UI detector"
            );
        }

        // Native desktop app with 20 elements:
        // - skips screenshot ONLY when prompt genuinely mentions a known element name,
        // - attaches screenshot when prompt targets an element NOT present in UIA!
        let native_screen = make_rich_screen("Windows 设置", 20);
        assert!(!should_attach_image(
            Some("帮我点开设置里的显示"),
            Some(&native_screen),
            false
        ));
        assert!(should_attach_image(
            Some("帮我点开个性化主题"),
            Some(&native_screen),
            false
        ));
    }

    #[test]
    fn act_patterns_route_filter_message_switch_retry_prompts_to_act() {
        let cfg = SkydiveConfig::default();
        for prompt in [
            "筛选未读邮件",
            "过滤掉推广邮件",
            "看看未读",
            "给张三发一句你好",
            "发条消息给李四",
            "发个表情",
            "切到微信",
            "切回浏览器",
            "重试一下",
        ] {
            assert!(
                is_act_request(prompt),
                "expected is_act_request == true for '{prompt}'"
            );
            let mut edge_screen = sample_screen(8, true);
            edge_screen.foreground_title = "收件箱 - Gmail - Microsoft Edge".into();
            let route = route_turn(
                &BrainTurnInput::text(prompt).with_screen(Some(edge_screen)),
                &cfg,
            );
            assert_eq!(
                route.intent,
                SuggestedIntent::Act,
                "expected SuggestedIntent::Act for '{prompt}'"
            );
            assert!(
                route.attach_image,
                "expected attach_image == true in Edge for '{prompt}'"
            );
        }
    }

    #[test]
    fn parser_max_prompt_elements_is_70_and_system_instruction_guides_browser_search_and_spoken_reply() {
        assert_eq!(crate::parser::MAX_PROMPT_ELEMENTS, 70);

        let mut screen = sample_screen(0, true);
        screen.foreground_title = "收件箱 - Gmail - Microsoft Edge".into();
        for id in 1..=80u32 {
            screen.elements.push(UiElementNode {
                som_id: id,
                name: format!("控件{id}"),
                role: "Button".into(),
                rect: ScreenRect {
                    x: 10,
                    y: (id as i32) * 10,
                    width: 80,
                    height: 24,
                },
                enabled: true,
                focused: false,
            });
        }
        let ctx = format_screen_context(&screen, true);
        assert!(ctx.contains("[70] Button \"控件70\""));
        assert!(!ctx.contains("[71] Button \"控件71\""));
        assert!(ctx.contains("...(其余 10 个控件已省略)"));

        for required in [
            "Ctrl+L",
            "is:unread",
            "https://mail.google.com/mail/u/0/#search/is%3Aunread",
            "必须先输出 2~8 字自然口语回复",
            "严禁跳过口语",
        ] {
            assert!(
                SKYDIVE_SYSTEM_INSTRUCTION.contains(required),
                "SKYDIVE_SYSTEM_INSTRUCTION missing '{required}'"
            );
        }
    }

    /// Optional live smoke test against the local `agy acp` binary.
    /// Automatically runs when `agy.exe` is installed on this machine and `SKYDIVE_RUN_LIVE_ACP=1`
    /// is set (or can be invoked directly via `cargo test -p skydive-brain live_agy_acp_smoke -- --ignored --nocapture`).
    #[tokio::test]
    #[ignore = "live local `agy acp` smoke check; run with `-- --ignored --nocapture`"]
    async fn live_agy_acp_smoke() {
        let bin = discover_agy_binary().expect("agy binary should be discoverable");
        let cfg = SkydiveConfig::default();
        assert_eq!(cfg.agy_fast_model, "gemini-4-hydrogen-low");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let brain = AntigravityAcpBrain::new(cfg, ".", tx).with_binary_path(bin);

        // Prewarm must connect + switch to fast model silently with zero UI events.
        let t_prewarm = std::time::Instant::now();
        brain.prewarm().await.expect("agy acp prewarm should succeed");
        let prewarm_ms = t_prewarm.elapsed().as_millis();
        assert!(rx.try_recv().is_err(), "prewarm must not emit UI events");
        assert_eq!(
            brain.current_model_id().await.as_deref(),
            Some("gemini-4-hydrogen-low")
        );

        let t_turn = std::time::Instant::now();
        brain
            .send_turn(BrainTurnInput::text("只回复三个字：已收到。"))
            .await
            .expect("agy acp turn should succeed");
        let turn_ms = t_turn.elapsed().as_millis();

        let mut got_final = false;
        let mut got_clause = false;
        let mut final_text = String::new();
        while let Ok(ev) = rx.try_recv() {
            match ev {
                BrainEvent::FinalReply(reply) => {
                    assert!(!reply.trim().is_empty());
                    final_text = reply;
                    got_final = true;
                }
                BrainEvent::SpeakClause(clause) => {
                    assert!(!clause.trim().is_empty());
                    got_clause = true;
                }
                _ => {}
            }
        }
        assert!(got_final, "expected FinalReply from live agy acp");
        assert!(got_clause, "expected SpeakClause from live agy acp");
        eprintln!(
            "[live_agy_acp_smoke] model=gemini-4-hydrogen-low prewarm={}ms turn={}ms reply={:?}",
            prewarm_ms, turn_ms, final_text
        );

        brain.shutdown().await.unwrap();
    }
}

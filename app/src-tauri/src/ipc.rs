//! Authenticated localhost IPC server for the single-engine architecture.
//!
//! Only the single running Tauri desktop application holds the overlay canvas,
//! Win32 low-level hook, and screen capture engine. `skydive-mcp` reads the
//! per-launch random token from `%LOCALAPPDATA%\AntigravitySkydive\ipc.json`
//! and forwards requests here, eliminating duplicate windows and blocking
//! unauthorized local webpage access.

use serde::{Deserialize, Serialize};
use skydive_protocol::{LocalIpcRequest, LocalIpcResponse, RuntimeSnapshot, SkydiveConfig};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tracing::{info, warn};

#[derive(Debug, Serialize, Deserialize)]
struct IpcDescriptor {
    port: u16,
    token: String,
    pid: u32,
}

#[derive(Debug, Deserialize)]
struct AuthenticatedEnvelope {
    token: String,
    request: LocalIpcRequest,
}

fn ipc_descriptor_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("AntigravitySkydive").join("ipc.json")
}

/// Builds the enriched `/status` IPC JSON payload containing the full `RuntimeSnapshot`
/// (including `mic_muted`, `wake_state`, `wake_window_remaining_secs`, `asr_engine`,
/// `active_input_device`, and `foreground_protection`) plus active hotkey, wake-word, and
/// microphone preference configuration (`ptt_hotkey`, `preferred_input_device`, etc.) while
/// remaining 100% deserializable back into `RuntimeSnapshot`.
pub fn build_status_payload(
    snapshot: &RuntimeSnapshot,
    config: &SkydiveConfig,
) -> Option<serde_json::Value> {
    let mut val = serde_json::to_value(snapshot).ok()?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "ptt_hotkey".to_string(),
            serde_json::to_value(&config.ptt_hotkey).ok()?,
        );
        obj.insert(
            "voice_trigger".to_string(),
            serde_json::to_value(config.voice_trigger).ok()?,
        );
        obj.insert(
            "wake_word_enabled".to_string(),
            serde_json::Value::Bool(config.wake_word_enabled),
        );
        obj.insert(
            "wake_word".to_string(),
            serde_json::Value::String(config.effective_wake_word().to_string()),
        );
        obj.insert(
            "wake_followup_secs".to_string(),
            serde_json::Value::from(config.clamped_wake_followup_secs()),
        );
        obj.insert(
            "preferred_input_device".to_string(),
            serde_json::to_value(&config.preferred_input_device).ok()?,
        );
    }
    Some(val)
}

pub async fn start_ipc_server<F, Fut>(handler: F) -> Result<u16, String>
where
    F: Fn(LocalIpcRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = LocalIpcResponse> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("bind localhost IPC failed: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("local_addr failed: {e}"))?
        .port();
    let token = uuid::Uuid::new_v4().simple().to_string();

    let path = ipc_descriptor_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let desc = IpcDescriptor {
        port,
        token: token.clone(),
        pid: std::process::id(),
    };
    if let Ok(raw) = serde_json::to_string_pretty(&desc) {
        let _ = std::fs::write(&path, raw);
    }

    info!("Authenticated local IPC server listening on 127.0.0.1:{port}");
    let handler = Arc::new(handler);
    let expected_token = Arc::new(token);

    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _peer)) => {
                    let h = Arc::clone(&handler);
                    let tok = Arc::clone(&expected_token);
                    tokio::spawn(async move {
                        let (reader, mut writer) = stream.into_split();
                        let mut lines = BufReader::new(reader).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let resp = match serde_json::from_str::<AuthenticatedEnvelope>(&line) {
                                Ok(env) if env.token == *tok => h(env.request).await,
                                Ok(_) => LocalIpcResponse {
                                    ok: false,
                                    message: "unauthorized: invalid local IPC token".into(),
                                    payload: None,
                                },
                                Err(e) => LocalIpcResponse {
                                    ok: false,
                                    message: format!("invalid JSON payload: {e}"),
                                    payload: None,
                                },
                            };
                            if let Ok(mut out) = serde_json::to_string(&resp) {
                                out.push('\n');
                                if writer.write_all(out.as_bytes()).await.is_err() {
                                    break;
                                }
                            }
                        }
                    });
                }
                Err(e) => {
                    warn!("IPC accept error: {e}");
                }
            }
        }
    });

    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use skydive_protocol::{
        AgentMode, AgentState, BrainProvider, ElevationStatus, ForegroundProtectionKind,
        ForegroundProtectionNotice, PttHotkeySpec, WakeState,
    };

    #[test]
    fn status_payload_reports_all_v23_fields_and_stays_snapshot_compatible() {
        let cfg = SkydiveConfig {
            preferred_input_device: Some("HyperX Virtual Surround Sound".into()),
            ..SkydiveConfig::default()
        };
        let snap = RuntimeSnapshot {
            state: AgentState::Idle,
            mode: AgentMode::Act,
            brain_provider: BrainProvider::AntigravityAcp,
            subtitle: String::new(),
            capture_protected: true,
            emergency_armed: true,
            hook_active: true,
            elevation: ElevationStatus {
                foreground_title: "Test".into(),
                foreground_elevated: false,
                self_elevated: false,
            },
            pending_confirmation: None,
            ipc_port: 12345,
            mic_muted: true,
            wake_state: WakeState::Active,
            wake_window_remaining_secs: 12,
            foreground_protection: Some(ForegroundProtectionNotice {
                kind: ForegroundProtectionKind::ProtectedSecurityControl,
                window_title: "安全控件".into(),
                message: "当前为密码保护控件".into(),
                blocked_action: true,
            }),
            asr_engine: "sensevoice-small-int8".into(),
            active_input_device: Some("HyperX Virtual Surround Sound".into()),
        };

        let val = build_status_payload(&snap, &cfg).expect("status payload");
        assert_eq!(val["mic_muted"], true);
        assert_eq!(val["wake_state"], "active");
        assert_eq!(val["wake_window_remaining_secs"], 12);
        assert_eq!(val["asr_engine"], "sensevoice-small-int8");
        assert_eq!(val["active_input_device"], "HyperX Virtual Surround Sound");
        assert_eq!(val["preferred_input_device"], "HyperX Virtual Surround Sound");
        assert_eq!(val["ptt_hotkey"]["vk_code"], PttHotkeySpec::right_alt().vk_code);
        assert_eq!(val["ptt_hotkey"]["label"], "右 Alt");
        assert_eq!(
            val["foreground_protection"]["kind"],
            "protected_security_control"
        );
        assert_eq!(val["foreground_protection"]["blocked_action"], true);

        // Must remain 100% compatible with existing RuntimeSnapshot deserializers (`skydive-mcp`).
        let parsed: RuntimeSnapshot = serde_json::from_value(val).expect("deserialize snapshot");
        assert!(parsed.mic_muted);
        assert_eq!(parsed.wake_state, WakeState::Active);
        assert_eq!(parsed.wake_window_remaining_secs, 12);
        assert_eq!(parsed.asr_engine, "sensevoice-small-int8");
        assert_eq!(
            parsed.active_input_device.as_deref(),
            Some("HyperX Virtual Surround Sound")
        );

        // Also verify None active/preferred input devices serialize cleanly as null and roundtrip.
        let default_cfg = SkydiveConfig::default();
        let mut snap_none = snap;
        snap_none.active_input_device = None;
        let val_none = build_status_payload(&snap_none, &default_cfg).expect("status payload none");
        assert!(val_none["active_input_device"].is_null());
        assert!(val_none["preferred_input_device"].is_null());
        let parsed_none: RuntimeSnapshot =
            serde_json::from_value(val_none).expect("deserialize snapshot with none mic");
        assert_eq!(parsed_none.active_input_device, None);
    }
}

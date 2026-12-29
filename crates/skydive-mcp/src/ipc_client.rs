//! Authenticated localhost IPC client for `skydive-mcp`.
//!
//! Reads `%LOCALAPPDATA%\AntigravitySkydive\ipc.json`, auto-launches the single
//! Tauri desktop engine executable when it is not yet running, and exchanges
//! newline-delimited authenticated JSON frames over `127.0.0.1:<port>`.

use serde::{Deserialize, Serialize};
use skydive_protocol::{LocalIpcRequest, LocalIpcResponse};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tracing::{debug, info, warn};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const LAUNCH_POLL_ATTEMPTS: usize = 30;
const LAUNCH_POLL_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcDescriptor {
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthenticatedEnvelope {
    pub token: String,
    pub request: LocalIpcRequest,
}

#[derive(Debug, Error)]
pub enum IpcClientError {
    #[error("failed to locate or read IPC descriptor at {path}: {reason}")]
    DescriptorUnavailable { path: String, reason: String },
    #[error("failed to launch Antigravity Skydive desktop engine: {0}")]
    AutoLaunchFailed(String),
    #[error("localhost IPC connection failed on port {port}: {reason}")]
    ConnectionFailed { port: u16, reason: String },
    #[error("localhost IPC request timed out")]
    Timeout,
    #[error("IPC protocol error: {0}")]
    Protocol(String),
}

/// Resolve the default descriptor path (`%LOCALAPPDATA%\AntigravitySkydive\ipc.json`).
pub fn default_ipc_descriptor_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("AntigravitySkydive").join("ipc.json")
}

/// Serialize a newline-delimited authenticated JSON frame for localhost IPC.
pub fn encode_authenticated_frame(
    token: &str,
    request: &LocalIpcRequest,
) -> Result<String, IpcClientError> {
    let env = AuthenticatedEnvelope {
        token: token.to_string(),
        request: request.clone(),
    };
    let mut line =
        serde_json::to_string(&env).map_err(|e| IpcClientError::Protocol(e.to_string()))?;
    line.push('\n');
    Ok(line)
}

/// Parse a single newline-delimited JSON response frame from the engine.
pub fn decode_response_frame(line: &str) -> Result<LocalIpcResponse, IpcClientError> {
    serde_json::from_str::<LocalIpcResponse>(line.trim())
        .map_err(|e| IpcClientError::Protocol(format!("invalid response JSON: {e}")))
}

#[derive(Debug, Clone)]
pub struct LocalIpcClient {
    descriptor_path: PathBuf,
    auto_launch: bool,
    app_exe_override: Option<PathBuf>,
}

impl Default for LocalIpcClient {
    fn default() -> Self {
        Self::new(default_ipc_descriptor_path(), true)
    }
}

impl LocalIpcClient {
    pub fn new(descriptor_path: PathBuf, auto_launch: bool) -> Self {
        let app_exe_override = std::env::var_os("SKYDIVE_APP_EXE").map(PathBuf::from);
        Self {
            descriptor_path,
            auto_launch,
            app_exe_override,
        }
    }

    #[allow(dead_code)]
    pub fn with_app_exe(mut self, exe: Option<PathBuf>) -> Self {
        self.app_exe_override = exe;
        self
    }

    pub fn read_descriptor(&self) -> Result<IpcDescriptor, IpcClientError> {
        let raw = std::fs::read_to_string(&self.descriptor_path).map_err(|e| {
            IpcClientError::DescriptorUnavailable {
                path: self.descriptor_path.display().to_string(),
                reason: e.to_string(),
            }
        })?;
        serde_json::from_str::<IpcDescriptor>(&raw).map_err(|e| {
            IpcClientError::DescriptorUnavailable {
                path: self.descriptor_path.display().to_string(),
                reason: format!("malformed ipc.json: {e}"),
            }
        })
    }

    /// Send an authenticated `LocalIpcRequest` to the running Tauri desktop engine.
    /// If the engine is not running and `auto_launch` is enabled, launches it once
    /// and waits briefly for a live `ipc.json` endpoint.
    pub async fn send(&self, request: LocalIpcRequest) -> Result<LocalIpcResponse, IpcClientError> {
        if let Ok(desc) = self.read_descriptor() {
            match send_once(&desc, &request).await {
                Ok(resp) => return Ok(resp),
                Err(IpcClientError::ConnectionFailed { .. }) if self.auto_launch => {
                    debug!(
                        "Existing ipc.json (port={}, pid={}) unreachable; attempting auto-launch",
                        desc.port, desc.pid
                    );
                }
                Err(e) => return Err(e),
            }
        } else if !self.auto_launch {
            return Err(IpcClientError::DescriptorUnavailable {
                path: self.descriptor_path.display().to_string(),
                reason: "desktop engine not running (auto-launch disabled)".into(),
            });
        }

        self.launch_engine_and_wait().await?;
        let desc = self.read_descriptor()?;
        send_once(&desc, &request).await
    }

    async fn launch_engine_and_wait(&self) -> Result<(), IpcClientError> {
        let exe = self.resolve_app_executable().ok_or_else(|| {
            IpcClientError::AutoLaunchFailed(
                "could not find antigravity-skydive-app.exe; set SKYDIVE_APP_EXE or launch the desktop app manually"
                    .into(),
            )
        })?;

        info!("Auto-launching Antigravity Skydive desktop engine: {}", exe.display());
        let previous_pid = self.read_descriptor().ok().map(|d| d.pid);

        let mut cmd = Command::new(&exe);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
        }

        cmd.spawn().map_err(|e| {
            IpcClientError::AutoLaunchFailed(format!("failed to spawn {}: {e}", exe.display()))
        })?;

        for attempt in 0..LAUNCH_POLL_ATTEMPTS {
            tokio::time::sleep(LAUNCH_POLL_INTERVAL).await;
            if let Ok(desc) = self.read_descriptor() {
                if previous_pid.is_some() && Some(desc.pid) == previous_pid && attempt < 4 {
                    continue;
                }
                if let Ok(resp) = send_once(&desc, &LocalIpcRequest::Ping).await {
                    if resp.ok {
                        info!(
                            "Antigravity Skydive desktop engine ready on 127.0.0.1:{} (pid={})",
                            desc.port, desc.pid
                        );
                        return Ok(());
                    }
                }
            }
        }

        warn!("Timed out waiting for Antigravity Skydive desktop engine IPC endpoint");
        Err(IpcClientError::AutoLaunchFailed(
            "launched desktop engine but IPC endpoint did not become ready within 6s".into(),
        ))
    }

    fn resolve_app_executable(&self) -> Option<PathBuf> {
        if let Some(ref custom) = self.app_exe_override {
            if custom.is_file() {
                return Some(custom.clone());
            }
        }

        let cur_exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let cwd = std::env::current_dir().ok();
        resolve_app_executable_from(cur_exe_dir.as_deref(), cwd.as_deref())
    }
}

fn app_executable_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["Skye.exe", "antigravity-skydive-app.exe"]
    } else {
        &["Skye", "antigravity-skydive-app"]
    }
}

pub(crate) fn resolve_app_executable_from(
    cur_exe_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    let names = app_executable_names();

    if let Some(dir) = cur_exe_dir {
        let search_dirs = [
            dir.to_path_buf(),
            dir.join(".."),
            dir.join("..").join(".."),
            dir.join("..").join("..").join("target").join("release"),
            dir.join("..").join("..").join("target").join("debug"),
        ];
        for base in &search_dirs {
            for &name in names {
                let cand = base.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }

    // Standard NSIS per-user and per-machine install directories on Windows
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data);
        for install_dir in [
            base.join("Skye"),
            base.join("Programs").join("Skye"),
            base.join("Antigravity Skydive"),
        ] {
            for &name in names {
                let cand = install_dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        let install_dir = PathBuf::from(pf).join("Skye");
        for &name in names {
            let cand = install_dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    if let Some(cwd) = cwd {
        for rel in [Path::new("target/release"), Path::new("target/debug")] {
            for &name in names {
                let cand = cwd.join(rel).join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }

    None
}

pub async fn send_once(
    desc: &IpcDescriptor,
    request: &LocalIpcRequest,
) -> Result<LocalIpcResponse, IpcClientError> {
    let addr = format!("127.0.0.1:{}", desc.port);
    let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr))
        .await
        .map_err(|_| IpcClientError::Timeout)?
        .map_err(|e| IpcClientError::ConnectionFailed {
            port: desc.port,
            reason: e.to_string(),
        })?;

    let frame = encode_authenticated_frame(&desc.token, request)?;
    let (reader, mut writer) = stream.into_split();

    timeout(REQUEST_TIMEOUT, async {
        writer
            .write_all(frame.as_bytes())
            .await
            .map_err(|e| IpcClientError::Protocol(format!("write failed: {e}")))?;
        writer
            .flush()
            .await
            .map_err(|e| IpcClientError::Protocol(format!("flush failed: {e}")))?;

        let mut buf_reader = BufReader::new(reader);
        let mut resp_line = String::new();
        let n = buf_reader
            .read_line(&mut resp_line)
            .await
            .map_err(|e| IpcClientError::Protocol(format!("read failed: {e}")))?;
        if n == 0 {
            return Err(IpcClientError::Protocol(
                "IPC server closed connection without responding".into(),
            ));
        }
        decode_response_frame(&resp_line)
    })
    .await
    .map_err(|_| IpcClientError::Timeout)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn authenticated_frame_encodes_and_decodes_cleanly() {
        let frame = encode_authenticated_frame(
            "secret-token-32",
            &LocalIpcRequest::ObserveScreen {
                include_image: true,
            },
        )
        .unwrap();
        assert!(frame.ends_with('\n'));

        let env: AuthenticatedEnvelope = serde_json::from_str(frame.trim()).unwrap();
        assert_eq!(env.token, "secret-token-32");
        assert!(matches!(
            env.request,
            LocalIpcRequest::ObserveScreen {
                include_image: true
            }
        ));
    }

    #[tokio::test]
    async fn client_authenticates_and_rejects_bad_token_over_tcp() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected_token = "0123456789abcdef0123456789abcdef".to_string();

        let server_tok = expected_token.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let (r, mut w) = stream.into_split();
                let mut lines = BufReader::new(r).lines();
                if let Ok(Some(line)) = lines.next_line().await {
                    let resp = match serde_json::from_str::<AuthenticatedEnvelope>(&line) {
                        Ok(env) if env.token == server_tok => LocalIpcResponse {
                            ok: true,
                            message: "pong".into(),
                            payload: Some(serde_json::json!({ "op": "ok" })),
                        },
                        Ok(_) => LocalIpcResponse {
                            ok: false,
                            message: "unauthorized".into(),
                            payload: None,
                        },
                        Err(e) => LocalIpcResponse {
                            ok: false,
                            message: e.to_string(),
                            payload: None,
                        },
                    };
                    let mut out = serde_json::to_string(&resp).unwrap();
                    out.push('\n');
                    w.write_all(out.as_bytes()).await.unwrap();
                }
            }
        });

        let tmp_dir = std::env::temp_dir().join(format!(
            "skydive-mcp-ipc-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let desc_path = tmp_dir.join("ipc.json");

        // 1) Valid token succeeds
        let good_desc = IpcDescriptor {
            port,
            token: expected_token,
            pid: std::process::id(),
        };
        std::fs::write(&desc_path, serde_json::to_string(&good_desc).unwrap()).unwrap();
        let client = LocalIpcClient::new(desc_path.clone(), false);
        let ok_resp = client.send(LocalIpcRequest::Ping).await.unwrap();
        assert!(ok_resp.ok);
        assert_eq!(ok_resp.message, "pong");

        // 2) Wrong token gets cleanly rejected
        let bad_desc = IpcDescriptor {
            port,
            token: "wrong-token".into(),
            pid: std::process::id(),
        };
        std::fs::write(&desc_path, serde_json::to_string(&bad_desc).unwrap()).unwrap();
        let err_resp = client.send(LocalIpcRequest::Ping).await.unwrap();
        assert!(!err_resp.ok);
        assert!(err_resp.message.contains("unauthorized"));

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn resolves_installed_skye_exe_from_plugin_bin_layout() {
        let root = std::env::temp_dir().join(format!(
            "skydive-mcp-resolve-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let plugin_bin = root.join("plugin").join("bin");
        std::fs::create_dir_all(&plugin_bin).unwrap();

        let skye_exe = root.join(if cfg!(windows) { "Skye.exe" } else { "Skye" });
        std::fs::write(&skye_exe, b"MZ").unwrap();

        let found = resolve_app_executable_from(Some(&plugin_bin), None)
            .expect("should discover Skye.exe two levels above plugin/bin");
        assert_eq!(
            std::fs::canonicalize(&found).unwrap(),
            std::fs::canonicalize(&skye_exe).unwrap()
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}

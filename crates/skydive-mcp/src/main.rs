//! `skydive-mcp`: Ultra-thin Antigravity MCP stdio proxy binary.
//!
//! Never spawns a duplicate overlay or duplicate low-level hook. Instead, it reads
//! the per-launch random auth token written by the single Tauri desktop engine at
//! `%LOCALAPPDATA%\AntigravitySkydive\ipc.json` (auto-launching the single engine
//! if not yet running) and forwards MCP tool calls over authenticated localhost TCP.

mod ipc_client;
mod server;

use crate::ipc_client::LocalIpcClient;
use crate::server::{run_stdio_loop, IpcBridge};
use std::sync::Arc;
use tokio::io::BufReader;

#[tokio::main]
async fn main() {
    // Log strictly to stderr so stdout remains clean JSON-RPC 2.0 MCP traffic.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "skydive_mcp=info".to_string()),
        )
        .init();

    let bridge: Arc<dyn IpcBridge> = Arc::new(LocalIpcClient::default());
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();

    if let Err(e) = run_stdio_loop(stdin, stdout, bridge).await {
        tracing::error!("skydive-mcp stdio loop exited with error: {e}");
        std::process::exit(1);
    }
}

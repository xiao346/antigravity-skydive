# Antigravity Skydive

Native Windows 11 AI desktop companion inspired by Skydive. Combines real-time screen perception, local speech recognition, a capture-protected 144Hz transparent guidance overlay, smooth desktop input automation, and an MCP server bridge in a lightweight Rust + Tauri v2 + React desktop application.

## Features

- **Screen Perception (`skydive-vision`)**: Captures monitor layout, DPI scaling, foreground window metadata, UIPI elevation status, and Windows UI Automation elements with Set-of-Mark (SoM) annotations.
- **144Hz Transparent Overlay & Crystal Orb UI (`app/`)**: Click-through, capture-protected (`WDA_EXCLUDEFROMCAPTURE`) Win32 overlay for highlight boxes, arrows, and callouts paired with a floating glass orb and confirmation capsule bar.
- **Safe Desktop Input Automation (`skydive-input`)**: Smooth Bezier cursor movement, lossless Unicode/Chinese clipboard text entry, per-step focus validation, 1ms Win32 physical emergency stop (mouse move or double-tap `Esc`), and local high-risk confirmation gating for financial, destructive, account, and system-security actions.
- **Local Voice & Audio (`skydive-voice`)**: Push-to-talk (Right `Alt`) with local SenseVoice Small INT8 speech recognition, wake/VAD pipeline, and audio playback.
- **Multi-Provider Brain (`skydive-brain`)**: Unified action-planning and tool-use layer supporting Antigravity ACP, Gemini Live, and OpenAI-compatible domestic providers.
- **MCP Bridge & Plugin (`skydive-mcp`, `plugin/`)**: Localhost authenticated IPC bridge exposing `skydive_get_status`, `skydive_observe_screen`, `skydive_draw_overlay`, `skydive_execute_batch`, `skydive_clear_overlay`, and `skydive_emergency_stop` as MCP tools.

## Architecture Overview

```text
antigravity-skydive/
├── app/                     # Tauri v2 + React 19 + TypeScript UI (orb, capsule bar, overlay bridge)
│   ├── src/                 # Frontend UI components (GlassOrb, CapsuleBar, settings)
│   └── src-tauri/           # Desktop engine binary (antigravity-skydive-app)
├── crates/
│   ├── skydive-protocol/    # Shared IPC messages, action schemas, and overlay types
│   ├── skydive-vision/      # Windows screen capture, UIA tree inspection, and SoM rendering
│   ├── skydive-input/       # Win32 SendInput, Bezier motion, 1ms hook, and risk safety policy
│   ├── skydive-brain/       # LLM/ACP/Gemini Live clients and action parser
│   ├── skydive-voice/       # Audio capture, VAD, SenseVoice ONNX ASR, and TTS
│   └── skydive-mcp/         # MCP stdio server bridging external clients to the desktop engine
└── plugin/                  # Antigravity plugin manifest, portable MCP config, and skill docs
```

## Local Build Instructions

### Prerequisites

- Windows 11 (x64)
- [Rust toolchain](https://rustup.rs/) (stable, MSVC target)
- [Node.js](https://nodejs.org/) (v20+) and [pnpm](https://pnpm.io/)

### 1. Build Frontend

```powershell
cd app
pnpm install
pnpm build
```

### 2. Run Tests & Lints

```powershell
cargo test --workspace
cargo clippy --workspace --tests -- -D warnings
```

### 3. Build Release Binaries

```powershell
cargo build --release --workspace
```

Compiled binaries are emitted to:
- `target/release/antigravity-skydive-app.exe`
- `target/release/skydive-mcp.exe`

For packaged plugin deployment, place both release binaries in `${PLUGIN_ROOT}/bin/` to match `plugin/mcp_config.json`.

## License

MIT

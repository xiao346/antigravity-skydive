<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-light.svg">
  <img alt="Skye (凌空) — Native Windows AI Desktop Companion" src="docs/assets/hero-dark.svg" width="100%">
</picture>

# Skye · 凌空

**A native Windows AI desktop companion that sees your screen, listens locally, and acts with 1ms physical takeover.**

**English** &nbsp;|&nbsp; [简体中文](README.zh-CN.md)

<p>
  <a href="https://github.com/xiao346/antigravity-skydive/releases/latest"><strong>Download Windows Installer (v1.0.0)</strong></a>
  &nbsp;&middot;&nbsp;
  <!-- Update with the deployed Google Cloud Run URL once live -->
  <a href="https://skye.run.app"><strong>Official Website</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="#architecture"><strong>Architecture</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="#build-from-source"><strong>Build from Source</strong></a>
</p>

<sub>Windows 10 / 11 (x64) &nbsp;&middot;&nbsp; Rust + Tauri v2 + React 19 + WebGL2 &nbsp;&middot;&nbsp; MIT License</sub>

</div>

---

**Skye (凌空)** — repository `antigravity-skydive` — is a lightweight, native Windows desktop companion engineered in Rust and Tauri v2. Floating quietly as a borderless WebGL2 liquid-silk orb, Skye combines dual-layer screen perception, offline SenseVoice speech recognition, a 144Hz capture-protected visual guidance overlay, smooth Bezier input automation, and a 1ms hardware emergency stop inside a single desktop engine.

## 1-Click Install for Windows Antigravity Users

Skye installs per-user with zero Administrator UAC prompt and connects automatically to your local Windows Antigravity installation.

1. **Download the installer** — grab [`Skye_1.0.0_x64-setup.exe`](https://github.com/xiao346/antigravity-skydive/releases/download/v1.0.0/Skye_1.0.0_x64-setup.exe) (`4.11 MB`) from [GitHub Releases (`v1.0.0`)](https://github.com/xiao346/antigravity-skydive/releases/latest).
2. **Double-click to install** — no elevated admin prompt required. The installer bundles `Skye.exe`, `skydive-mcp.exe`, and the Antigravity plugin out of the box. On first launch, Skye auto-discovers your local Windows `agy` CLI (via `PATH`, standard install directories, and Windows Registry) and provisions the offline SenseVoice-Small INT8 speech model in the background without blocking startup.
3. **Launch and talk** — say **`"sky"`** hands-free (with a 15-second continuous follow-up window) or hold **Right `Alt`** (customizable in Settings) to speak immediately.

> **Prerequisite:** For the default zero-key **Antigravity ACP** brain, make sure Antigravity is installed and signed in on Windows. You can also configure Google Gemini Live or OpenAI-compatible realtime providers (Alibaba Bailian Qwen-Omni-Realtime / Zhipu GLM-Realtime) directly in Settings.

### Release Package

| Artifact | Platform | Install Mode | Size | SHA-256 |
| --- | --- | --- | --- | --- |
| [`Skye_1.0.0_x64-setup.exe`](https://github.com/xiao346/antigravity-skydive/releases/download/v1.0.0/Skye_1.0.0_x64-setup.exe) | Windows 10 / 11 (x64) | Per-user NSIS (no UAC) | `4.11 MB` (`4,108,588` bytes) | `7d8259c474682f956d69c11eac424359558cd78040c8c298cb407c4963c67f1e` |

---

## Core Capabilities

### Borderless Living Fluid Orb (`app/src/GlassOrb.tsx`)
A real-time WebGL2 volumetric shader rendering three Snell-refracted (`IOR = 1.52`) liquid-silk aurora layers with an organic breathing contour and zero hard outer ring. Uses continuous phase integration for jump-free state transitions, 50Hz real-time voice amplitude resonance, and adaptive low-power frame pacing when settled idle or muted.

### Far-Field Wake & Fully Local Voice (`crates/skydive-voice`)
- **Hands-Free `"sky"` Wake Word**: Multi-language phonetic alias matching (English, Chinese, Japanese, Korean) backed by 3-tier anti-false-wake protection (utterance-start anchored aliases, standalone/punctuation-only slips, and bare-only phrases) so mid-sentence chatter never triggers a wake.
- **Anti-Tedium Continuous Follow-Up**: Stays active for a configurable 5–60s window (default `15s`) after waking, freezes the countdown while Skye is thinking, acting, or speaking, and dismisses naturally on short phrases (`"好了"`, `"没事了"`, `"dismiss"`).
- **Live-Rebindable Push-to-Talk & Click-to-Talk**: Defaults to **Right `Alt`** and rebinds cleanly to keyboard keys, modifier combos, or mouse side buttons (`XButton1` / `XButton2`) without restarting Win32 hooks.
- **Offline Bilingual ASR + Echo Cancellation**: Runs **SenseVoice-Small INT8** locally via `sherpa-onnx` v2.0.4 CPU runtime (`%LOCALAPPDATA%\antigravity-skydive\asr\`), paired with pure-Rust adaptive VAD, WASAPI loopback NLMS acoustic echo cancellation (AEC), and native Windows TTS with `<5ms` barge-in cutoff.

### Zero-Latency Screen-Aware Self-Correction & Fast Brain (`crates/skydive-brain`)
- **Native Antigravity ACP Integration**: Speaks JSON-RPC 2.0 to a persistent hidden `agy acp` process (`CREATE_NO_WINDOW`), defaulting to **Gemini Hydrogen Low** (`gemini-4-hydrogen-low`) with fast/deep tier routing and warm session rotation after 8 visual turns.
- **Instant Local Fast-Path & Streaming Execution**: Resolves common desktop intents locally in sub-millisecond time (`fast_path.rs`) and streams incremental actions (`IncrementalPlanActionScanner`) as the model responds.
- **Screen-Aware ASR Self-Correction**: Uses live foreground window context and visible UI controls to resolve homophones and bilingual speech-to-text slips without an extra round-trip.
- **Pluggable Multi-Provider Layer**: Supports **Antigravity ACP** (default, zero API key), **Google Gemini Live** (`BidiGenerateContent` WebSocket), and **Domestic Realtime** WebSocket backends (`Qwen-Omni-Realtime`, `GLM-Realtime`).

### Dual-Layer Screen Perception (`crates/skydive-vision`)
Combines hybrid-GPU Windows Graphics Capture (WGC, with GDI fallback and lightweight frame-diff skipping) with a hard-80ms bounded **Windows UI Automation (UIA)** accessibility tree extractor and DPI-aware **Set-of-Mark (`[1] [2] [3]`)** visual grounding.

### 144Hz Capture-Protected Guidance Overlay (`app/src/OverlayCanvas.tsx`)
A full-screen click-through (`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`) Win32 topmost canvas protected by `WDA_EXCLUDEFROMCAPTURE`. Draws highlight frames, directional arrows, numbered teaching callouts, smooth AI cursor trails, and emergency-stop flashes without stealing focus or polluting screenshots.

### Smooth Desktop Automation & Lossless Input (`crates/skydive-input`)
Executes cohesive multi-step desktop action batches with distance-adaptive Bezier cursor glides (scoped 1ms `timeBeginPeriod(1)` strictly during motion), smooth multi-point drag and drawing paths, targeted SMTC media controls, per-step window focus checks, and lossless Unicode/Chinese clipboard text entry.

---

## Safety Architecture

Skye is engineered so the human always holds physical override authority at the OS input layer.

| Safeguard | Mechanism | Runtime Behavior |
| --- | --- | --- |
| **1ms Physical Emergency Stop** | Native Win32 `WH_MOUSE_LL` & `WH_KEYBOARD_LL` hooks inspecting `LLMHF_INJECTED` and `SKYDIVE_MAGIC_TAG` | Physical mouse movement or double-tap `Esc` halts automation in ~1ms with zero self-triggering from synthetic AI cursor motion. |
| **Local Risk Confirmation Gate** | Microsecond local classifier (`crates/skydive-input/src/safety.rs`) scanning intent, window title, and typed text | Intercepts payments/transfers/checkout, permanent deletion/formatting/`rm -rf`/`git push --force`/uninstall, account termination, and password/shutdown/reboot/registry actions until approved on the floating card. |
| **Foreground Protection Shield** | `<0.5ms` OS signal detector (`crates/skydive-input/src/protection.rs`) via `SHQueryUserNotificationState`, `GetGUIThreadInfo`, and UIPI | Steps aside automatically for fullscreen exclusive D3D games, blocks automation inside protected banking/password (`ES_PASSWORD`) fields, and surfaces clear UIPI elevation notices for Admin windows. |
| **Per-Step Focus Validation** | Target window verification before each batch action | Safely aborts an active batch if foreground focus switches unexpectedly mid-sequence. |
| **Capture-Protected Visuals** | Win32 `WDA_EXCLUDEFROMCAPTURE` (`set_content_protected(true)`) | Guidance annotations stay visible to the user while remaining invisible to screen capture and self-observation loops. |
| **Authenticated Localhost IPC** | Per-launch random token stored in `%LOCALAPPDATA%\AntigravitySkydive\ipc.json` on `127.0.0.1` | Ensures only local authenticated clients (`skydive-mcp`) can invoke the single running desktop engine. |

---

## Architecture

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/architecture-light.svg">
  <img alt="Skye Single-Engine Windows Architecture Diagram" src="docs/assets/architecture-dark.svg" width="100%">
</picture>

### Workspace Layout

```text
antigravity-skydive/
├── app/                          # Tauri v2 + React 19 + TypeScript desktop UI
│   ├── src/                      # GlassOrb (WebGL2), CapsuleBar, OverlayCanvas, SettingsDrawer
│   └── src-tauri/                # Single-instance desktop engine, Win32 overlay hardening, IPC server
├── crates/
│   ├── skydive-protocol/         # Shared IPC contracts, action schemas, overlay commands & config types
│   ├── skydive-vision/           # Hybrid-GPU WGC capture, 80ms Windows UIA tree & Set-of-Mark renderer
│   ├── skydive-input/            # Win32 SendInput, Bezier glide, 1ms LL hook, safety & foreground shields
│   ├── skydive-brain/            # Antigravity ACP, Gemini Live, Domestic Realtime, fast-path & parser
│   ├── skydive-voice/            # Microphone capture, VAD, WASAPI AEC, wake tracker, SenseVoice ONNX & TTS
│   └── skydive-mcp/              # Spec-compliant JSON-RPC 2.0 MCP stdio bridge over localhost IPC
├── plugin/                       # Antigravity plugin manifest, portable mcp_config.json & skill guide
├── website/                      # Bilingual official product site & Google Cloud Run packaging
└── docs/assets/                  # Dark/light SVG hero banners and architecture diagrams
```

---

## MCP Tools & Antigravity Plugin

`skydive-mcp` exposes a spec-compliant JSON-RPC 2.0 stdio MCP server (`MCP 2024-11-05` & `2025-03-26`) that forwards tool calls over authenticated localhost IPC to the running Skye engine (auto-launching the desktop app if needed).

| Tool | Purpose | Key Inputs |
| --- | --- | --- |
| `skydive_get_status` | Inspect live engine state, active brain provider, 1ms hook status, capture protection, UIPI elevation, and pending confirmations. | None |
| `skydive_observe_screen` | Capture monitor geometry, DPI scale, foreground window title, UIPI flag, interactive UIA elements (`som_id` + physical `rect`), and optional SoM JPEG. | `include_image` (bool, default `true`) |
| `skydive_draw_overlay` | Draw click-through, capture-protected `highlight_box`, `arrow`, or numbered `callout` annotations on the 144Hz overlay. | `kind`, `id`, `rect` / `from`+`to` / `anchor`+`title`, `tone`, `duration_ms` |
| `skydive_execute_batch` | Execute 1–8 smooth desktop steps (`move_mouse`, `click`, `drag`, `draw_path`, `scroll`, `type_text`, `hotkey`, `wait`, `annotate`, `launch_app`, `focus_window`, `open_url`, `media_control`) with 1ms stop & local risk gating. | `intent`, `actions[]`, optional `target_window_title`, `risk_hint`, `continue_after` |
| `skydive_clear_overlay` | Remove a specific annotation by ID or clear all active guidance overlays. | Optional `id` |
| `skydive_emergency_stop` | Immediately halt any running desktop automation batch and flash the overlay border. | None |

Portable plugin manifests live in [`plugin/plugin.json`](plugin/plugin.json), [`plugin/mcp_config.json`](plugin/mcp_config.json), and [`plugin/skills/skydive/SKILL.md`](plugin/skills/skydive/SKILL.md).

---

## Build from Source

### Prerequisites

- **Windows 10 / 11 (x64)**
- **[Rust](https://rustup.rs/)** (stable toolchain, `x86_64-pc-windows-msvc`)
- **[Node.js](https://nodejs.org/)** (v20+) and **[pnpm](https://pnpm.io/)**

### 1. Build Frontend

```powershell
cd app
pnpm install
pnpm build
```

### 2. Verify Tests & Lints

```powershell
cargo test --workspace
cargo clippy --workspace --tests -- -D warnings
```

### 3. Build Release Binaries

```powershell
cargo build --release --workspace
```

Release binaries are written to `target/release/`:
- `target/release/antigravity-skydive-app.exe` (desktop engine)
- `target/release/skydive-mcp.exe` (MCP stdio bridge)

### 4. Build the Windows NSIS Installer

```powershell
cargo build --release -p skydive-mcp
cd app
pnpm tauri build --bundles nsis
```

The per-user installer is emitted at `target/release/bundle/nsis/Skye_1.0.0_x64-setup.exe` (bundling `skydive-mcp.exe` and `plugin/` automatically).

---

## License

Released under the [MIT License](LICENSE).

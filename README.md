<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-light.svg">
  <img alt="Skye (凌空) — Voice-Controlled Native Windows AI Companion" src="docs/assets/hero-dark.svg" width="100%">
</picture>

# Skye · 凌空

**Speak once. Your desktop moves with you.**

<sub>Say <code>"sky"</code> and speak naturally — Skye reads your Windows screen to click, type, switch apps, and finish cross-app tasks, with a 1ms physical stop anytime.</sub>

<br>

**English** &nbsp;|&nbsp; [简体中文](README.zh-CN.md)

<p>
  <a href="https://github.com/xiao346/antigravity-skydive/releases/download/v1.0.0/Skye_1.0.0_x64-setup.exe"><strong>Download Windows Installer (4.62 MB)</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="https://skyewoker.skye-website.workers.dev"><strong>Official Website</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="#why-skye-feels-instant"><strong>Why Skye</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="#architecture"><strong>Architecture</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="#build-from-source"><strong>Build from Source</strong></a>
</p>

<sub>Supports Antigravity & DeepSeek &nbsp;&middot;&nbsp; Windows 10 / 11 (x64) &nbsp;&middot;&nbsp; Rust + Tauri v2 + React 19 + WebGL2 &nbsp;&middot;&nbsp; Per-User Zero-UAC Setup &nbsp;&middot;&nbsp; MIT License</sub>

</div>

---

Most desktop AI agents feel slow, mishear spoken app names, wake up randomly, or make you wait until an entire response finishes before moving the mouse. **Skye** (`antigravity-skydive`) is engineered in native Rust + Tauri v2 from the ground up and natively supports both **Antigravity** and **DeepSeek** users — packing offline voice recognition, streaming desktop execution, warm brain sessions, a borderless WebGL2 liquid-silk orb, and 1ms hardware safety into a **4.62 MB** Windows installer.

## Real Skydive-Grade Desktop Control

Skye is not a chat sidebar — it reads live Windows apps and operates your PC like a human sitting beside you:

| Just Say | What Skye Actually Does | Desktop Control Capability |
| --- | --- | --- |
| *"sky, open WeChat and tell the pinned team chat the meeting moved to 3 PM"* | Launches or focuses the app → locates the chat & input → types lossless text and sends → verifies the screen updated | **Autonomous Multi-App Chaining + Visual Self-Check**: verifies visible screen changes after actions and self-adjusts if a click misses or a popup steals focus. |
| *"Open Paint and sketch a smiley face in the center of the canvas"* | Glides the cursor smoothly and draws continuous multi-point strokes right on the canvas | **Human-Smooth Bezier Cursor, Drag & `DrawPath` Drawing**: 1.5 ms high-resolution Windows timing for fluid motion, dragging, scrolling, and freehand canvas drawing. |
| *"Skip to the next track in NetEase Music and close this browser tab"* | Skips redundant screen captures, controls the exact music app, and fires clean shortcuts | **Lossless Unicode Typing, Hotkeys & Targeted Media Control (SMTC)**: immune to Chinese/English IME glitches; targets QQ Music, NetEase, or browsers individually. |
| *"Show me where to turn off this notification so I can click it myself"* | Keeps hands off your mouse and draws highlight boxes, arrows, and numbered callouts on screen | **Act & Hands-Off Guide Modes**: 144Hz click-through, capture-protected guidance layer teaches step by step without stealing focus or polluting screenshots. |
| *"Wait, don't send that — send it to Alex instead"* (or nudge the mouse) | Halts speech or clicks on the spot, clears queued steps, and pivots immediately to your new command | **`<5 ms` Voice Barge-In + `~1 ms` Mouse / Double-`Esc` Takeover**: absolute human override at any instant. |

## Why Skye Feels Instant

| Dimension | What Skye Delivers | How It Works Under the Hood |
| --- | --- | --- |
| **Voice Speed & Accuracy** | **`50–115 ms`** local transcription | Offline **SenseVoice-Small INT8** (ONNX Runtime) runs on-device with zero audio uploads, studio-clean dual-path HPF filtering that ignores keyboard clatter, and WASAPI echo cancellation. |
| **Reliable Far-Field Wake** | **`100+`** phonetic aliases · **3-tier** false-wake guard | Wakes cleanly across the desk on `"sky"` (English, Chinese, Japanese, Korean near-homophones & dragged vowels) while blocking everyday speech (`"skype meeting"`, `"The sky is blue"`, etc.), then holds a **15s** hands-free follow-up window. |
| **Zero-Latency Error Recovery** | **`0 ms`** homophone & screen self-correction | When speech-to-text mishears an app name, contact, or homophone, Skye resolves the true intent straight from live foreground window titles and visible UI controls — no audio upload and zero extra latency. |
| **Acts While Thinking** | **Streaming step-by-step** execution | Verified safe actions stream out and begin executing immediately as they are planned, rather than stalling until the model finishes talking. |
| **Fast, Accurate Grounding** | **Smart screenshot skip** + **UIA & High-DPI SoM** | Skips redundant image captures on pure commands; blends bounded **80 ms Windows UI Automation** trees with DPI-accurate **Set-of-Mark (`[1] [2] [3]`)** annotations on custom UIs. |
| **Silky Motion & Warm Engine** | **`1.5 ms`** Windows timing · **`31 ms`** warm recycling | Scoped Win32 `timeBeginPeriod(1)` turns choppy 15ms timer ticks into fluid Bezier cursor motion; in-process warm `agy acp` session rotation every 8 visual turns eliminates 10-second cold respawn stalls. |
| **Human-First Safety** | **`~1 ms`** physical stop · **Local risk gate** | Nudging the mouse or double-tapping `Esc` halts everything at the Win32 hook layer in ~1ms; financial, destructive, account, and security actions pause behind a mandatory local confirmation card. |
| **Dual Brain Ready** | **Supports Antigravity & DeepSeek** | Zero-API-key auto-connect for Antigravity users, or switch straight to **DeepSeek (`deepseek-flash`)** in Settings with your own key — no Antigravity required. |
| **Featherweight Native Footprint** | **`4.62 MB`** installer · **Low-power iGPU orb** | Pinned to integrated graphics with adaptive frame pacing (`60 / 30 / 18 FPS`) so hybrid-GPU laptops never wake the discrete GPU during idle standby. |

---

## 1-Click Install for Windows (Antigravity & DeepSeek Users)

Skye installs per-user with **no Administrator UAC prompt** and works out of the box for both **Antigravity** and **DeepSeek** users.

1. **Download** — grab [`Skye_1.0.0_x64-setup.exe`](https://github.com/xiao346/antigravity-skydive/releases/download/v1.0.0/Skye_1.0.0_x64-setup.exe) (`4.62 MB`) from [GitHub Releases (`v1.0.0`)](https://github.com/xiao346/antigravity-skydive/releases/latest).
2. **Double-click to install** — bundles `Skye.exe`, `skydive-mcp.exe`, and the Antigravity plugin automatically, and provisions the offline SenseVoice-Small INT8 voice model in the background without blocking startup.
3. **Pick your brain and go**:
   - **Antigravity Users (Zero API Key)**: Auto-discovers your local `agy` CLI across `PATH`, standard Windows directories, and the Windows Registry — ready immediately once signed in.
   - **DeepSeek Users (No Antigravity Required)**: Click the floating orb → open Settings → switch to **`DeepSeek`** → paste your DeepSeek API Key (`sk-...`, using the `deepseek-flash` endpoint with optional custom base URL) for the full local voice wake, streaming step-by-step execution, and 1ms physical stop experience.
4. **Just speak** — say **`"sky"`** hands-free (with automatic 15-second continuous follow-up) or tap/hold **Right `Alt`** (live-rebindable in Settings) to command your PC immediately.

> **More Brains:** Alongside **Antigravity ACP** (`gemini-4-hydrogen-low`) and **DeepSeek**, Skye also supports **Google Gemini Live** and realtime voice providers (**Qwen-Omni-Realtime** / **GLM-Realtime**) in Settings.

### Release Package

| Artifact | Platform | Install Mode | Size | SHA-256 |
| --- | --- | --- | --- | --- |
| [`Skye_1.0.0_x64-setup.exe`](https://github.com/xiao346/antigravity-skydive/releases/download/v1.0.0/Skye_1.0.0_x64-setup.exe) | Windows 10 / 11 (x64) | Per-user NSIS (no UAC) | `4.62 MB` (`4,621,874` bytes) | `3608c7a7cb4d5da4f47e6ca91bc1df9150a8e77ad18d5c3e5f819531a6bdbeb2` |

---

## Core Engineering Highlights

### 1. Sharp Local Voice & Screen-Aware Self-Correction (`crates/skydive-voice`, `crates/skydive-brain`)
- **Offline Bilingual ASR in 50–115 ms**: Runs **SenseVoice-Small INT8** locally via `sherpa-onnx` (`%LOCALAPPDATA%\antigravity-skydive\asr\`) with pure-Rust adaptive VAD, dual-path high-pass filtering (rejects desk bumps and keyboard taps), WASAPI loopback NLMS echo cancellation, and `<5 ms` barge-in TTS interruption.
- **100+ Phonetic Wake Aliases with 3-Tier Anti-False-Wake**: Recognizes far-field `"sky"` across English, Chinese, Japanese, and Korean phonetic slips plus dragged vowels, separated into utterance-anchored, standalone/punctuation-only, and bare-only tiers so normal conversation never causes false wakes.
- **Continuous 15s Follow-Up & Natural Push-to-Talk**: Stays awake for 5–60s (default `15s`) after waking, pauses the countdown while thinking/acting/speaking, and releases click-to-talk cleanly after `1.4s` of natural trailing silence without cutting you off mid-sentence.
- **0 ms Screen-Aware Self-Correction**: Uses live foreground window context and visible UI controls to fix spoken homophones and misheard app/contact names with zero extra audio upload or round-trip overhead.

### 2. Low-Latency Streaming Execution & Dual-Layer Vision (`crates/skydive-brain`, `crates/skydive-vision`, `crates/skydive-input`)
- **Streaming Step-by-Step Execution**: Safe action plans stream incrementally (`IncrementalPlanActionScanner`) and start executing on-screen before the full response completes.
- **Warm Antigravity ACP Engine (`31 ms` Session Rotation)**: Persistent hidden `agy acp` JSON-RPC 2.0 session defaulting to **Gemini Hydrogen Low** (`gemini-4-hydrogen-low`, selected from 108-turn live latency/accuracy benchmarks), with parallel startup prewarm and 31ms in-process session recycling every 8 visual turns.
- **Dual-Layer Screen Grounding**: Combines hybrid-GPU Windows Graphics Capture (WGC, with GDI fallback and pixel-free prompt skipping) with a bounded **80 ms Windows UI Automation (UIA)** tree walker and DPI-accurate **Set-of-Mark (`[1] [2] [3]`)** annotations.
- **Silky Bezier Control & Lossless Unicode Input**: Scoped 1ms Windows high-res timing (`timeBeginPeriod(1)` -> `1.5 ms` step cadence) strictly during pointer motion, multi-point drag/draw paths, targeted SMTC media controls, per-step window focus checks, and lossless Chinese/Unicode clipboard typing.

### 3. Borderless Liquid Orb & 144Hz Capture-Protected Overlay (`app/`)
- **Borderless Living Fluid Orb (`app/src/GlassOrb.tsx`)**: Real-time WebGL2 volumetric shader rendering 3 Snell-refracted (`IOR = 1.52`) liquid-silk aurora layers with an organic breathing silhouette, zero hard circular frame, continuous phase integration, 50Hz voice resonance, and low-power iGPU frame pacing (`60 / 30 / 18 FPS`).
- **144Hz Capture-Protected Guidance Overlay (`app/src/OverlayCanvas.tsx`)**: Full-screen click-through (`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`) Win32 canvas protected by `WDA_EXCLUDEFROMCAPTURE` — draws highlight frames, arrows, step callouts, and AI cursor trails without stealing focus or polluting screenshots.

---

## Safety Architecture

Skye is engineered so the human always holds absolute physical override authority at the OS input layer.

| Safeguard | Mechanism | Runtime Behavior |
| --- | --- | --- |
| **~1 ms Physical Emergency Stop** | Native Win32 `WH_MOUSE_LL` & `WH_KEYBOARD_LL` hooks filtering `LLMHF_INJECTED` & `SKYDIVE_MAGIC_TAG` | Moving the mouse or double-tapping `Esc` halts automation and flushes pending steps in ~1ms with zero self-triggering from AI cursor motion. |
| **Local Risk Confirmation Gate** | Microsecond local classifier (`crates/skydive-input/src/safety.rs`) inspecting intent, window title, and typed text | Intercepts payments/transfers/checkout, permanent deletion/formatting/`rm -rf`/`git push --force`/uninstall, account termination, and password/shutdown/reboot/registry actions behind a local floating approval card. |
| **Foreground Protection Shield** | `<0.5 ms` OS detector (`crates/skydive-input/src/protection.rs`) via `SHQueryUserNotificationState`, `GetGUIThreadInfo`, and UIPI | Yields automatically on fullscreen exclusive D3D games, blocks input inside banking/password (`ES_PASSWORD`) fields, and displays clear UIPI notices for elevated Admin windows. |
| **Per-Step Focus Validation** | Target window verification before every batch action | Aborts an active batch safely if foreground focus shifts unexpectedly mid-sequence. |
| **Capture-Protected Visuals** | Win32 `WDA_EXCLUDEFROMCAPTURE` (`set_content_protected(true)`) | Guidance annotations remain visible to your eyes while invisible to screenshots and self-observation frames. |
| **Authenticated Localhost IPC** | Per-launch random token in `%LOCALAPPDATA%\AntigravitySkydive\ipc.json` bound to `127.0.0.1` | Ensures only local authenticated clients (`skydive-mcp`) can invoke the running desktop engine. |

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
│   ├── skydive-brain/            # Antigravity ACP, DeepSeek, Gemini Live, Domestic Realtime, streaming plan parser
│   ├── skydive-voice/            # Microphone capture, VAD, WASAPI AEC, wake tracker, SenseVoice ONNX & TTS
│   └── skydive-mcp/              # Spec-compliant JSON-RPC 2.0 MCP stdio bridge over localhost IPC
├── plugin/                       # Antigravity plugin manifest, portable mcp_config.json & skill guide
├── website/                      # Bilingual Liquid Glass official site (Cloudflare Workers & Cloud Run)
└── docs/assets/                  # Dark/light SVG hero banners and architecture diagrams
```

---

## MCP Tools & Antigravity Plugin

`skydive-mcp` exposes a spec-compliant JSON-RPC 2.0 stdio MCP server (`MCP 2024-11-05` & `2025-03-26`) over authenticated localhost IPC (auto-launching the desktop engine if needed).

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

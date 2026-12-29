---
name: skydive
description: >-
  Observe the user's Windows 11 desktop screen, draw transparent capture-protected
  visual guidance overlays (highlights, arrows, callouts), and safely execute
  batched mouse/keyboard desktop actions through the Antigravity Skydive MCP bridge.
  Use whenever the user asks to see their screen, point out where to click, teach
  how to use a desktop app, or automate actions in a Windows desktop application.
---

# Antigravity Skydive Desktop Skill

Antigravity Skydive connects Antigravity to the single running Skydive desktop engine over an authenticated localhost IPC bridge (`skydive-mcp`). If the desktop engine is not running yet, calling any tool launches it automatically.

## Available MCP Tools

- `skydive_get_status` — Inspect runtime state (`idle` / `acting` / `guiding` / `stopped`), active brain provider, 1ms Win32 emergency hook status, capture protection, and UIPI foreground elevation.
- `skydive_observe_screen` — Capture monitor dimensions, DPI scale, foreground window title, UIPI elevation flag, interactive UI Automation elements (1-based `som_id` + physical pixel `rect`), and optionally a Set-of-Mark (SoM) annotated JPEG image (`include_image: true`).
- `skydive_draw_overlay` — Render click-through, capture-protected annotations (`highlight_box`, `arrow`, `callout`) on the 144Hz transparent overlay without stealing focus.
- `skydive_execute_batch` — Run 1–8 smooth desktop steps (`move_mouse`, `click`, `scroll`, `type_text`, `hotkey`, `wait`, `annotate`) with Bezier cursor glide, lossless Unicode/Chinese clipboard paste, per-step focus validation, 1ms physical emergency stop, and local high-risk interception.
- `skydive_clear_overlay` — Remove one annotation by `id` or clear the entire overlay.
- `skydive_emergency_stop` — Immediately halt any active desktop automation batch and flash the overlay border.

## Standard Workflow

1. **Observe Before Acting or Guiding**
   - Call `skydive_observe_screen`.
   - Use `include_image: false` when the UI Automation element list alone is sufficient for fast navigation; set `include_image: true` when visual layout or non-UIA controls (canvas/web/custom apps) are involved.
   - Check `foreground_elevated`: if the target window is running as Administrator and Skydive is not elevated, inform the user to click **一键提权重启** under the floating glass orb rather than retrying clicks silently.

2. **Choose Guide vs. Act Autonomously (Never Ask User to Toggle Modes)**
   - **Guiding / Teaching** ("教我怎么点", "这个按钮在哪", "指出这个位置"):
     - Use `skydive_draw_overlay` with `highlight_box`, `arrow`, or numbered `callout` elements referencing the observed physical pixel `rect` coordinates.
     - Set reasonable `duration_ms` (e.g., `8000`–`12000`) or clear stale overlays with `skydive_clear_overlay` before starting the next step.
   - **Acting / Automating** ("帮我打开", "帮我填进去", "帮我改这个设置"):
     - Plan a cohesive 1–8 step `skydive_execute_batch` call with a clear `intent` and `target_window_title` matching the observed foreground window.
     - Prefer clicking element centers (`x + width / 2`, `y + height / 2`) from `elements` and using `type_text` for lossless Chinese/English input.
     - Re-observe with `skydive_observe_screen` after significant UI transitions to confirm the outcome.

3. **Respect Safety & User Control**
   - **Never** attempt to bypass high-risk confirmations (payments, transfers, checkout, deleting files, passwords, system security changes). When `skydive_execute_batch` reports a high-risk stop, explain the blocked action clearly and let the user approve or cancel on the floating card below the orb.
   - If the user moves the mouse or double-taps `Esc` during a batch, execution stops within 1ms—acknowledge the handoff and wait for the user's next instruction.
   - Official Windows installations bundle `skydive-mcp.exe` and `plugin/` automatically (including `${PLUGIN_ROOT}/bin/skydive-mcp.exe`); `skydive-mcp.exe` auto-discovers `Skye.exe` or `antigravity-skydive-app.exe` in sibling, parent, and standard Windows install directories.

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-zh-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-zh-light.svg">
  <img alt="凌空 Skye — Windows 原生 AI 桌面伙伴" src="docs/assets/hero-zh-dark.svg" width="100%">
</picture>

# Skye · 凌空

**看得见屏幕、本地听得懂语音、1 毫秒物理接管护航的 Windows 原生 AI 桌面伙伴。**

[English](README.md) &nbsp;|&nbsp; **简体中文**

<p>
  <a href="https://github.com/xiao346/antigravity-skydive/releases/latest"><strong>下载 Windows 一键安装包 (v1.0.0)</strong></a>
  &nbsp;&middot;&nbsp;
  <!-- 官网部署至 Google Cloud Run 后替换为实际访问地址 -->
  <a href="https://skye.run.app"><strong>官方网站</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="#系统架构"><strong>系统架构</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="#从源码构建"><strong>从源码构建</strong></a>
</p>

<sub>Windows 10 / 11 (x64) &nbsp;&middot;&nbsp; Rust + Tauri v2 + React 19 + WebGL2 &nbsp;&middot;&nbsp; MIT 开源协议</sub>

</div>

---

**凌空（Skye）**（开源仓库 `antigravity-skydive`）是一款基于 Rust 与 Tauri v2 打造的轻量级 Windows 原生 AI 桌面伙伴。它以一颗无边界 WebGL2 流体极光球静驻屏幕顶部，在单一桌面引擎内融合了双层屏幕感知、本地离线 SenseVoice 语音识别、144Hz 防录屏透明视觉引导层、平滑贝塞尔桌面操控以及 1 毫秒物理急停保护。

## Windows Antigravity 用户一键安装

安装包采用当前用户级 NSIS 封装，全程无需管理员权限弹窗（无 UAC），安装后自动对接本地 Windows Antigravity 环境。

1. **下载安装包** — 前往 [GitHub Releases (`v1.0.0`)](https://github.com/xiao346/antigravity-skydive/releases/latest) 直接下载 [`Skye_1.0.0_x64-setup.exe`](https://github.com/xiao346/antigravity-skydive/releases/download/v1.0.0/Skye_1.0.0_x64-setup.exe)（`4.11 MB`）。
2. **双击一键安装** — 无需管理员权限，安装包已内置 `Skye.exe`、`skydive-mcp.exe` 与 Antigravity 插件资源。首次启动时，凌空会通过 `PATH`、常见安装目录与 Windows 注册表自动查找本地 `agy` 命令行，并在后台静默拉取离线语音模型（SenseVoice-Small INT8），不阻塞启动与使用。
3. **开口即用** — 直接喊一声 **`"sky"`** 免提唤醒（唤醒后支持 15 秒连续自然追问），或按住 **右 `Alt`** 键（可在设置中自由改键）随时说话。

> **使用前提：** 默认零密钥模式（**Antigravity ACP**）只需本机已安装并登录 Windows 版 Antigravity。你也可以在设置面板中按需切换 Google Gemini Live 或国内实时语音模型（阿里云百炼 Qwen-Omni-Realtime / 智谱 GLM-Realtime）。

### 发布包信息

| 安装包文件 | 适用系统 | 安装方式 | 文件大小 | SHA-256 校验值 |
| --- | --- | --- | --- | --- |
| [`Skye_1.0.0_x64-setup.exe`](https://github.com/xiao346/antigravity-skydive/releases/download/v1.0.0/Skye_1.0.0_x64-setup.exe) | Windows 10 / 11 (x64) | 当前用户免提权 NSIS 安装 | `4.11 MB`（`4,108,588` 字节） | `7d8259c474682f956d69c11eac424359558cd78040c8c298cb407c4963c67f1e` |

---

## 核心特性

### 无边界流体极光球（`app/src/GlassOrb.tsx`）
实时 WebGL2 体积着色器渲染三层斯涅尔折射（`IOR = 1.52`）流体丝绸极光，具备自然呼吸轮廓、无生硬外框、连续相位积分（切换状态零跳变）、50Hz 实时人声共振律动，以及静置/静音自动降帧省电调度。

### 远场语音唤醒与全本地离线语音（`crates/skydive-voice`）
- **免提 `"sky"` 远场唤醒**：内置中/英/日/韩多语种同音近音容错与三级防误唤醒机制（句首锚定词表、独立/标点词表、纯单呼词表），日常聊天提到相近词汇也不会误触发。
- **反繁琐连续对话窗口**：唤醒后默认保持 `15 秒`（可在 5–60 秒间调节）免重复唤醒连续对话；凌空思考、执行或播报期间自动暂停倒计时，说完 `"好了"` / `"没事了"` / `"退下"` 立即回归待命。
- **热切换按键说话 & 单击说话**：默认 **右 `Alt`** 触发，支持在设置中免重启热改绑为任意键盘按键、组合键或鼠标侧键（`XButton1` / `XButton2`）。
- **离线双语识别与回声消除**：基于 `sherpa-onnx` v2.0.4 CPU 运行时本地运行 **SenseVoice-Small INT8**（自动校验下载至 `%LOCALAPPDATA%\antigravity-skydive\asr\`），结合纯 Rust 自适应 VAD、WASAPI 环回 NLMS 回声消除与 `<5ms` 随时打断的 Windows 原生语音播报。

### 零延迟屏幕上下文自纠错与极速大脑（`crates/skydive-brain`）
- **原生 Antigravity ACP 接入**：通过隐藏窗口（`CREATE_NO_WINDOW`）的常驻 `agy acp` JSON-RPC 2.0 通道运行，默认使用 **Gemini Hydrogen Low（`gemini-4-hydrogen-low`）**，支持快/深双档模型热切换，每累计 8 轮看图对话自动轮换热会话保持轻量。
- **毫秒级本地直通与流式增量执行**：常见桌面快捷指令走本地极速通道（`fast_path.rs`）免等待直出；复杂操作通过 `IncrementalPlanActionScanner` 边生成边执行。
- **同音错词零延迟纠偏**：结合当前屏幕标题与可见控件列表，直接还原语音转写中的同音错别字与中英混读词，不额外增加网络往返。
- **多引擎可插拔架构**：除默认的零密钥 **Antigravity ACP** 外，同时内置 **Google Gemini Live** 与 **国内实时语音大脑**（阿里云百炼 `Qwen-Omni-Realtime`、智谱 `GLM-Realtime`）。

### 双层屏幕感知（`crates/skydive-vision`）
融合混合显卡 Windows Graphics Capture（WGC，含 GDI 自动回退与轻量级静止帧跳过）、硬限定 80ms 超时的 **Windows UI Automation（UIA）** 控件树提取，以及适配多屏与高分屏 DPI 的 **Set-of-Mark（`[1] [2] [3]`）** 视觉坐标标注。

### 144Hz 防录屏透明引导层（`app/src/OverlayCanvas.tsx`）
全屏鼠标穿透（`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`）且开启 `WDA_EXCLUDEFROMCAPTURE` 防捕获保护的 Win32 顶层画布。支持高亮框、指向箭头、分步教学气泡、平滑 AI 光标轨迹与急停边框闪烁，既不抢占当前窗口焦点，也不会污染截图与录屏画面。

### 平滑桌面操控与无损中文输入（`crates/skydive-input`）
支持距离自适应贝塞尔平滑鼠标移动（仅在移动期间通过 RAII 临时启用 1ms `timeBeginPeriod(1)`，闲置零功耗影响）、多点连续拖拽/绘图路径、定向 SMTC 媒体播放控制、每步窗口焦点校验以及基于剪贴板的无损中文与 Unicode 文本输入。

---

## 安全与风控体系

凌空从操作系统底层输入钩子出发，确保用户始终掌握最高物理接管权。

| 安全防线 | 实现机制 | 实际保护效果 |
| --- | --- | --- |
| **1 毫秒物理急停** | 原生 Win32 `WH_MOUSE_LL` / `WH_KEYBOARD_LL` 钩子校验 `LLMHF_INJECTED` 与 `SKYDIVE_MAGIC_TAG` | 只要用户物理晃动鼠标或连按两下 `Esc`，约 1 毫秒内彻底中断自动执行；AI 自身模拟移动零误触发。 |
| **本地高危风控拦截** | 微秒级本地规则引擎（`crates/skydive-input/src/safety.rs`）实时检查意图、窗口标题与输入文本 | 自动拦截支付/转账/下单、永久删除/格式化/`rm -rf`/`git push --force`/卸载、注销账号、修改密码/关机/重启/注册表等操作，并在悬浮卡片等待手动确认；普通发消息与日常导航顺畅放行。 |
| **前台保护自动避让** | `<0.5ms` 前台信号识别（`crates/skydive-input/src/protection.rs`），综合 `SHQueryUserNotificationState`、`GetGUIThreadInfo` 与 UIPI | 进入全屏独占 D3D 游戏时自动避让；遇到银行/密码安全控件（`ES_PASSWORD`）禁止代点；识别管理员提权窗口并给出明确提示。 |
| **单步焦点安全校验** | 执行每个动作前核对前台目标窗口 | 执行过程中如果焦点意外切换，立即安全中止，防止误点其他软件。 |
| **防捕获视觉覆盖** | Win32 `WDA_EXCLUDEFROMCAPTURE`（`set_content_protected(true)`） | 教学高亮与箭头仅用户肉眼可见，不进入系统截图、屏幕共享或 AI 视觉回看帧。 |
| **本地鉴权 IPC** | 每次启动生成随机令牌写入 `%LOCALAPPDATA%\AntigravitySkydive\ipc.json`，仅监听 `127.0.0.1` | 防止未授权网页或外部进程调用本机桌面操控引擎。 |

---

## 系统架构

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/architecture-light.svg">
  <img alt="凌空 Skye 单引擎 Windows 系统架构图" src="docs/assets/architecture-dark.svg" width="100%">
</picture>

### 代码仓库结构

```text
antigravity-skydive/
├── app/                          # Tauri v2 + React 19 + TypeScript 桌面界面
│   ├── src/                      # GlassOrb (WebGL2 流体球)、CapsuleBar、OverlayCanvas、设置面板
│   └── src-tauri/                # 单实例桌面主引擎、Win32 透明层加固、本地鉴权 IPC 服务
├── crates/
│   ├── skydive-protocol/         # 共享 IPC 协议、动作结构、覆盖层指令与配置定义
│   ├── skydive-vision/           # WGC 混合显卡抓屏、80ms UIA 控件树与 Set-of-Mark 标注渲染
│   ├── skydive-input/            # Win32 SendInput、贝塞尔移动、1ms 底层钩子、风控与前台保护
│   ├── skydive-brain/            # Antigravity ACP、Gemini Live、国内实时语音、极速直通与解析器
│   ├── skydive-voice/            # 麦克风采集、VAD、WASAPI 回声消除、唤醒追踪、SenseVoice ONNX 与 TTS
│   └── skydive-mcp/              # 标准 JSON-RPC 2.0 MCP stdio 桥接服务
├── plugin/                       # Antigravity 插件清单、便携 mcp_config.json 与技能说明
├── website/                      # 中英双语产品官网与 Google Cloud Run 容器部署配置
└── docs/assets/                  # 深浅双主题 SVG 品牌头图与系统架构图
```

---

## MCP 工具接口与 Antigravity 插件

`skydive-mcp` 实现了符合规范的 JSON-RPC 2.0 stdio MCP 服务端（兼容 `MCP 2024-11-05` 与 `2025-03-26`），通过本地鉴权 IPC 将工具调用转发至正在运行的桌面主引擎（若未启动则自动拉起）。

| 工具名称 | 核心作用 | 主要参数 |
| --- | --- | --- |
| `skydive_get_status` | 查询桌面引擎实时状态、当前大脑引擎、1ms 急停钩子、防捕获状态、UIPI 提权状态与待确认操作。 | 无 |
| `skydive_observe_screen` | 获取屏幕分辨率、DPI 缩放、前台窗口标题、UIPI 状态、带 `som_id` 坐标的交互式 UIA 控件列表，以及可选的 SoM 标注截图。 | `include_image`（布尔值，默认 `true`） |
| `skydive_draw_overlay` | 在 144Hz 透明引导层绘制不抢焦点、防录屏的 `highlight_box`（高亮框）、`arrow`（箭头）或带步骤号的 `callout`（说明气泡）。 | `kind`、`id`、`rect` / `from`+`to` / `anchor`+`title`、`tone`、`duration_ms` |
| `skydive_execute_batch` | 批量执行 1–8 步平滑桌面操作（`move_mouse`、`click`、`drag`、`draw_path`、`scroll`、`type_text`、`hotkey`、`wait`、`annotate`、`launch_app`、`focus_window`、`open_url`、`media_control`），全程受 1ms 急停与本地风控守护。 | `intent`、`actions[]`，可选 `target_window_title`、`risk_hint`、`continue_after` |
| `skydive_clear_overlay` | 按 `id` 清除指定标注，或省略参数一键清空全部引导图层。 | 可选 `id` |
| `skydive_emergency_stop` | 立即终止正在运行的自动操作批次，并触发屏幕边缘急停闪烁反馈。 | 无 |

便携插件清单与配置位于 [`plugin/plugin.json`](plugin/plugin.json)、[`plugin/mcp_config.json`](plugin/mcp_config.json) 与 [`plugin/skills/skydive/SKILL.md`](plugin/skills/skydive/SKILL.md)。

---

## 从源码构建

### 环境要求

- **Windows 10 / 11 (x64)**
- **[Rust](https://rustup.rs/)**（stable 工具链，`x86_64-pc-windows-msvc`）
- **[Node.js](https://nodejs.org/)**（v20+）与 **[pnpm](https://pnpm.io/)**

### 1. 构建前端界面

```powershell
cd app
pnpm install
pnpm build
```

### 2. 运行测试与静态检查

```powershell
cargo test --workspace
cargo clippy --workspace --tests -- -D warnings
```

### 3. 编译 Release 可执行文件

```powershell
cargo build --release --workspace
```

产物输出在 `target/release/`：
- `target/release/antigravity-skydive-app.exe`（桌面主程序）
- `target/release/skydive-mcp.exe`（MCP stdio 桥接程序）

### 4. 构建 Windows NSIS 一键安装包

```powershell
cargo build --release -p skydive-mcp
cd app
pnpm tauri build --bundles nsis
```

生成的当前用户级安装包位于 `target/release/bundle/nsis/Skye_1.0.0_x64-setup.exe`（自动打包 `skydive-mcp.exe` 与 `plugin/` 资源）。

---

## 开源协议

本项目基于 [MIT License](LICENSE) 开源。

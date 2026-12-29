<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-zh-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-zh-light.svg">
  <img alt="Skye · 凌空 — 语音直控 Windows 的原生 AI 桌面伙伴" src="docs/assets/hero-zh-dark.svg" width="100%">
</picture>

# Skye · 凌空

**开口即达，桌面随心而动。**

<sub>喊一声 <code>"sky"</code> 开口说话，Skye 就能看懂 Windows 屏幕，替你点击、输入、切换软件并完成跨应用操作，动鼠即可 1 毫秒随时叫停。</sub>

<br>

[English](README.md) &nbsp;|&nbsp; **简体中文**

<p>
  <a href="https://github.com/xiao346/antigravity-skydive/releases/download/v1.0.0/Skye_1.0.0_x64-setup.exe"><strong>下载 Windows 一键安装包 (4.62 MB)</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="https://skyewoker.skye-website.workers.dev"><strong>官方网站</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="#为什么-skye-用起来又快又稳"><strong>核心优势</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="#系统架构"><strong>系统架构</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="#从源码构建"><strong>从源码构建</strong></a>
</p>

<sub>支持 Antigravity & DeepSeek &nbsp;&middot;&nbsp; Windows 10 / 11 (x64) &nbsp;&middot;&nbsp; Rust + Tauri v2 + React 19 + WebGL2 &nbsp;&middot;&nbsp; 免管理员一键安装 &nbsp;&middot;&nbsp; MIT 开源协议</sub>

</div>

---

大多数桌面 AI 助手反应迟钝、语音经常听歪软件名、聊天动不动误唤醒，或者非要等大模型整段说完才开始动鼠标。**Skye**（仓库 `antigravity-skydive`）基于原生 Rust 与 Tauri v2 从底层打磨每一段链路，同时原生支持 **Antigravity** 与 **DeepSeek** 用户：把离线毫秒级语音识别、流式边想边执行、热会话引擎、无框流体光球和 1 毫秒硬件级急停，全部装进一个仅 **4.62 MB** 的 Windows 一键安装包里。

## 一句话，像真人一样替你操控电脑

Skye 不是只能聊天问答的侧边栏，而是真正贴近 **Skydive** 体验的桌面级操控引擎——看懂实时屏幕，直接帮你把整件事办完：

| 你只要这样说 | Skye 实际帮你怎么干 | 背后的真操控能力 |
| --- | --- | --- |
| *“sky，打开微信给置顶工作群发消息，说三点开会”* | 自动拉起窗口 → 识屏定位联系人与输入框 → 无损键入中文并发送 → 自动确认画面生效 | **跨应用多步自动连贯执行 + 视觉自检重试**：点偏或被弹窗挡住会自动微调重试，不用你一步步催。 |
| *“打开画图，在画布中间帮我画一个笑脸”* | 顺滑移动光标落笔，沿着平滑路径连续绘出图形 | **拟人贝塞尔控鼠 + 平滑拖拽 + 多点连续画图（`DrawPath`）**：1.5 ms 高精度轨迹，告别僵硬瞬移。 |
| *“把网易云切成下一首，再关掉浏览器当前标签”* | 跳过冗余截屏，直接定向切歌并精准发送快捷键关闭当前标签 | **无损中文输入 + 组合快捷键 + 指定软件媒体控制（SMTC）**：不怕输入法乱码，精准控播 QQ 音乐 / 网易云 / 浏览器。 |
| *“教我怎么关掉这个通知，圈出来我自己点”* | 全程不动你的鼠标，在屏幕上直接画出高亮框、箭头和步骤气泡指给你看 | **代劳（Act）与教学（Guide）双形态**：144Hz 防截屏透明引导层手把手演示，不抢焦点也不污染识图。 |
| *“等等，别发这个，改发给李明”*（或轻轻晃一下鼠标） | 正在说话或操作时立刻收手、清空动作队列，马上按你的新指令执行 | **`<5 ms` 随时插嘴打断 + 约 `1 ms` 动鼠 / 双击 `Esc` 抢回控制权**：像真人坐在旁边配合你一样自然可控。 |

## 为什么 Skye 用起来又快又稳

| 核心维度 | 实测体验优势 | 底层关键机制 |
| --- | --- | --- |
| **极速本地语音转写** | **`50–115 ms`** 离线转文字 | 本地运行 **SenseVoice-Small INT8**（ONNX Runtime），全程不上传原始录音；双路高通滤波滤掉敲键盘与环境杂音，配合 WASAPI 回声消除。 |
| **远场唤醒 · 绝不乱醒** | **`100+`** 谐音容错 · **三级**防误触 | 远距离喊 `"sky"` 支持中/英/日/韩相近读音与拖长音轻松唤醒，同时严格屏蔽“开始、思考、skype 会议、The sky is blue”等日常聊天误触；唤醒后自动保活 **15 秒**连续追问。 |
| **零延迟同音字纠偏** | **`0 ms`** 屏幕语境自动纠错 | 口语把“置顶”听成“自顶”或软件/联系人听歪时，大脑直接结合当前屏幕标题与可见控件秒级脑补纠偏，不传录音、不增加任何等待延迟。 |
| **边想边做，不等整句** | **流式逐动作**即刻执行 | 大脑刚规划出第一步安全操作就立刻开动鼠标与键盘，告别“苦等整段文字吐完才点第一下”的笨重感。 |
| **快且准的屏幕定位** | **智能免截图** + **UIA / SoM 双层感知** | 纯指令智能跳过冗余抓屏；复杂界面融合 **80 ms 有界 Windows UIA 控件树**与高 DPI **Set-of-Mark（`[1] [2] [3]`）** 视觉坐标，落点清晰不漂移。 |
| **顺滑调度 · 热会话接力** | **`1.5 ms`** 定时精度 · **`31 ms`** 热会话复用 | 控鼠期间按需启用 Windows 1ms 高精度计时，贝塞尔轨迹如丝般顺滑；每 8 轮看图自动进程内 31ms 无感刷新热会话，彻底告别 10 秒冷重启卡顿。 |
| **人类绝对优先风控** | **约 `1 ms`** 物理急停 · **本地高危强拦截** | 轻轻一动鼠标或双击 `Esc`，底层 Win32 钩子毫秒级清零动作队列；转账、删文件、改密码与系统安全操作强制本机弹窗把关。 |
| **双大脑开箱即用** | **支持 Antigravity & DeepSeek** | Antigravity 用户零密钥自动直连；未安装反重力的用户也可在设置中一键切到 **DeepSeek（`deepseek-flash`）** 填密钥即用，畅享同款语音与控电脑体验。 |
| **轻如无物的原生底座** | **`4.62 MB`** 单文件安装 · **核显低功耗** | Rust 原生引擎零臃肿；双显卡笔记本锁定核显渲染无框光球，待机自适应降帧（`60 / 30 / 18 FPS`），绝不吵醒独显耗电。 |

---

## Windows 一键安装（Antigravity & DeepSeek 用户均可用）

安装包采用当前用户级 NSIS 封装，全程**无需管理员权限弹窗（无 UAC）**，装好即同时支持 **Antigravity 零密钥直连** 与 **DeepSeek 独立直连**。

1. **下载安装包** — 直接获取 [`Skye_1.0.0_x64-setup.exe`](https://github.com/xiao346/antigravity-skydive/releases/download/v1.0.0/Skye_1.0.0_x64-setup.exe)（`4.62 MB`），或前往 [GitHub Releases (`v1.0.0`)](https://github.com/xiao346/antigravity-skydive/releases/latest)。
2. **双击一键安装** — 内置 `Skye.exe`、`skydive-mcp.exe` 与 Antigravity 插件清单。后台静默下载离线 SenseVoice-Small INT8 语音模型，不阻塞正常启动。
3. **选择你的大脑直接开口**：
   - **Antigravity 用户（零密钥默认）**：首次启动自动通过 `PATH`、常见安装目录与注册表识别本地 `agy` 命令行，登录后即可直接用。
   - **DeepSeek 用户（无需安装 Antigravity）**：点击桌面光球 → 打开设置 → 切换到 **`DeepSeek`** → 填入你的 DeepSeek API Key（`sk-...`，直连 `deepseek-flash` 接口，支持自定义接口地址）即可畅享完整本地语音唤醒、流式边想边执行与 1 毫秒物理急停！
4. **开口直接操控** — 远场喊一声 **`"sky"`** 免提唤醒（自动进入 15 秒连续追问窗口），或单击/按住 **右 `Alt`**（支持设置内热改键）随时下达指令。

> **更多大脑支持：** 除 **Antigravity ACP**（`gemini-4-hydrogen-low`）与 **DeepSeek** 外，还支持在设置中自由切换 **Google Gemini Live** 或国内实时语音模型（**Qwen-Omni-Realtime** / **GLM-Realtime**）。

### 发布包信息

| 安装包文件 | 适用系统 | 安装方式 | 文件大小 | SHA-256 校验值 |
| --- | --- | --- | --- | --- |
| [`Skye_1.0.0_x64-setup.exe`](https://github.com/xiao346/antigravity-skydive/releases/download/v1.0.0/Skye_1.0.0_x64-setup.exe) | Windows 10 / 11 (x64) | 当前用户免提权 NSIS 安装 | `4.62 MB`（`4,621,874` 字节） | `3608c7a7cb4d5da4f47e6ca91bc1df9150a8e77ad18d5c3e5f819531a6bdbeb2` |

---

## 核心工程亮点

### 1. 高准确本地语音与零延迟屏幕纠偏（`crates/skydive-voice`, `crates/skydive-brain`）
- **50–115 ms 本地离线双语识别**：基于 `sherpa-onnx` 本地运行 **SenseVoice-Small INT8**（自动缓存至 `%LOCALAPPDATA%\antigravity-skydive\asr\`），结合纯 Rust 自适应 VAD、双路高通滤噪（有效过滤敲键盘与桌面震动）、WASAPI 环回 NLMS 回声消除，以及 `<5 ms` 随时打断的本地语音播报。
- **100+ 谐音唤醒 + 三级防误触**：覆盖英/中/日/韩相近读音与远场拖长音，并按句首锚定、独立/标点词、纯单呼词三档分级过滤，远距离喊醒灵敏、日常聊天绝不误触发。
- **15 秒免唤醒连续对话 & 自然收音停顿**：唤醒后默认保持 `15 秒`（5–60 秒可调）免重复呼唤连续追问，思考、执行或播报期间自动暂停倒计时；单击说话保留 `1.4 秒`自然停顿判定，不抢话也不截断句子。
- **0 ms 同音字与专有名词屏幕纠偏**：直接依托前台窗口标题与可见 UI 控件列表在模型理解阶段自动修正同音错字（如“自顶 → 置顶”及各类软件/人名），无需上传音频、零额外延迟。

### 2. 低延迟流式执行与双层屏幕感知（`crates/skydive-brain`, `crates/skydive-vision`, `crates/skydive-input`）
- **流式逐动作，边想边执行**：通过 `IncrementalPlanActionScanner` 在模型流式输出阶段即刻校验并执行安全动作，显著缩短“说完到看见电脑动起来”的真实体感耗时。
- **31 ms 热会话复用引擎**：通过隐藏窗口常驻的 `agy acp` JSON-RPC 2.0 通道运行，默认搭载经 108 轮实测延迟与准确率胜出的 **Gemini Hydrogen Low（`gemini-4-hydrogen-low`）**，启动并行预热、每 8 轮看图对话自动 31ms 进程内热换新会话，彻底告别越用越慢与冷重启卡顿。
- **双层精准屏幕感知**：融合混合显卡 Windows Graphics Capture（WGC，支持 GDI 自动回退与纯指令智能免截图）、硬限定 80ms 的 **Windows UI Automation（UIA）** 渐进控件树扫描，以及适配多屏/高分屏的 **Set-of-Mark（`[1] [2] [3]`）** 视觉坐标标注。
- **1.5 ms 精准控鼠与无损中文输入**：仅在指针移动期间通过 RAII 临时启用 `timeBeginPeriod(1)`（消除 Windows 默认 15ms 定时器抖动），配合距离自适应贝塞尔轨迹、多点连续拖拽/绘图、SMTC 媒体控制、单步窗口焦点校验与无损中文/Unicode 剪贴板输入。

### 3. 无框灵动流体光球与 144Hz 防录屏透明引导（`app/`）
- **无框流体极光球（`app/src/GlassOrb.tsx`）**：实时 WebGL2 体积着色器渲染三层斯涅尔折射（`IOR = 1.52`）流体丝绸极光，彻底去除外周硬框、呈现自然呼吸轮廓，支持连续相位积分（状态切换零跳变）、50Hz 人声共振与低功耗核显帧率调度（`60 / 30 / 18 FPS`）。
- **144Hz 防录屏透明引导层（`app/src/OverlayCanvas.tsx`）**：全屏鼠标穿透（`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`）且启用 `WDA_EXCLUDEFROMCAPTURE` 防捕获保护的 Win32 顶层画布，绘制高亮框、指引箭头、步骤气泡与平滑光轨，既不抢占焦点，也不会污染后续识图截图。

---

## 安全与风控体系

Skye 从操作系统底层输入钩子出发，确保用户始终掌握最高物理接管权。

| 安全防线 | 实现机制 | 实际保护效果 |
| --- | --- | --- |
| **约 1 毫秒物理急停** | 原生 Win32 `WH_MOUSE_LL` / `WH_KEYBOARD_LL` 钩子校验 `LLMHF_INJECTED` 与 `SKYDIVE_MAGIC_TAG` | 只要用户物理晃动鼠标或连按两下 `Esc`，约 1 毫秒内彻底中断自动执行并清空队列；AI 自身模拟移动零误触发。 |
| **本地高危风控强拦截** | 微秒级本地规则引擎（`crates/skydive-input/src/safety.rs`）实时检查意图、窗口标题与输入文本 | 自动拦截支付/转账/下单、永久删除/格式化/`rm -rf`/`git push --force`/卸载、注销账号、修改密码/关机/重启/注册表等操作，在悬浮卡片等待手动放行；日常导航与发消息顺畅不打扰。 |
| **前台保护自动避让** | `<0.5 ms` 前台信号识别（`crates/skydive-input/src/protection.rs`），综合 `SHQueryUserNotificationState`、`GetGUIThreadInfo` 与 UIPI | 进入全屏独占 D3D 游戏时自动避让；遇到银行/密码安全控件（`ES_PASSWORD`）禁止代点；识别管理员提权窗口并给出温和清晰的提示。 |
| **单步焦点安全校验** | 执行每个动作前核对前台目标窗口 | 执行过程中如果窗口焦点意外切换，立即安全中止，防止误点到其他软件。 |
| **防捕获视觉覆盖** | Win32 `WDA_EXCLUDEFROMCAPTURE`（`set_content_protected(true)`） | 高亮框与引导箭头仅用户肉眼可见，不进入系统截图、屏幕共享或 AI 回看帧。 |
| **本地鉴权 IPC** | 每次启动生成随机令牌写入 `%LOCALAPPDATA%\AntigravitySkydive\ipc.json`，仅监听 `127.0.0.1` | 防止未授权网页或外部进程调用本机桌面操控引擎。 |

---

## 系统架构

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/architecture-light.svg">
  <img alt="Skye 单引擎 Windows 系统架构图" src="docs/assets/architecture-dark.svg" width="100%">
</picture>

### 代码仓库结构

```text
antigravity-skydive/
├── app/                          # Tauri v2 + React 19 + TypeScript 桌面界面
│   ├── src/                      # GlassOrb (WebGL2 无框光球)、CapsuleBar、OverlayCanvas、设置面板
│   └── src-tauri/                # 单实例桌面主引擎、Win32 透明层加固、本地鉴权 IPC 服务
├── crates/
│   ├── skydive-protocol/         # 共享 IPC 协议、动作结构、覆盖层指令与配置定义
│   ├── skydive-vision/           # WGC 混合显卡抓屏、80ms UIA 控件树与 Set-of-Mark 标注渲染
│   ├── skydive-input/            # Win32 SendInput、贝塞尔移动、1ms 底层钩子、风控与前台保护
│   ├── skydive-brain/            # Antigravity ACP、DeepSeek、Gemini Live、国内实时语音、流式规划解析器
│   ├── skydive-voice/            # 麦克风采集、VAD、WASAPI 回声消除、唤醒追踪、SenseVoice ONNX 与 TTS
│   └── skydive-mcp/              # 标准 JSON-RPC 2.0 MCP stdio 桥接服务
├── plugin/                       # Antigravity 插件清单、便携 mcp_config.json 与技能说明
├── website/                      # 中英双语液态玻璃产品官网（Cloudflare Workers / Cloud Run）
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

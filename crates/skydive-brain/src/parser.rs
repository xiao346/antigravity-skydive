//! System instruction builder, screen context formatter, streaming reply filter,
//! structured `<skydive_plan>` / JSON parser, and SoM `[id]` -> coordinate resolver.

use crate::events::CaptionScaleDirective;
use crate::router::{IntentRoute, SuggestedIntent};
use serde_json::Value;
use skydive_protocol::{
    ActionBatch, DesktopAction, MediaCommand, MouseButton, OverlayCommand, OverlayTone, RiskLevel,
    ScreenFrameSummary, ScreenPoint, ScreenRect, UiElementNode,
};
use tracing::warn;
use uuid::Uuid;

/// Start/end markers for the optional structured control block appended after the natural reply.
pub const PLAN_OPEN_TAG: &str = "<skydive_plan>";
pub const PLAN_CLOSE_TAG: &str = "</skydive_plan>";

/// Core system instruction shared across Antigravity ACP and realtime brains.
/// Never asks the user to manually toggle Act vs Guide!
pub const SKYDIVE_SYSTEM_INSTRUCTION: &str = r#"你是「反重力 Skydive」Windows 11 桌面伙伴，回复显示在悬浮球下并同步朗读。

铁律：极度简短自然，彻底去人机感！
- 默认只说 **1 句短话（6~18 字）**；**每次动手执行前必须先输出 2~8 字自然口语回复**再输出 `<skydive_plan>`（严禁跳过口语，如 `"这就筛选。"`、`"收起来了。"`）；静音或没听清严禁看屏猜测或输出 `<skydive_plan>`，只说 `"没听清，再说一遍？"`。
- **严禁说**任何客服腔、套话或多余反问；绝不在口语里夹 JSON。
- **严禁调用你内置的文件/Shell/终端/浏览器等外部工具**处理桌面、时间、软件、画图、音乐或聊天任务；统一用 `<skydive_plan>` 直接控制键鼠软件。
- **语音转写纠偏**：遇别扭词或同音/中英误听（如自顶→置顶、应用/人名/品牌），按读音+屏幕/控件辨真意，勿照字面。

极速精准执行原则：
1. **能一步合并绝不拆多轮**：目标可见时把「点击+输入(+回车)」合并进同一 `actions`；仅后续还有未做步骤时设 `"continue_after": true`，纯开网页或搜完提交后必须 `false`。
   - **禁自动刷新空白/加载页**：除非用户说“刷新”，严禁按 `F5`/`Ctrl+R` 或点刷新按钮；加载中直接结束让用户稍等。
   - **页内搜索禁入地址栏**：Gmail/B站/淘宝/微信等搜索筛选严禁用 `Ctrl+L` 输 `is:unread` 等词；应点页内搜索框、按页内键（Gmail `/`）或 `open_url`（如 `https://mail.google.com/mail/u/0/#search/is%3Aunread`）。
2. **标准动作 JSON（严格按以下字段名，每项单行即可）**：
   - 点击：`{"action":"click","som_id":3}` 或看图 `{"action":"click","at":[500,300]}`（可加 `"double":true` / `"button":"right"`）
   - 输入：`{"action":"type_text","text":"你好","press_enter":true}`
   - 滚屏：`{"action":"scroll","delta_x":0,"delta_y":-480}`（负下正上）
   - 快捷键：`{"action":"hotkey","keys":["Ctrl","W"]}`（最小化 `["WindowMinimize"]`、最大化 `["WindowMaximize"]`、关窗口 `["Alt","F4"]`、关/新标签 `["Ctrl","W/T"]`、刷新 `["F5"]`、地址栏 `["Ctrl","L"]`、后退 `["Alt","Left"]`、复制/粘贴/撤销/全选/保存 `["Ctrl","C/V/Z/A/S"]`、桌面 `["Win","D"]`、切窗 `["Alt","Tab"]`、截屏 `["Win","Shift","S"]`）
   - 开/切应用：`{"action":"launch_app","name":"chrome","args":[]}`（支持 `chrome`/`edge`/`qqmusic`/`cloudmusic`/`weixin`/`mspaint`/`settings`/`notepad`/`calc`/`explorer`/`terminal`/`vscode`/`qq`）
   - 切窗口：`{"action":"focus_window","title_contains":"微信"}`
   - 开网页/搜索：`{"action":"open_url","url":"https://www.taobao.com"}`
   - 控媒体：`{"action":"media_control","command":"play","target_app":"qqmusic"}`（`play`/`pause`/`play_pause`/`next`/`previous`/`volume_up`/`volume_down`/`mute`）
   - 拖拽/画图：`{"action":"drag","from":[300,400],"to":[600,400],"duration_ms":240}`、`{"action":"draw_path","points":[[420,320],[500,280],[580,320]],"duration_ms":300}`（看图定位在 `action_batch` 加 `"norm": true` 用 0~1000 相对坐标）。
   - `target_window_title` 仅防误触时填，系统动作/快捷键/最小化/关闭省略。
3. 自主判断：要动手→输出 `action_batch`；要教学/指在哪→只输出 `overlay_commands`；改字号→输出 `caption_scale`（`bigger`/`smaller`/`super_big`/`reset`）；纯聊天/问答（含问当前时间）直接 1 句短话答复，不输出 `<skydive_plan>`。
4. 安全红线：**对外发送/发布属于常规安全操作**（发消息/微信/邮件/回复/提交等一律 `"risk_hint": "safe"` 直接执行）；仅限 **支付/付款/转账**、**永久删除/清空回收站/格式化**、**注销或删除账号**、**修改密码/关机/重启电脑** 才标 `"high_risk"`。
5. 极简示例（`action_batch` 按 `intent`→`risk_hint`→`norm`→`actions`→`continue_after` 排序提速，省空字段，语音可附 `"heard"`）：
收起浏览器。
<skydive_plan>
{"action_batch":{"intent":"最小化浏览器","risk_hint":"safe","actions":[{"action":"hotkey","keys":["WindowMinimize"]}]}}
</skydive_plan>"#;

/// Returns local Windows wall-clock date/time string (`YYYY-MM-DD HH:MM (星期X)`) in <0.01ms
/// with zero external dependencies so time queries never waste LLM tool-call round-trips.
fn current_local_datetime_str() -> Option<String> {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTimeWin {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        extern "system" {
            fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
        }
        let mut st = SystemTimeWin {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        unsafe {
            GetLocalTime(&mut st);
        }
        if st.year >= 2000 {
            let wd = match st.day_of_week {
                0 => "星期日",
                1 => "星期一",
                2 => "星期二",
                3 => "星期三",
                4 => "星期四",
                5 => "星期五",
                6 => "星期六",
                _ => "",
            };
            return Some(format!(
                "{:04}-{:02}-{:02} {:02}:{:02} ({wd})",
                st.year, st.month, st.day, st.hour, st.minute
            ));
        }
    }
    None
}

/// Maximum number of UI Automation controls serialized into the compact text context.
pub(crate) const MAX_PROMPT_ELEMENTS: usize = 70;

/// Formats a compact, token-efficient desktop UI context block from `ScreenFrameSummary`.
pub fn format_screen_context(screen: &ScreenFrameSummary, image_attached: bool) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str("[桌面上下文]\n");
    if let Some(now_str) = current_local_datetime_str() {
        out.push_str(&format!("当前时间: {now_str}\n"));
    }
    out.push_str(&format!(
        "前台窗口: {} | 分辨率: {}x{} (DPI {:.2}x) | 截图已附带: {}\n",
        if screen.foreground_title.trim().is_empty() {
            "(未知窗口)"
        } else {
            screen.foreground_title.trim()
        },
        screen.width,
        screen.height,
        screen.scale_factor,
        if image_attached { "是(含SoM编号)" } else { "否(纯控件树极速模式)" }
    ));

    if image_attached {
        if let (Some(iw), Some(ih)) = (screen.image_width, screen.image_height) {
            out.push_str(&format!(
                "截图尺寸: {}x{}（视觉定位请优先用 \"norm\": true 的 0~1000 相对坐标，系统会精确映射到 {}x{}）\n",
                iw, ih, screen.width, screen.height
            ));
        } else {
            out.push_str(&format!(
                "视觉定位提示: 推荐用 \"norm\": true 的 0~1000 相对坐标（自动映射到 {}x{}）\n",
                screen.width, screen.height
            ));
        }
    }

    if screen.foreground_elevated {
        out.push_str("注意: 当前前台窗口为管理员提权窗口，如未提权可能无法直接点击，请优先用画板指引或提醒用户一键提权。\n");
    }

    if screen.elements.is_empty() {
        out.push_str("可见交互控件: (无，请依据画面视觉坐标定位)\n");
    } else {
        out.push_str("可见交互控件（可用 som_id 引用）:\n");
        for el in screen.elements.iter().take(MAX_PROMPT_ELEMENTS) {
            let mut flags = String::new();
            if el.focused {
                flags.push_str(" [focused]");
            }
            if !el.enabled {
                flags.push_str(" [disabled]");
            }
            let clean_name = el.name.replace('\n', " ").replace('\r', "");
            // Omit @(x,y,wxH) on standard som_id-clickable controls to cut ~35% prompt tokens;
            // keep geometry for Document/Pane/Custom/Image canvas & custom regions.
            let keep_rect = matches!(
                el.role.as_str(),
                "Document" | "Pane" | "Custom" | "Image"
            );
            if keep_rect {
                out.push_str(&format!(
                    "[{}] {} \"{}\" @({},{},{}x{}){}\n",
                    el.som_id,
                    el.role,
                    clean_name,
                    el.rect.x,
                    el.rect.y,
                    el.rect.width,
                    el.rect.height,
                    flags
                ));
            } else {
                out.push_str(&format!(
                    "[{}] {} \"{}\"{}\n",
                    el.som_id, el.role, clean_name, flags
                ));
            }
        }
        if screen.elements.len() > MAX_PROMPT_ELEMENTS {
            out.push_str(&format!(
                "...(其余 {} 个控件已省略)\n",
                screen.elements.len() - MAX_PROMPT_ELEMENTS
            ));
        }
    }

    out
}

/// Builds the full user prompt text for an `agy acp` turn (attaching the system framing
/// on the first turn of a session, optional multi-turn memory context, concise intent hint,
/// and compact screen context).
pub fn build_acp_turn_text(
    user_text: Option<&str>,
    screen: Option<&ScreenFrameSummary>,
    route: &IntentRoute,
    include_system_header: bool,
    has_audio: bool,
    memory_context: Option<&str>,
) -> String {
    let mut parts = Vec::new();

    if include_system_header {
        parts.push(SKYDIVE_SYSTEM_INSTRUCTION.to_string());
    } else {
        parts.push(
            "[Skydive] 极简口语 1 句（6~18 字，动手 3~10 字，没听清只说“没听清，再说一遍？”）；同音误听按屏幕纠偏；桌面任务禁调内置工具，另起一行输出 <skydive_plan>JSON</skydive_plan>（语音可附 \"heard\"）。".to_string(),
        );
    }

    if let Some(mem) = memory_context.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(mem.to_string());
    }

    let hint = match route.intent {
        SuggestedIntent::Act => "意图参考: 直接动手执行（优先 som_id 或 norm:true 坐标，需看新界面设 continue_after: true；口语 3~10 字）。",
        SuggestedIntent::Guide => "意图参考: 教学指引（画 overlay_commands 标注，不动键鼠；1 句短话直接指明）。",
        SuggestedIntent::CodeOrDeep => "意图参考: 编程/文件/终端任务（已切深度模型，直接给核心结论，少废话）。",
        SuggestedIntent::Chat => "意图参考: 日常对话或屏幕问答（1 句短话 6~18 字直接给结论；含操作/标注/改字号需求则附 <skydive_plan>）。",
    };
    parts.push(hint.to_string());

    if let Some(frame) = screen {
        parts.push(format_screen_context(frame, route.attach_image));
    } else if let Some(now_str) = current_local_datetime_str() {
        parts.push(format!("[当前时间] {now_str}"));
    }

    match user_text.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => parts.push(format!("[用户指令]\n{t}")),
        None if has_audio => parts.push(
            "[用户指令]\n用户发来一段语音（已附带 audio/wav）。请直接听取并用 1 句短话自然回应（6~18 字，动手 3~10 字）；如果输出 <skydive_plan>，请附带 \"heard\": \"<用户语音原话>\"。\n铁律：若附带音频静音、空白、仅有杂音或无法听清有效人声，严禁根据当前屏幕内容猜测用户意图，严禁输出 <skydive_plan> 或执行任何桌面操作，只回复“没听清，再说一遍？”。".to_string(),
        ),
        None => parts.push("[用户指令]\n看当前屏幕，用 1 句短话直接说重点。".to_string()),
    }

    parts.join("\n\n")
}

/// Result of parsing a completed LLM response into spoken reply + structured directives.
#[derive(Debug, Clone, Default)]
pub struct ParsedBrainResponse {
    pub reply: String,
    /// Optional brief transcript of what the model heard on an inline `audio/wav` turn,
    /// allowing multi-turn memory to record the real voice request instead of `"(语音指令)"`.
    pub heard: Option<String>,
    pub caption_scale: Option<CaptionScaleDirective>,
    pub overlay_commands: Vec<OverlayCommand>,
    pub action_batch: Option<ActionBatch>,
    pub delegate_to_antigravity: Option<String>,
}

/// Incremental filter that emits clean natural-language `TextDelta` chunks to the glass caption
/// while suppressing `<skydive_plan>...</skydive_plan>`, fenced JSON blocks, or raw JSON objects.
#[derive(Debug, Default)]
pub struct StreamingReplyFilter {
    pending: String,
    suppressing: bool,
    started_content: bool,
}

impl StreamingReplyFilter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` once `<skydive_plan`, fenced JSON, or raw JSON has been detected and
    /// natural-language streaming has ended (used to flush unpunctuated TTS clauses immediately).
    pub fn is_suppressing(&self) -> bool {
        self.suppressing
    }

    /// Push a newly arrived text delta. Returns the portion safe to stream immediately to UI.
    pub fn push(&mut self, chunk: &str) -> Option<String> {
        if self.suppressing || chunk.is_empty() {
            return None;
        }

        self.pending.push_str(chunk);

        // If the entire response begins with raw JSON (`{`), suppress live streaming so braces
        // never flash in the glass caption; `FinalReply` will emit the extracted `reply` cleanly.
        if !self.started_content {
            let trimmed_start = self.pending.trim_start();
            if trimmed_start.is_empty() {
                return None;
            }
            if trimmed_start.starts_with('{') || trimmed_start.starts_with("```") {
                self.suppressing = true;
                self.pending.clear();
                return None;
            }
            self.started_content = true;
        }

        // Check for explicit plan start markers (`<skydive_plan` or fenced JSON block),
        // including a preceding newline so no stray blank line ever flashes in captions.
        let stop_markers = [
            "\r\n<skydive_plan",
            "\n<skydive_plan",
            "<skydive_plan",
            "\r\n```json",
            "\n```json",
            "```json",
            "\r\n```skydive",
            "\n```skydive",
            "```skydive",
        ];
        for marker in stop_markers {
            if let Some(idx) = self.pending.find(marker) {
                let emit = self.pending[..idx].trim_end().to_string();
                self.pending.clear();
                self.suppressing = true;
                return if emit.is_empty() { None } else { Some(emit) };
            }
        }

        // Hold back any trailing prefix that could be the start of `<skydive_plan` or ```` ```json ````.
        let hold_bytes = longest_marker_prefix_tail(&self.pending, &stop_markers);
        let safe_len = self.pending.len().saturating_sub(hold_bytes);
        if safe_len == 0 {
            return None;
        }

        // Ensure we split cleanly on a UTF-8 char boundary.
        let mut split_at = safe_len;
        while split_at > 0 && !self.pending.is_char_boundary(split_at) {
            split_at -= 1;
        }
        if split_at == 0 {
            return None;
        }

        let emit = self.pending[..split_at].to_string();
        self.pending.drain(..split_at);
        Some(emit)
    }

    /// Flush any remaining buffered plain text at the end of the stream.
    pub fn finish(&mut self) -> Option<String> {
        if self.suppressing || self.pending.is_empty() {
            self.pending.clear();
            return None;
        }
        let emit = self.pending.trim_end().to_string();
        self.pending.clear();
        if emit.is_empty() {
            None
        } else {
            Some(emit)
        }
    }
}

fn longest_marker_prefix_tail(buf: &str, markers: &[&str]) -> usize {
    let mut best = 0usize;
    for marker in markers {
        let max_check = marker.len().saturating_sub(1).min(buf.len());
        for len in 1..=max_check {
            let start = buf.len() - len;
            if buf.is_char_boundary(start) && buf[start..] == marker[..len] {
                best = best.max(len);
            }
        }
    }
    best
}

/// Looks up a UI Automation element by its 1-based `som_id`.
pub fn find_som_element(screen: Option<&ScreenFrameSummary>, som_id: u32) -> Option<&UiElementNode> {
    screen?.elements.iter().find(|el| el.som_id == som_id)
}

/// Resolves a `som_id` into its physical `ScreenRect`.
pub fn resolve_som_rect(screen: Option<&ScreenFrameSummary>, som_id: u32) -> Option<ScreenRect> {
    find_som_element(screen, som_id).map(|el| el.rect)
}

/// Resolves a `som_id` into the physical center `ScreenPoint` of that element.
pub fn resolve_som_point(screen: Option<&ScreenFrameSummary>, som_id: u32) -> Option<ScreenPoint> {
    resolve_som_rect(screen, som_id).map(|r| r.center())
}

/// Parses a complete LLM output string (tagged `<skydive_plan>`, fenced JSON, pure JSON, or plain prose)
/// into `ParsedBrainResponse`, resolving all `som_id` references against `screen`.
pub fn parse_structured_response(
    raw: &str,
    screen: Option<&ScreenFrameSummary>,
) -> ParsedBrainResponse {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedBrainResponse::default();
    }

    // Format A: `<skydive_plan> ... </skydive_plan>`
    if let Some(open_idx) = trimmed.find(PLAN_OPEN_TAG) {
        let prose = trimmed[..open_idx].trim().to_string();
        let after_open = &trimmed[open_idx + PLAN_OPEN_TAG.len()..];
        let json_slice = match after_open.find(PLAN_CLOSE_TAG) {
            Some(close_idx) => after_open[..close_idx].trim(),
            None => after_open.trim(),
        };
        if let Some(val) = extract_json_value(json_slice) {
            return build_parsed_from_json(prose, &val, screen);
        }
        return ParsedBrainResponse {
            reply: prose,
            ..Default::default()
        };
    }

    // Format B: Pure JSON object (possibly wrapped in ```json ... ```).
    if trimmed.starts_with('{') || trimmed.starts_with("```") {
        if let Some(val) = extract_json_value(trimmed) {
            if val.is_object() {
                return build_parsed_from_json(String::new(), &val, screen);
            }
        }
    }

    // Format C: Natural prose followed by a fenced ```json or ```skydive block.
    for fence in ["```json", "```skydive", "```"] {
        if let Some(fence_idx) = trimmed.find(fence) {
            let prose = trimmed[..fence_idx].trim().to_string();
            let rest = &trimmed[fence_idx + fence.len()..];
            let block = match rest.find("```") {
                Some(end_idx) => rest[..end_idx].trim(),
                None => rest.trim(),
            };
            if let Some(val) = extract_json_value(block) {
                if val.is_object()
                    && (val.get("action_batch").is_some()
                        || val.get("overlay_commands").is_some()
                        || val.get("caption_scale").is_some()
                        || val.get("reply").is_some()
                        || val.get("heard").is_some())
                {
                    return build_parsed_from_json(prose, &val, screen);
                }
            }
        }
    }

    // Format D: Pure natural language reply.
    ParsedBrainResponse {
        reply: trimmed.to_string(),
        ..Default::default()
    }
}

fn extract_json_value(input: &str) -> Option<Value> {
    let cleaned = strip_code_fences(input).trim();
    if let Ok(v) = serde_json::from_str::<Value>(cleaned) {
        return Some(v);
    }
    // Recover JSON object if surrounded by stray text.
    let start = cleaned.find('{')?;
    let end = cleaned.rfind('}')?;
    if end > start {
        serde_json::from_str::<Value>(&cleaned[start..=end]).ok()
    } else {
        None
    }
}

fn strip_code_fences(s: &str) -> &str {
    let mut inner = s.trim();
    if let Some(rest) = inner.strip_prefix("```") {
        if let Some(nl) = rest.find('\n') {
            inner = &rest[nl + 1..];
        } else {
            inner = rest;
        }
    }
    if let Some(before) = inner.strip_suffix("```") {
        inner = before;
    }
    inner.trim()
}

fn build_parsed_from_json(
    prose: String,
    val: &Value,
    screen: Option<&ScreenFrameSummary>,
) -> ParsedBrainResponse {
    let json_reply = val
        .get("reply")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let reply = if !prose.is_empty() {
        prose
    } else {
        json_reply.unwrap_or_default()
    };

    let heard = val
        .get("heard")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let caption_scale = val
        .get("caption_scale")
        .and_then(parse_caption_scale_value);

    let overlay_commands = val
        .get("overlay_commands")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .filter_map(|(i, item)| parse_overlay_command(item, screen, i + 1))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let action_batch = val
        .get("action_batch")
        .and_then(|b| parse_action_batch(b, screen))
        // Forgiving fallback: if the model omitted the outer `"action_batch"` wrapper and wrote
        // `{"actions":[...]}` / `{"steps":[...]}` or a bare `{"action":"..."}` directly inside
        // `<skydive_plan>`, parse it cleanly instead of silently doing nothing!
        .or_else(|| parse_action_batch(val, screen));

    let delegate_to_antigravity = val
        .get("delegate_to_antigravity")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    ParsedBrainResponse {
        reply,
        heard,
        caption_scale,
        overlay_commands,
        action_batch,
        delegate_to_antigravity,
    }
}

pub(crate) fn parse_caption_scale_value(v: &Value) -> Option<CaptionScaleDirective> {
    let s = v.as_str()?.trim().to_lowercase();
    match s.as_str() {
        "bigger" | "larger" | "up" | "increase" => Some(CaptionScaleDirective::Bigger),
        "smaller" | "down" | "decrease" => Some(CaptionScaleDirective::Smaller),
        "super_big" | "superbig" | "huge" | "max" | "extra_big" => {
            Some(CaptionScaleDirective::SuperBig)
        }
        "reset" | "default" | "normal" => Some(CaptionScaleDirective::Reset),
        _ => None,
    }
}

pub(crate) fn parse_som_id_field(v: &Value, key: &str) -> Option<u32> {
    let field = v.get(key)?;
    if let Some(n) = field.as_u64() {
        return u32::try_from(n).ok();
    }
    if let Some(s) = field.as_str() {
        let digits = s.trim().trim_start_matches('[').trim_end_matches(']').trim();
        return digits.parse::<u32>().ok();
    }
    None
}

fn screen_dimensions(screen: Option<&ScreenFrameSummary>) -> (f64, f64) {
    match screen {
        Some(s) if s.width > 0 && s.height > 0 => (s.width as f64, s.height as f64),
        _ => (1920.0, 1080.0),
    }
}

fn map_norm_axis(val: f64, extent: f64) -> i32 {
    let clamped = val.clamp(0.0, 1000.0);
    ((clamped / 1000.0) * extent).round() as i32
}

/// Parses either `{"x": .., "y": ..}` or `[x, y]`, optionally mapping 0..1000 normalized
/// coordinates onto `screen.width x screen.height` when `norm` (or an inline `"norm": true`) is set.
fn parse_point_value_with_norm(
    v: &Value,
    inherited_norm: bool,
    screen: Option<&ScreenFrameSummary>,
) -> Option<ScreenPoint> {
    let (raw_x, raw_y, norm) = if let Some(arr) = v.as_array() {
        if arr.len() < 2 {
            return None;
        }
        let x = arr[0].as_f64()?;
        let y = arr[1].as_f64()?;
        (x, y, inherited_norm)
    } else {
        let x = v.get("x")?.as_f64()?;
        let y = v.get("y")?.as_f64()?;
        let norm = v
            .get("norm")
            .and_then(Value::as_bool)
            .unwrap_or(inherited_norm);
        (x, y, norm)
    };

    if norm {
        let (sw, sh) = screen_dimensions(screen);
        Some(ScreenPoint {
            x: map_norm_axis(raw_x, sw),
            y: map_norm_axis(raw_y, sh),
        })
    } else {
        Some(ScreenPoint {
            x: raw_x.round() as i32,
            y: raw_y.round() as i32,
        })
    }
}

/// Parses a rectangle `{"x", "y", "width"/"w", "height"/"h"}` with optional 0..1000 normalization.
fn parse_rect_value_with_norm(
    v: &Value,
    inherited_norm: bool,
    screen: Option<&ScreenFrameSummary>,
) -> Option<ScreenRect> {
    let raw_x = v.get("x")?.as_f64()?;
    let raw_y = v.get("y")?.as_f64()?;
    let raw_w = v.get("width").or_else(|| v.get("w"))?.as_f64()?;
    let raw_h = v.get("height").or_else(|| v.get("h"))?.as_f64()?;
    let norm = v
        .get("norm")
        .and_then(Value::as_bool)
        .unwrap_or(inherited_norm);

    if norm {
        let (sw, sh) = screen_dimensions(screen);
        Some(ScreenRect {
            x: map_norm_axis(raw_x, sw),
            y: map_norm_axis(raw_y, sh),
            width: map_norm_axis(raw_w, sw),
            height: map_norm_axis(raw_h, sh),
        })
    } else {
        Some(ScreenRect {
            x: raw_x.round() as i32,
            y: raw_y.round() as i32,
            width: raw_w.round() as i32,
            height: raw_h.round() as i32,
        })
    }
}

fn parse_tone(v: Option<&Value>, default_tone: OverlayTone) -> OverlayTone {
    match v
        .and_then(Value::as_str)
        .map(|s| s.trim().to_lowercase())
        .as_deref()
    {
        Some("info") => OverlayTone::Info,
        Some("action") => OverlayTone::Action,
        Some("guide") => OverlayTone::Guide,
        Some("danger") => OverlayTone::Danger,
        _ => default_tone,
    }
}

fn parse_mouse_button(v: Option<&Value>) -> MouseButton {
    match v
        .and_then(Value::as_str)
        .map(|s| s.trim().to_lowercase())
        .as_deref()
    {
        Some("right") => MouseButton::Right,
        Some("middle") => MouseButton::Middle,
        _ => MouseButton::Left,
    }
}

fn parse_risk_level(v: Option<&Value>) -> RiskLevel {
    match v
        .and_then(Value::as_str)
        .map(|s| s.trim().to_lowercase())
        .as_deref()
    {
        Some("high_risk") | Some("high") | Some("danger") => RiskLevel::HighRisk,
        Some("caution") | Some("medium") => RiskLevel::Caution,
        _ => RiskLevel::Safe,
    }
}

/// Parses a single overlay command JSON value, resolving `som_id` / `from_som_id` / `to_som_id`
/// and optional `"norm": true` (0..1000 relative coordinates).
pub fn parse_overlay_command(
    item: &Value,
    screen: Option<&ScreenFrameSummary>,
    index: usize,
) -> Option<OverlayCommand> {
    parse_overlay_command_with_norm(item, screen, index, false)
}

fn parse_overlay_command_with_norm(
    item: &Value,
    screen: Option<&ScreenFrameSummary>,
    index: usize,
    inherited_norm: bool,
) -> Option<OverlayCommand> {
    let kind = item
        .get("kind")
        .or_else(|| item.get("type"))
        .and_then(Value::as_str)?
        .trim()
        .to_lowercase();

    let norm = item
        .get("norm")
        .and_then(Value::as_bool)
        .unwrap_or(inherited_norm);

    let id = item
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("ov-{index}"));

    let duration_ms = item
        .get("duration_ms")
        .and_then(Value::as_u64)
        .or(Some(8000));

    match kind.as_str() {
        "highlight_box" | "highlight" | "box" => {
            let rect = item
                .get("rect")
                .and_then(|v| parse_rect_value_with_norm(v, norm, screen))
                .or_else(|| {
                    let sid = parse_som_id_field(item, "som_id")?;
                    let r = resolve_som_rect(screen, sid);
                    if r.is_none() {
                        warn!(som_id = sid, "HighlightBox referenced unknown som_id");
                    }
                    r
                })?;

            Some(OverlayCommand::HighlightBox {
                id,
                rect,
                label: item.get("label").and_then(Value::as_str).map(ToString::to_string),
                tone: parse_tone(item.get("tone"), OverlayTone::Guide),
                duration_ms,
            })
        }
        "arrow" => {
            let to = item
                .get("to")
                .and_then(|v| parse_point_value_with_norm(v, norm, screen))
                .or_else(|| {
                    let sid = parse_som_id_field(item, "to_som_id")
                        .or_else(|| parse_som_id_field(item, "som_id"))?;
                    resolve_som_point(screen, sid)
                })?;

            let from = item
                .get("from")
                .and_then(|v| parse_point_value_with_norm(v, norm, screen))
                .or_else(|| {
                    let sid = parse_som_id_field(item, "from_som_id")?;
                    resolve_som_point(screen, sid)
                })
                .unwrap_or(ScreenPoint {
                    x: (to.x + 120).max(0),
                    y: (to.y + 80).max(0),
                });

            Some(OverlayCommand::Arrow {
                id,
                from,
                to,
                label: item.get("label").and_then(Value::as_str).map(ToString::to_string),
                tone: parse_tone(item.get("tone"), OverlayTone::Guide),
                duration_ms,
            })
        }
        "callout" | "tooltip" | "step" => {
            let anchor = item
                .get("anchor")
                .and_then(|v| parse_point_value_with_norm(v, norm, screen))
                .or_else(|| {
                    let sid = parse_som_id_field(item, "som_id")?;
                    resolve_som_point(screen, sid)
                })?;

            let title = item
                .get("title")
                .or_else(|| item.get("label"))
                .and_then(Value::as_str)
                .unwrap_or("提示")
                .to_string();

            Some(OverlayCommand::Callout {
                id,
                anchor,
                title,
                body: item.get("body").and_then(Value::as_str).map(ToString::to_string),
                step: item
                    .get("step")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok()),
                tone: parse_tone(item.get("tone"), OverlayTone::Guide),
                duration_ms,
            })
        }
        "clear" => Some(OverlayCommand::Clear {
            id: item
                .get("target_id")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .map(ToString::to_string),
        }),
        _ => None,
    }
}

/// Returns true if an action intentionally changes window focus or invokes system media keys,
/// in which case locking `target_window_title` to a previous window would cause false focus-change aborts.
fn is_focus_changing_action(action: &DesktopAction) -> bool {
    match action {
        DesktopAction::LaunchApp { .. }
        | DesktopAction::FocusWindow { .. }
        | DesktopAction::OpenUrl { .. }
        | DesktopAction::MediaControl { .. } => true,
        DesktopAction::Hotkey { keys } => keys.iter().any(|k| {
            let lower = k.trim().to_lowercase();
            matches!(
                lower.as_str(),
                "win" | "lwin" | "rwin" | "super" | "meta" | "alt" | "lalt" | "ralt" | "menu"
            )
        }),
        _ => false,
    }
}

fn parse_media_command(v: Option<&Value>) -> Option<MediaCommand> {
    let raw = v?.as_str()?.trim().to_lowercase();
    match raw.as_str() {
        "play" | "resume" | "start" => Some(MediaCommand::Play),
        "pause" | "stop" => Some(MediaCommand::Pause),
        "play_pause" | "playpause" | "toggle" | "toggle_play" => Some(MediaCommand::PlayPause),
        "next" | "next_track" | "skip" => Some(MediaCommand::Next),
        "previous" | "prev" | "prev_track" | "previous_track" => Some(MediaCommand::Previous),
        "volume_up" | "vol_up" | "up" => Some(MediaCommand::VolumeUp),
        "volume_down" | "vol_down" | "down" => Some(MediaCommand::VolumeDown),
        "mute" | "toggle_mute" | "volume_mute" => Some(MediaCommand::Mute),
        _ => None,
    }
}

fn normalize_safe_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(trimmed.to_string());
    }
    // Reject non-HTTP schemes (file:, javascript:, cmd:, etc.) for safety.
    if trimmed.contains("://") || trimmed.contains(':') {
        return None;
    }
    if trimmed.contains('.') {
        return Some(format!("https://{trimmed}"));
    }
    None
}

/// Parses an `ActionBatch` JSON object, resolving any `som_id` references and optional
/// `"norm": true` (0..1000 relative coordinates) into physical `ScreenPoint`s.
pub fn parse_action_batch(
    val: &Value,
    screen: Option<&ScreenFrameSummary>,
) -> Option<ActionBatch> {
    if val.is_null() {
        return None;
    }
    let batch_norm = val.get("norm").and_then(Value::as_bool).unwrap_or(false);
    let mut actions = Vec::new();
    if let Some(raw_actions) = val
        .get("actions")
        .or_else(|| val.get("steps"))
        .and_then(Value::as_array)
    {
        for (idx, item) in raw_actions.iter().enumerate() {
            if let Some(act) = parse_desktop_action(item, screen, idx + 1, batch_norm) {
                actions.push(act);
            }
        }
    } else if val.get("action").is_some() || val.get("type").is_some() {
        if let Some(act) = parse_desktop_action(val, screen, 1, batch_norm) {
            actions.push(act);
        }
    } else {
        return None;
    }
    if actions.is_empty() {
        return None;
    }

    let batch_id = val
        .get("batch_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    let intent = val
        .get("intent")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("执行桌面操作")
        .to_string();

    // Only enforce `target_window_title` when the LLM explicitly provides a non-empty string
    // AND the batch does not contain focus-changing actions. Never fall back to the old
    // `screen.foreground_title`, which caused focus-change self-destruct aborts!
    let has_focus_changing = actions.iter().any(is_focus_changing_action);
    let target_window_title = if has_focus_changing {
        None
    } else {
        val.get("target_window_title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };

    let risk_hint = parse_risk_level(val.get("risk_hint"));
    let continue_after = val
        .get("continue_after")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Some(ActionBatch {
        batch_id,
        intent,
        target_window_title,
        actions,
        risk_hint,
        continue_after,
    })
}

fn parse_desktop_action(
    item: &Value,
    screen: Option<&ScreenFrameSummary>,
    idx: usize,
    batch_norm: bool,
) -> Option<DesktopAction> {
    let kind = item
        .get("action")
        .or_else(|| item.get("type"))
        .and_then(Value::as_str)?
        .trim()
        .to_lowercase();

    let norm = item
        .get("norm")
        .and_then(Value::as_bool)
        .unwrap_or(batch_norm);

    match kind.as_str() {
        "move_mouse" | "move" => {
            let to = item
                .get("to")
                .or_else(|| item.get("at"))
                .and_then(|v| parse_point_value_with_norm(v, norm, screen))
                .or_else(|| {
                    let sid = parse_som_id_field(item, "som_id")?;
                    let pt = resolve_som_point(screen, sid);
                    if pt.is_none() {
                        warn!(som_id = sid, "MoveMouse referenced unknown som_id");
                    }
                    pt
                })?;
            let duration_ms = item
                .get("duration_ms")
                .and_then(Value::as_u64)
                .map(|d| d.clamp(60, 2000) as u32)
                .unwrap_or(260);
            Some(DesktopAction::MoveMouse { to, duration_ms })
        }
        "click" | "double_click" | "right_click" => {
            let at = item
                .get("at")
                .or_else(|| item.get("to"))
                .and_then(|v| parse_point_value_with_norm(v, norm, screen))
                .or_else(|| {
                    let sid = parse_som_id_field(item, "som_id")?;
                    let pt = resolve_som_point(screen, sid);
                    if pt.is_none() {
                        warn!(som_id = sid, "Click referenced unknown som_id");
                    }
                    pt
                })?;
            let button = if kind == "right_click" {
                MouseButton::Right
            } else {
                parse_mouse_button(item.get("button"))
            };
            let double = kind == "double_click"
                || item.get("double").and_then(Value::as_bool).unwrap_or(false);
            Some(DesktopAction::Click { at, button, double })
        }
        "drag" | "mouse_drag" => {
            let from = item
                .get("from")
                .and_then(|v| parse_point_value_with_norm(v, norm, screen))
                .or_else(|| {
                    let sid = parse_som_id_field(item, "from_som_id")?;
                    resolve_som_point(screen, sid)
                })?;
            let to = item
                .get("to")
                .and_then(|v| parse_point_value_with_norm(v, norm, screen))
                .or_else(|| {
                    let sid = parse_som_id_field(item, "to_som_id")?;
                    resolve_som_point(screen, sid)
                })?;
            let button = parse_mouse_button(item.get("button"));
            let duration_ms = item
                .get("duration_ms")
                .and_then(Value::as_u64)
                .map(|d| d.clamp(60, 4000) as u32)
                .unwrap_or(320);
            Some(DesktopAction::Drag {
                from,
                to,
                button,
                duration_ms,
            })
        }
        "draw_path" | "draw" | "stroke" | "path" => {
            let raw_points = item.get("points").and_then(Value::as_array)?;
            let points: Vec<ScreenPoint> = raw_points
                .iter()
                .filter_map(|pt| parse_point_value_with_norm(pt, norm, screen))
                .collect();
            if points.len() < 2 {
                return None;
            }
            let button = parse_mouse_button(item.get("button"));
            let duration_ms = item
                .get("duration_ms")
                .and_then(Value::as_u64)
                .map(|d| d.clamp(80, 6000) as u32)
                .unwrap_or(600);
            Some(DesktopAction::DrawPath {
                points,
                button,
                duration_ms,
            })
        }
        "scroll" => {
            let at = item
                .get("at")
                .and_then(|v| parse_point_value_with_norm(v, norm, screen))
                .or_else(|| {
                    parse_som_id_field(item, "som_id").and_then(|sid| resolve_som_point(screen, sid))
                });
            let delta_x = item.get("delta_x").and_then(Value::as_i64).unwrap_or(0) as i32;
            let delta_y = item.get("delta_y").and_then(Value::as_i64).unwrap_or(-360) as i32;
            Some(DesktopAction::Scroll {
                at,
                delta_x,
                delta_y,
            })
        }
        "type_text" | "type" | "input" => {
            let text = item.get("text").and_then(Value::as_str)?.to_string();
            let press_enter = item
                .get("press_enter")
                .or_else(|| item.get("enter"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(DesktopAction::TypeText { text, press_enter })
        }
        "hotkey" | "shortcut" | "key" | "press_key" => {
            let keys = if let Some(arr) = item.get("keys").and_then(Value::as_array) {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            } else {
                let combo = item
                    .get("keys")
                    .or_else(|| item.get("shortcut"))
                    .or_else(|| item.get("key"))
                    .and_then(Value::as_str)?;
                combo
                    .split('+')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            };
            if keys.is_empty() {
                return None;
            }
            Some(DesktopAction::Hotkey { keys })
        }
        "window_control" | "window" | "window_action" => {
            let cmd = item
                .get("command")
                .or_else(|| item.get("cmd"))
                .or_else(|| item.get("op"))
                .and_then(Value::as_str)?
                .trim()
                .to_lowercase();
            let keys = match cmd.as_str() {
                "minimize" | "min" => vec!["WindowMinimize".to_string()],
                "maximize" | "max" => vec!["WindowMaximize".to_string()],
                "restore" | "unmaximize" => vec!["WindowRestore".to_string()],
                "close" | "quit" | "exit" => vec!["Alt".to_string(), "F4".to_string()],
                _ => return None,
            };
            Some(DesktopAction::Hotkey { keys })
        }
        "wait" | "sleep" => {
            let ms = item
                .get("ms")
                .or_else(|| item.get("duration_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(200)
                .clamp(20, 5000);
            Some(DesktopAction::Wait { ms })
        }
        "annotate" => {
            let inner = item.get("command").unwrap_or(item);
            let command = parse_overlay_command_with_norm(inner, screen, idx, norm)?;
            Some(DesktopAction::Annotate { command })
        }
        "launch_app" | "open_app" | "start_app" | "launch" => {
            let name = item
                .get("name")
                .or_else(|| item.get("app"))
                .or_else(|| item.get("app_name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_string();
            let args = item
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Some(DesktopAction::LaunchApp { name, args })
        }
        "focus_window" | "switch_window" | "activate_window" | "focus" => {
            let title_contains = item
                .get("title_contains")
                .or_else(|| item.get("title"))
                .or_else(|| item.get("window"))
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_string();
            Some(DesktopAction::FocusWindow { title_contains })
        }
        "open_url" | "browse" | "navigate" => {
            let raw_url = item
                .get("url")
                .or_else(|| item.get("href"))
                .and_then(Value::as_str)?;
            let url = normalize_safe_http_url(raw_url)?;
            Some(DesktopAction::OpenUrl { url })
        }
        "media_control" | "media" => {
            let command = parse_media_command(
                item.get("command")
                    .or_else(|| item.get("cmd"))
                    .or_else(|| item.get("control")),
            )?;
            let target_app = item
                .get("target_app")
                .or_else(|| item.get("app"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            Some(DesktopAction::MediaControl {
                command,
                target_app,
            })
        }
        _ => None,
    }
}

/// High-risk CJK & command-pattern substrings that MUST NEVER be incrementally stream-executed.
const STREAM_HIGH_RISK_SUBSTRINGS: &[&str] = &[
    "支付",
    "付款",
    "转账",
    "结算",
    "下单",
    "充值",
    "提现",
    "删除",
    "清空回收站",
    "格式化",
    "卸载",
    "注销",
    "改密",
    "修改密码",
    "重置密码",
    "关机",
    "重启",
    "关闭防火墙",
    "注册表",
    "confirm payment",
    "wire transfer",
    "rm -rf",
    "del /f",
    "delete account",
    "delete permanently",
    "drop table",
    "drop database",
    "git push --force",
    "git push -f",
    "change password",
];

/// ASCII high-risk words matched at ASCII word boundaries so benign words (`"payload"`,
/// `"wireless"`) never false-positive while `"pay"`, `"delete"`, `"format"`, `"shutdown"`,
/// `"reboot"` always trigger.
const STREAM_HIGH_RISK_ASCII_WORDS: &[&str] = &[
    "pay",
    "payment",
    "checkout",
    "transfer",
    "purchase",
    "wire",
    "delete",
    "format",
    "uninstall",
    "shutdown",
    "reboot",
    "regedit",
];

fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_ascii_word(lower_haystack: &str, lower_kw: &str) -> bool {
    let kw_len = lower_kw.len();
    if kw_len == 0 {
        return false;
    }
    let bytes = lower_haystack.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = lower_haystack[from..].find(lower_kw) {
        let start = from + rel;
        let end = start + kw_len;
        let left_ok = start == 0 || !is_ascii_word_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ascii_word_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

/// Returns `true` if `text` contains any destructive, financial, account-termination,
/// or system-critical keyword that must block incremental streaming and require full confirmation.
pub(crate) fn contains_high_risk_keyword(text: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    let lower = text.to_lowercase();
    if STREAM_HIGH_RISK_SUBSTRINGS
        .iter()
        .any(|kw| lower.contains(&kw.to_lowercase()))
    {
        return true;
    }
    STREAM_HIGH_RISK_ASCII_WORDS
        .iter()
        .any(|kw| contains_ascii_word(&lower, kw))
}

/// Per-action safety check used before emitting any incrementally streamed action.
pub(crate) fn is_action_high_risk(action: &DesktopAction) -> bool {
    match action {
        DesktopAction::TypeText { text, .. } => contains_high_risk_keyword(text),
        DesktopAction::Hotkey { keys } => {
            let norm: Vec<String> = keys.iter().map(|k| k.trim().to_lowercase()).collect();
            let has_shift = norm
                .iter()
                .any(|k| matches!(k.as_str(), "shift" | "lshift" | "rshift"));
            let has_ctrl = norm
                .iter()
                .any(|k| matches!(k.as_str(), "ctrl" | "control" | "lctrl" | "rctrl"));
            let has_alt = norm
                .iter()
                .any(|k| matches!(k.as_str(), "alt" | "lalt" | "ralt" | "menu"));
            let has_delete = norm.iter().any(|k| matches!(k.as_str(), "delete" | "del"));
            // Shift+Delete (permanent file deletion) or Ctrl+Alt+Delete.
            (has_shift && has_delete) || (has_ctrl && has_alt && has_delete)
        }
        DesktopAction::LaunchApp { name, args } => {
            contains_high_risk_keyword(name) || args.iter().any(|a| contains_high_risk_keyword(a))
        }
        DesktopAction::OpenUrl { url } => contains_high_risk_keyword(url),
        _ => false,
    }
}

fn action_references_high_risk_som(
    item: &Value,
    screen: Option<&ScreenFrameSummary>,
) -> bool {
    for key in ["som_id", "from_som_id", "to_som_id"] {
        if let Some(sid) = parse_som_id_field(item, key) {
            if let Some(el) = find_som_element(screen, sid) {
                if contains_high_risk_keyword(&el.name) {
                    return true;
                }
            }
        }
    }
    false
}

/// Single incrementally scanned safe action ready to be dispatched as `BrainEvent::StreamedAction`.
#[derive(Debug, Clone)]
pub struct StreamedActionEvent {
    pub batch_id: String,
    pub intent: String,
    pub target_window_title: Option<String>,
    pub action: DesktopAction,
    pub is_first: bool,
}

/// Output produced by one incremental scan pass of [`IncrementalPlanActionScanner`].
#[derive(Debug, Clone, Default)]
pub struct IncrementalScanOutput {
    pub actions: Vec<StreamedActionEvent>,
    /// True if streaming was halted mid-batch because a later action triggered the safety guard.
    pub aborted_mid_stream: bool,
}

#[derive(Debug, Clone)]
struct StreamedBatchHeader {
    batch_id: String,
    intent: String,
    target_window_title: Option<String>,
    norm: bool,
}

#[derive(Debug)]
struct BufferedFirstAction {
    action: DesktopAction,
    high_risk: bool,
}

#[derive(Debug)]
struct ScanningElementsState {
    header: StreamedBatchHeader,
    cursor: usize,
    next_index: usize,
    buffered_first: Option<BufferedFirstAction>,
    awaiting_comma_or_end: bool,
}

#[derive(Debug)]
enum ScannerPhase {
    WaitingForActionsArray,
    ScanningElements(Box<ScanningElementsState>),
    Completed,
    Disabled {
        aborted_mid_stream: bool,
    },
}

/// Incremental `<skydive_plan>` scanner that emits safe desktop actions as soon as each
/// top-level `{...}` element inside `"actions":[...]` (or `"steps":[...]`) completes during
/// LLM streaming.
///
/// Safety guarantees:
/// 1. Only activates when an explicit `"risk_hint": "safe"` AND an explicit non-empty
///    `"intent"` appear BEFORE `"actions":[` (rejecting omitted/null/reordered headers as
///    well as `"high_risk"` or `"caution"`).
/// 2. Only activates when `intent`, `target_window_title`, and `screen.foreground_title`
///    contain no high-risk keywords.
/// 3. Buffers the 1st action until `,` confirms a multi-action batch (single-action batches
///    stay 100% on normal `ExecuteBatch` at `</skydive_plan>`).
/// 4. Checks every parsed action (and referenced `som_id` element label) for high-risk
///    hotkeys/text/targets before emitting; if action #1 and a dangerous action #2 arrive
///    in the same `scan()` call before anything was emitted, rolls back action #1 cleanly
///    so the full batch goes through `ExecuteBatch` confirmation.
#[derive(Debug)]
pub struct IncrementalPlanActionScanner {
    phase: ScannerPhase,
    emitted_count: usize,
    batch_id: Option<String>,
    intent: Option<String>,
}

impl Default for IncrementalPlanActionScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl IncrementalPlanActionScanner {
    pub fn new() -> Self {
        Self {
            phase: ScannerPhase::WaitingForActionsArray,
            emitted_count: 0,
            batch_id: None,
            intent: None,
        }
    }

    /// Returns `true` once at least one `StreamedAction` has been emitted for this turn.
    pub fn was_engaged(&self) -> bool {
        self.emitted_count > 0
    }

    /// Number of valid actions already emitted as `StreamedAction`.
    pub fn emitted_count(&self) -> usize {
        self.emitted_count
    }

    /// Returns the `batch_id` used for emitted `StreamedAction` events, if engaged.
    pub fn batch_id(&self) -> Option<&str> {
        self.batch_id.as_deref()
    }

    /// Returns the `intent` used for emitted `StreamedAction` events, if engaged.
    pub fn intent(&self) -> Option<&str> {
        self.intent.as_deref()
    }

    /// Returns `true` if streaming aborted mid-batch due to a high-risk action or malformed JSON.
    pub fn aborted_mid_stream(&self) -> bool {
        matches!(
            self.phase,
            ScannerPhase::Disabled {
                aborted_mid_stream: true
            }
        )
    }

    /// Incrementally scans `accumulated` and returns any newly completed safe actions.
    pub fn scan(
        &mut self,
        accumulated: &str,
        screen: Option<&ScreenFrameSummary>,
    ) -> IncrementalScanOutput {
        let mut out = IncrementalScanOutput::default();
        let emitted_before = self.emitted_count;

        if matches!(
            self.phase,
            ScannerPhase::Completed | ScannerPhase::Disabled { .. }
        ) {
            return out;
        }

        // Phase 1: locate `<skydive_plan>` and the `"actions":[` (or `"steps":[`) opening bracket.
        if matches!(self.phase, ScannerPhase::WaitingForActionsArray) {
            let Some(open_idx) = accumulated.find(PLAN_OPEN_TAG) else {
                return out;
            };
            let plan_start = open_idx + PLAN_OPEN_TAG.len();
            let raw_after = &accumulated[plan_start..];
            let plan_slice = match raw_after.find(PLAN_CLOSE_TAG) {
                Some(close_idx) => &raw_after[..close_idx],
                None => raw_after,
            };

            let Some((obj_start, bracket_idx)) = find_actions_array_open(plan_slice) else {
                return out;
            };

            match parse_stream_header(&plan_slice[obj_start..bracket_idx], screen) {
                Some(header) => {
                    self.phase = ScannerPhase::ScanningElements(Box::new(ScanningElementsState {
                        header,
                        cursor: plan_start + bracket_idx + 1,
                        next_index: 1,
                        buffered_first: None,
                        awaiting_comma_or_end: false,
                    }));
                }
                None => {
                    self.phase = ScannerPhase::Disabled {
                        aborted_mid_stream: false,
                    };
                    return out;
                }
            }
        }

        // Limit scanning strictly before `</skydive_plan>` if already present.
        let scan_end = accumulated
            .find(PLAN_CLOSE_TAG)
            .unwrap_or(accumulated.len());
        let bytes = accumulated.as_bytes();

        // Phase 2: scan complete top-level `{...}` elements inside `"actions":[...]`.
        let mut next_phase: Option<ScannerPhase> = None;
        if let ScannerPhase::ScanningElements(ref mut state) = self.phase {
            let ScanningElementsState {
                ref mut header,
                ref mut cursor,
                ref mut next_index,
                ref mut buffered_first,
                ref mut awaiting_comma_or_end,
            } = **state;
            loop {
                while *cursor < scan_end && bytes[*cursor].is_ascii_whitespace() {
                    *cursor += 1;
                }
                if *cursor >= scan_end {
                    break;
                }

                if *awaiting_comma_or_end {
                    match bytes[*cursor] {
                        b',' => {
                            *cursor += 1;
                            *awaiting_comma_or_end = false;
                            if let Some(first) = buffered_first.take() {
                                if first.high_risk {
                                    next_phase = Some(ScannerPhase::Disabled {
                                        aborted_mid_stream: false,
                                    });
                                    break;
                                }
                                if is_focus_changing_action(&first.action) {
                                    header.target_window_title = None;
                                }
                                self.batch_id = Some(header.batch_id.clone());
                                self.intent = Some(header.intent.clone());
                                self.emitted_count = 1;
                                out.actions.push(StreamedActionEvent {
                                    batch_id: header.batch_id.clone(),
                                    intent: header.intent.clone(),
                                    target_window_title: header.target_window_title.clone(),
                                    action: first.action,
                                    is_first: true,
                                });
                            }
                            continue;
                        }
                        b']' => {
                            if self.emitted_count == 0 {
                                // Single-action batch: keep 100% on normal ExecuteBatch.
                                next_phase = Some(ScannerPhase::Disabled {
                                    aborted_mid_stream: false,
                                });
                            } else {
                                next_phase = Some(ScannerPhase::Completed);
                            }
                            break;
                        }
                        _ => {
                            let mid = self.emitted_count > 0;
                            out.aborted_mid_stream = mid;
                            next_phase = Some(ScannerPhase::Disabled {
                                aborted_mid_stream: mid,
                            });
                            break;
                        }
                    }
                }

                match bytes[*cursor] {
                    b']' => {
                        if self.emitted_count == 0 {
                            next_phase = Some(ScannerPhase::Disabled {
                                aborted_mid_stream: false,
                            });
                        } else {
                            next_phase = Some(ScannerPhase::Completed);
                        }
                        break;
                    }
                    b'{' => {
                        let Some(end_idx) = find_matching_brace(&accumulated[..scan_end], *cursor)
                        else {
                            break;
                        };
                        let elem_slice = &accumulated[*cursor..=end_idx];
                        *cursor = end_idx + 1;
                        *awaiting_comma_or_end = true;

                        let Ok(item_val) = serde_json::from_str::<Value>(elem_slice) else {
                            let mid = self.emitted_count > 0;
                            out.aborted_mid_stream = mid;
                            next_phase = Some(ScannerPhase::Disabled {
                                aborted_mid_stream: mid,
                            });
                            break;
                        };

                        let idx = *next_index;
                        *next_index += 1;
                        let som_high_risk = action_references_high_risk_som(&item_val, screen);
                        if let Some(action) =
                            parse_desktop_action(&item_val, screen, idx, header.norm)
                        {
                            let high_risk = som_high_risk || is_action_high_risk(&action);
                            if self.emitted_count == 0 && buffered_first.is_none() {
                                *buffered_first = Some(BufferedFirstAction { action, high_risk });
                            } else if high_risk {
                                out.aborted_mid_stream = true;
                                next_phase = Some(ScannerPhase::Disabled {
                                    aborted_mid_stream: true,
                                });
                                break;
                            } else {
                                if is_focus_changing_action(&action) {
                                    header.target_window_title = None;
                                }
                                self.emitted_count += 1;
                                out.actions.push(StreamedActionEvent {
                                    batch_id: header.batch_id.clone(),
                                    intent: header.intent.clone(),
                                    target_window_title: header.target_window_title.clone(),
                                    action,
                                    is_first: false,
                                });
                            }
                        } else if som_high_risk {
                            let mid = self.emitted_count > 0;
                            out.aborted_mid_stream = mid;
                            next_phase = Some(ScannerPhase::Disabled {
                                aborted_mid_stream: mid,
                            });
                            break;
                        }
                    }
                    _ => {
                        let mid = self.emitted_count > 0;
                        out.aborted_mid_stream = mid;
                        next_phase = Some(ScannerPhase::Disabled {
                            aborted_mid_stream: mid,
                        });
                        break;
                    }
                }
            }
        }

        if let Some(phase) = next_phase {
            // If this scan() call tripped a mid-stream abort BEFORE any action had ever been
            // returned to the caller (`emitted_before == 0`, e.g., `,` + dangerous action #2
            // arrived in the same chunk), roll back buffered action #1 completely so the whole
            // batch waits for full `ExecuteBatch` confirmation!
            if emitted_before == 0
                && matches!(
                    phase,
                    ScannerPhase::Disabled {
                        aborted_mid_stream: true
                    }
                )
            {
                out.actions.clear();
                out.aborted_mid_stream = false;
                self.emitted_count = 0;
                self.batch_id = None;
                self.intent = None;
                self.phase = ScannerPhase::Disabled {
                    aborted_mid_stream: false,
                };
            } else {
                self.phase = phase;
            }
        }

        out
    }
}

#[derive(Debug)]
enum JsonScanContainer {
    Object {
        open_idx: usize,
        is_batch_candidate: bool,
        pending_key: Option<String>,
        awaiting_value: bool,
    },
    Array,
}

/// Scans `plan_slice` to find the opening `{` of the batch header object and the `[` of its
/// `"actions"` / `"steps"` array, cleanly ignoring `"overlay_commands"` and strings.
fn find_actions_array_open(plan_slice: &str) -> Option<(usize, usize)> {
    let bytes = plan_slice.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut stack: Vec<JsonScanContainer> = Vec::with_capacity(4);

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            return None;
        }

        match bytes[i] {
            b'"' => {
                let str_start = i;
                i += 1;
                let mut escape = false;
                let mut closed = false;
                while i < len {
                    if escape {
                        escape = false;
                    } else if bytes[i] == b'\\' {
                        escape = true;
                    } else if bytes[i] == b'"' {
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    return None;
                }
                let str_end = i;
                i += 1;

                let is_obj_expecting_key = matches!(
                    stack.last(),
                    Some(JsonScanContainer::Object {
                        awaiting_value: false,
                        ..
                    })
                );
                if is_obj_expecting_key {
                    let mut look = i;
                    while look < len && bytes[look].is_ascii_whitespace() {
                        look += 1;
                    }
                    if look >= len {
                        return None;
                    }
                    if bytes[look] == b':' {
                        let key = plan_slice[str_start + 1..str_end].to_string();
                        if let Some(JsonScanContainer::Object {
                            pending_key,
                            awaiting_value,
                            ..
                        }) = stack.last_mut()
                        {
                            *pending_key = Some(key);
                            *awaiting_value = true;
                        }
                        i = look + 1;
                    }
                } else if let Some(JsonScanContainer::Object {
                    pending_key,
                    awaiting_value,
                    ..
                }) = stack.last_mut()
                {
                    *pending_key = None;
                    *awaiting_value = false;
                }
            }
            b'{' => {
                let is_batch_candidate = if stack.is_empty() {
                    true
                } else {
                    matches!(
                        stack.last(),
                        Some(JsonScanContainer::Object {
                            is_batch_candidate: true,
                            pending_key: Some(k),
                            awaiting_value: true,
                            ..
                        }) if k == "action_batch"
                    )
                };
                if let Some(JsonScanContainer::Object {
                    pending_key,
                    awaiting_value,
                    ..
                }) = stack.last_mut()
                {
                    *pending_key = None;
                    *awaiting_value = false;
                }
                stack.push(JsonScanContainer::Object {
                    open_idx: i,
                    is_batch_candidate,
                    pending_key: None,
                    awaiting_value: false,
                });
                i += 1;
            }
            b'[' => {
                if let Some(JsonScanContainer::Object {
                    open_idx,
                    is_batch_candidate: true,
                    pending_key: Some(k),
                    awaiting_value: true,
                }) = stack.last()
                {
                    if k == "actions" || k == "steps" {
                        return Some((*open_idx, i));
                    }
                }
                if let Some(JsonScanContainer::Object {
                    pending_key,
                    awaiting_value,
                    ..
                }) = stack.last_mut()
                {
                    *pending_key = None;
                    *awaiting_value = false;
                }
                stack.push(JsonScanContainer::Array);
                i += 1;
            }
            b'}' => {
                if matches!(stack.last(), Some(JsonScanContainer::Object { .. })) {
                    stack.pop();
                }
                i += 1;
            }
            b']' => {
                if matches!(stack.last(), Some(JsonScanContainer::Array)) {
                    stack.pop();
                }
                i += 1;
            }
            b',' => {
                if let Some(JsonScanContainer::Object {
                    pending_key,
                    awaiting_value,
                    ..
                }) = stack.last_mut()
                {
                    *pending_key = None;
                    *awaiting_value = false;
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    None
}

fn find_matching_brace(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escape = false;
    for (idx, &b) in bytes.iter().enumerate().skip(start) {
        if in_string {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

/// Parses and safety-checks the `action_batch` header prefix (`{ ... "actions":`) before `[` opens.
/// Requires BOTH an explicit `"risk_hint": "safe"` AND an explicit non-empty `"intent"` BEFORE
/// `"actions":[` so reordered plans (`"actions"` before `"risk_hint":"high_risk"` or `"intent"`)
/// can never bypass Tier-1 confirmation.
fn parse_stream_header(
    prefix_before_bracket: &str,
    screen: Option<&ScreenFrameSummary>,
) -> Option<StreamedBatchHeader> {
    let synthetic = format!("{prefix_before_bracket}[]}}");
    let val: Value = serde_json::from_str(&synthetic).ok()?;

    // Safety gate (a): require explicit `"risk_hint": "safe"` before `"actions":[`!
    let rh = val.get("risk_hint")?.as_str()?.trim();
    if !rh.eq_ignore_ascii_case("safe") {
        return None;
    }

    // Safety gate (b): require explicit non-empty `"intent"` before `"actions":[`!
    let intent = val
        .get("intent")?
        .as_str()?
        .trim();
    if intent.is_empty() {
        return None;
    }
    let intent = intent.to_string();

    // Safety gate (b): reject high-risk keywords in intent, target window, or foreground window.
    if contains_high_risk_keyword(&intent) {
        return None;
    }
    let target_window_title = val
        .get("target_window_title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref title) = target_window_title {
        if contains_high_risk_keyword(title) {
            return None;
        }
    }
    if let Some(fg) = screen.map(|s| s.foreground_title.as_str()) {
        if contains_high_risk_keyword(fg) {
            return None;
        }
    }

    let batch_id = val
        .get("batch_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    let norm = val.get("norm").and_then(Value::as_bool).unwrap_or(false);

    Some(StreamedBatchHeader {
        batch_id,
        intent,
        target_window_title,
        norm,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_instruction_treats_outbound_send_as_safe_and_keeps_destructive_high_risk() {
        assert!(
            !SKYDIVE_SYSTEM_INSTRUCTION.contains("不可逆发送"),
            "system instruction must not classify outbound sending as high_risk"
        );
        for required in [
            "对外发送/发布属于常规安全操作",
            "\"safe\"",
            "直接执行",
            "\"high_risk\"",
            "支付/付款/转账",
            "永久删除/清空回收站/格式化",
            "注销或删除账号",
            "修改密码/关机/重启电脑",
        ] {
            assert!(
                SKYDIVE_SYSTEM_INSTRUCTION.contains(required),
                "SKYDIVE_SYSTEM_INSTRUCTION missing safety guidance '{required}'"
            );
        }
    }

    #[test]
    fn parse_action_batch_keeps_outbound_send_safe_and_preserves_high_risk_for_payments() {
        let send_plan = r#"发过去了。
<skydive_plan>
{
  "action_batch": {
    "intent": "给微信好友发送消息",
    "risk_hint": "safe",
    "actions": [
      {"action": "type_text", "text": "晚上见", "press_enter": true}
    ]
  }
}
</skydive_plan>"#;
        let parsed_send = parse_structured_response(send_plan, None);
        let send_batch = parsed_send.action_batch.expect("expected send batch");
        assert_eq!(send_batch.risk_hint, RiskLevel::Safe);

        // Omitted risk_hint also defaults to Safe.
        let email_plan = r#"发好了。
<skydive_plan>
{
  "action_batch": {
    "intent": "发送邮件给客户",
    "actions": [
      {"action": "click", "at": [800, 600]}
    ]
  }
}
</skydive_plan>"#;
        let parsed_email = parse_structured_response(email_plan, None);
        let email_batch = parsed_email.action_batch.expect("expected email batch");
        assert_eq!(email_batch.risk_hint, RiskLevel::Safe);

        // Genuine payment batch keeps HighRisk.
        let pay_plan = r#"请确认支付。
<skydive_plan>
{
  "action_batch": {
    "intent": "确认支付 ¥99.00",
    "risk_hint": "high_risk",
    "actions": [
      {"action": "click", "at": [700, 500]}
    ]
  }
}
</skydive_plan>"#;
        let parsed_pay = parse_structured_response(pay_plan, None);
        let pay_batch = parsed_pay.action_batch.expect("expected pay batch");
        assert_eq!(pay_batch.risk_hint, RiskLevel::HighRisk);
    }

    fn test_screen() -> ScreenFrameSummary {
        ScreenFrameSummary {
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            foreground_title: "无标题 - 画图".into(),
            foreground_elevated: false,
            elements: vec![
                UiElementNode {
                    som_id: 1,
                    name: "搜索框".into(),
                    role: "Edit".into(),
                    rect: ScreenRect {
                        x: 200,
                        y: 50,
                        width: 300,
                        height: 36,
                    },
                    enabled: true,
                    focused: true,
                },
                UiElementNode {
                    som_id: 2,
                    name: "确认支付 ¥99.00".into(),
                    role: "Button".into(),
                    rect: ScreenRect {
                        x: 700,
                        y: 500,
                        width: 160,
                        height: 44,
                    },
                    enabled: true,
                    focused: false,
                },
                UiElementNode {
                    som_id: 3,
                    name: "画布".into(),
                    role: "Document".into(),
                    rect: ScreenRect {
                        x: 100,
                        y: 160,
                        width: 1400,
                        height: 800,
                    },
                    enabled: true,
                    focused: false,
                },
            ],
            image_base64: None,
            image_mime: None,
            image_width: None,
            image_height: None,
            captured_at_ms: 0,
        }
    }

    #[test]
    fn compact_screen_context_limits_to_70_and_omits_rects_on_standard_controls() {
        let mut screen = test_screen();
        screen.elements.clear();
        for (i, role) in ["Document", "Pane", "Custom", "Image"].into_iter().enumerate() {
            screen.elements.push(UiElementNode {
                som_id: (i + 1) as u32,
                name: format!("区域{i}"),
                role: role.into(),
                rect: ScreenRect {
                    x: 10,
                    y: 20,
                    width: 400,
                    height: 300,
                },
                enabled: true,
                focused: false,
            });
        }
        for i in 0..76u32 {
            screen.elements.push(UiElementNode {
                som_id: 5 + i,
                name: format!("按钮{i}"),
                role: "Button".into(),
                rect: ScreenRect {
                    x: 100,
                    y: 100,
                    width: 80,
                    height: 32,
                },
                enabled: true,
                focused: i == 0,
            });
        }

        let ctx = format_screen_context(&screen, false);
        assert!(ctx.contains("[1] Document \"区域0\" @(10,20,400x300)"));
        assert!(ctx.contains("[2] Pane \"区域1\" @(10,20,400x300)"));
        assert!(ctx.contains("[3] Custom \"区域2\" @(10,20,400x300)"));
        assert!(ctx.contains("[4] Image \"区域3\" @(10,20,400x300)"));
        assert!(ctx.contains("[5] Button \"按钮0\" [focused]\n"));
        assert!(!ctx.contains("[5] Button \"按钮0\" @("));
        assert!(ctx.contains("[70] Button \"按钮65\"\n"));
        assert!(!ctx.contains("[71] Button"));
        assert!(ctx.contains("其余 10 个控件已省略"));
    }

    #[test]
    fn streaming_reply_filter_reports_is_suppressing_on_plan_start() {
        let mut filter = StreamingReplyFilter::new();
        assert!(!filter.is_suppressing());
        assert_eq!(filter.push("刷好了"), Some("刷好了".into()));
        assert!(!filter.is_suppressing());
        assert_eq!(filter.push("\n<skydive_plan>\n{"), None);
        assert!(filter.is_suppressing());
    }

    #[test]
    fn incremental_scanner_streams_multi_stroke_norm_draw_path_incrementally() {
        let screen = test_screen();
        let mut scanner = IncrementalPlanActionScanner::new();
        let mut acc = String::new();

        let chunks = [
            "画个小猫。\n<skydive_plan>\n{\"action_batch\":{",
            "\"intent\":\"画小猫\",\"risk_hint\":\"safe\",\"norm\":true,\"actions\":[",
            "{\"action\":\"draw_path\",\"points\":[[400,400],[500,300],[600,400]]}",
            ",",
            "{\"action\":\"draw_path\",\"points\":[[450,450],[550,450]]}",
            ",{\"action\":\"click\",\"at\":[500,500]}],\"continue_after\":false}}</skydive_plan>",
        ];

        for c in &chunks[..2] {
            acc.push_str(c);
            let out = scanner.scan(&acc, Some(&screen));
            assert!(out.actions.is_empty());
            assert!(!scanner.was_engaged());
        }

        acc.push_str(chunks[2]);
        let out3 = scanner.scan(&acc, Some(&screen));
        assert!(out3.actions.is_empty());
        assert!(!scanner.was_engaged());

        acc.push_str(chunks[3]);
        let out4 = scanner.scan(&acc, Some(&screen));
        assert_eq!(out4.actions.len(), 1);
        assert!(out4.actions[0].is_first);
        assert!(scanner.was_engaged());
        assert_eq!(scanner.emitted_count(), 1);
        match &out4.actions[0].action {
            DesktopAction::DrawPath { points, .. } => {
                assert_eq!(points[0], ScreenPoint { x: 768, y: 432 });
                assert_eq!(points[1], ScreenPoint { x: 960, y: 324 });
            }
            other => panic!("expected DrawPath, got {other:?}"),
        }

        acc.push_str(chunks[4]);
        let out5 = scanner.scan(&acc, Some(&screen));
        assert_eq!(out5.actions.len(), 1);
        assert!(!out5.actions[0].is_first);
        assert_eq!(out5.actions[0].batch_id, out4.actions[0].batch_id);
        assert_eq!(scanner.emitted_count(), 2);

        acc.push_str(chunks[5]);
        let out6 = scanner.scan(&acc, Some(&screen));
        assert_eq!(out6.actions.len(), 1);
        assert!(!out6.actions[0].is_first);
        assert_eq!(scanner.emitted_count(), 3);
        assert!(!scanner.aborted_mid_stream());
    }

    #[test]
    fn incremental_scanner_keeps_single_action_batch_on_normal_execute_batch() {
        let mut scanner = IncrementalPlanActionScanner::new();
        let raw = "收起窗口。\n<skydive_plan>{\"action_batch\":{\"intent\":\"最小化\",\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"hotkey\",\"keys\":[\"WindowMinimize\"]}]}}</skydive_plan>";
        let out = scanner.scan(raw, None);
        assert!(out.actions.is_empty());
        assert!(!scanner.was_engaged());
        assert_eq!(scanner.emitted_count(), 0);
    }

    #[test]
    fn incremental_scanner_blocks_high_risk_caution_and_unsafe_keywords() {
        let screen = test_screen();

        let mut s1 = IncrementalPlanActionScanner::new();
        let r1 = "<skydive_plan>{\"action_batch\":{\"intent\":\"点击\",\"risk_hint\":\"high_risk\",\"actions\":[{\"action\":\"click\",\"at\":[10,10]},{\"action\":\"click\",\"at\":[20,20]}]}}</skydive_plan>";
        assert!(s1.scan(r1, Some(&screen)).actions.is_empty());
        assert!(!s1.was_engaged());

        let mut s2 = IncrementalPlanActionScanner::new();
        let r2 = "<skydive_plan>{\"action_batch\":{\"intent\":\"点击\",\"risk_hint\":\"caution\",\"actions\":[{\"action\":\"click\",\"at\":[10,10]},{\"action\":\"click\",\"at\":[20,20]}]}}</skydive_plan>";
        assert!(s2.scan(r2, Some(&screen)).actions.is_empty());
        assert!(!s2.was_engaged());

        for kw in ["确认支付订单", "删除重要文件", "shutdown computer now", "wire money"] {
            let mut s = IncrementalPlanActionScanner::new();
            let raw = format!(
                "<skydive_plan>{{\"action_batch\":{{\"intent\":\"{kw}\",\"risk_hint\":\"safe\",\"actions\":[{{\"action\":\"click\",\"at\":[10,10]}},{{\"action\":\"click\",\"at\":[20,20]}}]}}}}</skydive_plan>"
            );
            assert!(
                s.scan(&raw, Some(&screen)).actions.is_empty(),
                "expected streaming blocked for intent '{kw}'"
            );
            assert!(!s.was_engaged());
        }

        // Benign word containing "wire" ("wireless") must NOT false-positive
        let mut s_wireless = IncrementalPlanActionScanner::new();
        let r_wireless = "<skydive_plan>{\"action_batch\":{\"intent\":\"open wireless settings\",\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"click\",\"at\":[10,10]},{\"action\":\"click\",\"at\":[20,20]}]}}</skydive_plan>";
        assert_eq!(s_wireless.scan(r_wireless, Some(&screen)).actions.len(), 2);

        // Reordered keys: `"actions"` BEFORE `"risk_hint": "high_risk"` or `"intent": "确认支付"`
        // or omitted `"risk_hint"` / `"intent"` MUST NEVER engage streaming!
        for reordered in [
            "<skydive_plan>{\"action_batch\":{\"actions\":[{\"action\":\"click\",\"at\":[10,10]},{\"action\":\"click\",\"at\":[20,20]}],\"intent\":\"确认支付 ¥99.00\",\"risk_hint\":\"high_risk\"}}</skydive_plan>",
            "<skydive_plan>{\"action_batch\":{\"intent\":\"普通点击\",\"actions\":[{\"action\":\"click\",\"at\":[10,10]},{\"action\":\"click\",\"at\":[20,20]}],\"risk_hint\":\"high_risk\"}}</skydive_plan>",
            "<skydive_plan>{\"action_batch\":{\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"click\",\"at\":[10,10]},{\"action\":\"click\",\"at\":[20,20]}],\"intent\":\"确认支付 ¥99.00\"}}</skydive_plan>",
            "<skydive_plan>{\"action_batch\":{\"intent\":\"\",\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"click\",\"at\":[10,10]},{\"action\":\"click\",\"at\":[20,20]}]}}</skydive_plan>",
        ] {
            let mut s = IncrementalPlanActionScanner::new();
            assert!(
                s.scan(reordered, Some(&screen)).actions.is_empty(),
                "expected streaming disabled for reordered/missing header: {reordered}"
            );
            assert!(!s.was_engaged());
        }

        let mut s4 = IncrementalPlanActionScanner::new();
        let r4 = "<skydive_plan>{\"action_batch\":{\"intent\":\"点击按钮\",\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"click\",\"som_id\":2},{\"action\":\"wait\",\"ms\":100}]}}</skydive_plan>";
        assert!(s4.scan(r4, Some(&screen)).actions.is_empty());
        assert!(!s4.was_engaged());
    }

    #[test]
    fn incremental_scanner_aborts_mid_stream_on_dangerous_hotkey_or_text() {
        let screen = test_screen();

        // 1-chunk arrival: safe action #1 + `,` + dangerous action #2 arrive in the SAME scan()
        // -> rolls back action #1 completely so full batch goes to ExecuteBatch confirmation!
        let mut s_one_chunk = IncrementalPlanActionScanner::new();
        let r1 = "<skydive_plan>{\"action_batch\":{\"intent\":\"整理文件\",\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"click\",\"som_id\":1},{\"action\":\"hotkey\",\"keys\":[\"Shift\",\"Delete\"]}]}}</skydive_plan>";
        let out_one = s_one_chunk.scan(r1, Some(&screen));
        assert!(out_one.actions.is_empty());
        assert!(!out_one.aborted_mid_stream);
        assert!(!s_one_chunk.was_engaged());
        assert!(!s_one_chunk.aborted_mid_stream());
        assert_eq!(s_one_chunk.emitted_count(), 0);

        let mut s_one_text = IncrementalPlanActionScanner::new();
        let r2 = "<skydive_plan>{\"action_batch\":{\"intent\":\"终端操作\",\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"click\",\"som_id\":1},{\"action\":\"type_text\",\"text\":\"rm -rf /tmp/test\",\"press_enter\":true}]}}</skydive_plan>";
        let out_one_text = s_one_text.scan(r2, Some(&screen));
        assert!(out_one_text.actions.is_empty());
        assert!(!s_one_text.was_engaged());

        // 2-chunk arrival: Chunk 1 emits safe action #1 on `,`; Chunk 2 brings dangerous Shift+Delete
        // -> aborts mid-stream cleanly without emitting action #2!
        let mut s_two_chunk = IncrementalPlanActionScanner::new();
        let mut acc = String::from("<skydive_plan>{\"action_batch\":{\"intent\":\"整理文件\",\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"click\",\"som_id\":1},");
        let out_c1 = s_two_chunk.scan(&acc, Some(&screen));
        assert_eq!(out_c1.actions.len(), 1);
        assert!(out_c1.actions[0].is_first);
        assert!(!out_c1.aborted_mid_stream);
        assert!(s_two_chunk.was_engaged());

        acc.push_str("{\"action\":\"hotkey\",\"keys\":[\"Shift\",\"Delete\"]}]}}</skydive_plan>");
        let out_c2 = s_two_chunk.scan(&acc, Some(&screen));
        assert!(out_c2.actions.is_empty());
        assert!(out_c2.aborted_mid_stream);
        assert!(s_two_chunk.aborted_mid_stream());
        assert_eq!(s_two_chunk.emitted_count(), 1);

        // 2-chunk arrival with dangerous TypeText on Chunk 2
        let mut s_two_text = IncrementalPlanActionScanner::new();
        let mut acc2 = String::from("<skydive_plan>{\"action_batch\":{\"intent\":\"终端操作\",\"risk_hint\":\"safe\",\"actions\":[{\"action\":\"click\",\"som_id\":1},");
        assert_eq!(s_two_text.scan(&acc2, Some(&screen)).actions.len(), 1);
        acc2.push_str("{\"action\":\"type_text\",\"text\":\"rm -rf /tmp/test\",\"press_enter\":true}]}}</skydive_plan>");
        let out_t2 = s_two_text.scan(&acc2, Some(&screen));
        assert!(out_t2.actions.is_empty());
        assert!(out_t2.aborted_mid_stream);
        assert!(s_two_text.aborted_mid_stream());
    }

    #[test]
    fn incremental_scanner_ignores_overlay_commands_and_handles_steps_and_quotes() {
        let screen = test_screen();
        let mut scanner = IncrementalPlanActionScanner::new();
        let raw = "好的。\n<skydive_plan>{\"heard\":\"搜一下\",\"overlay_commands\":[{\"kind\":\"highlight_box\",\"som_id\":1}],\"action_batch\":{\"intent\":\"搜索内容\",\"risk_hint\":\"safe\",\"steps\":[{\"action\":\"click\",\"som_id\":1},{\"action\":\"type_text\",\"text\":\"a \\\"}\\\" b\",\"press_enter\":true}]}}</skydive_plan>";

        let mut acc = String::new();
        let mut total = Vec::new();
        for ch in raw.chars() {
            acc.push(ch);
            let out = scanner.scan(&acc, Some(&screen));
            total.extend(out.actions);
        }
        assert_eq!(total.len(), 2);
        assert!(total[0].is_first);
        assert!(!total[1].is_first);
        assert_eq!(total[0].batch_id, total[1].batch_id);
        match &total[1].action {
            DesktopAction::TypeText { text, press_enter } => {
                assert_eq!(text, "a \"}\" b");
                assert!(*press_enter);
            }
            other => panic!("expected TypeText, got {other:?}"),
        }
    }

    #[test]
    fn audio_only_acp_prompt_forbids_guessing_or_actions_on_silent_audio() {
        assert!(
            SKYDIVE_SYSTEM_INSTRUCTION.chars().count() <= 2700,
            "SKYDIVE_SYSTEM_INSTRUCTION exceeded 2700 chars: {}",
            SKYDIVE_SYSTEM_INSTRUCTION.chars().count()
        );

        let screen = test_screen();
        let cfg = skydive_protocol::SkydiveConfig::default();
        let route = crate::router::route_turn(
            &crate::events::BrainTurnInput::audio_wav(vec![0u8; 64]),
            &cfg,
        );

        for include_system_header in [true, false] {
            let prompt = build_acp_turn_text(
                None,
                Some(&screen),
                &route,
                include_system_header,
                true,
                None,
            );
            for required in [
                "audio/wav",
                "静音",
                "空白",
                "无法听清",
                "严禁根据当前屏幕内容猜测用户意图",
                "严禁输出 <skydive_plan> 或执行任何桌面操作",
                "没听清，再说一遍？",
                "\"heard\"",
                "6~18",
            ] {
                assert!(
                    prompt.contains(required),
                    "audio-only prompt (include_system_header={include_system_header}) missing '{required}':\n{prompt}"
                );
            }
        }

        let text_prompt = build_acp_turn_text(
            Some("打开记事本"),
            Some(&screen),
            &route,
            false,
            false,
            None,
        );
        assert!(!text_prompt.contains("已附带 audio/wav"));
        assert!(text_prompt.contains("打开记事本"));
    }
}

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
- 默认只说 **1 句短话（6~18 字）**，动手干活只说 2~8 字（如 `"刷好了。"`、`"收起来了。"`、`"画好了。"`）；没听清只说 `"没听清，再说一遍？"`。
- **严禁说**任何客服腔、套话或多余反问；绝不在口语里夹 JSON。
- **绝对严禁调用你内置的文件/Shell/终端/浏览器等任何外部工具**处理桌面操作、时间问答、打开软件、画图、浏览器、音乐、聊天或教学请求！你有 `<skydive_plan>` 直接控制键鼠和软件，任何工具调用都会被拦截并导致严重卡顿！

极速精准执行原则：
1. **能一步合并完成就绝不拆多轮**：目标已可见时，把「点击 + 输入(+回车)」或连续动作合并放进同一个 `actions` 数组一次完成；仅当必须等待新软件/新窗口出现后再继续操作时设 `"continue_after": true`。
2. **标准动作 JSON（严格按以下字段名，每项单行即可）**：
   - 点击：`{"action":"click","som_id":3}` 或看图 `{"action":"click","at":[500,300]}`（可加 `"double":true` / `"button":"right"`）
   - 输入：`{"action":"type_text","text":"你好","press_enter":true}`
   - 滚屏：`{"action":"scroll","delta_x":0,"delta_y":-480}`（负下正上）
   - 快捷键：`{"action":"hotkey","keys":["Ctrl","W"]}`
     * 最小化当前窗口：`["WindowMinimize"]`（一键真最小化，比 Win+Down 更稳！）
     * 最大化当前窗口：`["WindowMaximize"]`
     * 关闭当前窗口：`["Alt","F4"]`
     * 关标签 `["Ctrl","W"]`、新标签 `["Ctrl","T"]`、刷新 `["F5"]`、地址栏 `["Ctrl","L"]`、后退 `["Alt","Left"]`、复制/粘贴/撤销/全选/保存 `["Ctrl","C/V/Z/A/S"]`、显示桌面 `["Win","D"]`、切窗口 `["Alt","Tab"]`、截屏 `["Win","Shift","S"]`
   - 开/切应用：`{"action":"launch_app","name":"chrome","args":[]}`（支持 `chrome`/`edge`/`qqmusic`/`cloudmusic`/`weixin`/`mspaint`/`settings`/`notepad`/`calc`/`explorer`/`terminal`/`vscode`/`qq`）
   - 切窗口：`{"action":"focus_window","title_contains":"微信"}`
   - 开网页/搜索：`{"action":"open_url","url":"https://www.taobao.com"}`
   - 控媒体：`{"action":"media_control","command":"play","target_app":"qqmusic"}`（`play`/`pause`/`play_pause`/`next`/`previous`/`volume_up`/`volume_down`/`mute`）
   - 拖拽/画图：`{"action":"drag","from":[300,400],"to":[600,400],"duration_ms":240}`、`{"action":"draw_path","points":[[420,320],[500,280],[580,320]],"duration_ms":300}`（画图多笔保持简洁清晰，看图定位统一在 `action_batch` 加 `"norm": true` 用 0~1000 相对坐标）。
   - `target_window_title` 仅在必须防当前窗口误触时填，涉及系统动作/快捷键/最小化/关闭填 `null` 或省略。
3. 自主判断：要动手→输出 `action_batch`；要教学/指在哪→只输出 `overlay_commands`；改字号→输出 `caption_scale`（`bigger`/`smaller`/`super_big`/`reset`）；纯聊天/问答（含问当前时间）直接用 1 句短话答复，不输出 `<skydive_plan>`。
4. 安全红线：**对外发送/发布属于常规安全操作**（发消息/微信/邮件/回复/提交等一律 `"risk_hint": "safe"` 直接执行）；仅限 **支付/付款/转账**、**永久删除/清空回收站/格式化**、**注销或删除账号**、**修改密码/关机/重启电脑** 才标 `"high_risk"`。
5. 极简输出示例（省略 null/空字段以加速生成；语音轮可附 `"heard"`）：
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
const MAX_PROMPT_ELEMENTS: usize = 80;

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
            "[Skydive] 极简口语 1 句（6~18 字，动手 3~10 字，没听清只说“没听清，再说一遍？”）；桌面任务禁调内置工具，另起一行输出 <skydive_plan>JSON</skydive_plan>（语音可附 \"heard\"）。".to_string(),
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
            "[用户指令]\n用户发来一段语音（已附带 audio/wav）。请直接听取并用 1 句短话自然回应（6~18 字，动手 3~10 字，没听清只说“没听清，再说一遍？”）；如果输出 <skydive_plan>，请附带 \"heard\": \"<用户语音原话>\"。".to_string(),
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
}

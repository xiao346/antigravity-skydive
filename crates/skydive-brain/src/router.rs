//! Intelligent intent router, zero-key image attachment optimizer,
//! caption-scale intent detector, and 3ms fast/deep model selector.

use crate::events::{BrainTurnInput, CaptionScaleDirective};
use skydive_protocol::{ScreenFrameSummary, SkydiveConfig};

/// Model speed/depth tier used for 3ms hot switching on `agy acp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelTier {
    /// Fast low-latency GUI actions, overlays, and snappy voice replies (`agy_fast_model`).
    Fast,
    /// Deep reasoning for coding, debugging, file edits, and terminal work (`agy_deep_model`).
    Deep,
}

/// Autonomous intent hint (never forces the user to toggle a manual Act/Guide switch!).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestedIntent {
    /// User wants the assistant to perform desktop actions directly.
    Act,
    /// User wants visual annotations/guidance on screen without moving their mouse.
    Guide,
    /// Heavy engineering task (coding, debugging, files, terminal) -> deep Antigravity model.
    CodeOrDeep,
    /// Conversational Q&A or screen explanation.
    Chat,
}

/// Routing decision computed before dispatching a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentRoute {
    pub intent: SuggestedIntent,
    pub model_tier: ModelTier,
    pub target_model_id: String,
    pub attach_image: bool,
    pub caption_scale: Option<CaptionScaleDirective>,
    pub pure_caption_scale: bool,
}

/// Detects an explicit caption-size directive from Chinese or English text.
pub fn detect_caption_scale(text: &str) -> Option<CaptionScaleDirective> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();

    // Never hijack audio volume commands ("音量大一点", "声音小一点", "volume up/down")
    // as subtitle font-size directives unless the user also explicitly mentions text/font/caption.
    const VOLUME_HINTS: &[&str] = &[
        "音量", "声音", "大声", "小声", "volume", "louder", "quieter", "softer", "sound", "audio",
    ];
    const TEXT_HINTS: &[&str] = &["字", "字幕", "文字", "font", "text", "caption"];
    let mentions_volume = VOLUME_HINTS
        .iter()
        .any(|p| trimmed.contains(p) || lower.contains(p));
    let mentions_text = TEXT_HINTS
        .iter()
        .any(|p| trimmed.contains(p) || lower.contains(p));
    if mentions_volume && !mentions_text {
        return None;
    }

    // SuperBig takes priority over Bigger because "超大" / "super big" contains "大" / "big".
    const SUPER_BIG_PATTERNS: &[&str] = &[
        "超大",
        "特大",
        "最大号",
        "最大字",
        "调到最大",
        "放到最大",
        "巨幕",
        "super big",
        "super large",
        "extra big",
        "extra large",
        "huge text",
        "huge font",
        "huge caption",
        "make it huge",
        "max size",
        "maximum size",
    ];
    if SUPER_BIG_PATTERNS
        .iter()
        .any(|p| trimmed.contains(p) || lower.contains(p))
        || lower == "huge"
        || trimmed == "最大"
    {
        return Some(CaptionScaleDirective::SuperBig);
    }

    // Reset size
    let is_reset_zh = (trimmed.contains("恢复") || trimmed.contains("重置"))
        && (trimmed.contains("大小") || trimmed.contains("字号") || trimmed.contains("默认"));
    const RESET_PATTERNS: &[&str] = &[
        "默认字号",
        "默认大小",
        "原来大小",
        "正常字号",
        "normal size",
        "default size",
        "reset size",
        "reset font",
        "reset caption",
    ];
    if is_reset_zh
        || RESET_PATTERNS
            .iter()
            .any(|p| trimmed.contains(p) || lower.contains(p))
    {
        return Some(CaptionScaleDirective::Reset);
    }

    // Bigger
    const BIGGER_PATTERNS: &[&str] = &[
        "字大一点",
        "字大点",
        "字再大",
        "字放大",
        "字变大",
        "字调大",
        "字太小",
        "大一点",
        "大一档",
        "再大点",
        "再大些",
        "放大字幕",
        "放大文字",
        "放大一点",
        "bigger",
        "larger",
        "increase font",
        "bigger text",
        "larger text",
        "scale up",
    ];
    if BIGGER_PATTERNS
        .iter()
        .any(|p| trimmed.contains(p) || lower.contains(p))
        || trimmed == "放大"
        || trimmed == "变大"
    {
        return Some(CaptionScaleDirective::Bigger);
    }

    // Smaller
    const SMALLER_PATTERNS: &[&str] = &[
        "字小一点",
        "字小点",
        "字再小",
        "字缩小",
        "字变小",
        "字调小",
        "字太大",
        "小一点",
        "小一档",
        "再小点",
        "再小些",
        "缩小字幕",
        "缩小文字",
        "缩小一点",
        "smaller",
        "decrease font",
        "smaller text",
        "scale down",
    ];
    if SMALLER_PATTERNS
        .iter()
        .any(|p| trimmed.contains(p) || lower.contains(p))
        || trimmed == "缩小"
        || trimmed == "变小"
    {
        return Some(CaptionScaleDirective::Smaller);
    }

    None
}

/// Returns `Some(directive)` if the entire user message is ONLY asking to resize the caption
/// (so we can satisfy it locally in <1ms without spending an LLM round-trip!).
pub fn is_pure_caption_scale_request(text: &str) -> Option<CaptionScaleDirective> {
    let directive = detect_caption_scale(text)?;
    let trimmed = text.trim();
    let lower = trimmed.to_lowercase();

    // If the prompt also asks for another task (multi-clause / desktop / coding verb),
    // let the LLM run while still applying the resize directive immediately.
    const OTHER_TASK_MARKERS: &[&str] = &[
        "顺便",
        "然后",
        "并且",
        "帮我点",
        "帮我开",
        "帮我找",
        "帮我写",
        "帮我改",
        "打开",
        "点击",
        "搜索",
        "发送",
        "教我",
        "看看",
        "代码",
        "报错",
        " and ",
        " then ",
        " also ",
        " open ",
        " click ",
        " show me",
        " help me",
        " fix ",
    ];
    if OTHER_TASK_MARKERS
        .iter()
        .any(|m| trimmed.contains(m) || lower.contains(m))
    {
        return None;
    }

    // Short standalone phrasing like "字大一点", "把字调超大", "make the caption super big please".
    if trimmed.chars().count() <= 24 {
        Some(directive)
    } else {
        None
    }
}

/// Returns true if the request involves coding, files, debugging, or terminal engineering work
/// and should hot-switch (3ms) to `agy_deep_model`.
pub fn is_deep_coding_task(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();

    const DEEP_KEYWORDS_ZH: &[&str] = &[
        "写代码",
        "改代码",
        "看代码",
        "查代码",
        "分析代码",
        "修报错",
        "修复报错",
        "修一下报错",
        "修这个报错",
        "修bug",
        "修 bug",
        "重构",
        "编译",
        "报错",
        "编译失败",
        "单元测试",
        "写个测试",
        "写个脚本",
        "写个函数",
        "改文件",
        "读文件",
        "删文件",
        "终端",
        "命令行",
        "仓库",
        "代码库",
        "架构",
        "性能瓶颈",
        "内存泄漏",
        "死锁",
        "sql",
        "接口设计",
    ];
    if DEEP_KEYWORDS_ZH
        .iter()
        .any(|k| trimmed.contains(k) || lower.contains(k))
    {
        return true;
    }

    const DEEP_KEYWORDS_EN: &[&str] = &[
        "refactor",
        "debug",
        "compile",
        "compiler",
        "stack trace",
        "stacktrace",
        "traceback",
        "exception",
        "segfault",
        "cargo ",
        "rustc",
        "npm ",
        "pnpm ",
        "yarn ",
        "pytest",
        "git ",
        "commit",
        "pull request",
        "dockerfile",
        "kubernetes",
        "typescript",
        "javascript",
        "python",
        "rust",
        "golang",
        "c++",
        "powershell",
        "bash",
        "terminal",
        "shell script",
        "fix this error",
        "fix the error",
        "fix this bug",
        "fix the bug",
        "write code",
        "edit file",
        "unit test",
        "code review",
        "algorithm",
    ];
    DEEP_KEYWORDS_EN.iter().any(|k| lower.contains(k))
}

/// Returns true if the user is asking for visual guidance/teaching rather than direct mouse control.
pub fn is_guide_request(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();

    const GUIDE_PATTERNS: &[&str] = &[
        "教我",
        "怎么点",
        "在哪点",
        "在哪里",
        "在哪儿",
        "哪个按钮",
        "指给我",
        "标出来",
        "圈出来",
        "高亮",
        "演示给我",
        "别帮我点",
        "我自己点",
        "一步步教",
        "怎么操作",
        "where is",
        "where do i click",
        "how do i",
        "show me where",
        "point to",
        "highlight",
        "guide me",
        "teach me",
        "don't click",
    ];
    GUIDE_PATTERNS
        .iter()
        .any(|p| trimmed.contains(p) || lower.contains(p))
}

/// Returns true if the user's text expresses drawing/painting/sketching intent
/// (without false-matching non-drawing compounds like "规划" or "计划").
pub fn has_drawing_intent(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();

    const DRAW_COMPOUNDS: &[&str] = &[
        "画板",
        "画图",
        "画个",
        "画只",
        "画一",
        "画画",
        "画布",
        "画条",
        "画圆",
        "画方",
        "画线",
        "画笔",
        "绘画",
        "涂鸦",
        "素描",
        "帮我画",
        "给我画",
        "来画",
        "再画",
        "接着画",
        "继续画",
        "画出来",
        "画上",
        "mspaint",
        "draw",
        "paint",
        "sketch",
        "canvas",
        "doodle",
    ];
    if DRAW_COMPOUNDS
        .iter()
        .any(|p| trimmed.contains(p) || lower.contains(p))
    {
        return true;
    }

    // Handle bare "画" (e.g. "画太阳", "画猫", "画笑脸") while excluding planning words.
    if trimmed.contains('画') {
        const NON_DRAW_HUA: &[&str] = &[
            "规划", "计划", "策划", "筹划", "企划", "刻画", "动画", "漫画", "画面", "壁画",
            "挂画", "名画", "电影画面",
        ];
        let mut cleaned = trimmed.to_string();
        for ignore in NON_DRAW_HUA {
            cleaned = cleaned.replace(ignore, "");
        }
        return cleaned.contains('画');
    }

    false
}

/// Returns true if the user asks the assistant to actively perform desktop actions.
pub fn is_act_request(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if has_drawing_intent(trimmed) {
        return true;
    }
    let lower = trimmed.to_lowercase();

    const ACT_PATTERNS: &[&str] = &[
        "帮我",
        "替我",
        "点击",
        "点一下",
        "点开",
        "打开",
        "关闭",
        "关掉",
        "输入",
        "打字",
        "发送",
        "发过去",
        "发给",
        "发一句",
        "发条",
        "发个",
        "搜索",
        "搜一下",
        "查一下",
        "筛选",
        "过滤",
        "未读",
        "滚下去",
        "向下滚",
        "向上滚",
        "翻页",
        "切换",
        "切到",
        "切回",
        "重试",
        "选中",
        "勾选",
        "取消勾选",
        "复制",
        "粘贴",
        "保存",
        "改设置",
        "调一下",
        "拖动",
        "拖拽",
        "拉动",
        "播放",
        "点播",
        "放首歌",
        "放一首",
        "click",
        "open ",
        "close ",
        "type ",
        "enter ",
        "press ",
        "scroll ",
        "search ",
        "send ",
        "switch to",
        "select ",
        "check ",
        "fill ",
        "submit",
        "go to ",
        "navigate",
        "drag",
        "play ",
    ];
    ACT_PATTERNS
        .iter()
        .any(|p| trimmed.contains(p) || lower.contains(p))
}

/// Returns true if the user's request requires inspecting actual pixels/visual layout
/// rather than relying solely on the UI Automation element list.
pub fn needs_visual_inspection(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if has_drawing_intent(trimmed) {
        return true;
    }
    let lower = trimmed.to_lowercase();

    const VISUAL_PATTERNS: &[&str] = &[
        "看图",
        "截图",
        "屏幕上",
        "画面",
        "图片",
        "照片",
        "图表",
        "曲线",
        "颜色",
        "红色",
        "蓝色",
        "绿色",
        "黄色",
        "图标",
        "长什么样",
        "排版",
        "布局",
        "设计",
        "好不好看",
        "右上角",
        "左上角",
        "右下角",
        "左下角",
        "中间那个",
        "旁边那个",
        "这个弹窗",
        "报错截图",
        "翻译屏幕",
        "读一下屏幕",
        "上面写了什么",
        "画板",
        "画图",
        "画个",
        "播放",
        "点播",
        "歌曲",
        "歌单",
        "look at",
        "what's on",
        "what is on",
        "on my screen",
        "screenshot",
        "image",
        "picture",
        "photo",
        "chart",
        "graph",
        "color",
        "icon",
        "layout",
        "design",
        "visual",
        "top right",
        "top left",
        "bottom right",
        "bottom left",
        "read the screen",
        "what does it say",
        "play song",
    ];
    VISUAL_PATTERNS
        .iter()
        .any(|p| trimmed.contains(p) || lower.contains(p))
}

/// Returns `true` when the user's request is a short, self-contained keyboard/scroll/tab/window/
/// media operation that NEVER needs screen pixels (so it skips the +2s JPEG upload cleanly!).
///
/// Crucially returns `false` for:
/// - Multi-step autonomous continuations (`"上一步已完成..."`) and verification retries (`"刚执行「..."`),
/// - Compound requests (`"打开微信给置顶联系人发消息"`, `"打开淘宝搜索外套"`),
/// - Any prompt referring to clicking/dragging/typing/selecting/reading on-screen targets!
pub fn is_pixel_free_action_prompt(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("上一步已完成")
        || trimmed.starts_with("刚执行「")
        || trimmed.chars().count() > 14
        || needs_visual_inspection(trimmed)
        || is_guide_request(trimmed)
    {
        return false;
    }
    let lower = trimmed.to_lowercase();

    // Any request referring to on-screen targets, multi-step chains, messaging, searching, or
    // dialogs genuinely benefits from visual pixels when UIA is sparse.
    const NEEDS_TARGET_OR_COMPOUND: &[&str] = &[
        "点击", "点一下", "点开", "点那个", "拖动", "拖拽", "拉动", "找到", "选中", "勾选",
        "取消勾选", "发给", "给", "发一个", "发消息", "回复", "填一下", "写进", "看看",
        "这是什么", "什么内容", "搜索", "搜一下", "查一下", "挑", "找", "然后", "接着",
        "并且", "顺便", "不保存", "微信", "淘宝", "京东", "抖音", "B站", "b站",
        "click", "drag", "select ", "check ", "find ", "read ", "what is ", "search ", "send ",
        "then ", " and ",
    ];
    if NEEDS_TARGET_OR_COMPOUND
        .iter()
        .any(|m| trimmed.contains(m) || lower.contains(m))
    {
        return false;
    }

    const PIXEL_FREE_INTENTS: &[&str] = &[
        "往下滚", "向上滚", "向下滚", "往上滚", "往下滑", "往上滑", "下滑", "上滑", "翻页",
        "滚到底", "回顶部", "回到顶部", "滚到顶部", "滚到底部", "刷新", "重新加载",
        "新建标签", "新开标签", "关闭标签", "关掉标签", "关闭当前标签", "关掉当前标签",
        "关闭这个标签", "关掉这个标签", "恢复标签", "切换标签", "下个标签",
        "下一个标签", "上个标签", "上一个标签", "后退", "前进", "上一页", "下一页", "返回上一页",
        "复制", "粘贴", "剪切", "撤销", "撤回", "重做", "全选", "全屏", "最小化", "最小号",
        "最大化", "回到桌面", "显示桌面", "返回桌面", "切换窗口", "切窗口", "截屏", "暂停",
        "下一首", "上一首", "静音", "音量", "声音",
        "scroll ", "page down", "page up", "refresh", "reload", "new tab", "close tab",
        "next tab", "prev tab", "go back", "go forward", "copy", "paste", "cut", "undo",
        "redo", "select all", "fullscreen", "minimize", "maximize", "show desktop",
        "switch window", "alt tab",
    ];
    PIXEL_FREE_INTENTS
        .iter()
        .any(|m| trimmed.contains(m) || lower.contains(m))
}

fn contains_ascii_word(haystack_lower: &str, word: &str) -> bool {
    let bytes = haystack_lower.as_bytes();
    let wlen = word.len();
    if wlen == 0 || bytes.len() < wlen {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = haystack_lower[start..].find(word) {
        let idx = start + rel;
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let end = idx + wlen;
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Returns `true` when `foreground_title` belongs to a web browser, Electron/chat app,
/// media player, or rich web application whose UI Automation tree often exposes >= 8 chrome
/// controls (tabs, address bar, toolbar) while hiding the actual page or chat canvas.
pub fn is_browser_or_rich_ui_window(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();

    const RICH_UI_TITLE_MARKERS: &[&str] = &[
        // Browsers
        "microsoft edge",
        "google chrome",
        "chrome",
        "chromium",
        "firefox",
        "vivaldi",
        "safari",
        "浏览器",
        "夸克",
        // Chat / IM / Electron collaboration apps
        "微信",
        "wechat",
        "企业微信",
        "wecom",
        "飞书",
        "feishu",
        "钉钉",
        "dingtalk",
        "telegram",
        "discord",
        "microsoft teams",
        "notion",
        "obsidian",
        "figma",
        // Music & media rich-UI apps
        "网易云",
        "cloudmusic",
        "qq音乐",
        "qqmusic",
        "酷狗",
        "酷我",
        "spotify",
        "汽水音乐",
        "剪映",
        "爱奇艺",
        "腾讯视频",
        "优酷",
        // Common web apps / sites (also covers PWAs or truncated browser titles)
        "gmail",
        "outlook",
        "邮箱",
        "收件箱",
        "youtube",
        "bilibili",
        "b站",
        "哔哩哔哩",
        "抖音",
        "douyin",
        "tiktok",
        "小红书",
        "微博",
        "知乎",
        "淘宝",
        "天猫",
        "京东",
        "拼多多",
        "美团",
        "携程",
        "github",
        "chatgpt",
        "claude",
        "deepseek",
        "twitter",
        "x.com",
    ];

    if RICH_UI_TITLE_MARKERS
        .iter()
        .any(|m| trimmed.contains(m) || lower.contains(m))
    {
        return true;
    }

    // Word-bounded ASCII browser/app markers so "Knowledge" / "Operation" never false-match.
    const WORD_BOUNDED_MARKERS: &[&str] = &["edge", "brave", "opera", "lark", "slack", "qq"];
    if WORD_BOUNDED_MARKERS
        .iter()
        .any(|w| contains_ascii_word(&lower, w))
    {
        return true;
    }

    // Match X (formerly Twitter) page titles like "Home / X", "Explore / X", or bare "X"
    // without false-matching unrelated words containing 'x' (e.g. "Explorer", "Excel").
    lower == "x"
        || lower.ends_with(" / x")
        || lower.contains(" / x ")
        || lower.contains(" / x -")
        || lower.ends_with(" - x")
        || lower.starts_with("x - ")
        || lower.starts_with("x / ")
}

/// Zero-key speed optimizer:
/// Decides whether to attach the SoM JPEG screenshot or send a lightweight text-only prompt (~2.3s).
pub fn should_attach_image(
    text: Option<&str>,
    screen: Option<&ScreenFrameSummary>,
    has_audio: bool,
) -> bool {
    let Some(frame) = screen else {
        return false;
    };
    let has_image = frame
        .image_base64
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !has_image {
        return false;
    }

    // If the user spoke an audio clip without pre-transcribed text, attach the screenshot so
    // any visual deictic reference ("点那个图标" / "这个报错") works on the very first turn.
    let Some(prompt) = text.map(str::trim).filter(|s| !s.is_empty()) else {
        return has_audio
            || is_browser_or_rich_ui_window(&frame.foreground_title)
            || frame.elements.len() < 8;
    };

    // Autonomous continuation steps ("上一步已完成...") & visual verification retries
    // ("刚执行「...") MUST ALWAYS see the freshly captured screen pixels!
    if prompt.starts_with("上一步已完成") || prompt.starts_with("刚执行「") {
        return true;
    }

    // Visual queries always attach the screenshot.
    if needs_visual_inspection(prompt) {
        return true;
    }

    // Pure deep coding tasks rarely need desktop pixels unless visual keywords matched above.
    if is_deep_coding_task(prompt) {
        return false;
    }

    // Short, self-contained keyboard/scroll/tab/window/media intents skip the +2s screenshot!
    if is_pixel_free_action_prompt(prompt) {
        return false;
    }

    // Browsers & rich-UI apps (Edge/Chrome/WeChat/Electron/web apps) expose >= 8 toolbar/tab
    // UIA chrome controls even when the webpage/chat canvas has zero UIA controls -> ALWAYS
    // attach the screenshot so the brain is never blind!
    if is_browser_or_rich_ui_window(&frame.foreground_title) {
        return true;
    }

    // Sparse accessibility tree (canvas app, media player, custom UI) -> need pixels!
    if frame.elements.len() < 5 {
        return true;
    }

    // Simple native desktop app with rich UI Automation tree (>= 5 controls):
    // only skip JPEG upload when the prompt genuinely mentions a known UIA element by name!
    if is_act_request(prompt) || is_guide_request(prompt) {
        let lower_prompt = prompt.to_lowercase();
        let mentions_known_element = frame.elements.iter().any(|el| {
            let name = el.name.trim();
            name.chars().count() >= 2
                && (prompt.contains(name) || lower_prompt.contains(&name.to_lowercase()))
        });
        if mentions_known_element {
            return false;
        }
        return true;
    }

    // General screen Q&A with no explicit UI control reference benefits from visual context.
    true
}

/// Computes the complete routing decision for an incoming turn.
pub fn route_turn(input: &BrainTurnInput, cfg: &SkydiveConfig) -> IntentRoute {
    let text = input.text.as_deref().unwrap_or("").trim();
    let has_audio = input.audio_wav.as_ref().is_some_and(|b| !b.is_empty());

    let caption_scale = if !text.is_empty() {
        detect_caption_scale(text)
    } else {
        None
    };
    let pure_caption_scale = !has_audio && is_pure_caption_scale_request(text).is_some();

    let (intent, model_tier) = if !text.is_empty() && is_deep_coding_task(text) {
        (SuggestedIntent::CodeOrDeep, ModelTier::Deep)
    } else if !text.is_empty() && is_guide_request(text) {
        (SuggestedIntent::Guide, ModelTier::Fast)
    } else if !text.is_empty() && is_act_request(text) {
        (SuggestedIntent::Act, ModelTier::Fast)
    } else {
        (SuggestedIntent::Chat, ModelTier::Fast)
    };

    let target_model_id = match model_tier {
        ModelTier::Fast => {
            if cfg.agy_fast_model.trim().is_empty() {
                "gemini-4-hydrogen-low".to_string()
            } else {
                cfg.agy_fast_model.clone()
            }
        }
        ModelTier::Deep => {
            if cfg.agy_deep_model.trim().is_empty() {
                "gemini-4-neon-high".to_string()
            } else {
                cfg.agy_deep_model.clone()
            }
        }
    };

    let attach_image = if pure_caption_scale {
        false
    } else {
        should_attach_image(
            if text.is_empty() { None } else { Some(text) },
            input.screen.as_ref(),
            has_audio,
        )
    };

    IntentRoute {
        intent,
        model_tier,
        target_model_id,
        attach_image,
        caption_scale,
        pure_caption_scale,
    }
}

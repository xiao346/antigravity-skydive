//! Skydive-standard instant local fast-path (<30ms acknowledge-first + act-simultaneously)
//! and natural, zero-robotic intent-specific acknowledgments for cloud LLM turns.

use crate::events::CaptionScaleDirective;
use crate::memory::{detect_memory_command, preferred_music_app_from_prefs};
use crate::router::{
    detect_caption_scale, has_drawing_intent, is_deep_coding_task, is_guide_request,
    is_pure_caption_scale_request,
};
use skydive_protocol::{ActionBatch, DesktopAction, MediaCommand, RiskLevel};
use url::Url;
use uuid::Uuid;

/// Immediate local execution plan resolved in <1ms without waiting for a cloud LLM round-trip.
#[derive(Debug, Clone)]
pub struct FastActionPlan {
    /// Crisp, warm, human spoken & caption reply emitted immediately while actions run concurrently.
    pub instant_reply: String,
    /// Desktop action batch executed right away (may set `continue_after = true` for multi-step handoff).
    pub batch: ActionBatch,
    /// Optional piggybacked caption scale directive if user requested one in the same utterance.
    pub caption_scale: Option<CaptionScaleDirective>,
}

fn make_fast_batch(
    intent: impl Into<String>,
    actions: Vec<DesktopAction>,
    continue_after: bool,
) -> ActionBatch {
    ActionBatch {
        batch_id: Uuid::new_v4().to_string(),
        intent: intent.into(),
        target_window_title: None,
        actions,
        risk_hint: RiskLevel::Safe,
        continue_after,
    }
}

fn build_plan(
    instant_reply: impl Into<String>,
    intent: impl Into<String>,
    actions: Vec<DesktopAction>,
    continue_after: bool,
    caption_scale: Option<CaptionScaleDirective>,
) -> FastActionPlan {
    FastActionPlan {
        instant_reply: instant_reply.into(),
        batch: make_fast_batch(intent, actions, continue_after),
        caption_scale,
    }
}

const TRIM_CHARS: &[char] = &[
    ' ', '\t', '\n', '\r', '。', '！', '？', '.', '!', '?', '，', ',', '~', '～', '、', '“', '”',
    '"', '\'',
];

/// Strips polite prefixes/suffixes and punctuation while keeping the core command intact.
fn normalize_command(raw: &str) -> String {
    let mut s = raw.trim().trim_matches(TRIM_CHARS).to_string();

    const PREFIXES_ZH: &[&str] = &[
        "麻烦你帮我",
        "麻烦帮我",
        "请你帮我",
        "请帮我",
        "能不能帮我",
        "可不可以帮我",
        "可以帮我",
        "能帮我",
        "快帮我",
        "马上帮我",
        "立刻帮我",
        "现在帮我",
        "你帮我",
        "帮我",
        "给我",
        "替我",
        "麻烦你",
        "麻烦",
        "请你",
        "请",
        "我要",
        "我想",
        "能不能",
        "可不可以",
        "可以",
        "立刻",
        "马上",
        "现在",
        "先",
        "快",
        "顺便",
        "那你",
        "你就",
    ];
    const PREFIXES_EN: &[&str] = &[
        "hey skydive ",
        "skydive ",
        "could you please ",
        "can you please ",
        "please ",
        "could you ",
        "can you ",
        "would you ",
        "help me ",
        "i want to ",
        "go ahead and ",
    ];

    loop {
        let mut changed = false;
        let trimmed = s.trim().trim_matches(TRIM_CHARS);
        if trimmed.len() != s.len() {
            s = trimmed.to_string();
            changed = true;
        }
        for p in PREFIXES_ZH {
            if let Some(rest) = s.strip_prefix(p) {
                let candidate = rest.trim().trim_matches(TRIM_CHARS);
                if !candidate.is_empty() {
                    s = candidate.to_string();
                    changed = true;
                    break;
                }
            }
        }
        if changed {
            continue;
        }
        let lower = s.to_lowercase();
        for p in PREFIXES_EN {
            if lower.starts_with(p) {
                let candidate = s[p.len()..].trim().trim_matches(TRIM_CHARS);
                if !candidate.is_empty() {
                    s = candidate.to_string();
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }

    const SUFFIXES_ZH: &[&str] = &[
        "谢谢你",
        "谢谢",
        "好不好",
        "行不行",
        "可以吗",
        "好吗",
        "一下下",
        "一下",
        "吧",
        "呀",
        "啊",
        "嘛",
        "哦",
        "噢",
        "啦",
        "咯",
        "呢",
        "吗",
    ];
    const SUFFIXES_EN: &[&str] = &[" thank you", " thanks", " please", " right now", " now"];

    loop {
        let mut changed = false;
        let trimmed = s.trim().trim_matches(TRIM_CHARS);
        if trimmed.len() != s.len() {
            s = trimmed.to_string();
            changed = true;
        }
        for suf in SUFFIXES_ZH {
            if let Some(head) = s.strip_suffix(suf) {
                let candidate = head.trim().trim_matches(TRIM_CHARS);
                if *suf == "一下"
                    && matches!(
                        candidate,
                        "停" | "先停" | "搜" | "搜索" | "查" | "百度" | "谷歌"
                    )
                {
                    continue;
                }
                if !candidate.is_empty() {
                    s = candidate.to_string();
                    changed = true;
                    break;
                }
            }
        }
        if changed {
            continue;
        }
        let lower = s.to_lowercase();
        for suf in SUFFIXES_EN {
            if lower.ends_with(suf) {
                let keep_len = s.len() - suf.len();
                let candidate = s[..keep_len].trim().trim_matches(TRIM_CHARS);
                if !candidate.is_empty() {
                    s = candidate.to_string();
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }

    s
}

/// Checks if the utterance is asking a question/teaching/explanation rather than executing an action.
fn is_question_or_guide(raw: &str) -> bool {
    if is_guide_request(raw) {
        return true;
    }
    let lower = raw.to_lowercase();
    const QUESTION_MARKERS: &[&str] = &[
        "怎么",
        "如何",
        "为什么",
        "啥意思",
        "什么意思",
        "是什么",
        "是不是",
        "有没有",
        "能否解释",
        "介绍一下",
        "告诉我",
        "how to ",
        "how do ",
        "what is ",
        "why ",
        "explain ",
    ];
    QUESTION_MARKERS
        .iter()
        .any(|m| raw.contains(m) || lower.contains(m))
}

/// Checks if the utterance explicitly negates or asks to close/uninstall rather than open/play.
fn has_negative_or_close_intent(raw: &str) -> bool {
    let lower = raw.to_lowercase();
    const NEGATIVES: &[&str] = &[
        "不要",
        "别打开",
        "别开",
        "别播",
        "别听",
        "不用打开",
        "不需要",
        "别帮我",
        "关闭",
        "关掉",
        "退出",
        "卸载",
        "删除",
        "don't ",
        "do not ",
        "close ",
        "quit ",
        "exit ",
        "uninstall ",
    ];
    NEGATIVES
        .iter()
        .any(|m| raw.contains(m) || lower.contains(m))
}

/// Strips optional Chinese/English caption-scale prefix clause if the user combined
/// e.g. "字大一点，顺便打开浏览器" -> returns (remaining_command, Some(Bigger)).
fn strip_leading_caption_clause(raw: &str) -> (&str, Option<CaptionScaleDirective>) {
    let scale = detect_caption_scale(raw);
    if scale.is_none() {
        return (raw, None);
    }
    for sep in ['，', ',', '、', '；', ';', '。'] {
        if let Some((head, tail)) = raw.split_once(sep) {
            if detect_caption_scale(head).is_some() && !tail.trim().is_empty() {
                return (tail.trim(), scale);
            }
        }
    }
    if let Some((_, tail)) = raw.split_once("顺便") {
        if !tail.trim().is_empty() {
            return (tail.trim(), scale);
        }
    }
    (raw, scale)
}

fn try_media_controls(
    cmd: &str,
    lower: &str,
    raw: &str,
    preferred_music: Option<&'static str>,
    caption_scale: Option<CaptionScaleDirective>,
) -> Option<FastActionPlan> {
    // 1. Pause / stop playback (explicit Pause avoids toggling a paused player back ON)
    if !raw.contains("不要暂停") && !raw.contains("别暂停") {
        const PAUSE_EXACT: &[&str] = &[
            "暂停",
            "暂停音乐",
            "暂停播放",
            "暂停歌",
            "暂停歌曲",
            "停止播放",
            "停止音乐",
            "停一下",
            "把音乐停了",
            "把歌停了",
            "别放了",
            "别放歌了",
            "别放歌",
            "不要放歌",
            "音乐暂停",
            "歌停了",
            "pause",
            "pause music",
            "pause playback",
            "stop music",
            "stop playing",
            "stop the music",
        ];
        if PAUSE_EXACT.contains(&lower) || PAUSE_EXACT.contains(&cmd) {
            return Some(build_plan(
                "停了。",
                "暂停播放",
                vec![DesktopAction::MediaControl {
                    command: MediaCommand::Pause,
                    target_app: None,
                }],
                false,
                caption_scale,
            ));
        }
    }

    // 2. Mute / unmute (checked before general "关闭" guard so "关闭声音" works)
    const MUTE_EXACT: &[&str] = &[
        "静音",
        "开启静音",
        "打开静音",
        "关闭声音",
        "关掉声音",
        "把声音关了",
        "mute",
        "mute audio",
        "mute volume",
        "toggle mute",
    ];
    if MUTE_EXACT.contains(&lower) || MUTE_EXACT.contains(&cmd) {
        return Some(build_plan(
            "静音了。",
            "切换系统静音",
            vec![DesktopAction::MediaControl {
                command: MediaCommand::Mute,
                target_app: None,
            }],
            false,
            caption_scale,
        ));
    }

    const UNMUTE_EXACT: &[&str] = &[
        "取消静音",
        "解除静音",
        "关闭静音",
        "打开声音",
        "恢复声音",
        "unmute",
        "unmute audio",
        "unmute volume",
    ];
    if UNMUTE_EXACT.contains(&lower) || UNMUTE_EXACT.contains(&cmd) {
        return Some(build_plan(
            "声音恢复了。",
            "取消系统静音",
            vec![DesktopAction::MediaControl {
                command: MediaCommand::Mute,
                target_app: None,
            }],
            false,
            caption_scale,
        ));
    }

    // 3. Next track (targeted at music players so browser videos aren't skipped by mistake)
    const NEXT_EXACT: &[&str] = &[
        "下一首",
        "下一曲",
        "下首歌",
        "切歌",
        "切一首",
        "切下一首",
        "换一首",
        "换首歌",
        "换一首歌",
        "跳过这首",
        "跳过",
        "next",
        "next song",
        "next track",
        "skip",
        "skip song",
        "skip track",
    ];
    if NEXT_EXACT.contains(&lower) || NEXT_EXACT.contains(&cmd) {
        return Some(build_plan(
            "下一首。",
            "切换下一首歌曲",
            vec![DesktopAction::MediaControl {
                command: MediaCommand::Next,
                target_app: Some("music".to_string()),
            }],
            false,
            caption_scale,
        ));
    }

    // 4. Previous track
    const PREV_EXACT: &[&str] = &[
        "上一首",
        "上一曲",
        "上首歌",
        "前一首",
        "回到上一首",
        "切回上一首",
        "切上一首",
        "previous",
        "prev",
        "prev song",
        "previous song",
        "previous track",
        "last song",
    ];
    if PREV_EXACT.contains(&lower) || PREV_EXACT.contains(&cmd) {
        return Some(build_plan(
            "上一首。",
            "切换上一首歌曲",
            vec![DesktopAction::MediaControl {
                command: MediaCommand::Previous,
                target_app: Some("music".to_string()),
            }],
            false,
            caption_scale,
        ));
    }

    // 5. Volume up (3x steps so the change is clearly audible)
    const VOL_UP_EXACT: &[&str] = &[
        "音量大一点",
        "音量大点",
        "音量再大一点",
        "声音大一点",
        "声音大点",
        "声音再大一点",
        "调大音量",
        "增大音量",
        "加大音量",
        "调高音量",
        "把音量调大",
        "把声音调大",
        "音量调大",
        "音量调高",
        "声音调大",
        "声音调高",
        "音量加",
        "音量放大",
        "大声一点",
        "大声点",
        "响一点",
        "volume up",
        "turn up volume",
        "turn up the volume",
        "louder",
        "increase volume",
        "raise volume",
    ];
    if VOL_UP_EXACT.contains(&lower) || VOL_UP_EXACT.contains(&cmd) {
        return Some(build_plan(
            "声音大了。",
            "调大系统音量",
            vec![
                DesktopAction::MediaControl {
                    command: MediaCommand::VolumeUp,
                    target_app: None,
                },
                DesktopAction::MediaControl {
                    command: MediaCommand::VolumeUp,
                    target_app: None,
                },
                DesktopAction::MediaControl {
                    command: MediaCommand::VolumeUp,
                    target_app: None,
                },
            ],
            false,
            caption_scale,
        ));
    }

    // 6. Volume down (3x steps)
    const VOL_DOWN_EXACT: &[&str] = &[
        "音量小一点",
        "音量小点",
        "音量再小一点",
        "声音小一点",
        "声音小点",
        "声音再小一点",
        "调小音量",
        "减小音量",
        "降低音量",
        "调低音量",
        "把音量调小",
        "把声音调小",
        "音量调小",
        "音量调低",
        "声音调小",
        "声音调低",
        "音量减",
        "小声一点",
        "小声点",
        "轻一点",
        "volume down",
        "turn down volume",
        "turn down the volume",
        "quieter",
        "softer",
        "decrease volume",
        "lower volume",
    ];
    if VOL_DOWN_EXACT.contains(&lower) || VOL_DOWN_EXACT.contains(&cmd) {
        return Some(build_plan(
            "声音小了。",
            "调小系统音量",
            vec![
                DesktopAction::MediaControl {
                    command: MediaCommand::VolumeDown,
                    target_app: None,
                },
                DesktopAction::MediaControl {
                    command: MediaCommand::VolumeDown,
                    target_app: None,
                },
                DesktopAction::MediaControl {
                    command: MediaCommand::VolumeDown,
                    target_app: None,
                },
            ],
            false,
            caption_scale,
        ));
    }

    // 7. Resume / generic bare play (targeted Play so already-playing music never gets paused!)
    const RESUME_EXACT: &[&str] = &[
        "继续播放",
        "继续放",
        "继续放歌",
        "继续听",
        "恢复播放",
        "继续音乐",
        "开始播放",
        "播放",
        "resume",
        "resume music",
        "resume playback",
        "unpause",
        "play",
    ];
    if RESUME_EXACT.contains(&lower) || RESUME_EXACT.contains(&cmd) {
        let target = preferred_music.unwrap_or("music").to_string();
        return Some(build_plan(
            "继续放了。",
            "继续播放音乐",
            vec![DesktopAction::MediaControl {
                command: MediaCommand::Play,
                target_app: Some(target),
            }],
            false,
            caption_scale,
        ));
    }

    None
}

fn try_play_music(
    cmd: &str,
    lower: &str,
    preferred_music: Option<&'static str>,
    caption_scale: Option<CaptionScaleDirective>,
) -> Option<FastActionPlan> {
    // Explicit NetEase generic play
    const GENERIC_PLAY_NETEASE: &[&str] = &[
        "用网易云放首歌",
        "在网易云放首歌",
        "网易云放首歌",
        "网易云播放音乐",
        "网易云播放",
    ];
    if GENERIC_PLAY_NETEASE.contains(&lower) || GENERIC_PLAY_NETEASE.contains(&cmd) {
        return Some(build_plan(
            "放歌了。",
            "打开网易云音乐并开始播放",
            vec![
                DesktopAction::LaunchApp {
                    name: "cloudmusic".to_string(),
                    args: vec![],
                },
                DesktopAction::Wait { ms: 110 },
                DesktopAction::MediaControl {
                    command: MediaCommand::Play,
                    target_app: Some("cloudmusic".to_string()),
                },
            ],
            false,
            caption_scale,
        ));
    }

    // Explicit QQMusic generic play
    const GENERIC_PLAY_EXPLICIT_QQ: &[&str] = &[
        "用qq音乐放首歌",
        "在qq音乐放首歌",
        "qq音乐放首歌",
        "qq音乐播放",
    ];
    if GENERIC_PLAY_EXPLICIT_QQ.contains(&lower) || GENERIC_PLAY_EXPLICIT_QQ.contains(&cmd) {
        return Some(build_plan(
            "放歌了。",
            "打开QQ音乐并开始播放",
            vec![
                DesktopAction::LaunchApp {
                    name: "qqmusic".to_string(),
                    args: vec![],
                },
                DesktopAction::Wait { ms: 110 },
                DesktopAction::MediaControl {
                    command: MediaCommand::Play,
                    target_app: Some("qqmusic".to_string()),
                },
            ],
            false,
            caption_scale,
        ));
    }

    // Generic music playback -> respects remembered music preference (defaulting to qqmusic)
    // and uses targeted MediaCommand::Play so Edge/Douyin tabs are NEVER accidentally toggled!
    const GENERIC_PLAY_ANY: &[&str] = &[
        "放首歌",
        "放一首歌",
        "放首音乐",
        "放点歌",
        "放点音乐",
        "放音乐",
        "播放音乐",
        "播放歌曲",
        "播放一首歌",
        "播放首歌",
        "播放点音乐",
        "来首歌",
        "来一首歌",
        "来首音乐",
        "来点音乐",
        "来点歌",
        "听首歌",
        "听一首歌",
        "听音乐",
        "听点音乐",
        "听点歌",
        "听歌",
        "开音乐",
        "打开音乐",
        "play music",
        "play a song",
        "play some music",
        "start music",
    ];
    if GENERIC_PLAY_ANY.contains(&lower) || GENERIC_PLAY_ANY.contains(&cmd) {
        let app_name = preferred_music.unwrap_or("qqmusic");
        let label = if app_name == "cloudmusic" {
            "网易云音乐"
        } else {
            "QQ音乐"
        };
        return Some(build_plan(
            "放歌了。",
            format!("打开{label}并开始播放"),
            vec![
                DesktopAction::LaunchApp {
                    name: app_name.to_string(),
                    args: vec![],
                },
                DesktopAction::Wait { ms: 110 },
                DesktopAction::MediaControl {
                    command: MediaCommand::Play,
                    target_app: Some(app_name.to_string()),
                },
            ],
            false,
            caption_scale,
        ));
    }

    // Specific song or artist request -> NEVER swallow into blind Play!
    // Open/focus the music app immediately and set `continue_after = true` so the multi-step
    // brain sees the music window and searches & plays the exact song.
    let mentions_netease = cmd.contains("网易云") || lower.contains("cloudmusic");
    let mentions_qqmusic = lower.contains("qq音乐") || lower.contains("qqmusic");

    let is_in_music_app_search = (mentions_qqmusic || mentions_netease)
        && (cmd.contains("搜") || cmd.contains("放") || cmd.contains("播放") || cmd.contains("听"));

    let specific_song_prefixes = [
        "放一首",
        "放首",
        "来一首",
        "来首",
        "听一首",
        "听首",
        "播放一首",
        "播放首",
        "点一首",
        "点首",
        "播放歌曲",
        "播放歌",
    ];
    let has_specific_song_prefix = specific_song_prefixes.iter().any(|p| {
        cmd.strip_prefix(p)
            .map(|r| !r.trim().is_empty())
            .unwrap_or(false)
    });

    let has_named_play_target = cmd
        .strip_prefix("播放")
        .map(|r| !r.trim().is_empty())
        .unwrap_or(false)
        || cmd
            .strip_prefix("放一首")
            .map(|r| !r.trim().is_empty())
            .unwrap_or(false)
        || lower
            .strip_prefix("play ")
            .map(|r| !r.trim().is_empty())
            .unwrap_or(false);
    let is_named_play = has_named_play_target
        && !cmd.contains("视频")
        && !cmd.contains("电影")
        && !cmd.contains("这个")
        && !cmd.contains("上面")
        && !lower.contains("video")
        && !lower.contains("this")
        && !lower.contains("that");

    let is_artist_song = cmd.starts_with("听") && cmd.ends_with("的歌") && cmd.chars().count() > 3;

    if is_in_music_app_search || has_specific_song_prefix || is_named_play || is_artist_song {
        let app_name = if mentions_netease {
            "cloudmusic"
        } else if mentions_qqmusic {
            "qqmusic"
        } else {
            preferred_music.unwrap_or("qqmusic")
        };
        let reply = if app_name == "cloudmusic" {
            "打开网易云找歌。"
        } else {
            "打开QQ音乐找歌。"
        };
        return Some(build_plan(
            reply,
            format!("打开{app_name}搜索播放指定歌曲"),
            vec![DesktopAction::LaunchApp {
                name: app_name.to_string(),
                args: vec![],
            }],
            true,
            caption_scale,
        ));
    }

    None
}

fn try_paint_and_draw(
    cmd: &str,
    lower: &str,
    caption_scale: Option<CaptionScaleDirective>,
) -> Option<FastActionPlan> {
    // 1. Pure open Paint / 画板 / 画图
    const PAINT_OPEN_EXACT: &[&str] = &[
        "打开画板",
        "打开画图",
        "开画板",
        "开画图",
        "开个画板",
        "开个画图",
        "启动画板",
        "启动画图",
        "打开画图工具",
        "打开画画",
        "open paint",
        "open mspaint",
        "launch paint",
        "start paint",
    ];
    if PAINT_OPEN_EXACT.contains(&lower) || PAINT_OPEN_EXACT.contains(&cmd) {
        return Some(build_plan(
            "画图开了。",
            "打开画图",
            vec![DesktopAction::LaunchApp {
                name: "mspaint".to_string(),
                args: vec![],
            }],
            false,
            caption_scale,
        ));
    }

    // 2. Open Paint + Draw ("打开画板画个笑脸", "打开画图帮我画太阳", "帮我用画板画只猫", "在画板里画个圆")
    const PAINT_PREFIXES: &[&str] = &[
        "打开画板",
        "打开画图",
        "开个画板",
        "开个画图",
        "开画板",
        "开画图",
        "用画板",
        "用画图",
        "在画板",
        "在画图",
        "去画板",
        "去画图",
        "open paint",
        "launch paint",
    ];
    for prefix in PAINT_PREFIXES {
        let matched_tail = if prefix.is_ascii() {
            lower.strip_prefix(prefix).map(str::trim)
        } else {
            cmd.strip_prefix(prefix).map(str::trim)
        };
        if let Some(tail) = matched_tail {
            if !tail.is_empty() && (has_drawing_intent(tail) || is_followup_tail(tail)) {
                return Some(build_plan(
                    "打开画图，这就画。",
                    "打开画图并开始绘制",
                    vec![DesktopAction::LaunchApp {
                        name: "mspaint".to_string(),
                        args: vec![],
                    }],
                    true,
                    caption_scale,
                ));
            }
        }
    }

    // English phrasing like "draw a smiley in paint" / "draw a cat with paint"
    if (lower.contains("in paint") || lower.contains("with paint") || lower.contains("in mspaint"))
        && has_drawing_intent(cmd)
    {
        return Some(build_plan(
            "打开画图，这就画。",
            "打开画图并开始绘制",
            vec![DesktopAction::LaunchApp {
                name: "mspaint".to_string(),
                args: vec![],
            }],
            true,
            caption_scale,
        ));
    }

    None
}

fn is_followup_tail(tail: &str) -> bool {
    tail.starts_with("并")
        || tail.starts_with("然后")
        || tail.starts_with("再")
        || tail.starts_with("帮")
        || tail.starts_with("给")
        || tail.starts_with("把")
        || tail.starts_with("看")
        || tail.starts_with("查")
        || tail.starts_with("搜")
        || tail.starts_with("找")
        || tail.starts_with("发")
        || tail.starts_with("听")
        || tail.starts_with("放")
        || tail.starts_with("画")
        || tail.starts_with("里")
        || tail.starts_with("上")
        || tail.starts_with('，')
        || tail.starts_with(',')
        || tail.starts_with("and ")
        || tail.starts_with("then ")
        || tail.starts_with("to ")
}

fn encode_search_url(base: &str, param_key: &str, query: &str) -> Option<String> {
    let parsed = Url::parse_with_params(base, &[(param_key, query)]).ok()?;
    Some(parsed.to_string())
}

fn try_web_search_or_url(
    cmd: &str,
    lower: &str,
    caption_scale: Option<CaptionScaleDirective>,
) -> Option<FastActionPlan> {
    // 1. Explicit http(s) URL
    for prefix in ["打开", "访问", "进入", "open ", "go to ", "visit "] {
        let rest = if prefix.is_ascii() {
            if lower.starts_with(prefix) {
                Some(cmd[prefix.len()..].trim())
            } else {
                None
            }
        } else {
            cmd.strip_prefix(prefix).map(str::trim)
        };
        if let Some(target) = rest {
            if (target.starts_with("https://") || target.starts_with("http://"))
                && !target.contains(char::is_whitespace)
            {
                return Some(build_plan(
                    "网页开了。",
                    format!("打开网址 {target}"),
                    vec![DesktopAction::OpenUrl {
                        url: target.to_string(),
                    }],
                    false,
                    caption_scale,
                ));
            }
        }
    }

    // 2. Direct search queries ("搜一下 XXX", "百度一下 XXX", "B站搜 XXX", "打开浏览器搜 XXX")
    let search_rules: &[(&str, &str, &str, &str)] = &[
        ("百度一下", "https://www.baidu.com/s", "wd", "百度"),
        ("百度搜索", "https://www.baidu.com/s", "wd", "百度"),
        ("百度搜", "https://www.baidu.com/s", "wd", "百度"),
        ("在百度搜", "https://www.baidu.com/s", "wd", "百度"),
        ("用百度搜", "https://www.baidu.com/s", "wd", "百度"),
        ("谷歌一下", "https://www.google.com/search", "q", "谷歌"),
        ("谷歌搜索", "https://www.google.com/search", "q", "谷歌"),
        ("谷歌搜", "https://www.google.com/search", "q", "谷歌"),
        ("google ", "https://www.google.com/search", "q", "谷歌"),
        (
            "哔哩哔哩搜",
            "https://search.bilibili.com/all",
            "keyword",
            "B站",
        ),
        ("去b站搜", "https://search.bilibili.com/all", "keyword", "B站"),
        ("在b站搜", "https://search.bilibili.com/all", "keyword", "B站"),
        ("b站搜", "https://search.bilibili.com/all", "keyword", "B站"),
        (
            "打开浏览器搜一下",
            "https://www.bing.com/search",
            "q",
            "浏览器",
        ),
        (
            "打开浏览器搜索",
            "https://www.bing.com/search",
            "q",
            "浏览器",
        ),
        ("打开浏览器搜", "https://www.bing.com/search", "q", "浏览器"),
        ("打开chrome搜", "https://www.bing.com/search", "q", "浏览器"),
        ("打开edge搜", "https://www.bing.com/search", "q", "浏览器"),
        ("上网搜一下", "https://www.bing.com/search", "q", "浏览器"),
        ("上网查一下", "https://www.bing.com/search", "q", "浏览器"),
        ("上网搜", "https://www.bing.com/search", "q", "浏览器"),
        ("上网查", "https://www.bing.com/search", "q", "浏览器"),
        ("搜索一下", "https://www.bing.com/search", "q", "浏览器"),
        ("搜一下", "https://www.bing.com/search", "q", "浏览器"),
        ("查一下", "https://www.bing.com/search", "q", "浏览器"),
        ("搜索", "https://www.bing.com/search", "q", "浏览器"),
        ("search for ", "https://www.bing.com/search", "q", "浏览器"),
        ("search ", "https://www.bing.com/search", "q", "浏览器"),
    ];

    for &(prefix, base_url, param_key, engine_label) in search_rules {
        let matched_query = if prefix.is_ascii() {
            if lower.starts_with(prefix) {
                Some(cmd[prefix.len()..].trim())
            } else {
                None
            }
        } else if lower.starts_with(prefix) {
            let prefix_chars = prefix.chars().count();
            let byte_idx = cmd
                .char_indices()
                .nth(prefix_chars)
                .map(|(i, _)| i)
                .unwrap_or(cmd.len());
            Some(cmd[byte_idx..].trim())
        } else {
            None
        };

        if let Some(q) = matched_query {
            let query = q.trim_matches(TRIM_CHARS).trim();
            if query.is_empty() {
                continue;
            }
            const LOCAL_SEARCH_GUARDS: &[&str] = &[
                "当前", "这个文件", "本地", "代码", "报错", "日志", "微信", "设置", "屏幕上",
            ];
            if LOCAL_SEARCH_GUARDS.iter().any(|g| query.contains(g)) {
                return None;
            }
            if let Some(url) = encode_search_url(base_url, param_key, query) {
                let reply = if engine_label == "浏览器" {
                    format!("搜“{query}”。")
                } else {
                    format!("{engine_label}搜“{query}”。")
                };
                return Some(build_plan(
                    reply,
                    format!("在{engine_label}搜索 {query}"),
                    vec![DesktopAction::OpenUrl { url }],
                    false,
                    caption_scale,
                ));
            }
        }
    }

    // 3. Popular direct websites ("打开B站", "打开百度", "打开YouTube", "打开GitHub", ...)
    const SITES: &[(&[&str], &str, &str)] = &[
        (
            &[
                "打开b站",
                "打开哔哩哔哩",
                "打开bilibili",
                "上b站",
                "去b站",
                "open bilibili",
            ],
            "https://www.bilibili.com",
            "B站",
        ),
        (
            &["打开百度", "打开百度网页", "上百度", "open baidu"],
            "https://www.baidu.com",
            "百度",
        ),
        (
            &["打开youtube", "打开油管", "open youtube"],
            "https://www.youtube.com",
            "YouTube",
        ),
        (
            &["打开github", "上github", "open github"],
            "https://github.com",
            "GitHub",
        ),
        (
            &["打开知乎", "上知乎", "open zhihu"],
            "https://www.zhihu.com",
            "知乎",
        ),
        (
            &["打开抖音", "上抖音", "open douyin"],
            "https://www.douyin.com",
            "抖音",
        ),
        (
            &["打开小红书", "上小红书"],
            "https://www.xiaohongshu.com",
            "小红书",
        ),
        (&["打开淘宝", "上淘宝"], "https://www.taobao.com", "淘宝"),
        (&["打开京东", "上京东"], "https://www.jd.com", "京东"),
        (
            &["打开谷歌", "open google"],
            "https://www.google.com",
            "谷歌",
        ),
        (
            &["打开必应", "open bing"],
            "https://www.bing.com",
            "必应",
        ),
    ];

    for &(triggers, url, site_label) in SITES {
        for &trigger in triggers {
            if lower == trigger {
                return Some(build_plan(
                    format!("{site_label}开了。"),
                    format!("打开{site_label}"),
                    vec![DesktopAction::OpenUrl {
                        url: url.to_string(),
                    }],
                    false,
                    caption_scale,
                ));
            }
            if let Some(rest) = lower.strip_prefix(trigger) {
                let tail = rest.trim();
                if is_followup_tail(tail) {
                    return Some(build_plan(
                        format!("打开{site_label}，这就弄。"),
                        format!("打开{site_label}并继续后续任务"),
                        vec![DesktopAction::OpenUrl {
                            url: url.to_string(),
                        }],
                        true,
                        caption_scale,
                    ));
                }
            }
        }
    }

    None
}

fn try_launch_or_focus_app(
    cmd: &str,
    lower: &str,
    caption_scale: Option<CaptionScaleDirective>,
) -> Option<FastActionPlan> {
    // Ordered specifically so longer / more exact triggers match before shorter ones.
    const APPS: &[(&[&str], &str, &str, &str)] = &[
        (
            &[
                "打开edge浏览器",
                "打开edge",
                "开个edge",
                "启动edge",
                "打开微软浏览器",
                "切到edge",
                "切换到edge",
                "open edge",
                "launch edge",
                "start edge",
            ],
            "edge",
            "Edge浏览器",
            "浏览器开了。",
        ),
        (
            &[
                "打开谷歌浏览器",
                "打开chrome浏览器",
                "打开chrome",
                "开个chrome",
                "启动chrome",
                "切到chrome",
                "切换到chrome",
                "打开浏览器",
                "开个浏览器",
                "开浏览器",
                "启动浏览器",
                "切到浏览器",
                "切换到浏览器",
                "切回浏览器",
                "打开网页",
                "open chrome",
                "launch chrome",
                "open browser",
                "launch browser",
                "start browser",
            ],
            "chrome",
            "浏览器",
            "浏览器开了。",
        ),
        (
            &[
                "打开微信",
                "开个微信",
                "开微信",
                "启动微信",
                "切到微信",
                "切换到微信",
                "切回微信",
                "open wechat",
                "open weixin",
                "launch wechat",
            ],
            "weixin",
            "微信",
            "微信开了。",
        ),
        (
            &[
                "打开qq音乐",
                "开qq音乐",
                "启动qq音乐",
                "切到qq音乐",
                "切换到qq音乐",
                "open qqmusic",
                "open qq music",
                "launch qqmusic",
            ],
            "qqmusic",
            "QQ音乐",
            "QQ音乐开了。",
        ),
        (
            &[
                "打开网易云音乐",
                "打开网易云",
                "开网易云",
                "启动网易云",
                "切到网易云",
                "切换到网易云",
                "open cloudmusic",
                "open netease music",
            ],
            "cloudmusic",
            "网易云音乐",
            "网易云开了。",
        ),
        (
            &[
                "打开windows设置",
                "打开系统设置",
                "打开电脑设置",
                "打开设置",
                "进入设置",
                "open settings",
                "open system settings",
            ],
            "settings",
            "设置",
            "设置开了。",
        ),
        (
            &[
                "打开记事本",
                "开个记事本",
                "新建记事本",
                "open notepad",
                "launch notepad",
            ],
            "notepad",
            "记事本",
            "记事本开了。",
        ),
        (
            &[
                "打开计算器",
                "开个计算器",
                "open calculator",
                "open calc",
                "launch calculator",
            ],
            "calc",
            "计算器",
            "计算器开了。",
        ),
        (
            &[
                "打开文件管理器",
                "打开资源管理器",
                "打开文件资源管理器",
                "打开我的电脑",
                "打开此电脑",
                "打开文件夹",
                "open explorer",
                "open file explorer",
            ],
            "explorer",
            "文件管理器",
            "文件管理器开了。",
        ),
        (
            &["打开任务管理器", "open task manager"],
            "taskmgr",
            "任务管理器",
            "任务管理器开了。",
        ),
        (
            &[
                "打开终端",
                "开个终端",
                "启动终端",
                "打开命令行",
                "打开powershell",
                "open terminal",
                "launch terminal",
            ],
            "terminal",
            "终端",
            "终端开了。",
        ),
        (
            &[
                "打开vscode",
                "打开vs code",
                "切到vscode",
                "切换到vscode",
                "切回vscode",
                "open vscode",
                "open vs code",
                "launch vscode",
            ],
            "vscode",
            "VS Code",
            "VS Code 开了。",
        ),
        (
            &[
                "打开qq",
                "启动qq",
                "切到qq",
                "切换到qq",
                "切回qq",
                "open qq",
                "launch qq",
            ],
            "qq",
            "QQ",
            "QQ 开了。",
        ),
    ];

    for &(triggers, app_name, display_name, exact_reply) in APPS {
        for &trigger in triggers {
            if lower == trigger {
                return Some(build_plan(
                    exact_reply,
                    format!("打开{display_name}"),
                    vec![DesktopAction::LaunchApp {
                        name: app_name.to_string(),
                        args: vec![],
                    }],
                    false,
                    caption_scale,
                ));
            }
            if let Some(rest) = lower.strip_prefix(trigger) {
                let tail = rest.trim();
                if is_followup_tail(tail) {
                    return Some(build_plan(
                        format!("打开{display_name}，这就弄。"),
                        format!("打开{display_name}并继续后续操作"),
                        vec![DesktopAction::LaunchApp {
                            name: app_name.to_string(),
                            args: vec![],
                        }],
                        true,
                        caption_scale,
                    ));
                }
            }
        }
    }

    // Generic window switch ("切换到 <窗口名>", "切到 <窗口名>", "focus <window>")
    for prefix in ["切换到", "切到", "切回", "focus ", "switch to "] {
        let rest = if prefix.is_ascii() {
            if lower.starts_with(prefix) {
                Some(cmd[prefix.len()..].trim())
            } else {
                None
            }
        } else {
            cmd.strip_prefix(prefix).map(str::trim)
        };
        if let Some(target) = rest {
            let target_clean = target.trim_matches(TRIM_CHARS).trim();
            let char_len = target_clean.chars().count();
            if (1..=16).contains(&char_len)
                && !target_clean.contains('，')
                && !target_clean.contains(',')
                && !target_clean.contains("然后")
                && !target_clean.contains("输入法")
                && !target_clean.contains("英文")
                && !target_clean.contains("中文")
            {
                return Some(build_plan(
                    format!("切到{target_clean}了。"),
                    format!("切换窗口到 {target_clean}"),
                    vec![DesktopAction::FocusWindow {
                        title_contains: target_clean.to_string(),
                    }],
                    false,
                    caption_scale,
                ));
            }
        }
    }

    None
}

/// Instant (<15ms) local execution for everyday deterministic desktop, browser, editing,
/// and scrolling shortcuts so they NEVER wait 2–4s on a cloud LLM round-trip.
fn try_desktop_shortcuts(
    cmd: &str,
    lower: &str,
    raw: &str,
    caption_scale: Option<CaptionScaleDirective>,
) -> Option<FastActionPlan> {
    if raw.contains("不要") || raw.contains("别") {
        return None;
    }

    let hk = |keys: &[&str]| {
        vec![DesktopAction::Hotkey {
            keys: keys.iter().map(|s| (*s).to_string()).collect(),
        }]
    };

    const HOTKEY_RULES: &[(&[&str], &[&str], &str, &str)] = &[
        // Editing shortcuts
        (&["复制", "copy"], &["Ctrl", "C"], "复制了。", "复制选中内容"),
        (&["粘贴", "paste"], &["Ctrl", "V"], "粘贴了。", "粘贴剪贴板内容"),
        (&["剪切", "cut"], &["Ctrl", "X"], "剪切了。", "剪切选中内容"),
        (&["撤销", "撤回", "undo"], &["Ctrl", "Z"], "撤销了。", "撤销上一步"),
        (&["重做", "恢复撤销", "redo"], &["Ctrl", "Y"], "重做了。", "重做"),
        (&["全选", "select all"], &["Ctrl", "A"], "全选了。", "全选内容"),
        (&["保存", "保存文件", "save"], &["Ctrl", "S"], "保存了。", "保存当前文件"),
        // Browser & navigation shortcuts
        (
            &["刷新", "刷新页面", "重新加载", "refresh", "reload"],
            &["F5"],
            "刷新了。",
            "刷新当前页面",
        ),
        (
            &["新建标签页", "新开标签页", "开个新标签", "new tab"],
            &["Ctrl", "T"],
            "新标签开了。",
            "新建浏览器标签页",
        ),
        (
            &[
                "关闭标签页",
                "关掉标签页",
                "关闭当前标签页",
                "关掉这个标签",
                "关掉当前标签",
                "close tab",
            ],
            &["Ctrl", "W"],
            "标签关了。",
            "关闭当前标签页",
        ),
        (
            &["恢复标签页", "重新打开标签页", "reopen tab"],
            &["Ctrl", "Shift", "T"],
            "恢复标签页了。",
            "重新打开已关闭的标签页",
        ),
        (
            &["下一个标签页", "切换标签页", "下个标签页", "next tab"],
            &["Ctrl", "Tab"],
            "切到下个标签了。",
            "切换到下一个标签页",
        ),
        (
            &["上一个标签页", "上个标签页", "previous tab", "prev tab"],
            &["Ctrl", "Shift", "Tab"],
            "切到上个标签了。",
            "切换到上一个标签页",
        ),
        (
            &["返回上一页", "后退", "go back"],
            &["Alt", "Left"],
            "退回上一页了。",
            "返回上一页",
        ),
        (
            &["前进", "下一页", "go forward"],
            &["Alt", "Right"],
            "前进了。",
            "前进一页",
        ),
        (
            &["全屏", "进入全屏", "退出全屏", "fullscreen"],
            &["F11"],
            "切换全屏了。",
            "切换全屏模式",
        ),
        (
            &["网页放大", "放大页面", "页面放大", "zoom in"],
            &["Ctrl", "Plus"],
            "页面放大了。",
            "放大页面",
        ),
        (
            &["网页缩小", "缩小页面", "页面缩小", "zoom out"],
            &["Ctrl", "Minus"],
            "页面缩小了。",
            "缩小页面",
        ),
        // Desktop & window shortcuts
        (
            &["回到桌面", "显示桌面", "返回桌面", "切到桌面", "show desktop"],
            &["Win", "D"],
            "回到桌面了。",
            "显示桌面",
        ),
        (
            &["切换窗口", "切窗口", "上一个窗口", "切回上一个窗口", "switch window", "alt tab"],
            &["Alt", "Tab"],
            "切换窗口了。",
            "切换窗口",
        ),
        (
            &["截屏", "截个屏", "屏幕截图", "截个图", "take a screenshot", "screenshot"],
            &["Win", "Shift", "S"],
            "截屏工具开了。",
            "打开系统截屏工具",
        ),
        (
            &["回到顶部", "滚到顶部", "跳到顶部", "scroll to top"],
            &["Home"],
            "回到顶部了。",
            "滚动到顶部",
        ),
        (
            &["滚到底部", "到底部", "跳到底部", "scroll to bottom"],
            &["End"],
            "滚到底部了。",
            "滚动到底部",
        ),
    ];

    for &(triggers, keys, reply, intent) in HOTKEY_RULES {
        if triggers.contains(&lower) || triggers.contains(&cmd) {
            return Some(build_plan(reply, intent, hk(keys), false, caption_scale));
        }
    }

    // Smooth vertical page scrolling
    const SCROLL_DOWN_EXACT: &[&str] = &[
        "往下滚",
        "向下滚",
        "往下滚动",
        "向下滚动",
        "往下翻",
        "向下翻",
        "向下翻页",
        "往下翻页",
        "翻页",
        "scroll down",
        "page down",
    ];
    if SCROLL_DOWN_EXACT.contains(&lower) || SCROLL_DOWN_EXACT.contains(&cmd) {
        return Some(build_plan(
            "往下翻了。",
            "向下滚动页面",
            vec![DesktopAction::Scroll {
                at: None,
                delta_x: 0,
                delta_y: -480,
            }],
            false,
            caption_scale,
        ));
    }

    const SCROLL_UP_EXACT: &[&str] = &[
        "往上滚",
        "向上滚",
        "往上滚动",
        "向上滚动",
        "往上翻",
        "向上翻",
        "向上翻页",
        "往上翻页",
        "scroll up",
        "page up",
    ];
    if SCROLL_UP_EXACT.contains(&lower) || SCROLL_UP_EXACT.contains(&cmd) {
        return Some(build_plan(
            "往上翻了。",
            "向上滚动页面",
            vec![DesktopAction::Scroll {
                at: None,
                delta_x: 0,
                delta_y: 480,
            }],
            false,
            caption_scale,
        ));
    }

    None
}

/// Attempts to resolve everyday Chinese & English desktop/media/browser/paint commands locally
/// in <1ms so the app can speak & act simultaneously without waiting for cloud LLM latency.
///
/// Honors any remembered user preferences (e.g. defaulting generic music playback to NetEase
/// Cloud Music when the user asked to remember `"默认用网易云音乐听歌"`).
pub fn try_fast_local_command_with_prefs(
    text: &str,
    preferences: &[String],
) -> Option<FastActionPlan> {
    let raw = text.trim();
    if raw.is_empty() {
        return None;
    }

    // Never hijack questions or visual guide requests ("教我怎么打开浏览器", "浏览器在哪里").
    if is_question_or_guide(raw) {
        return None;
    }

    let (effective_raw, caption_scale) = strip_leading_caption_clause(raw);
    let cmd = normalize_command(effective_raw);
    if cmd.is_empty() {
        return None;
    }
    let lower = cmd.to_lowercase();
    let preferred_music = preferred_music_app_from_prefs(preferences);

    // Media transport & volume controls first (handles "暂停", "别放了", "关闭声音", "音量大一点", etc.).
    if let Some(plan) = try_media_controls(
        &cmd,
        &lower,
        effective_raw,
        preferred_music,
        caption_scale,
    ) {
        return Some(plan);
    }

    // Deterministic desktop/browser/editing/scrolling shortcuts (checked before general "关闭"
    // guard so safe "关闭标签页" executes locally while "关闭微信" still stays guarded!).
    if let Some(plan) = try_desktop_shortcuts(&cmd, &lower, effective_raw, caption_scale) {
        return Some(plan);
    }

    // Guard against negative/close/delete commands ("不要打开浏览器", "关闭微信", "卸载...").
    if has_negative_or_close_intent(effective_raw) {
        return None;
    }

    // Explicit web search & popular websites ("搜一下 Rust教程", "百度一下 XXX", "打开B站", "打开GitHub").
    // Checked before the general deep-coding guard so searching programming topics still opens the browser!
    if let Some(plan) = try_web_search_or_url(&cmd, &lower, caption_scale) {
        return Some(plan);
    }

    // Guard against coding/debugging prompts ("修一下打开浏览器的报错"), while still allowing
    // pure bare terminal/editor launches ("打开终端", "打开VSCode") to execute locally in <15ms!
    if is_deep_coding_task(effective_raw) {
        if let Some(plan) = try_launch_or_focus_app(&cmd, &lower, caption_scale) {
            if !plan.batch.continue_after {
                return Some(plan);
            }
        }
        return None;
    }

    // Open Paint / 画板 (standalone OR open-and-draw multi-step handoff).
    if let Some(plan) = try_paint_and_draw(&cmd, &lower, caption_scale) {
        return Some(plan);
    }

    // Generic & specific music playback ("放首歌", "放一首晴天", "在QQ音乐搜周杰伦").
    if let Some(plan) = try_play_music(&cmd, &lower, preferred_music, caption_scale) {
        return Some(plan);
    }

    // Everyday Windows apps & window focus ("打开浏览器", "打开微信", "打开设置", ...).
    if let Some(plan) = try_launch_or_focus_app(&cmd, &lower, caption_scale) {
        return Some(plan);
    }

    None
}

/// Attempts to resolve everyday Chinese & English desktop/media/browser/paint commands locally
/// in <1ms using default preferences.
pub fn try_fast_local_command(text: &str) -> Option<FastActionPlan> {
    try_fast_local_command_with_prefs(text, &[])
}

/// Strict fast-command gate for local voice STT transcripts.
///
/// Returns `true` ONLY when `text` is a 100% exact memory command, pure caption-scale
/// directive, or local fast-path desktop/media command — ensuring the app NEVER discards
/// raw 16kHz WAV audio for free-form speech, complex requests, or STT gibberish.
pub fn is_exact_fast_voice_command(text: &str, preferences: &[String]) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    detect_memory_command(trimmed).is_some()
        || is_pure_caption_scale_request(trimmed).is_some()
        || try_fast_local_command_with_prefs(trimmed, preferences).is_some()
}

/// Returns `None` for ALL normal/complex LLM turns so the app NEVER speaks a robotic filler
/// phrase (`"我看一下。"` / `"好，打开看看。"`) before Gemini's real answer.
///
/// Instead, the app gives subtle tactile chime + orb feedback and streams the model's concise
/// single-sentence reply once.
pub fn generate_instant_ack(_text: Option<&str>, _has_audio: bool) -> Option<String> {
    None
}

//! Modern local bilingual ZH+EN offline STT powered by `SenseVoice-Small int8` via
//! `sherpa-onnx` v2.0.4 (or any custom [`crate::extension::OfflineAsrHook`] registered in
//! [`crate::extension::SpeechExtensionHooks`]).
//!
//! Architecture:
//! - Runs `SenseVoice-Small int8` (`language="auto"`, `use_itn=1`, punctuation enabled) ONCE
//!   per utterance and returns BOTH the clean full transcript (`SttTranscription::text`, for
//!   `"sky"` wake-word routing and LLM turns) AND any matched instant local fast command
//!   (`SttTranscription::fast_command`).
//! - Never blocks app startup: warms up and/or auto-provisions in the background and hot-loads
//!   automatically as soon as cached artifacts verify.
//! - Keeps clean 16kHz PCM untouched (ZERO double-DSP / re-filtering).

use crate::extension::SpeechExtensionHooks;
use crate::sensevoice::{SenseVoiceAsrHook, ASR_STATUS_UNAVAILABLE};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Default wall-clock ceiling (ms) for bounded local SenseVoice transcription.
/// Typical 1–5s utterances complete in ~50–150ms on CPU (`num_threads=2..4`); generous 1500ms
/// cap ensures longer 8–12s sentences never time out mid-decode.
pub const DEFAULT_FAST_STT_TIMEOUT_MS: u64 = 1_500;

/// Combined single-pass local STT output containing BOTH the full open transcript and any
/// matched canonical local fast command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SttTranscription {
    /// Clean bilingual ZH+EN open transcript with punctuation & ITN (empty if silence/unavailable).
    pub text: String,
    /// Matched canonical local fast command if the whole utterance maps cleanly to one.
    pub fast_command: Option<String>,
    /// Wall-clock transcription latency in milliseconds.
    pub latency_ms: u64,
    /// Active engine identifier (`"sensevoice-small-int8"`, `"downloading"`, `"unavailable"`,
    /// or custom [`crate::extension::OfflineAsrHook::name`]).
    pub engine: String,
}

/// Canonical short desktop, media, volume, caption, and session fast commands.
///
/// Whole-utterance matches against this set (or verified natural ZH/EN aliases) fire locally in
/// milliseconds while EVERY natural/complex sentence keeps its full raw transcript for LLM routing.
pub const FAST_COMMAND_PHRASES: &[&str] = &[
    // Browser & Websites
    "打开浏览器",
    "打开谷歌浏览器",
    "打开B站",
    "打开百度",
    "打开知乎",
    "打开抖音",
    // Desktop Apps
    "打开画板",
    "打开画图",
    "打开微信",
    "打开QQ音乐",
    "打开网易云",
    "打开设置",
    "打开记事本",
    "打开计算器",
    "打开文件管理器",
    "打开任务管理器",
    "打开终端",
    "打开VSCode",
    "打开QQ",
    // Everyday Desktop & Browser Shortcuts
    "复制",
    "粘贴",
    "剪切",
    "撤销",
    "重做",
    "全选",
    "保存",
    "刷新",
    "新建标签页",
    "关闭标签页",
    "恢复标签页",
    "下一个标签页",
    "上一个标签页",
    "后退",
    "前进",
    "回到桌面",
    "切换窗口",
    "截屏",
    "往下滚",
    "往上滚",
    "回到顶部",
    "滚到底部",
    // Music & Media Playback
    "放首歌",
    "放一首歌",
    "播放音乐",
    "放音乐",
    "听首歌",
    "继续播放",
    "暂停",
    "暂停播放",
    "暂停音乐",
    "停一下",
    "下一首",
    "切歌",
    "换一首",
    "上一首",
    // Volume Controls
    "声音大一点",
    "音量大一点",
    "声音小一点",
    "音量小一点",
    "静音",
    "取消静音",
    // Caption Size & Session / Canvas Controls
    "字大一点",
    "字体大一点",
    "字小一点",
    "字体小一点",
    "超大",
    "恢复默认大小",
    "开启新对话",
    "新对话",
    "清空画板",
    // Common short polite forms
    "帮我打开浏览器",
    "帮我打开画板",
    "帮我打开微信",
    "帮我放首歌",
];

/// Natural Chinese & English short-command variants mapped cleanly to canonical fast commands.
const FAST_COMMAND_ALIASES: &[(&str, &str)] = &[
    // Browser & Websites
    ("openbrowser", "打开浏览器"),
    ("launchbrowser", "打开浏览器"),
    ("openchrome", "打开谷歌浏览器"),
    ("launchchrome", "打开谷歌浏览器"),
    ("打开chrome", "打开谷歌浏览器"),
    ("打开谷歌", "打开谷歌浏览器"),
    ("帮我打开谷歌浏览器", "打开谷歌浏览器"),
    ("openbilibili", "打开B站"),
    ("打开bilibili", "打开B站"),
    ("打开哔哩哔哩", "打开B站"),
    ("openbaidu", "打开百度"),
    ("openzhihu", "打开知乎"),
    ("opendouyin", "打开抖音"),
    // Desktop Apps
    ("openpaint", "打开画板"),
    ("opencanvas", "打开画板"),
    ("openwechat", "打开微信"),
    ("openqqmusic", "打开QQ音乐"),
    ("opennetease", "打开网易云"),
    ("openneteasemusic", "打开网易云"),
    ("打开网易云音乐", "打开网易云"),
    ("opensettings", "打开设置"),
    ("opennotepad", "打开记事本"),
    ("opencalculator", "打开计算器"),
    ("openexplorer", "打开文件管理器"),
    ("openfileexplorer", "打开文件管理器"),
    ("opentaskmanager", "打开任务管理器"),
    ("openterminal", "打开终端"),
    ("openvscode", "打开VSCode"),
    ("openqq", "打开QQ"),
    // Everyday Shortcuts
    ("copy", "复制"),
    ("paste", "粘贴"),
    ("cut", "剪切"),
    ("undo", "撤销"),
    ("撤回", "撤销"),
    ("redo", "重做"),
    ("selectall", "全选"),
    ("save", "保存"),
    ("保存文件", "保存"),
    ("refresh", "刷新"),
    ("reload", "刷新"),
    ("刷新页面", "刷新"),
    ("newtab", "新建标签页"),
    ("closetab", "关闭标签页"),
    ("关掉标签页", "关闭标签页"),
    ("reopentab", "恢复标签页"),
    ("nexttab", "下一个标签页"),
    ("prevtab", "上一个标签页"),
    ("goback", "后退"),
    ("返回上一页", "后退"),
    ("goforward", "前进"),
    ("showdesktop", "回到桌面"),
    ("显示桌面", "回到桌面"),
    ("返回桌面", "回到桌面"),
    ("switchwindow", "切换窗口"),
    ("切窗口", "切换窗口"),
    ("screenshot", "截屏"),
    ("屏幕截图", "截屏"),
    ("scrolldown", "往下滚"),
    ("向下滚", "往下滚"),
    ("往下翻", "往下滚"),
    ("scrollup", "往上滚"),
    ("向上滚", "往上滚"),
    ("往上翻", "往上滚"),
    // Media Playback
    ("playmusic", "放首歌"),
    ("playsong", "放首歌"),
    ("playasong", "放首歌"),
    ("放点歌", "放首歌"),
    ("放首音乐", "放首歌"),
    ("来首歌", "放首歌"),
    ("resume", "继续播放"),
    ("resumemusic", "继续播放"),
    ("resumeplayback", "继续播放"),
    ("继续放", "继续播放"),
    ("pause", "暂停播放"),
    ("pausemusic", "暂停播放"),
    ("pauseplayback", "暂停播放"),
    ("stopmusic", "暂停播放"),
    ("暂停一下", "暂停播放"),
    ("nextsong", "下一首"),
    ("nexttrack", "下一首"),
    ("skipsong", "下一首"),
    ("下一曲", "下一首"),
    ("换首歌", "下一首"),
    ("previoussong", "上一首"),
    ("previoustrack", "上一首"),
    ("prevsong", "上一首"),
    ("上一曲", "上一首"),
    // Volume Controls
    ("volumeup", "声音大一点"),
    ("louder", "声音大一点"),
    ("turnupvolume", "声音大一点"),
    ("turnupthevolume", "声音大一点"),
    ("大点声", "声音大一点"),
    ("大声点", "声音大一点"),
    ("声音大点", "声音大一点"),
    ("音量大点", "声音大一点"),
    ("调大音量", "声音大一点"),
    ("调大声音", "声音大一点"),
    ("音量调大", "声音大一点"),
    ("声音调大", "声音大一点"),
    ("volumedown", "声音小一点"),
    ("quieter", "声音小一点"),
    ("turndownvolume", "声音小一点"),
    ("turndownthevolume", "声音小一点"),
    ("小点声", "声音小一点"),
    ("小声点", "声音小一点"),
    ("声音小点", "声音小一点"),
    ("音量小点", "声音小一点"),
    ("调小音量", "声音小一点"),
    ("调小声音", "声音小一点"),
    ("音量调小", "声音小一点"),
    ("声音调小", "声音小一点"),
    ("mute", "静音"),
    ("mutevolume", "静音"),
    ("unmute", "取消静音"),
    ("unmutevolume", "取消静音"),
    // Captions & Session / Canvas
    ("largertext", "字大一点"),
    ("biggertext", "字大一点"),
    ("字大点", "字大一点"),
    ("字体大点", "字大一点"),
    ("字幕大一点", "字大一点"),
    ("smallertext", "字小一点"),
    ("字小点", "字小一点"),
    ("字体小点", "字小一点"),
    ("字幕小一点", "字小一点"),
    ("newchat", "开启新对话"),
    ("newconversation", "开启新对话"),
    ("newsession", "开启新对话"),
    ("新建对话", "开启新对话"),
    ("clearcanvas", "清空画板"),
    ("清除画板", "清空画板"),
    ("清空画布", "清空画板"),
];

fn normalize_command_key(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_alphanumeric() || ('\u{4E00}'..='\u{9FFF}').contains(c))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Strips punctuation/whitespace and maps exact canonical commands or natural Chinese/English
/// variants to their canonical fast command string, while returning `None` for every open /
/// multi-clause utterance so the full raw transcript flows cleanly to LLM / wake-word routing.
pub fn match_fast_command_phrase(raw_text: &str) -> Option<String> {
    let key = normalize_command_key(raw_text);
    if key.is_empty() {
        return None;
    }
    if let Some(&canonical) = FAST_COMMAND_PHRASES
        .iter()
        .find(|phrase| normalize_command_key(phrase) == key)
    {
        return Some(canonical.to_string());
    }
    if let Some(&(_, canonical)) = FAST_COMMAND_ALIASES
        .iter()
        .find(|(alias, _)| *alias == key)
    {
        return Some(canonical.to_string());
    }
    None
}

/// Filters out empty outputs, punctuation-only fragments, tiny single-character noise
/// hallucinations (e.g. `"嗯"`, `"啊"`, `"的"`, `"a"`, `"I"`, `"."`), and pure non-command
/// filler interjections.
pub fn sanitize_stt_transcript(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let meaningful: String = trimmed
        .chars()
        .filter(|c| {
            c.is_alphanumeric()
                || ('\u{4E00}'..='\u{9FFF}').contains(c)
                || ('\u{3040}'..='\u{30FF}').contains(c)
        })
        .collect();

    if meaningful.chars().count() <= 1 {
        return None;
    }

    let lowered = meaningful.to_lowercase();
    const FILLER_HALLUCINATIONS: &[&str] = &[
        "嗯嗯",
        "啊啊",
        "呃呃",
        "哦哦",
        "噢噢",
        "哈哈",
        "呵呵",
        "嘿嘿",
        "哎呀",
        "uh",
        "um",
        "ah",
        "eh",
        "oh",
        "hm",
        "hmm",
        "mm",
        "mmm",
        "huh",
        "mhm",
    ];
    if FILLER_HALLUCINATIONS.contains(&lowered.as_str()) {
        return None;
    }

    Some(trimmed.to_string())
}

/// Local offline STT worker backed by [`SenseVoiceAsrHook`] (default) or any custom
/// [`crate::extension::OfflineAsrHook`] registered in [`SpeechExtensionHooks`].
pub struct FastSttWorker {
    sensevoice: Option<Arc<SenseVoiceAsrHook>>,
    extensions: Arc<Mutex<SpeechExtensionHooks>>,
}

impl FastSttWorker {
    /// Creates a `FastSttWorker` using the default `SenseVoiceAsrHook` unless `disabled == true`.
    pub fn spawn(disabled: bool) -> Self {
        Self::with_extensions(disabled, Arc::new(Mutex::new(SpeechExtensionHooks::default())))
    }

    /// Creates a `FastSttWorker` connected to a shared [`SpeechExtensionHooks`] registry so
    /// custom `OfflineAsrHook` implementations override the built-in SenseVoice backend seamlessly.
    pub fn with_extensions(
        disabled: bool,
        extensions: Arc<Mutex<SpeechExtensionHooks>>,
    ) -> Self {
        let sensevoice = if disabled {
            None
        } else {
            Some(Arc::new(SenseVoiceAsrHook::new()))
        };
        Self {
            sensevoice,
            extensions,
        }
    }

    /// Creates a `FastSttWorker` backed by a specific [`SenseVoiceAsrHook`] instance (useful for tests).
    pub fn with_sensevoice(
        hook: Arc<SenseVoiceAsrHook>,
        extensions: Arc<Mutex<SpeechExtensionHooks>>,
    ) -> Self {
        Self {
            sensevoice: Some(hook),
            extensions,
        }
    }

    /// Asynchronously warms up / provisions the local SenseVoice recognizer (strictly non-blocking).
    pub fn prewarm(&self) {
        if let Some(sv) = self.sensevoice.as_ref() {
            sv.prewarm();
        }
    }

    /// Returns `true` if the underlying SenseVoice recognizer is currently loaded and warm in RAM
    /// (or a custom `OfflineAsrHook` override is mounted).
    pub fn is_loaded(&self) -> bool {
        if self
            .extensions
            .lock()
            .ok()
            .and_then(|g| g.asr.as_ref().map(|_| true))
            .unwrap_or(false)
        {
            return true;
        }
        self.sensevoice.as_ref().is_some_and(|sv| sv.is_loaded())
    }

    /// Returns `true` if either a custom `OfflineAsrHook` is mounted or SenseVoice is loaded/cached.
    pub fn is_available(&self) -> bool {
        if self
            .extensions
            .lock()
            .ok()
            .and_then(|g| g.asr.as_ref().map(|_| true))
            .unwrap_or(false)
        {
            return true;
        }
        self.sensevoice
            .as_ref()
            .is_some_and(|sv| sv.is_available())
    }

    /// Returns the live ASR engine status string:
    /// - `"sensevoice-small-int8"` when loaded/ready,
    /// - `"downloading"` while background provisioning is running,
    /// - `"unavailable"` when offline without cache (or disabled), or
    /// - the custom hook's `name()` when an `OfflineAsrHook` override is mounted.
    pub fn engine_status(&self) -> String {
        if let Some(name) = self
            .extensions
            .lock()
            .ok()
            .and_then(|g| g.asr.as_ref().map(|a| a.name().to_string()))
        {
            return name;
        }
        if let Some(sv) = self.sensevoice.as_ref() {
            sv.engine_status().to_string()
        } else {
            ASR_STATUS_UNAVAILABLE.to_string()
        }
    }

    /// Runs local offline ASR ONCE on clean 16kHz mono PCM and returns BOTH the clean bilingual
    /// open transcript (`text`) AND any matched local fast command (`fast_command`).
    pub fn transcribe_and_match_fast(
        &self,
        pcm16: &[i16],
        timeout: Duration,
    ) -> SttTranscription {
        let t0 = Instant::now();
        if pcm16.is_empty() {
            return SttTranscription {
                text: String::new(),
                fast_command: None,
                latency_ms: 0,
                engine: self.engine_status(),
            };
        }

        // 1) Prefer any explicitly mounted custom OfflineAsrHook from SpeechExtensionHooks.
        let custom_hook = self
            .extensions
            .lock()
            .ok()
            .and_then(|g| g.asr.clone());
        if let Some(hook) = custom_hook {
            let engine = hook.name().to_string();
            return match hook.transcribe_16k(pcm16) {
                Ok(raw) => {
                    let text = raw.trim().to_string();
                    let fast_command = match_fast_command_phrase(&text);
                    SttTranscription {
                        text,
                        fast_command,
                        latency_ms: t0.elapsed().as_millis() as u64,
                        engine,
                    }
                }
                Err(_) => SttTranscription {
                    text: String::new(),
                    fast_command: None,
                    latency_ms: t0.elapsed().as_millis() as u64,
                    engine,
                },
            };
        }

        // 2) Built-in SenseVoice-Small int8 via sherpa-onnx v2.0.4.
        let Some(sv) = self.sensevoice.as_ref() else {
            return SttTranscription {
                text: String::new(),
                fast_command: None,
                latency_ms: 0,
                engine: ASR_STATUS_UNAVAILABLE.to_string(),
            };
        };

        let decoded = sv.transcribe_16k_timeout(pcm16, timeout);
        let engine = sv.engine_status().to_string();
        let latency_ms = t0.elapsed().as_millis() as u64;

        match decoded {
            Ok(raw) => {
                let text = sanitize_stt_transcript(&raw).unwrap_or_default();
                let fast_command = match_fast_command_phrase(&text);
                SttTranscription {
                    text,
                    fast_command,
                    latency_ms,
                    engine,
                }
            }
            Err(_) => SttTranscription {
                text: String::new(),
                fast_command: None,
                latency_ms,
                engine,
            },
        }
    }

    /// Open high-accuracy ZH+EN transcription with punctuation and ITN.
    pub fn transcribe_pcm_16k(&self, pcm16: &[i16], timeout: Duration) -> Option<String> {
        let res = self.transcribe_and_match_fast(pcm16, timeout);
        if res.text.is_empty() {
            None
        } else {
            Some(res.text)
        }
    }

    /// Backwards-compatible alias delegating directly to [`Self::transcribe_pcm_16k`].
    pub fn recognize_pcm_16k(&self, pcm16: &[i16], timeout: Duration) -> Option<String> {
        self.transcribe_pcm_16k(pcm16, timeout)
    }
}

/// Returns `true` if local SenseVoice offline ASR artifacts are cached and verified on disk.
pub fn is_local_asr_ready() -> bool {
    crate::sensevoice::SenseVoicePaths::default_paths().is_all_ready()
}

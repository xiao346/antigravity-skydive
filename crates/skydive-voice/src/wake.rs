//! Optional `"sky"` wake-word detection and anti-tedium continuous follow-up conversation window
//! for Hands-Free mode.
//!
//! Design goals:
//! - **100% wake recall across Chinese & English voices**: matches `"sky"` (and friendly prefixes
//!   like `"hey sky"`, `"嘿 sky"`, `"斯凯"`) PLUS SenseVoice's empirically verified Chinese-accent
//!   bare/prefix outputs (`"スカイ"`, `"使カい"`, `"skype"` ONLY at utterance start or standalone,
//!   NEVER mid-sentence like `"下载 skype"`).
//! - **One-breath convenience**: supports both bare `"sky"` -> `BareWake` and single-breath
//!   `"sky，打开浏览器"` / `"sky帮我放首歌"` -> `WakeWithCommand("打开浏览器")`.
//! - **Anti-tedium continuous follow-up**: once awakened, stays `Active` for a configurable
//!   5–60s (default 15s) window so multi-turn follow-ups never have to repeat `"sky"`.
//! - **Busy-pause protection**: freezes the countdown while Skydive is thinking, executing tools,
//!   or speaking via `set_busy(true)`, then resets a fresh full window on
//!   `on_assistant_reply_finished()`.
//! - **Instant natural dismissal**: brief phrases like `"好了"` / `"没事了"` / `"退下"` return
//!   immediately to `Standby` without falsely matching longer commands containing `"好了"`.

pub use skydive_protocol::WakeState;
use skydive_protocol::{
    WAKE_FOLLOWUP_DEFAULT_SECS, WAKE_FOLLOWUP_MAX_SECS, WAKE_FOLLOWUP_MIN_SECS,
};
use std::time::{Duration, Instant};

/// Result of matching a single ASR transcript against the configured wake word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeMatch {
    /// Utterance did not start with (or equal) the configured wake word.
    NotMatched,
    /// User spoke the bare wake word alone (e.g., `"sky"`, `"嘿 sky"`, `"スカイ。"`).
    BareWake,
    /// User spoke wake word + command in one breath (e.g., `"sky，打开浏览器"` -> `"打开浏览器"`).
    WakeWithCommand(String),
}

/// Decision produced by [`WakeConversationTracker::evaluate_utterance`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeDecision {
    /// Wake word gating is off, or we are already inside an `Active` follow-up window (refreshed!).
    PassThrough(String),
    /// Matched `"sky，..."` while in `Standby` -> activates follow-up window and runs stripped command.
    AwakenedWithCommand(String),
    /// Matched bare `"sky"` -> activates follow-up window and signals soft chime / brief `"我在"`.
    AwakenedBare,
    /// Matched a short natural dismissal phrase while `Active` -> immediately returns to `Standby`.
    Dismissed,
    /// In `Standby` and no wake word matched -> silently ignore background chatter.
    IgnoredStandby,
}

const GREETING_PREFIXES: &[&str] = &[
    "hello", "okay", "hey", "hi", "ok", "yo", "哈喽", "你好", "嗨", "嘿", "喂", "小",
];

/// Longest-first prefix/standalone alias list when the configured wake word is `"sky"`.
///
/// Covers SenseVoice's empirically verified multilingual outputs for Chinese-accent `"sky"`
/// (English, Japanese katakana, Korean Hangul, and Chinese phonetic transliterations),
/// always strictly anchored to utterance start or standalone so mid-sentence mentions like
/// `"下载 skype"` NEVER falsely wake Skydive.
const SKY_ALIASES_LONGEST_FIRST: &[&str] = &[
    "skydive",
    "skype",
    "sakai",
    "skye",
    "skyi",
    "skai",
    "scai",
    "sky",
    "スカーイ",
    "スカイ",
    "使カい",
    "스카이",
    "斯凯",
    "思凯",
    "丝凯",
    "司凯",
    "史凯",
    "世凯",
    "士凯",
    "斯盖",
    "思盖",
    "斯卡",
];

/// Additional short phonetic near-misses that ONLY match when spoken standalone or followed by
/// an explicit pause/punctuation (never triggering mid-word on normal Chinese/English phrases).
const SKY_STANDALONE_OR_PUNCT_ALIASES: &[&str] = &[
    "s guy",
    "sky's",
    "スカ",
    "스카",
    "死开",
    "四开",
];

const DISMISSAL_PHRASES: &[&str] = &[
    "好了",
    "好啦",
    "没事了",
    "没事",
    "退下",
    "退下吧",
    "先退下",
    "先退下吧",
    "不用了",
    "没别的事了",
    "没别的事",
    "就这样",
    "就这样吧",
    "先这样",
    "辛苦了没事",
    "sleep",
    "dismiss",
];

#[inline]
fn is_separator_or_punct(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            ',' | '，'
                | '.'
                | '。'
                | '!'
                | '！'
                | '?'
                | '？'
                | '、'
                | ':'
                | '：'
                | ';'
                | '；'
                | '"'
                | '\''
                | '“'
                | '”'
                | '‘'
                | '’'
                | '「'
                | '」'
                | '（'
                | '）'
                | '('
                | ')'
                | '-'
                | '—'
                | '…'
                | '~'
                | '～'
                | '·'
                | '/'
        )
}

fn trim_leading_punct_and_space(s: &str) -> &str {
    s.trim_start_matches(is_separator_or_punct)
}

fn has_meaningful_content(s: &str) -> bool {
    s.chars().any(|c| !is_separator_or_punct(c))
}

/// Attempts a case-insensitive prefix match of `needle` against `haystack`, enforcing an ASCII
/// word boundary when `needle` ends with an ASCII alphanumeric character so `"sky"` never matches
/// `"skyline"` or `"skill"` while still cleanly matching `"sky帮我放首歌"` and `"sky，打开浏览器"`.
fn strip_prefix_word_ci<'a>(haystack: &'a str, needle: &str) -> Option<&'a str> {
    if needle.is_empty() {
        return None;
    }

    let mut hay_chars = haystack.char_indices();
    let mut last_end = 0usize;
    for n_ch in needle.chars() {
        let (_, h_ch) = hay_chars.next()?;
        if !chars_eq_ci(h_ch, n_ch) {
            return None;
        }
        last_end += h_ch.len_utf8();
    }

    let rest = &haystack[last_end..];
    let needle_ends_ascii_alnum = needle
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    if needle_ends_ascii_alnum {
        if let Some(next_ch) = rest.chars().next() {
            if next_ch.is_ascii_alphanumeric() {
                return None;
            }
        }
    }

    Some(rest)
}

#[inline]
fn chars_eq_ci(a: char, b: char) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a.to_lowercase().eq(b.to_lowercase())
    }
}

fn strip_optional_greeting(input: &str) -> Option<&str> {
    for &greet in GREETING_PREFIXES {
        if let Some(after_greet) = strip_prefix_word_ci(input, greet) {
            let trimmed = trim_leading_punct_and_space(after_greet);
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

fn finalize_wake_remainder(after_wake: &str) -> WakeMatch {
    let cleaned = trim_leading_punct_and_space(after_wake).trim_end();
    if !has_meaningful_content(cleaned) {
        WakeMatch::BareWake
    } else {
        WakeMatch::WakeWithCommand(cleaned.to_string())
    }
}

/// Matches a wake word at utterance start (or standalone) and cleanly strips the wake word plus
/// any leading punctuation/whitespace.
///
/// Never matches mid-sentence mentions (e.g. `"下载 skype"` -> `WakeMatch::NotMatched`).
pub fn match_and_strip_wake_word(transcript: &str, wake_word: &str) -> WakeMatch {
    let start = trim_leading_punct_and_space(transcript);
    if start.is_empty() {
        return WakeMatch::NotMatched;
    }

    let effective_wake = {
        let trimmed = wake_word.trim();
        if trimmed.is_empty() {
            "sky"
        } else {
            trimmed
        }
    };
    let is_default_sky = effective_wake.eq_ignore_ascii_case("sky");

    // Candidate starting slices: direct start, plus start after an optional greeting prefix
    // (e.g. "hey sky", "hi sky", "ok sky", "嗨 sky", "嘿sky").
    let mut candidates = [Some(start), strip_optional_greeting(start)];

    for candidate in candidates.iter_mut().flatten() {
        if is_default_sky {
            for &alias in SKY_ALIASES_LONGEST_FIRST {
                if let Some(rest) = strip_prefix_word_ci(candidate, alias) {
                    return finalize_wake_remainder(rest);
                }
            }
            for &alias in SKY_STANDALONE_OR_PUNCT_ALIASES {
                if let Some(rest) = strip_prefix_word_ci(candidate, alias) {
                    if rest.is_empty() || rest.chars().next().is_some_and(is_separator_or_punct) {
                        return finalize_wake_remainder(rest);
                    }
                }
            }
        } else if let Some(rest) = strip_prefix_word_ci(candidate, effective_wake) {
            return finalize_wake_remainder(rest);
        }
    }

    WakeMatch::NotMatched
}

/// Returns `true` when `transcript` is a brief natural end-of-conversation dismissal phrase
/// (`<= 8` normalized characters) such as `"好了"`, `"没事了"`, `"退下"`, `"不用了"`, `"sleep"`.
///
/// Longer utterances or commands merely containing `"好了"` return `false` cleanly.
pub fn is_dismissal_phrase(transcript: &str) -> bool {
    let normalized: String = transcript
        .chars()
        .filter(|c| !is_separator_or_punct(*c))
        .flat_map(|c| c.to_lowercase())
        .collect();

    if normalized.is_empty() || normalized.chars().count() > 8 {
        return false;
    }

    DISMISSAL_PHRASES.contains(&normalized.as_str())
}

/// Stateful wake-word and continuous follow-up conversation window tracker.
#[derive(Debug, Clone)]
pub struct WakeConversationTracker {
    enabled: bool,
    wake_word: String,
    followup_secs: u32,
    active_until: Option<Instant>,
    paused_busy: bool,
    paused_remaining: Option<Duration>,
}

impl Default for WakeConversationTracker {
    fn default() -> Self {
        Self::new(true, "sky", WAKE_FOLLOWUP_DEFAULT_SECS)
    }
}

impl WakeConversationTracker {
    /// Creates a new tracker configured with `(enabled, wake_word, followup_secs)`.
    pub fn new(enabled: bool, wake_word: impl Into<String>, followup_secs: u32) -> Self {
        let mut tracker = Self {
            enabled,
            wake_word: String::new(),
            followup_secs: WAKE_FOLLOWUP_DEFAULT_SECS,
            active_until: None,
            paused_busy: false,
            paused_remaining: None,
        };
        tracker.update_config(enabled, wake_word, followup_secs);
        tracker
    }

    /// Updates wake-word settings cleanly at runtime.
    pub fn update_config(
        &mut self,
        enabled: bool,
        wake_word: impl Into<String>,
        followup_secs: u32,
    ) {
        self.enabled = enabled;
        let raw = wake_word.into();
        let trimmed = raw.trim();
        self.wake_word = if trimmed.is_empty() {
            "sky".to_string()
        } else {
            trimmed.to_string()
        };
        self.followup_secs = followup_secs.clamp(WAKE_FOLLOWUP_MIN_SECS, WAKE_FOLLOWUP_MAX_SECS);
        if !self.enabled {
            self.active_until = None;
            self.paused_busy = false;
            self.paused_remaining = None;
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn wake_word(&self) -> &str {
        &self.wake_word
    }

    pub fn followup_secs(&self) -> u32 {
        self.followup_secs
    }

    /// Returns `true` while the follow-up countdown is paused for an active assistant turn/TTS.
    pub fn is_busy(&self) -> bool {
        self.paused_busy
    }

    fn followup_duration(&self) -> Duration {
        Duration::from_secs(self.followup_secs as u64)
    }

    fn is_currently_active(&self, now: Instant) -> bool {
        if self.paused_busy {
            self.active_until.is_some() || self.paused_remaining.is_some()
        } else {
            self.active_until.is_some_and(|until| now < until)
        }
    }

    /// Activates (or refreshes) the continuous follow-up conversation window starting from `now`.
    pub fn activate(&mut self, now: Instant) {
        let dur = self.followup_duration();
        self.active_until = Some(now + dur);
        self.paused_busy = false;
        self.paused_remaining = None;
    }

    /// Immediately ends any active follow-up window and returns to `Standby`.
    pub fn force_standby(&mut self) {
        self.active_until = None;
        self.paused_busy = false;
        self.paused_remaining = None;
    }

    /// Pauses or unpauses the follow-up countdown while Skydive is thinking, executing, or
    /// speaking so a multi-second task never expires the conversation window mid-turn.
    pub fn set_busy(&mut self, busy: bool) {
        self.set_busy_at(busy, Instant::now());
    }

    /// Deterministic time-injectable variant of [`Self::set_busy`].
    pub fn set_busy_at(&mut self, busy: bool, now: Instant) {
        if busy {
            if !self.paused_busy {
                if let Some(until) = self.active_until {
                    let rem = if until > now {
                        until.duration_since(now)
                    } else {
                        Duration::ZERO
                    };
                    if rem > Duration::ZERO {
                        self.paused_remaining = Some(rem);
                        self.paused_busy = true;
                    } else {
                        self.active_until = None;
                        self.paused_remaining = None;
                        self.paused_busy = false;
                    }
                }
            }
        } else if self.paused_busy {
            self.paused_busy = false;
            if let Some(rem) = self.paused_remaining.take() {
                self.active_until = Some(now + rem);
            }
        }
    }

    /// Called when Skydive finishes replying / speaking: unpauses busy mode and grants a fresh
    /// full `followup_secs` continuous conversation window if currently active.
    pub fn on_assistant_reply_finished(&mut self) {
        self.on_assistant_reply_finished_at(Instant::now());
    }

    /// Deterministic time-injectable variant of [`Self::on_assistant_reply_finished`].
    pub fn on_assistant_reply_finished_at(&mut self, now: Instant) {
        let was_active = self.is_currently_active(now);
        self.paused_busy = false;
        self.paused_remaining = None;
        if was_active {
            self.active_until = Some(now + self.followup_duration());
        } else {
            self.active_until = None;
        }
    }

    /// Returns `(WakeState, remaining_secs)` at timestamp `now`.
    pub fn current_state(&self, hands_free_active: bool, now: Instant) -> (WakeState, u32) {
        if !hands_free_active || !self.enabled {
            return (WakeState::Off, 0);
        }

        if self.paused_busy {
            if let Some(rem) = self.paused_remaining {
                let secs = (rem.as_secs_f64().ceil() as u32).clamp(1, self.followup_secs);
                return (WakeState::Active, secs);
            }
            if self.active_until.is_some() {
                return (WakeState::Active, self.followup_secs);
            }
            return (WakeState::Standby, 0);
        }

        if let Some(until) = self.active_until {
            if until > now {
                let rem = until.duration_since(now);
                let secs = (rem.as_secs_f64().ceil() as u32).clamp(1, self.followup_secs);
                return (WakeState::Active, secs);
            }
        }

        (WakeState::Standby, 0)
    }

    /// Evaluates a transcribed utterance against the wake-word gate and continuous follow-up window.
    pub fn evaluate_utterance(
        &mut self,
        transcript: &str,
        hands_free_active: bool,
        now: Instant,
    ) -> WakeDecision {
        let trimmed = transcript.trim();

        if !hands_free_active || !self.enabled {
            return WakeDecision::PassThrough(trimmed.to_string());
        }

        if self.is_currently_active(now) {
            // Ignore empty / punctuation-only cough/noise transcripts WITHOUT refreshing the
            // active follow-up window so ambient noise can never keep WakeState::Active alive.
            if trimmed.is_empty() || !has_meaningful_content(trimmed) {
                return WakeDecision::PassThrough(String::new());
            }

            if is_dismissal_phrase(trimmed) {
                self.force_standby();
                return WakeDecision::Dismissed;
            }

            // Refresh full follow-up window on every meaningful follow-up turn.
            self.activate(now);

            // If user reflexively repeated the wake word while already active, strip it cleanly.
            return match match_and_strip_wake_word(trimmed, &self.wake_word) {
                WakeMatch::BareWake => WakeDecision::AwakenedBare,
                WakeMatch::WakeWithCommand(cmd) => WakeDecision::PassThrough(cmd),
                WakeMatch::NotMatched => WakeDecision::PassThrough(trimmed.to_string()),
            };
        }

        // Clear any expired active deadline before checking Standby wake word.
        self.force_standby();

        match match_and_strip_wake_word(trimmed, &self.wake_word) {
            WakeMatch::NotMatched => WakeDecision::IgnoredStandby,
            WakeMatch::BareWake => {
                self.activate(now);
                WakeDecision::AwakenedBare
            }
            WakeMatch::WakeWithCommand(cmd) => {
                self.activate(now);
                WakeDecision::AwakenedWithCommand(cmd)
            }
        }
    }
}

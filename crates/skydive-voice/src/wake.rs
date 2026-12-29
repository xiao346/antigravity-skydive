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
    "hello", "okay", "hey", "hi", "ok", "yo", "哈喽", "哈罗", "你好", "嗨", "嘿", "喂", "小",
];

/// Longest-first unambiguous prefix/standalone alias list when the configured wake word is `"sky"`.
///
/// Covers SenseVoice-Small (`zh`/`en`/`ja`/`ko`/`yue`) empirically observed outputs for
/// Chinese/English-accent `"sky"` that almost never start an everyday desktop command, so they
/// can safely match BOTH bare `"<alias>"` AND one-breath `"<alias>，打开浏览器"` / `"<alias>打开浏览器"`.
/// Always anchored to utterance start (or after an optional greeting prefix) with ASCII word-boundary
/// enforcement so mid-sentence mentions (`"下载 skype"`) and English words (`"skyscraper"`,
/// `"skyline"`, `"diskette"`) NEVER falsely wake.
const SKY_ALIASES_LONGEST_FIRST: &[&str] = &[
    // English / Romaji / spacing / STT slip variants (longest first within each prefix family)
    "skydive",
    "skaiy",
    "sakai",
    "sky's",
    "sky’s",
    "s-kai",
    "s kai",
    "s-ky",
    "s ky",
    "skye",
    "skyi",
    "skai",
    "skay",
    "skey",
    "scai",
    "scay",
    "sgai",
    "esky",
    "isky",
    "sky",
    // Japanese / Korean unambiguous katakana, hiragana & hangul variants
    "スカーイ",
    "スカーィ",
    "スカイ",
    "すかい",
    "スカィ",
    "スガイ",
    "使カい",
    "스카이",
    "스까이",
    // Unambiguous 3-char Chinese phonetic transliterations (MUST precede 2-char prefixes!)
    "斯凯伊",
    "斯凯艾",
    "斯盖伊",
    "思凯伊",
    "史凯伊",
    // Unambiguous 2-char Chinese phonetic transliterations (`*凯`, `*盖`, `*改`, `*开`, `*该`, `*嘎`, `*噶`, `*加`, `*卡`, `*客`)
    "斯凯",
    "思凯",
    "史凯",
    "丝凯",
    "司凯",
    "诗凯",
    "世凯",
    "士凯",
    "死凯",
    "四凯",
    "苏凯",
    "赛凯",
    "萨凯",
    "瑟凯",
    "西凯",
    "锡凯",
    "希凯",
    "斯盖",
    "思盖",
    "史盖",
    "丝盖",
    "司盖",
    "斯改",
    "思改",
    "斯开",
    "思开",
    "斯该",
    "丝该",
    "斯嘎",
    "斯噶",
    "斯加",
    "斯卡",
    "思卡",
    "丝卡",
    "史卡",
    "斯客",
];

/// Shorter or slightly riskier phonetic slips that ONLY match when spoken standalone OR
/// immediately followed by punctuation/whitespace — NEVER glued directly onto normal words
/// (e.g. `"四开本画纸"`, `"时开时关"`, `"石凯的歌"`, `"skype会议"`, `"スカート"`, `"스카프"`, `"s key键坏了"`).
const SKY_STANDALONE_OR_PUNCT_ALIASES: &[&str] = &[
    "shi kai",
    "si kai",
    "si gai",
    "skype",
    "s-key",
    "s key",
    "s guy",
    "スカ",
    "스카",
    "스까",
    "丝开",
    "死开",
    "四开",
    "时开",
    "使开",
    "试开",
    "死该",
    "死盖",
    "四盖",
    "十凯",
    "时凯",
    "石凯",
    "是凯",
    "使凯",
    "事凯",
    "试凯",
    "市凯",
    "适凯",
    "识凯",
    "实凯",
    "斯科",
    "斯可",
];

/// Bare-utterance-only English article/plural slips that SenseVoice occasionally emits for an
/// isolated `"sky"` call (`"The sky."`, `"A sky."`, `"Skies."`), strictly restricted to
/// `WakeMatch::BareWake` so everyday English sentences (`"The sky is blue"`, `"A sky full of stars"`,
/// `"Skies are clear"`) can NEVER falsely wake.
const SKY_BARE_ONLY_ALIASES: &[&str] = &["the sky", "a sky", "skies"];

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

/// Raw case-insensitive prefix match without enforcing trailing word boundaries.
fn strip_prefix_raw_ci<'a>(haystack: &'a str, needle: &str) -> Option<&'a str> {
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

    Some(&haystack[last_end..])
}

#[inline]
fn is_ascii_word_boundary(rest: &str) -> bool {
    let mut chars = rest.chars();
    match chars.next() {
        None => true,
        Some(ch) if ch.is_ascii_alphanumeric() => false,
        // Treat English apostrophe contractions/possessives (e.g. `"sky's"`, `"sky'll"`) as part
        // of the same token so `"sky"` never partially strips into `"s"` or `"ll"`.
        Some('\'' | '’') => !chars.next().is_some_and(|c| c.is_ascii_alphanumeric()),
        Some(_) => true,
    }
}

/// Attempts a case-insensitive prefix match of `needle` against `haystack`, enforcing an ASCII
/// word boundary when `needle` ends with an ASCII alphanumeric character so `"sky"` never matches
/// `"skyline"`, `"skyscraper"`, or `"skill"` while still cleanly matching `"sky帮我放首歌"` and
/// `"sky，打开浏览器"`.
fn strip_prefix_word_ci<'a>(haystack: &'a str, needle: &str) -> Option<&'a str> {
    let rest = strip_prefix_raw_ci(haystack, needle)?;
    let needle_ends_ascii_alnum = needle
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    if needle_ends_ascii_alnum && !is_ascii_word_boundary(rest) {
        return None;
    }

    Some(rest)
}

/// Matches dragged trailing vowels when users call `"sky"` from afar (e.g. `"skyy"`, `"skyyy"`,
/// `"skyee"`, `"skyie"`, `"skaii"`, `"s kyyy"`, `"スカーーイ"`, `"スカイーー"`, `"すかいい"`,
/// `"스카이이"`), strictly enforcing an ASCII word boundary on Latin stems so `"skype"`,
/// `"skyscraper"`, `"skyline"`, `"skyed"`, `"skyer"` NEVER partially match.
fn strip_dragged_sky_prefix(haystack: &str) -> Option<&str> {
    const LATIN_DRAGGED_STEMS: &[&str] = &[
        "s-kai", "s kai", "s-key", "s key", "s-ky", "s ky", "skai", "skay", "skey", "scai", "scay",
        "sgai", "sky",
    ];
    for &stem in LATIN_DRAGGED_STEMS {
        if let Some(after_stem) = strip_prefix_raw_ci(haystack, stem) {
            let mut extra_bytes = 0usize;
            for ch in after_stem.chars() {
                if matches!(ch, 'y' | 'Y' | 'i' | 'I' | 'e' | 'E') {
                    extra_bytes += ch.len_utf8();
                } else {
                    break;
                }
            }
            if extra_bytes > 0 {
                let rest = &after_stem[extra_bytes..];
                if is_ascii_word_boundary(rest) {
                    return Some(rest);
                }
            }
        }
    }

    // Dragged Japanese katakana: `"スカ"` + 0+ `'ー'` + (`'イ'` | `'ィ'`) + 0+ (`'ー'` | `'イ'` | `'ィ'`).
    // Never matches `"スカート"` because `'ト'` is not `'イ'`/`'ィ'`.
    if let Some(after_suka) = haystack.strip_prefix("スカ") {
        let mut idx = 0usize;
        let mut chars = after_suka.char_indices().peekable();
        while let Some(&(_, 'ー')) = chars.peek() {
            idx += 'ー'.len_utf8();
            chars.next();
        }
        if let Some(&(_, ch @ ('イ' | 'ィ'))) = chars.peek() {
            idx += ch.len_utf8();
            chars.next();
            while let Some(&(_, trail @ ('ー' | 'イ' | 'ィ'))) = chars.peek() {
                idx += trail.len_utf8();
                chars.next();
            }
            return Some(&after_suka[idx..]);
        }
    }

    // Dragged Japanese hiragana: `"すかい"` + 1+ (`'い'` | `'ー'`).
    if let Some(after_hira) = haystack.strip_prefix("すかい") {
        let mut extra_bytes = 0usize;
        for ch in after_hira.chars() {
            if matches!(ch, 'い' | 'ー') {
                extra_bytes += ch.len_utf8();
            } else {
                break;
            }
        }
        if extra_bytes > 0 {
            return Some(&after_hira[extra_bytes..]);
        }
    }

    // Dragged Korean Hangul: `"스카이"` / `"스까이"` + 1+ `'이'`.
    for stem in ["스카이", "스까이"] {
        if let Some(after_ko) = haystack.strip_prefix(stem) {
            let mut extra_bytes = 0usize;
            for ch in after_ko.chars() {
                if ch == '이' {
                    extra_bytes += ch.len_utf8();
                } else {
                    break;
                }
            }
            if extra_bytes > 0 {
                return Some(&after_ko[extra_bytes..]);
            }
        }
    }

    None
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
            if let Some(rest) = strip_dragged_sky_prefix(candidate) {
                return finalize_wake_remainder(rest);
            }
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
            for &alias in SKY_BARE_ONLY_ALIASES {
                if let Some(rest) = strip_prefix_word_ci(candidate, alias) {
                    if !has_meaningful_content(rest) {
                        return WakeMatch::BareWake;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn sky_alias_tables_have_no_duplicates_or_prefix_shadowing() {
        let mut seen = HashSet::new();
        for &alias in SKY_ALIASES_LONGEST_FIRST
            .iter()
            .chain(SKY_STANDALONE_OR_PUNCT_ALIASES.iter())
            .chain(SKY_BARE_ONLY_ALIASES.iter())
        {
            assert!(
                seen.insert(alias),
                "duplicate alias found across sky alias tables: {alias:?}"
            );
        }

        // In SKY_ALIASES_LONGEST_FIRST, no earlier alias may be a strict prefix of a later alias
        // (would shadow longer transliterations like "斯凯伊" behind "斯凯").
        for (i, &earlier) in SKY_ALIASES_LONGEST_FIRST.iter().enumerate() {
            for &later in &SKY_ALIASES_LONGEST_FIRST[i + 1..] {
                assert!(
                    !later.starts_with(earlier),
                    "earlier alias {earlier:?} shadows later longer alias {later:?}"
                );
            }
        }
    }

    #[test]
    fn sky_phonetic_aliases_true_positives_bare_and_with_commands() {
        // 1) English / Romaji / spacing / hyphenated / apostrophe / dragged vowels (bare)
        for bare in [
            "sky",
            "Sky.",
            "skye",
            "skai",
            "skay",
            "skey",
            "scai",
            "scay",
            "skyi",
            "sgai",
            "sakai",
            "skaiy",
            "s-ky",
            "s ky",
            "S ky!",
            "s-kai",
            "s kai",
            "s-key",
            "s key",
            "S key.",
            "sky's",
            "sky’s",
            "esky",
            "isky",
            "skies",
            "Skies.",
            "a sky",
            "A sky.",
            "the sky",
            "The sky!",
            "si kai",
            "si gai",
            "shi kai",
            "s guy",
            "skyy",
            "skyyy",
            "SkYyYy!",
            "skyee",
            "skyie",
            "skaii",
            "skaiyy",
            "s kyyy!",
            "s-kyyy",
            "s keyyy",
            "hey skyyy",
            "哈罗 sky",
        ] {
            assert_eq!(
                match_and_strip_wake_word(bare, "sky"),
                WakeMatch::BareWake,
                "expected BareWake for English/Romaji/dragged alias {bare:?}"
            );
        }

        // 2) Japanese & Korean SenseVoice outputs (including dragged vowels & Tier-2 standalone)
        for bare in [
            "スカイ",
            "すかい",
            "スカィ",
            "スガイ",
            "スカーイ",
            "スカーィ",
            "スカーーイ",
            "スカイーー",
            "すかいい！",
            "すかいー",
            "使カい",
            "스카이",
            "스까이",
            "스카이이!",
            "スカ。",
            "스카!",
            "스까。",
        ] {
            assert_eq!(
                match_and_strip_wake_word(bare, "sky"),
                WakeMatch::BareWake,
                "expected BareWake for JA/KO alias {bare:?}"
            );
        }

        // 3) Chinese Tier-1 unambiguous phonetic transliterations (bare)
        for bare in [
            "斯凯",
            "思凯",
            "史凯",
            "丝凯",
            "司凯",
            "诗凯",
            "世凯",
            "士凯",
            "死凯",
            "四凯",
            "斯盖",
            "思盖",
            "史盖",
            "丝盖",
            "司盖",
            "斯改",
            "思改",
            "斯开",
            "思开",
            "斯凯伊",
            "斯凯艾",
            "斯盖伊",
            "思凯伊",
            "史凯伊",
            "斯该",
            "丝该",
            "斯嘎",
            "斯噶",
            "斯加",
            "斯卡",
            "思卡",
            "丝卡",
            "史卡",
            "苏凯",
            "赛凯",
            "萨凯",
            "瑟凯",
            "西凯",
            "锡凯",
            "希凯",
            "斯客",
        ] {
            assert_eq!(
                match_and_strip_wake_word(bare, "sky"),
                WakeMatch::BareWake,
                "expected BareWake for Tier-1 Chinese alias {bare:?}"
            );
        }

        // 4) Chinese Tier-2 standalone/punctuated phonetic slips
        for bare in [
            "丝开",
            "死开。",
            "四开！",
            "时开",
            "使开",
            "试开",
            "死该",
            "死盖",
            "四盖",
            "十凯",
            "时凯",
            "石凯",
            "是凯",
            "使凯",
            "事凯",
            "试凯",
            "市凯",
            "适凯",
            "识凯",
            "实凯",
            "斯科。",
            "斯可!",
        ] {
            assert_eq!(
                match_and_strip_wake_word(bare, "sky"),
                WakeMatch::BareWake,
                "expected BareWake for Tier-2 standalone/punct alias {bare:?}"
            );
        }

        // 5) One-breath wake + command (both punctuated and directly glued on Tier 1)
        for (utterance, expected_cmd) in [
            ("嘿 斯凯，打开浏览器", "打开浏览器"),
            ("思凯帮我查天气", "帮我查天气"),
            ("史凯，调大音量", "调大音量"),
            ("斯盖打开记事本", "打开记事本"),
            ("斯卡帮我放首歌", "帮我放首歌"),
            ("斯开，查一下日程", "查一下日程"),
            ("斯凯伊，打开微信", "打开微信"),
            ("skai, open browser", "open browser"),
            ("skye，打开设置", "打开设置"),
            ("s key，打开浏览器", "打开浏览器"),
            ("s ky帮我搜索", "帮我搜索"),
            ("sky's，打开浏览器", "打开浏览器"),
            ("skyyy，打开浏览器", "打开浏览器"),
            ("skyyy帮我查天气", "帮我查天气"),
            ("スカイ，打开浏览器", "打开浏览器"),
            ("すかい、打开浏览器", "打开浏览器"),
            ("スカイーー，下一首", "下一首"),
            ("스카이，打开设置", "打开设置"),
            ("스까이，查天气", "查天气"),
            ("石凯，打开浏览器", "打开浏览器"),
            ("斯科，帮我截屏", "帮我截屏"),
            ("si kai, open terminal", "open terminal"),
        ] {
            assert_eq!(
                match_and_strip_wake_word(utterance, "sky"),
                WakeMatch::WakeWithCommand(expected_cmd.to_string()),
                "expected WakeWithCommand({expected_cmd:?}) for {utterance:?}"
            );
        }
    }

    #[test]
    fn sky_false_positive_guards_never_wake_on_everyday_speech() {
        for non_wake in [
            // English false-positive guards (word boundaries, partial tokens, everyday words/sentences)
            "下载 skype",
            "打开 skype",
            "skype会议",
            "skype账号",
            "skyscraper",
            "skyscrapers are tall",
            "skyline",
            "diskette",
            "skip this",
            "skip",
            "skill",
            "skill issue",
            "skin",
            "skin care",
            "skirt",
            "scar",
            "scan",
            "scan this",
            "scale",
            "scale up",
            "skier",
            "skyed",
            "skyer",
            "sky'll be fine",
            "guy",
            "hey guy",
            "hi guy",
            "ok",
            "okay",
            "hey",
            "hi",
            "hello",
            "The sky is blue",
            "A sky full of stars",
            "Skies are clear today",
            "hey, the sky is blue",
            // Everyday Chinese sentences & forbidden common words
            "开始工作",
            "开始",
            "思考一下",
            "司机师傅",
            "司机来了",
            "时刻注意",
            "世界你好",
            "打开浏览器",
            "打开",
            "死机了",
            "十块钱",
            "试看一下",
            "实况转播",
            "时间到了",
            "使用说明",
            "市中心",
            "过来一下",
            "应该可以",
            "开",
            "来",
            "改",
            "买",
            "快",
            "该",
            "带",
            "太",
            "看",
            "好",
            "是",
            "四",
            "十",
            "卡",
            "高",
            // Tier-2 glued-word protection (must NOT trigger when glued onto normal words!)
            "四开本画纸",
            "时开时关",
            "使开劲儿",
            "试开一下",
            "死开点",
            "丝开包装",
            "石凯的歌",
            "斯科特是谁",
            "斯可馨家具",
            "s key键坏了",
            "スカート",
            "スカッシュ",
            "스카프",
            "스카웃",
        ] {
            assert_eq!(
                match_and_strip_wake_word(non_wake, "sky"),
                WakeMatch::NotMatched,
                "FALSE WAKE GUARD FAILED: {non_wake:?} MUST NOT wake!"
            );
        }
    }
}

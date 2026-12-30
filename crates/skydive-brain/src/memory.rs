//! Persistent multi-turn conversation memory & long-term user preferences (`MemoryStore`).
//!
//! - Atomically persisted to `%LOCALAPPDATA%\AntigravitySkydive\memory.json` (or a custom path in tests)
//! - Maintains a rolling window of the last 16 turns (`ConversationTurn`) plus up to 20 deduplicated
//!   long-term user preferences (`preferences`)
//! - Tracks `synced_to_acp` per turn so local fast-path executions and cross-brain turns are
//!   automatically injected into warm `AntigravityAcpBrain` sessions without repeating already-seen turns
//! - Provides `detect_memory_command` for `"开启新对话"` / `"记住我..."` natural voice & text commands

use serde::{Deserialize, Serialize};
use skydive_protocol::now_ms;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tracing::warn;
use uuid::Uuid;

/// Maximum number of recent conversation turns kept in the rolling memory window.
pub const MAX_MEMORY_TURNS: usize = 16;

/// Maximum number of deduplicated long-term user preferences retained across sessions.
pub const MAX_MEMORY_PREFERENCES: usize = 20;

const MAX_TURN_TEXT_CHARS: usize = 400;
const MAX_SUMMARY_CHARS: usize = 160;
const MAX_WINDOW_CHARS: usize = 120;
const MAX_PREF_CHARS: usize = 160;

/// A single recorded user-assistant interaction turn persisted in `memory.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationTurn {
    pub user_text: String,
    pub assistant_reply: String,
    #[serde(default)]
    pub actions_summary: Option<String>,
    #[serde(default)]
    pub active_window: Option<String>,
    pub timestamp_ms: u64,
    #[serde(default)]
    pub synced_to_acp: bool,
    /// Runtime-only monotonic identifier used to safely watermark ACP synchronization
    /// even when multiple turns occur within the same millisecond.
    #[serde(skip)]
    pub(crate) runtime_seq: u64,
}

/// On-disk JSON payload persisted to `%LOCALAPPDATA%\AntigravitySkydive\memory.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryData {
    #[serde(default)]
    pub turns: Vec<ConversationTurn>,
    #[serde(default)]
    pub preferences: Vec<String>,
}

/// Explicit natural-language memory control commands recognized before routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryCommand {
    /// Clears recent conversation turns and resets live LLM sessions, while keeping preferences.
    ResetConversation,
    /// Saves a long-term user preference (e.g. `"默认用网易云音乐听歌"`, `"回话简短自然"`).
    RememberPreference(String),
}

struct MemoryStoreInner {
    path: Option<PathBuf>,
    state: StdMutex<MemoryState>,
    next_seq: AtomicU64,
}

struct MemoryState {
    data: MemoryData,
    /// Monotonic preference revision counter so warm ACP sessions notice newly added preferences.
    prefs_version: u64,
    prefs_synced_version: u64,
}

/// Snapshot watermark returned alongside formatted memory prompt context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncWatermark {
    pub max_turn_seq: u64,
    pub prefs_version: u64,
}

/// Thread-safe, cloneable persistent memory store shared by `BrainManager` and all 3 brains.
#[derive(Clone)]
pub struct MemoryStore {
    inner: Arc<MemoryStoreInner>,
}

impl MemoryStore {
    /// Returns the default Windows persistence path: `%LOCALAPPDATA%\AntigravitySkydive\memory.json`.
    pub fn default_memory_path() -> PathBuf {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let trimmed = local_app_data.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("AntigravitySkydive")
                    .join("memory.json");
            }
        }
        if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join(".antigravity-skydive")
                    .join("memory.json");
            }
        }
        PathBuf::from("memory.json")
    }

    /// Loads memory from the default `%LOCALAPPDATA%\AntigravitySkydive\memory.json` path,
    /// falling back gracefully to an empty store if missing or corrupted.
    pub fn load_default() -> Self {
        Self::load_or_default(Self::default_memory_path())
    }

    /// Loads memory from a custom path (ideal for unit tests and isolated profiles),
    /// falling back gracefully to an empty store if missing or corrupted.
    pub fn load_or_default(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut data = match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<MemoryData>(&raw) {
                Ok(parsed) => parsed,
                Err(e) => {
                    warn!(path = %path.display(), "Corrupt memory.json; starting with clean defaults: {e}");
                    MemoryData::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => MemoryData::default(),
            Err(e) => {
                warn!(path = %path.display(), "Unable to read memory.json; starting with clean defaults: {e}");
                MemoryData::default()
            }
        };

        // Enforce caps defensively in case an external edit appended extra entries.
        if data.turns.len() > MAX_MEMORY_TURNS {
            let excess = data.turns.len() - MAX_MEMORY_TURNS;
            data.turns.drain(..excess);
        }
        if data.preferences.len() > MAX_MEMORY_PREFERENCES {
            let excess = data.preferences.len() - MAX_MEMORY_PREFERENCES;
            data.preferences.drain(..excess);
        }

        // Assign runtime sequence IDs to loaded turns.
        let mut seq = 1u64;
        for turn in &mut data.turns {
            turn.runtime_seq = seq;
            seq += 1;
        }

        let prefs_version = if data.preferences.is_empty() { 0 } else { 1 };
        Self {
            inner: Arc::new(MemoryStoreInner {
                path: Some(path),
                state: StdMutex::new(MemoryState {
                    data,
                    prefs_version,
                    prefs_synced_version: 0,
                }),
                next_seq: AtomicU64::new(seq),
            }),
        }
    }

    /// Creates an ephemeral in-memory store with no disk I/O (useful for standalone brain tests).
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(MemoryStoreInner {
                path: None,
                state: StdMutex::new(MemoryState {
                    data: MemoryData::default(),
                    prefs_version: 0,
                    prefs_synced_version: 0,
                }),
                next_seq: AtomicU64::new(1),
            }),
        }
    }

    /// Returns the backing file path, if disk persistence is enabled.
    pub fn path(&self) -> Option<&Path> {
        self.inner.path.as_deref()
    }

    /// Records a conversation turn (local fast-path or LLM turn) and persists atomically.
    pub fn record_turn(
        &self,
        user_text: impl Into<String>,
        assistant_reply: impl Into<String>,
        actions_summary: Option<String>,
        active_window: Option<String>,
        synced_to_acp: bool,
    ) {
        let user_clean = truncate_chars(user_text.into().trim(), MAX_TURN_TEXT_CHARS);
        let reply_clean = truncate_chars(assistant_reply.into().trim(), MAX_TURN_TEXT_CHARS);
        let actions_clean = actions_summary
            .map(|s| truncate_chars(s.trim(), MAX_SUMMARY_CHARS))
            .filter(|s| !s.is_empty());
        if user_clean.is_empty() && reply_clean.is_empty() && actions_clean.is_none() {
            return;
        }
        let window_clean = active_window
            .map(|s| truncate_chars(s.trim(), MAX_WINDOW_CHARS))
            .filter(|s| !s.is_empty());

        let seq = self.inner.next_seq.fetch_add(1, Ordering::Relaxed);
        let turn = ConversationTurn {
            user_text: user_clean,
            assistant_reply: reply_clean,
            actions_summary: actions_clean,
            active_window: window_clean,
            timestamp_ms: now_ms(),
            synced_to_acp,
            runtime_seq: seq,
        };

        let snapshot = {
            let mut st = self.inner.state.lock().unwrap();
            st.data.turns.push(turn);
            if st.data.turns.len() > MAX_MEMORY_TURNS {
                let excess = st.data.turns.len() - MAX_MEMORY_TURNS;
                st.data.turns.drain(..excess);
            }
            st.data.clone()
        };

        self.persist_atomic(&snapshot);
    }

    /// Stores a deduplicated long-term user preference (max 20) and persists atomically.
    /// Returns `true` if a non-empty preference was stored/updated.
    pub fn remember_preference(&self, pref: impl Into<String>) -> bool {
        let cleaned = clean_preference_text(&pref.into());
        if cleaned.is_empty() {
            return false;
        }

        let snapshot = {
            let mut st = self.inner.state.lock().unwrap();
            let norm_new = cleaned.to_lowercase();
            // Deduplicate case-insensitively while moving the latest phrasing to the most recent slot.
            if let Some(pos) = st
                .data
                .preferences
                .iter()
                .position(|existing| existing.trim().to_lowercase() == norm_new)
            {
                st.data.preferences.remove(pos);
            }
            st.data.preferences.push(cleaned);
            if st.data.preferences.len() > MAX_MEMORY_PREFERENCES {
                let excess = st.data.preferences.len() - MAX_MEMORY_PREFERENCES;
                st.data.preferences.drain(..excess);
            }
            st.prefs_version = st.prefs_version.saturating_add(1);
            st.data.clone()
        };

        self.persist_atomic(&snapshot);
        true
    }

    /// Clears recent conversation turns while preserving long-term user preferences,
    /// then persists atomically.
    pub fn reset_conversation(&self) {
        let snapshot = {
            let mut st = self.inner.state.lock().unwrap();
            st.data.turns.clear();
            // Ensure a fresh session re-receives preserved preferences.
            st.prefs_synced_version = 0;
            st.data.clone()
        };

        self.persist_atomic(&snapshot);
    }

    /// Returns the number of recent turns currently stored.
    pub fn turn_count(&self) -> usize {
        self.inner.state.lock().unwrap().data.turns.len()
    }

    /// Returns a cloned snapshot of all stored recent turns (oldest first).
    pub fn turns(&self) -> Vec<ConversationTurn> {
        self.inner.state.lock().unwrap().data.turns.clone()
    }

    /// Returns a cloned snapshot of all stored long-term preferences.
    pub fn preferences(&self) -> Vec<String> {
        self.inner.state.lock().unwrap().data.preferences.clone()
    }

    /// Infers the user's preferred music player from remembered preferences (most recent wins).
    /// Returns `Some("cloudmusic")` for NetEase Cloud Music or `Some("qqmusic")` for QQ Music.
    pub fn preferred_music_app(&self) -> Option<&'static str> {
        let st = self.inner.state.lock().unwrap();
        preferred_music_app_from_prefs(&st.data.preferences)
    }

    /// Formats full memory context (long-term preferences + rolling recent turns) for a fresh
    /// or reconnected brain session, returning both the prompt block and a sync watermark.
    pub fn format_full_context(&self) -> (Option<String>, SyncWatermark) {
        let st = self.inner.state.lock().unwrap();
        let max_turn_seq = st
            .data
            .turns
            .iter()
            .map(|t| t.runtime_seq)
            .max()
            .unwrap_or(0);
        let watermark = SyncWatermark {
            max_turn_seq,
            prefs_version: st.prefs_version,
        };

        if st.data.preferences.is_empty() && st.data.turns.is_empty() {
            return (None, watermark);
        }

        let mut sections = Vec::new();
        if !st.data.preferences.is_empty() {
            let mut block = String::from("[长期用户偏好]\n");
            for pref in &st.data.preferences {
                block.push_str(&format!("- {pref}\n"));
            }
            sections.push(block.trim_end().to_string());
        }

        if !st.data.turns.is_empty() {
            let mut block = String::from("[最近多轮对话记忆]\n");
            for turn in &st.data.turns {
                block.push_str(&format_turn_line(turn));
                block.push('\n');
            }
            sections.push(block.trim_end().to_string());
        }

        (Some(sections.join("\n\n")), watermark)
    }

    /// Formats ONLY turns not yet synced to the warm `agy acp` session (`synced_to_acp == false`),
    /// plus newly added preferences if any changed since the last ACP sync.
    pub fn format_unsynced_for_acp(&self) -> (Option<String>, SyncWatermark) {
        let st = self.inner.state.lock().unwrap();
        let unsynced: Vec<&ConversationTurn> = st
            .data
            .turns
            .iter()
            .filter(|t| !t.synced_to_acp)
            .collect();
        let max_turn_seq = unsynced.iter().map(|t| t.runtime_seq).max().unwrap_or(0);
        let prefs_dirty =
            !st.data.preferences.is_empty() && st.prefs_version > st.prefs_synced_version;

        let watermark = SyncWatermark {
            max_turn_seq,
            prefs_version: st.prefs_version,
        };

        if unsynced.is_empty() && !prefs_dirty {
            return (None, watermark);
        }

        let mut sections = Vec::new();
        if prefs_dirty {
            let mut block = String::from("[长期用户偏好更新]\n");
            for pref in &st.data.preferences {
                block.push_str(&format!("- {pref}\n"));
            }
            sections.push(block.trim_end().to_string());
        }

        if !unsynced.is_empty() {
            let mut block = String::from("[刚发生的本地/跨大脑对话补充]\n");
            for turn in unsynced {
                block.push_str(&format_turn_line(turn));
                block.push('\n');
            }
            sections.push(block.trim_end().to_string());
        }

        (Some(sections.join("\n\n")), watermark)
    }

    /// Marks all turns up to `watermark` as `synced_to_acp = true` and persists if modified.
    pub fn mark_synced_to_acp(&self, watermark: SyncWatermark) {
        let maybe_snapshot = {
            let mut st = self.inner.state.lock().unwrap();
            let mut changed = false;
            for turn in &mut st.data.turns {
                if turn.runtime_seq <= watermark.max_turn_seq && !turn.synced_to_acp {
                    turn.synced_to_acp = true;
                    changed = true;
                }
            }
            if watermark.prefs_version > st.prefs_synced_version {
                st.prefs_synced_version = watermark.prefs_version;
            }
            if changed {
                Some(st.data.clone())
            } else {
                None
            }
        };

        if let Some(snapshot) = maybe_snapshot {
            self.persist_atomic(&snapshot);
        }
    }

    fn persist_atomic(&self, data: &MemoryData) {
        let Some(path) = &self.inner.path else {
            return;
        };

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    warn!(path = %parent.display(), "Failed to create memory directory: {e}");
                    return;
                }
            }
        }

        let payload = match serde_json::to_string_pretty(data) {
            Ok(s) => s,
            Err(e) => {
                warn!("Failed to serialize memory.json: {e}");
                return;
            }
        };

        let tmp_name = format!(
            "{}.{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("memory.json"),
            Uuid::new_v4()
        );
        let tmp_path = path.with_file_name(tmp_name);

        if let Err(e) = std::fs::write(&tmp_path, payload.as_bytes()) {
            warn!(path = %tmp_path.display(), "Failed to write temporary memory file: {e}");
            return;
        }

        if let Err(rename_err) = std::fs::rename(&tmp_path, path) {
            // On Windows, transient readers/AV scanners can occasionally block rename;
            // clean up tmp and fall back to direct write so memory is not silently lost.
            let _ = std::fs::remove_file(&tmp_path);
            if let Err(write_err) = std::fs::write(path, payload.as_bytes()) {
                warn!(
                    path = %path.display(),
                    "Failed to persist memory.json (rename: {rename_err}; direct write: {write_err})"
                );
            }
        }
    }
}

/// Inspects a list of preference strings and returns the most recently specified music app
/// (`"cloudmusic"` or `"qqmusic"`), if any.
pub fn preferred_music_app_from_prefs(preferences: &[String]) -> Option<&'static str> {
    for pref in preferences.iter().rev() {
        let lower = pref.to_lowercase();
        if pref.contains("网易云")
            || lower.contains("cloudmusic")
            || lower.contains("netease")
        {
            return Some("cloudmusic");
        }
        if lower.contains("qq音乐") || lower.contains("qqmusic") {
            return Some("qqmusic");
        }
    }
    None
}

/// Composes initial system instructions for realtime WebSocket brains by appending
/// persisted preferences and recent rolling turns to the base instruction.
pub fn compose_instructions_with_memory(base: &str, memory: &MemoryStore) -> String {
    let (ctx, _) = memory.format_full_context();
    match ctx {
        Some(mem_block) => format!("{base}\n\n{mem_block}"),
        None => base.to_string(),
    }
}

fn format_turn_line(turn: &ConversationTurn) -> String {
    let mut line = format!("- 用户: {}", turn.user_text);
    if !turn.assistant_reply.is_empty() {
        line.push_str(&format!(" | 助手: {}", turn.assistant_reply));
    }
    if let Some(act) = turn.actions_summary.as_deref().filter(|s| !s.is_empty()) {
        line.push_str(&format!(" [动作: {act}]"));
    }
    if let Some(win) = turn.active_window.as_deref().filter(|s| !s.is_empty()) {
        line.push_str(&format!(" [窗口: {win}]"));
    }
    line
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

const PREF_TRIM_CHARS: &[char] = &[
    ' ', '\t', '\n', '\r', '。', '！', '？', '.', '!', '?', '，', ',', '：', ':', '、', '“', '”',
    '"', '\'', '吧', '啊', '呀', '哦', '噢',
];

const PREF_EDGE_CHARS: &[char] = &[
    ' ', '\t', '\n', '\r', '。', '！', '.', '!', '，', ',', '：', ':',
];
const SENTENCE_EDGE_CHARS: &[char] = &[' ', '\t', '\n', '\r', '。', '！', '.', '!'];
const CLAUSE_SEP_CHARS: &[char] = &[' ', '，', ',', '：', ':'];

fn clean_preference_text(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches(PREF_EDGE_CHARS);
    truncate_chars(trimmed, MAX_PREF_CHARS)
}

/// Detects natural-language conversation reset or long-term preference storage commands.
///
/// Examples:
/// - `ResetConversation`: `"开启新对话"`, `"新对话"`, `"忘掉刚才的"`, `"清空对话记忆"`,
///   `"重新开始聊"`, `"new chat"`, `"reset memory"`
/// - `RememberPreference`: `"记住我默认用网易云音乐听歌"`, `"以后默认回话简短自然"`,
///   `"记住以后用网易云放歌"`, `"remember that I prefer concise replies"`
pub fn detect_memory_command(text: &str) -> Option<MemoryCommand> {
    let raw = text.trim();
    if raw.is_empty() {
        return None;
    }

    let trimmed = raw.trim_matches(PREF_TRIM_CHARS).trim();
    let lower = trimmed.to_lowercase();

    // 1. Check ResetConversation first.
    // Avoid hijacking prompts explicitly referring to a browser/web app chat (e.g. "在浏览器里开启新对话").
    const EXTERNAL_CHAT_GUARDS: &[&str] = &["浏览器", "网页", "chatgpt", "claude", "网页里"];
    let mentions_external_chat = EXTERNAL_CHAT_GUARDS
        .iter()
        .any(|g| trimmed.contains(g) || lower.contains(g));

    if !mentions_external_chat {
        // Strip common polite wrappers for reset matching.
        let mut core = trimmed.to_string();
        for prefix in [
            "麻烦帮我", "请帮我", "帮我", "请你", "请", "给我", "现在", "立刻", "马上",
            "please ", "can you ", "could you ",
        ] {
            let core_lower = core.to_lowercase();
            if prefix.is_ascii() {
                if core_lower.starts_with(prefix) {
                    core = core[prefix.len()..].trim().to_string();
                }
            } else if let Some(rest) = core.strip_prefix(prefix) {
                core = rest.trim().to_string();
            }
        }
        for suffix in ["一下", "好了", "吧", "啦", "谢谢", " please", " now"] {
            let core_lower = core.to_lowercase();
            if suffix.is_ascii() {
                if core_lower.ends_with(suffix) {
                    let keep = core.len() - suffix.len();
                    core = core[..keep].trim().to_string();
                }
            } else if let Some(head) = core.strip_suffix(suffix) {
                core = head.trim().to_string();
            }
        }
        let core_lower = core.to_lowercase();

        const RESET_EXACT: &[&str] = &[
            "开启新对话",
            "开始新对话",
            "开个新对话",
            "新建对话",
            "新对话",
            "忘掉刚才的",
            "忘了刚才的",
            "忘掉之前的",
            "忘了之前的",
            "忘掉刚才说的",
            "忘掉前面说的",
            "忘掉刚才的对话",
            "忘记刚才的",
            "清空对话记忆",
            "清除对话记忆",
            "清空记忆",
            "清除记忆",
            "清空对话",
            "重置记忆",
            "重置对话",
            "重置对话记忆",
            "重新开始聊",
            "重新开始对话",
            "重新聊",
            "new chat",
            "start new chat",
            "start a new chat",
            "new conversation",
            "reset memory",
            "clear memory",
            "reset conversation",
            "clear conversation",
            "forget previous",
            "forget what i just said",
        ];

        if RESET_EXACT.contains(&core.as_str()) || RESET_EXACT.contains(&core_lower.as_str()) {
            return Some(MemoryCommand::ResetConversation);
        }
    }

    // 2. Check RememberPreference.
    // Guard against negations, questions, or login password prompts.
    const REMEMBER_GUARDS: &[&str] = &[
        "不要记住",
        "别记住",
        "密码",
        "登录",
        "账号",
        "记住我了吗",
        "记住吗",
        "还记得",
        "don't remember",
        "do not remember",
        "password",
    ];
    if REMEMBER_GUARDS
        .iter()
        .any(|g| raw.contains(g) || lower.contains(g))
    {
        return None;
    }

    // Normalize leading polite prefixes before checking remember stems.
    let mut candidate = raw.trim().trim_matches(SENTENCE_EDGE_CHARS);
    for polite in ["麻烦帮我", "请帮我", "帮我", "请你", "请", "你", "please "] {
        if polite.is_ascii() {
            if candidate.to_lowercase().starts_with(polite) {
                candidate = candidate[polite.len()..].trim();
            }
        } else if let Some(rest) = candidate.strip_prefix(polite) {
            let r = rest.trim();
            if !r.is_empty() {
                candidate = r;
            }
        }
    }

    // Rule A: "记住以后..." / "记住，以后..."
    for prefix in ["记住以后", "记住，以后", "记住,以后"] {
        if let Some(rest) = candidate.strip_prefix(prefix) {
            let pref = clean_preference_text(rest);
            if pref.chars().count() >= 2 {
                return Some(MemoryCommand::RememberPreference(pref));
            }
        }
    }

    // Rule B: "以后默认..." -> keep "默认..."
    if let Some(rest) = candidate.strip_prefix("以后默认") {
        let rest_clean = clean_preference_text(rest);
        if rest_clean.chars().count() >= 2 {
            return Some(MemoryCommand::RememberPreference(format!(
                "默认{rest_clean}"
            )));
        }
    }

    // Rule C: "记住我..." -> if followed by "默认"/"以后" strip "我", else keep "我..." so "我叫小明" stays intact
    if let Some(rest) = candidate.strip_prefix("记住我") {
        let rest_trimmed = rest.trim_start_matches(CLAUSE_SEP_CHARS);
        if !rest_trimmed.is_empty() {
            let extracted = if let Some(after_later) = rest_trimmed.strip_prefix("以后") {
                clean_preference_text(after_later)
            } else if rest_trimmed.starts_with("默认") {
                clean_preference_text(rest_trimmed)
            } else {
                clean_preference_text(&format!("我{rest_trimmed}"))
            };
            if extracted.chars().count() >= 2 {
                return Some(MemoryCommand::RememberPreference(extracted));
            }
        }
    }

    // Rule D: "记住，..." / "记住: ..." / "记住..." (general Chinese remember)
    if let Some(rest) = candidate.strip_prefix("记住") {
        let mut rest_trimmed = rest.trim_start_matches(CLAUSE_SEP_CHARS);
        if let Some(after_yixia) = rest_trimmed.strip_prefix("一下") {
            rest_trimmed = after_yixia.trim_start_matches(CLAUSE_SEP_CHARS);
        }
        // Avoid matching short non-preference phrases like "记住这个" / "记住这"
        if !rest_trimmed.is_empty()
            && !matches!(rest_trimmed, "这个" | "这" | "它" | "那个" | "了")
        {
            let pref = clean_preference_text(rest_trimmed);
            if pref.chars().count() >= 2 {
                return Some(MemoryCommand::RememberPreference(pref));
            }
        }
    }

    // Rule E: English "remember that ..." / "remember: ..."
    let cand_lower = candidate.to_lowercase();
    for en_prefix in ["remember that ", "remember: ", "remember, "] {
        if cand_lower.starts_with(en_prefix) {
            let pref = clean_preference_text(&candidate[en_prefix.len()..]);
            if pref.chars().count() >= 2 {
                return Some(MemoryCommand::RememberPreference(pref));
            }
        }
    }

    None
}

//! Zero-key local `agy acp` brain backend (`AntigravityAcpBrain`).
//!
//! Speaks JSON-RPC 2.0 over stdio to a persistent hidden `agy acp` child process:
//! - Auto-discovers `agy` across ALL Windows install locations (`SKYDIVE_AGY_PATH` -> `PATH` ->
//!   standard `%LOCALAPPDATA%` / `%APPDATA%` / `%ProgramFiles%` / `%USERPROFILE%` dirs ->
//!   Windows Registry App Paths, Uninstall keys & Registry Environment PATH)
//! - Spawns with `CREATE_NO_WINDOW` on Windows (never flashes a black terminal)
//! - Keeps session warm across turns with 3ms `session/set_model` hot-switching
//! - Streams `session/update` (`agent_message_chunk`) notifications into live `TextDelta` captions
//! - Supports native inline `image/jpeg` (SoM) and `audio/wav` prompt blocks
//! - Supports lock-free instant `session/cancel` for 1ms emergency stop / barge-in

use crate::events::{
    is_auth_error_text, BrainError, BrainEvent, BrainSession, BrainTurnInput, CaptionScaleDirective,
};
use crate::memory::MemoryStore;
use crate::parser::{
    build_acp_turn_text, is_action_high_risk, parse_structured_response,
    IncrementalPlanActionScanner, ParsedBrainResponse, StreamingReplyFilter, PLAN_CLOSE_TAG,
    SKYDIVE_SYSTEM_INSTRUCTION,
};
use crate::router::{route_turn, IntentRoute};
use crate::util::bytes_to_base64;
use async_trait::async_trait;
use serde_json::{json, Value};
use skydive_protocol::{
    ActionBatch, AgentState, BrainProvider, DesktopAction, OverlayCommand, RiskLevel,
    ScreenFrameSummary, SkydiveConfig,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Mutex, Notify};
use tracing::{debug, info, warn};

/// Bounded post-cancel grace window before dropping/recycling a stale `agy acp` connection
/// so a slow-unwinding cancelled `session/prompt` never blocks the user's next turn.
pub(crate) const POST_CANCEL_GRACE_TIMEOUT: Duration = Duration::from_millis(2500);

/// Default fast model ID when `cfg.agy_fast_model` is blank.
pub(crate) const DEFAULT_ACP_FAST_MODEL: &str = "gemini-4-hydrogen-low";

/// Maximum retry attempts for cold `session/new` `avail=0` race & `session/set_model` errors.
const SESSION_MODEL_RETRY_ATTEMPTS: u32 = 3;

/// Delay between `session/new` / `session/set_model` retry attempts on a warm daemon.
const SESSION_MODEL_RETRY_DELAY: Duration = Duration::from_millis(250);

/// Rotate the warm `agy acp` session via `session/close` + `session/new` (~31ms) once this
/// many visual (screenshot-bearing) turns have accumulated, keeping context lean without
/// killing the child process.
pub(crate) const VISUAL_TURNS_ROTATION_THRESHOLD: u32 = 8;

/// Subdirectories relative to an Antigravity install root where `agy` may reside.
const AGY_INSTALL_SUBDIRS: &[&str] = &["", "bin", "cli", "resources\\bin", "resources\\app\\bin"];

/// Candidate filenames for `agy`, ordered so native `.exe` always wins over `.cmd`/`.bat` shims.
#[cfg(windows)]
const AGY_BIN_CANDIDATES: &[&str] = &["agy.exe", "agy.cmd", "agy.bat", "agy"];

#[cfg(not(windows))]
const AGY_BIN_CANDIDATES: &[&str] = &["agy"];

/// Probes a list of candidate directories for an `agy` executable, preferring native `agy.exe`
/// over `.cmd`/`.bat` shims across the search list.
pub(crate) fn probe_agy_in_dirs<I, P>(dirs: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    let mut shim_fallback: Option<PathBuf> = None;
    for dir in dirs {
        let dir = dir.as_ref();
        if dir.as_os_str().is_empty() {
            continue;
        }
        for &bin in AGY_BIN_CANDIDATES {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                if bin.eq_ignore_ascii_case("agy.exe") || !cfg!(windows) {
                    return Some(candidate);
                }
                if shim_fallback.is_none() {
                    shim_fallback = Some(candidate);
                }
            }
        }
    }
    shim_fallback
}

/// Pushes an Antigravity root directory plus its standard CLI subdirectories (`bin`, `cli`,
/// `resources\bin`, `resources\app\bin`) into `out`.
pub(crate) fn push_install_root_candidates(out: &mut Vec<PathBuf>, root: &Path) {
    if root.as_os_str().is_empty() {
        return;
    }
    for sub in AGY_INSTALL_SUBDIRS {
        if sub.is_empty() {
            out.push(root.to_path_buf());
        } else {
            out.push(root.join(sub));
        }
    }
}

/// Expands common `%VAR%` Windows environment references found inside Registry `REG_EXPAND_SZ`
/// values (such as `%LOCALAPPDATA%\Programs\Antigravity`).
pub(crate) fn expand_windows_env_vars(raw: &str) -> String {
    let mut result = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        result.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var_name = &after[..end];
            if !var_name.is_empty() {
                if let Ok(val) = std::env::var(var_name) {
                    result.push_str(&val);
                    rest = &after[end + 1..];
                    continue;
                }
            }
            result.push('%');
            result.push_str(var_name);
            result.push('%');
            rest = &after[end + 1..];
        } else {
            result.push_str(&rest[start..]);
            return result;
        }
    }
    result.push_str(rest);
    result
}

/// Extracts the parent install directory from Windows Registry values such as:
/// - `InstallLocation`: `C:\Users\Alice\AppData\Local\Programs\Antigravity`
/// - `DisplayIcon`: `C:\Users\Alice\AppData\Local\Programs\antigravity\Antigravity.exe,0`
/// - `UninstallString`: `"C:\Users\Alice\AppData\Local\Programs\antigravity\Uninstall Antigravity.exe" /currentuser`
pub(crate) fn extract_install_dir_from_registry_value(raw: &str) -> Option<PathBuf> {
    let expanded = expand_windows_env_vars(raw.trim());
    let trimmed = expanded.trim();
    if trimmed.is_empty() {
        return None;
    }

    let path_str = if let Some(after_quote) = trimmed.strip_prefix('"') {
        after_quote.split('"').next().unwrap_or("").trim()
    } else {
        // Strip trailing icon index (e.g. `,0`) first, then any CLI arguments after `.exe`
        let no_icon = match trimmed.rfind(',') {
            Some(idx) if trimmed[idx + 1..].trim().chars().all(|c| c.is_ascii_digit() || c == '-') => {
                trimmed[..idx].trim()
            }
            _ => trimmed,
        };
        let lower = no_icon.to_ascii_lowercase();
        if let Some(exe_pos) = lower.find(".exe") {
            &no_icon[..exe_pos + 4]
        } else {
            no_icon
        }
    };

    let clean = path_str.trim().trim_matches('"');
    if clean.is_empty() {
        return None;
    }

    let p = PathBuf::from(clean);
    let lower = clean.to_ascii_lowercase();
    if lower.ends_with(".exe") || lower.ends_with(".cmd") || lower.ends_with(".bat") || lower.ends_with(".ico") {
        p.parent().map(Path::to_path_buf)
    } else {
        Some(p)
    }
}

#[cfg(windows)]
mod win_reg_discovery {
    use super::{
        expand_windows_env_vars, extract_install_dir_from_registry_value,
        push_install_root_candidates,
    };
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn open_key(root: HKEY, subkey: &str) -> Option<RegKeyGuard> {
        let wide = to_wide_nul(subkey);
        let mut hkey = HKEY::default();
        let status = unsafe { RegOpenKeyExW(root, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut hkey) };
        if status == ERROR_SUCCESS {
            Some(RegKeyGuard(hkey))
        } else {
            None
        }
    }

    fn query_string_value(hkey: HKEY, value_name: Option<&str>) -> Option<String> {
        let wide_name = value_name.map(to_wide_nul);
        let name_ptr = match &wide_name {
            Some(v) => PCWSTR(v.as_ptr()),
            None => PCWSTR::null(),
        };

        let mut reg_type = REG_VALUE_TYPE::default();
        let mut byte_len: u32 = 0;
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                name_ptr,
                None,
                Some(&mut reg_type),
                None,
                Some(&mut byte_len),
            )
        };
        if status != ERROR_SUCCESS || byte_len == 0 {
            return None;
        }
        if reg_type != REG_SZ && reg_type != REG_EXPAND_SZ {
            return None;
        }

        let mut buf = vec![0u8; byte_len as usize];
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                name_ptr,
                None,
                Some(&mut reg_type),
                Some(buf.as_mut_ptr()),
                Some(&mut byte_len),
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }

        let (pairs, _) = buf.as_chunks::<2>();
        let mut wide: Vec<u16> = pairs
            .iter()
            .map(|&[lo, hi]| u16::from_le_bytes([lo, hi]))
            .collect();
        while wide.last() == Some(&0) {
            wide.pop();
        }
        let s = OsString::from_wide(&wide).to_string_lossy().into_owned();
        if reg_type == REG_EXPAND_SZ {
            Some(expand_windows_env_vars(&s))
        } else {
            Some(s)
        }
    }

    /// Collects candidate directories (and direct `App Paths` files) from Windows Registry:
    /// 1) `App Paths\agy.exe` & `App Paths\Antigravity.exe` (HKCU & HKLM)
    /// 2) `Uninstall` entries matching `Antigravity` (HKCU, HKLM, WOW6432Node)
    /// 3) Registry `Environment\Path` (HKCU & HKLM) for newly installed CLIs not yet in process PATH
    pub fn collect_registry_candidates() -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut direct_files = Vec::new();
        let mut dirs = Vec::new();

        // 1) App Paths
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for app in ["agy.exe", "Antigravity.exe"] {
                let subkey = format!(
                    r"Software\Microsoft\Windows\CurrentVersion\App Paths\{app}"
                );
                if let Some(key) = open_key(root, &subkey) {
                    if let Some(default_val) = query_string_value(key.0, None) {
                        let clean = expand_windows_env_vars(default_val.trim().trim_matches('"'));
                        let p = PathBuf::from(&clean);
                        if app.eq_ignore_ascii_case("agy.exe") {
                            direct_files.push(p.clone());
                        }
                        if let Some(parent) = p.parent() {
                            push_install_root_candidates(&mut dirs, parent);
                        }
                    }
                    if let Some(path_val) = query_string_value(key.0, Some("Path")) {
                        for entry in std::env::split_paths(&expand_windows_env_vars(&path_val)) {
                            push_install_root_candidates(&mut dirs, &entry);
                        }
                    }
                }
            }
        }

        // 2) Uninstall registry keys (HKCU + HKLM + WOW6432Node)
        let uninstall_roots = [
            (HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
            (HKEY_LOCAL_MACHINE, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
            (
                HKEY_LOCAL_MACHINE,
                r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
        ];
        for (hive, subkey_path) in uninstall_roots {
            let Some(parent_key) = open_key(hive, subkey_path) else {
                continue;
            };
            let mut idx: u32 = 0;
            loop {
                let mut name_buf = [0u16; 256];
                let mut name_len = name_buf.len() as u32;
                let status = unsafe {
                    RegEnumKeyExW(
                        parent_key.0,
                        idx,
                        PWSTR(name_buf.as_mut_ptr()),
                        &mut name_len,
                        None,
                        PWSTR::null(),
                        None,
                        None,
                    )
                };
                if status == ERROR_NO_MORE_ITEMS {
                    break;
                }
                idx += 1;
                if status != ERROR_SUCCESS || name_len == 0 {
                    continue;
                }
                let child_name = OsString::from_wide(&name_buf[..name_len as usize])
                    .to_string_lossy()
                    .into_owned();
                let full_child = format!(r"{subkey_path}\{child_name}");
                let Some(child_key) = open_key(hive, &full_child) else {
                    continue;
                };
                let display_name = query_string_value(child_key.0, Some("DisplayName"))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if !display_name.contains("antigravity") {
                    continue;
                }
                for field in ["InstallLocation", "DisplayIcon", "UninstallString"] {
                    if let Some(val) = query_string_value(child_key.0, Some(field)) {
                        if let Some(dir) = extract_install_dir_from_registry_value(&val) {
                            push_install_root_candidates(&mut dirs, &dir);
                        }
                    }
                }
            }
        }

        // 3) User & System Registry PATH (catches CLI installed without Explorer restart)
        for (hive, subkey) in [
            (HKEY_CURRENT_USER, "Environment"),
            (
                HKEY_LOCAL_MACHINE,
                r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
            ),
        ] {
            if let Some(key) = open_key(hive, subkey) {
                if let Some(path_val) = query_string_value(key.0, Some("Path")) {
                    for entry in std::env::split_paths(&expand_windows_env_vars(&path_val)) {
                        dirs.push(entry);
                    }
                }
            }
        }

        (direct_files, dirs)
    }
}

/// Discovers the local `agy` executable path across all Windows / Unix install locations.
///
/// Search priority:
/// 1. `SKYDIVE_AGY_PATH` environment variable (direct binary file or directory containing `agy`)
/// 2. Current process `PATH` (preferring native `agy.exe` over `.cmd`/`.bat` shims)
/// 3. Standard user & system Antigravity install directories (`%LOCALAPPDATA%`, `%APPDATA%`,
///    `%ProgramFiles%`, `%ProgramFiles(x86)%`, `%USERPROFILE%`, `%ProgramData%`)
/// 4. Windows Registry (`App Paths`, `Uninstall` keys, and User/Machine `Environment\Path`)
pub fn discover_agy_binary() -> Option<PathBuf> {
    // 1. Explicit environment override (file path or directory)
    if let Ok(custom) = std::env::var("SKYDIVE_AGY_PATH") {
        let trimmed = custom.trim().trim_matches('"');
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
            if p.is_dir() {
                if let Some(found) = probe_agy_in_dirs([&p]) {
                    return Some(found);
                }
            }
        }
    }

    // 2. Search current process PATH
    if let Some(path_var) = std::env::var_os("PATH") {
        if let Some(found) = probe_agy_in_dirs(std::env::split_paths(&path_var)) {
            return Some(found);
        }
    }

    // 3. Standard Windows user & system installation directories (zero hardcoded user/drive paths)
    let mut standard_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data);
        push_install_root_candidates(&mut standard_dirs, &base.join("Programs").join("Antigravity"));
        push_install_root_candidates(
            &mut standard_dirs,
            &base.join("Programs").join("AntigravityCLI"),
        );
        push_install_root_candidates(&mut standard_dirs, &base.join("Antigravity"));
        push_install_root_candidates(&mut standard_dirs, &base.join("AntigravityCLI"));
    }
    if let Ok(app_data) = std::env::var("APPDATA") {
        let base = PathBuf::from(app_data);
        push_install_root_candidates(&mut standard_dirs, &base.join("Antigravity"));
        standard_dirs.push(base.join("npm"));
    }
    for pf_var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(pf) = std::env::var(pf_var) {
            let base = PathBuf::from(pf);
            push_install_root_candidates(&mut standard_dirs, &base.join("Antigravity"));
            push_install_root_candidates(&mut standard_dirs, &base.join("AntigravityCLI"));
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let base = PathBuf::from(profile);
        standard_dirs.push(base.join(".gemini").join("antigravity").join("bin"));
        standard_dirs.push(base.join(".antigravity").join("bin"));
        standard_dirs.push(base.join(".antigravity"));
        standard_dirs.push(base.join(".local").join("bin"));
        standard_dirs.push(base.join("scoop").join("shims"));
    }
    if let Ok(program_data) = std::env::var("ProgramData") {
        standard_dirs.push(PathBuf::from(program_data).join("chocolatey").join("bin"));
    }
    if let Some(found) = probe_agy_in_dirs(&standard_dirs) {
        return Some(found);
    }

    // 4. Windows Registry App Paths, Uninstall keys, and Registry Environment PATH
    #[cfg(windows)]
    {
        let (direct_files, reg_dirs) = win_reg_discovery::collect_registry_candidates();
        if let Some(found) = direct_files.into_iter().find(|p| p.is_file()) {
            return Some(found);
        }
        if let Some(found) = probe_agy_in_dirs(&reg_dirs) {
            return Some(found);
        }
    }

    None
}

/// Builds JSON-RPC 2.0 `initialize` request for `agy acp`.
pub fn build_initialize_request(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {}
        }
    })
}

/// Builds JSON-RPC 2.0 `session/new` request for `agy acp`.
pub fn build_session_new_request(id: u64, cwd: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/new",
        "params": {
            "cwd": cwd,
            "mcpServers": []
        }
    })
}

/// Builds JSON-RPC 2.0 `session/close` request to cleanly retire a session on the warm process.
pub fn build_session_close_request(id: u64, session_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/close",
        "params": {
            "sessionId": session_id
        }
    })
}

/// Returns `true` if a `session/new` response reports an empty `models.availableModels` array
/// (the cold `agy acp` daemon `avail=0` race where immediate `session/set_model` fails with
/// `Unknown model ID`).
pub(crate) fn session_new_models_empty(res: &Value) -> bool {
    res.get("models")
        .and_then(|m| m.get("availableModels"))
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
}

/// Returns `true` when `text` is an autonomous continuation (`"上一步已完成..."`) or
/// visual verification retry (`"刚执行「..."`) turn that must keep its live in-session context.
pub(crate) fn is_continuation_or_verify_prompt(text: Option<&str>) -> bool {
    let Some(t) = text.map(str::trim) else {
        return false;
    };
    t.starts_with("上一步已完成") || t.starts_with("刚执行「")
}

/// Builds JSON-RPC 2.0 `session/set_model` request (3ms hot model switch!).
pub fn build_set_model_request(id: u64, session_id: &str, model_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/set_model",
        "params": {
            "sessionId": session_id,
            "modelId": model_id
        }
    })
}

/// Builds the multimodal `prompt` content array for `session/prompt`
/// (text block + optional inline SoM JPEG + optional inline 16kHz WAV audio).
pub fn build_acp_prompt_blocks(
    prompt_text: &str,
    screen: Option<&ScreenFrameSummary>,
    attach_image: bool,
    audio_wav: Option<&[u8]>,
) -> Vec<Value> {
    let mut blocks = vec![json!({
        "type": "text",
        "text": prompt_text
    })];

    if attach_image {
        if let Some(frame) = screen {
            if let Some(b64) = frame.image_base64.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let mime = frame
                    .image_mime
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("image/jpeg");
                blocks.push(json!({
                    "type": "image",
                    "mimeType": mime,
                    "data": b64
                }));
            }
        }
    }

    if let Some(wav) = audio_wav.filter(|b| !b.is_empty()) {
        blocks.push(json!({
            "type": "audio",
            "mimeType": "audio/wav",
            "data": bytes_to_base64(wav)
        }));
    }

    blocks
}

/// Builds JSON-RPC 2.0 `session/prompt` request for `agy acp`.
pub fn build_prompt_request(
    id: u64,
    session_id: &str,
    prompt_text: &str,
    screen: Option<&ScreenFrameSummary>,
    attach_image: bool,
    audio_wav: Option<&[u8]>,
) -> Value {
    let blocks = build_acp_prompt_blocks(prompt_text, screen, attach_image, audio_wav);
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": blocks
        }
    })
}

/// Builds JSON-RPC 2.0 `session/cancel` notification for instant 1ms emergency stop.
pub fn build_cancel_notification(session_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": {
            "sessionId": session_id
        }
    })
}

/// Extracts streaming text delta from an `agy acp` `session/update` JSON-RPC message.
pub fn extract_acp_message_chunk(msg: &Value) -> Option<&str> {
    if msg.get("method").and_then(Value::as_str) != Some("session/update") {
        return None;
    }
    let update = msg.get("params")?.get("update")?;
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("agent_message_chunk") {
        return None;
    }
    let content = update.get("content")?;
    if content.get("type").and_then(Value::as_str) == Some("text") {
        content.get("text").and_then(Value::as_str)
    } else {
        None
    }
}

/// Incremental sentence/clause splitter for streaming clause-by-clause TTS.
///
/// Emits complete natural clauses as soon as a sentence boundary (`。`, `！`, `？`, `\n`, `!`, `?`,
/// `；`, `;`) arrives, or a comma (`，`, `,`) arrives after at least 12 characters, so voice output
/// begins speaking sentence 1 while the rest of the reply and `<skydive_plan>` are still streaming.
#[derive(Debug, Default)]
pub struct ClauseSplitter {
    buf: String,
}

impl ClauseSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    fn has_speakable_content(s: &str) -> bool {
        s.chars()
            .any(|c| c.is_alphanumeric() || ('\u{4E00}'..='\u{9FFF}').contains(&c))
    }

    /// Pushes a clean streaming text delta and returns zero or more newly completed clauses.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        let mut out = Vec::new();
        for ch in delta.chars() {
            self.buf.push(ch);
            let is_hard_boundary = matches!(ch, '。' | '！' | '？' | '\n' | '!' | '?' | '；' | ';');
            let is_comma_boundary =
                matches!(ch, '，' | ',') && self.buf.trim().chars().count() >= 12;

            if is_hard_boundary || is_comma_boundary {
                let candidate = self.buf.trim();
                if Self::has_speakable_content(candidate) {
                    out.push(candidate.to_string());
                }
                self.buf.clear();
            }
        }
        out
    }

    /// Flushes any remaining trailing text at the end of a stream.
    pub fn finish(&mut self) -> Option<String> {
        let candidate = self.buf.trim().to_string();
        self.buf.clear();
        if Self::has_speakable_content(&candidate) {
            Some(candidate)
        } else {
            None
        }
    }
}

struct ActiveTurnState {
    filter: StreamingReplyFilter,
    clause_splitter: ClauseSplitter,
    plan_scanner: IncrementalPlanActionScanner,
    accumulated: String,
    cancelled: Arc<AtomicBool>,
    screen_snapshot: Option<ScreenFrameSummary>,
    route_caption_scale: Option<CaptionScaleDirective>,
    plan_dispatched: bool,
}

struct CancelHandle {
    stdin_tx: mpsc::UnboundedSender<String>,
    session_id: String,
    active_cancel: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
}

pub(crate) type PendingRpcMap =
    Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<Value, BrainError>>>>>;

struct AcpConnection {
    stdin_tx: mpsc::UnboundedSender<String>,
    pending: PendingRpcMap,
    active_turn: Arc<StdMutex<Option<ActiveTurnState>>>,
    cwd: String,
    session_id: String,
    current_model: String,
    system_header_sent: bool,
    visual_turns_in_session: u32,
    alive: Arc<AtomicBool>,
    child: Child,
}

/// Persistent zero-key brain backed by local `agy acp`.
pub struct AntigravityAcpBrain {
    config: Arc<StdMutex<SkydiveConfig>>,
    default_cwd: Arc<StdMutex<String>>,
    agy_path_override: Option<PathBuf>,
    events_tx: mpsc::UnboundedSender<BrainEvent>,
    memory: MemoryStore,
    next_id: AtomicU64,
    turn_lock: Mutex<()>,
    conn: Mutex<Option<AcpConnection>>,
    /// Lock-free / non-async handle so 1ms emergency stop never waits for an in-flight turn.
    cancel_handle: Arc<StdMutex<Option<CancelHandle>>>,
    latest_screen: Arc<StdMutex<Option<ScreenFrameSummary>>>,
}

impl AntigravityAcpBrain {
    pub fn new(
        config: SkydiveConfig,
        default_cwd: impl Into<String>,
        events_tx: mpsc::UnboundedSender<BrainEvent>,
    ) -> Self {
        Self {
            config: Arc::new(StdMutex::new(config)),
            default_cwd: Arc::new(StdMutex::new(default_cwd.into())),
            agy_path_override: None,
            events_tx,
            memory: MemoryStore::in_memory(),
            next_id: AtomicU64::new(1),
            turn_lock: Mutex::new(()),
            conn: Mutex::new(None),
            cancel_handle: Arc::new(StdMutex::new(None)),
            latest_screen: Arc::new(StdMutex::new(None)),
        }
    }

    /// Attaches a shared persistent `MemoryStore` for multi-turn continuity & preference injection.
    pub fn with_memory(mut self, memory: MemoryStore) -> Self {
        self.memory = memory;
        self
    }

    /// Cleanly resets the active `agy acp` session by recycling via `session/close` +
    /// `session/new` (~31ms) + `session/set_model` (<3ms) on the SAME warm child process,
    /// falling back to process shutdown/respawn ONLY if the process is dead or `session/new` fails.
    pub async fn reset_session(&self) -> Result<(), BrainError> {
        self.cancel_now();
        let _turn_guard = self.turn_lock.lock().await;
        let target_fast_model = self.effective_fast_model();

        let recycle_outcome = {
            let mut guard = self.conn.lock().await;
            match guard.as_mut() {
                Some(conn) if conn.alive.load(Ordering::Relaxed) => {
                    Some(self.recycle_session_in_place(conn, Some(&target_fast_model)).await)
                }
                Some(_) => Some(Err(BrainError::NotConnected(BrainProvider::AntigravityAcp))),
                None => return Ok(()),
            }
        };

        match recycle_outcome {
            Some(Ok(())) => {
                info!("Recycled warm `agy acp` session in place via session/close + session/new");
                Ok(())
            }
            Some(Err(e)) => {
                warn!("Warm `agy acp` session recycle failed ({e}); falling back to process respawn");
                self.shutdown().await
            }
            None => Ok(()),
        }
    }

    fn effective_fast_model(&self) -> String {
        let cfg = self.config.lock().unwrap();
        if cfg.agy_fast_model.trim().is_empty() {
            DEFAULT_ACP_FAST_MODEL.to_string()
        } else {
            cfg.agy_fast_model.clone()
        }
    }

    /// Best-effort `session/close` RPC so the warm `agy acp` process releases old session state.
    async fn close_session_best_effort(
        &self,
        stdin_tx: &mpsc::UnboundedSender<String>,
        pending: &PendingRpcMap,
        session_id: &str,
    ) {
        if session_id.trim().is_empty() {
            return;
        }
        let close_id = self.alloc_id();
        let close_req = build_session_close_request(close_id, session_id);
        if let Err(e) = send_rpc_raw(
            stdin_tx,
            pending,
            close_id,
            &close_req,
            Duration::from_secs(2),
        )
        .await
        {
            debug!(session_id = %session_id, "best-effort session/close ignored: {e}");
        }
    }

    /// Calls `session/new` with up to 3 attempts (250ms backoff) if cold `agy acp` returns
    /// empty `models.availableModels` (preventing subsequent `Unknown model ID` fallback to
    /// slow `gemini-4-neon-high`).
    async fn open_session_with_retry(
        &self,
        stdin_tx: &mpsc::UnboundedSender<String>,
        pending: &PendingRpcMap,
        cwd: &str,
    ) -> Result<(String, String), BrainError> {
        let mut last_result: Option<(String, String)> = None;
        for attempt in 1..=SESSION_MODEL_RETRY_ATTEMPTS {
            let new_id = self.alloc_id();
            let new_req = build_session_new_request(new_id, cwd);
            let new_res = send_rpc_raw(
                stdin_tx,
                pending,
                new_id,
                &new_req,
                Duration::from_secs(20),
            )
            .await?;

            let session_id = new_res
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| BrainError::Protocol("session/new missing sessionId".into()))?
                .to_string();

            let current_model = new_res
                .get("models")
                .and_then(|m| m.get("currentModelId"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();

            if session_new_models_empty(&new_res) && attempt < SESSION_MODEL_RETRY_ATTEMPTS {
                warn!(
                    attempt,
                    session_id = %session_id,
                    "`agy acp` session/new returned empty availableModels; retrying in 250ms"
                );
                self.close_session_best_effort(stdin_tx, pending, &session_id)
                    .await;
                tokio::time::sleep(SESSION_MODEL_RETRY_DELAY).await;
                last_result = Some((session_id, current_model));
                continue;
            }

            return Ok((session_id, current_model));
        }

        last_result.ok_or_else(|| BrainError::Protocol("session/new exhausted retries".into()))
    }

    /// Switches `conn` to `target_model`, retrying `session/close` + `session/new` +
    /// `session/set_model` up to 3 attempts (250ms backoff) if `session/set_model` errors
    /// (e.g. cold `Unknown model ID` race).
    async fn select_model_with_retry(&self, conn: &mut AcpConnection, target_model: &str) {
        if target_model.trim().is_empty() || conn.current_model == target_model {
            return;
        }

        for attempt in 1..=SESSION_MODEL_RETRY_ATTEMPTS {
            let set_id = self.alloc_id();
            let set_req = build_set_model_request(set_id, &conn.session_id, target_model);
            match send_rpc_raw(
                &conn.stdin_tx,
                &conn.pending,
                set_id,
                &set_req,
                Duration::from_secs(5),
            )
            .await
            {
                Ok(_) => {
                    debug!(
                        from = %conn.current_model,
                        to = %target_model,
                        attempt,
                        "Selected `agy acp` model"
                    );
                    conn.current_model = target_model.to_string();
                    return;
                }
                Err(e) => {
                    if attempt < SESSION_MODEL_RETRY_ATTEMPTS {
                        warn!(
                            target_model = %target_model,
                            attempt,
                            "session/set_model failed ({e}); waiting 250ms and retrying session/new + set_model"
                        );
                        let old_sid = conn.session_id.clone();
                        self.close_session_best_effort(&conn.stdin_tx, &conn.pending, &old_sid)
                            .await;
                        tokio::time::sleep(SESSION_MODEL_RETRY_DELAY).await;
                        match self
                            .open_session_with_retry(&conn.stdin_tx, &conn.pending, &conn.cwd)
                            .await
                        {
                            Ok((new_sid, new_model)) => {
                                conn.session_id = new_sid;
                                conn.current_model = new_model;
                                conn.system_header_sent = false;
                                conn.visual_turns_in_session = 0;
                                if conn.current_model == target_model {
                                    return;
                                }
                            }
                            Err(new_err) => {
                                warn!(
                                    target_model = %target_model,
                                    "retry session/new failed while recovering set_model: {new_err}"
                                );
                                return;
                            }
                        }
                    } else {
                        warn!(
                            target_model = %target_model,
                            current_model = %conn.current_model,
                            "session/set_model failed after {SESSION_MODEL_RETRY_ATTEMPTS} attempts (continuing on current model): {e}"
                        );
                    }
                }
            }
        }
    }

    /// Recycles `conn` to a fresh session on the SAME warm `agy acp` process (~31ms)
    /// via `session/close` + `session/new` + `session/set_model`.
    async fn recycle_session_in_place(
        &self,
        conn: &mut AcpConnection,
        target_model: Option<&str>,
    ) -> Result<(), BrainError> {
        let old_sid = conn.session_id.clone();
        self.close_session_best_effort(&conn.stdin_tx, &conn.pending, &old_sid)
            .await;
        let (new_sid, new_model) = self
            .open_session_with_retry(&conn.stdin_tx, &conn.pending, &conn.cwd)
            .await?;
        conn.session_id = new_sid;
        conn.current_model = new_model;
        conn.system_header_sent = false;
        conn.visual_turns_in_session = 0;

        if let Some(model) = target_model.filter(|m| !m.trim().is_empty()) {
            self.select_model_with_retry(conn, model).await;
        }
        Ok(())
    }

    /// Optional custom binary path override (useful for testing or portable installs).
    pub fn with_binary_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.agy_path_override = Some(path.into());
        self
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn emit(&self, ev: BrainEvent) {
        let _ = self.events_tx.send(ev);
    }

    fn resolve_binary(&self) -> Result<PathBuf, BrainError> {
        if let Some(p) = &self.agy_path_override {
            if p.is_file() {
                return Ok(p.clone());
            }
        }
        discover_agy_binary().ok_or(BrainError::AgyNotFound)
    }

    /// Ensures the persistent `agy acp` child process and session are alive and initialized.
    pub async fn ensure_connected(&self, cwd_override: Option<&str>) -> Result<(), BrainError> {
        let mut guard = self.conn.lock().await;
        if let Some(existing) = guard.as_ref() {
            if existing.alive.load(Ordering::Relaxed) {
                return Ok(());
            }
        }

        // Clean up any stale handle before respawning.
        if let Some(mut old) = guard.take() {
            let _ = old.child.kill().await;
        }
        *self.cancel_handle.lock().unwrap() = None;

        let bin = self.resolve_binary()?;
        let cwd = cwd_override
            .map(ToString::to_string)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                // Prefer an isolated empty desktop workspace for `agy acp` so it never scans a
                // giant repo unless an explicit `cwd_override` is passed (faster startup & zero
                // accidental workspace tool calls!).
                if let Some(local) = std::env::var_os("LOCALAPPDATA") {
                    let lean_dir = PathBuf::from(local)
                        .join("AntigravitySkydive")
                        .join("acp-workspace");
                    if std::fs::create_dir_all(&lean_dir).is_ok() {
                        if let Some(s) = lean_dir.to_str() {
                            return s.to_string();
                        }
                    }
                }
                self.default_cwd.lock().unwrap().clone()
            });

        info!(path = %bin.display(), cwd = %cwd, "Spawning persistent `agy acp` process");

        let mut cmd = Command::new(&bin);
        cmd.args([
            "acp",
            "--include-default-customizations=false",
            "--disable-telemetry",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        #[cfg(windows)]
        {
            // CREATE_NO_WINDOW: never flash a console window on Windows 11.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| BrainError::ProcessIo(format!("failed to spawn agy acp: {e}")))?;

        let mut child_stdin = child
            .stdin
            .take()
            .ok_or_else(|| BrainError::ProcessIo("missing agy acp stdin pipe".into()))?;
        let child_stdout = child
            .stdout
            .take()
            .ok_or_else(|| BrainError::ProcessIo("missing agy acp stdout pipe".into()))?;
        let child_stderr = child.stderr.take();

        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
        let pending: PendingRpcMap = Arc::new(StdMutex::new(HashMap::new()));
        let active_turn: Arc<StdMutex<Option<ActiveTurnState>>> = Arc::new(StdMutex::new(None));
        let alive = Arc::new(AtomicBool::new(true));

        // Stdin writer task
        let alive_w = Arc::clone(&alive);
        tokio::spawn(async move {
            while let Some(line) = stdin_rx.recv().await {
                if let Err(e) = child_stdin.write_all(line.as_bytes()).await {
                    warn!("agy acp stdin write failed: {e}");
                    break;
                }
                if let Err(e) = child_stdin.write_all(b"\n").await {
                    warn!("agy acp stdin newline write failed: {e}");
                    break;
                }
                if let Err(e) = child_stdin.flush().await {
                    warn!("agy acp stdin flush failed: {e}");
                    break;
                }
            }
            alive_w.store(false, Ordering::Relaxed);
        });

        // Stderr drain task (prevents OS pipe buffer from stalling child AND records recent stderr
        // so sign-in / auth failures produce clear Chinese onboarding guidance instead of generic EOF).
        let recent_stderr = Arc::new(StdMutex::new(String::new()));
        if let Some(stderr) = child_stderr {
            let stderr_buf = Arc::clone(&recent_stderr);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line).await {
                    if n == 0 {
                        break;
                    }
                    let trimmed = line.trim_end();
                    debug!(target: "agy_acp_stderr", "{}", trimmed);
                    if !trimmed.is_empty() {
                        let mut guard = stderr_buf.lock().unwrap();
                        if guard.len() > 3072 {
                            let cut = guard.len() - 1536;
                            let safe_cut = guard
                                .char_indices()
                                .find(|(idx, _)| *idx >= cut)
                                .map(|(idx, _)| idx)
                                .unwrap_or(guard.len());
                            guard.drain(..safe_cut);
                        }
                        if !guard.is_empty() {
                            guard.push('\n');
                        }
                        guard.push_str(trimmed);
                    }
                    line.clear();
                }
            });
        }

        // Stdout JSON-RPC demultiplexer task
        let pending_r = Arc::clone(&pending);
        let active_r = Arc::clone(&active_turn);
        let alive_r = Arc::clone(&alive);
        let events_r = self.events_tx.clone();
        let stdin_reply_tx = stdin_tx.clone();
        let stderr_for_eof = Arc::clone(&recent_stderr);

        tokio::spawn(async move {
            let mut reader = BufReader::new(child_stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) => {
                        debug!("agy acp stdout closed (EOF)");
                        break;
                    }
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let msg: Value = match serde_json::from_str(trimmed) {
                            Ok(v) => v,
                            Err(e) => {
                                debug!("ignoring non-JSON line from agy acp: {e}");
                                continue;
                            }
                        };

                        let has_id = msg.get("id").and_then(Value::as_u64);
                        let has_method = msg.get("method").and_then(Value::as_str);

                        match (has_id, has_method) {
                            // Server-initiated RPC request (e.g., permission prompt)
                            (Some(req_id), Some(method)) => {
                                debug!(id = req_id, method, "Handling server-initiated ACP request");
                                let reply = build_server_request_reply(req_id, method, &msg);
                                if let Ok(s) = serde_json::to_string(&reply) {
                                    let _ = stdin_reply_tx.send(s);
                                }
                            }
                            // JSON-RPC response to our request
                            (Some(resp_id), None) => {
                                let waiter = pending_r.lock().unwrap().remove(&resp_id);
                                if let Some(tx) = waiter {
                                    if let Some(err) = msg.get("error") {
                                        let err_msg = err
                                            .get("message")
                                            .and_then(Value::as_str)
                                            .unwrap_or("unknown JSON-RPC error")
                                            .to_string();
                                        let brain_err = if is_auth_error_text(&err_msg) {
                                            BrainError::AgyNotSignedIn(err_msg)
                                        } else {
                                            BrainError::Protocol(err_msg)
                                        };
                                        let _ = tx.send(Err(brain_err));
                                    } else {
                                        let result =
                                            msg.get("result").cloned().unwrap_or(Value::Null);
                                        let _ = tx.send(Ok(result));
                                    }
                                }
                            }
                            // JSON-RPC notification (e.g., session/update streaming chunks)
                            (None, Some(_)) => {
                                if let Some(chunk) = extract_acp_message_chunk(&msg) {
                                    let mut guard = active_r.lock().unwrap();
                                    if let Some(turn) = guard.as_mut() {
                                        if !turn.cancelled.load(Ordering::Relaxed) {
                                            turn.accumulated.push_str(chunk);
                                            let was_suppressing = turn.filter.is_suppressing();
                                            if let Some(clean_delta) = turn.filter.push(chunk) {
                                                let _ = events_r
                                                    .send(BrainEvent::TextDelta(clean_delta.clone()));
                                                for clause in turn.clause_splitter.push(&clean_delta) {
                                                    let _ =
                                                        events_r.send(BrainEvent::SpeakClause(clause));
                                                }
                                            }
                                            // The instant `<skydive_plan` starts arriving, flush any
                                            // unpunctuated short reply so TTS begins 300–1,200ms earlier!
                                            if !was_suppressing && turn.filter.is_suppressing() {
                                                if let Some(rem) = turn.clause_splitter.finish() {
                                                    let _ =
                                                        events_r.send(BrainEvent::SpeakClause(rem));
                                                }
                                            }
                                            // Per-action incremental streaming execution for confirmed
                                            // safe multi-action batches (e.g. UI chains & multi-stroke
                                            // drawings) while remaining JSON is still generating!
                                            if !turn.plan_dispatched {
                                                let scan = turn.plan_scanner.scan(
                                                    &turn.accumulated,
                                                    turn.screen_snapshot.as_ref(),
                                                );
                                                for ev in scan.actions {
                                                    if ev.is_first {
                                                        let _ = events_r.send(BrainEvent::Status(
                                                            AgentState::Acting,
                                                        ));
                                                    }
                                                    let _ = events_r.send(
                                                        BrainEvent::StreamedAction {
                                                            batch_id: ev.batch_id,
                                                            intent: ev.intent,
                                                            target_window_title: ev
                                                                .target_window_title,
                                                            action: ev.action,
                                                            is_first: ev.is_first,
                                                        },
                                                    );
                                                }
                                            }
                                            // Early streaming plan close: flush final actions/overlays
                                            // the instant `</skydive_plan>` arrives, cutting trailing
                                            // JSON-RPC turn-close wait!
                                            if !turn.plan_dispatched
                                                && turn.accumulated.contains(PLAN_CLOSE_TAG)
                                            {
                                                let parsed = parse_structured_response(
                                                    &turn.accumulated,
                                                    turn.screen_snapshot.as_ref(),
                                                );
                                                let has_plan_work = turn.plan_scanner.was_engaged()
                                                    || parsed.action_batch.is_some()
                                                    || !parsed.overlay_commands.is_empty();
                                                if has_plan_work {
                                                    if let Some(tail) = turn.filter.finish() {
                                                        let _ = events_r.send(
                                                            BrainEvent::TextDelta(tail.clone()),
                                                        );
                                                        for clause in
                                                            turn.clause_splitter.push(&tail)
                                                        {
                                                            let _ = events_r.send(
                                                                BrainEvent::SpeakClause(clause),
                                                            );
                                                        }
                                                    }
                                                    if let Some(rem) = turn.clause_splitter.finish()
                                                    {
                                                        let _ = events_r
                                                            .send(BrainEvent::SpeakClause(rem));
                                                    }
                                                    let dispatched = dispatch_plan_events(
                                                        parsed.caption_scale,
                                                        parsed.overlay_commands,
                                                        parsed.action_batch,
                                                        &turn.plan_scanner,
                                                        turn.route_caption_scale,
                                                        false,
                                                        &mut |ev| {
                                                            let _ = events_r.send(ev);
                                                        },
                                                    );
                                                    if dispatched {
                                                        turn.plan_dispatched = true;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            (None, None) => {}
                        }
                    }
                    Err(e) => {
                        warn!("agy acp stdout read error: {e}");
                        break;
                    }
                }
            }

            alive_r.store(false, Ordering::Relaxed);
            // Fail any in-flight waiters cleanly so callers never hang; classify sign-in stderr clearly.
            let stderr_snapshot = stderr_for_eof.lock().unwrap().clone();
            let drained: Vec<_> = pending_r.lock().unwrap().drain().collect();
            for (_, tx) in drained {
                let err = if is_auth_error_text(&stderr_snapshot) {
                    BrainError::AgyNotSignedIn(stderr_snapshot.clone())
                } else {
                    BrainError::ProcessIo("agy acp process terminated unexpectedly".into())
                };
                let _ = tx.send(Err(err));
            }
        });

        // 1. Handshake: initialize (typically ~0.13s)
        let init_id = self.alloc_id();
        let init_req = build_initialize_request(init_id);
        send_rpc_raw(
            &stdin_tx,
            &pending,
            init_id,
            &init_req,
            Duration::from_secs(15),
        )
        .await?;

        // 2. Handshake: session/new (with cold avail=0 retry)
        let (session_id, current_model) = self
            .open_session_with_retry(&stdin_tx, &pending, &cwd)
            .await?;

        info!(
            session_id = %session_id,
            model = %current_model,
            "`agy acp` session ready"
        );

        *guard = Some(AcpConnection {
            stdin_tx,
            pending,
            active_turn,
            cwd,
            session_id,
            current_model,
            system_header_sent: false,
            visual_turns_in_session: 0,
            alive,
            child,
        });

        Ok(())
    }

    /// Pre-warms `agy acp` in the background: spawns the hidden process, completes
    /// `initialize` + `session/new`, and switches to `agy_fast_model` without emitting any UI events.
    pub async fn prewarm(&self) -> Result<(), BrainError> {
        let _turn_guard = self.turn_lock.lock().await;
        self.ensure_connected(None).await?;

        let target_fast_model = self.effective_fast_model();

        let mut guard = self.conn.lock().await;
        let conn = guard
            .as_mut()
            .ok_or(BrainError::NotConnected(BrainProvider::AntigravityAcp))?;

        self.select_model_with_retry(conn, &target_fast_model).await;

        // Silently prime the backend model + system instruction once at startup (`active_turn`
        // is None so ZERO UI events/captions/TTS emit!), cutting 2.5–4.0s off the user's first turn!
        // Uses `send_rpc_cancellable` + `cancel_handle` so if the user speaks early right after
        // startup, `cancel_now()` interrupts priming immediately without blocking!
        if !conn.system_header_sent {
            let prime_id = self.alloc_id();
            let prime_text = format!(
                "{SKYDIVE_SYSTEM_INSTRUCTION}\n\n[系统预热] 仅回复 OK，不要输出任何计划块或调用工具。"
            );
            let prime_req =
                build_prompt_request(prime_id, &conn.session_id, &prime_text, None, false, None);
            let cancel_flag = Arc::new(AtomicBool::new(false));
            let cancel_notify = Arc::new(Notify::new());
            *self.cancel_handle.lock().unwrap() = Some(CancelHandle {
                stdin_tx: conn.stdin_tx.clone(),
                session_id: conn.session_id.clone(),
                active_cancel: Arc::clone(&cancel_flag),
                cancel_notify: Arc::clone(&cancel_notify),
            });
            let stdin_tx = conn.stdin_tx.clone();
            let pending = Arc::clone(&conn.pending);
            drop(guard);

            let outcome = send_rpc_cancellable(
                &stdin_tx,
                &pending,
                prime_id,
                &prime_req,
                Duration::from_secs(25),
                CancelWatch {
                    flag: &cancel_flag,
                    notify: &cancel_notify,
                    grace: Duration::from_millis(1200),
                },
            )
            .await;
            *self.cancel_handle.lock().unwrap() = None;

            match outcome {
                CancellableRpcOutcome::Response(Ok(_)) if !cancel_flag.load(Ordering::Acquire) => {
                    if let Some(c) = self.conn.lock().await.as_mut() {
                        c.system_header_sent = true;
                    }
                    info!("Pre-warmed `agy acp` backend KV/TLS & system framing silently");
                }
                CancellableRpcOutcome::CancelGraceTimedOut => {
                    warn!("Prewarm priming cancelled & timed out; recycling stale connection");
                    let stale = self.conn.lock().await.take();
                    if let Some(mut c) = stale {
                        c.alive.store(false, Ordering::Relaxed);
                        let _ = c.child.start_kill();
                    }
                }
                CancellableRpcOutcome::Response(Err(e)) => {
                    warn!("Silent prewarm priming prompt failed (will inject header on turn 1): {e}");
                }
                CancellableRpcOutcome::Response(Ok(_)) => {
                    debug!("Silent prewarm priming interrupted by early user turn");
                }
            }
        }

        Ok(())
    }

    /// Executes a turn with explicit routing decision (used both for normal turns and
    /// delegated deep-model turns from realtime brains).
    pub async fn send_turn_with_route(
        &self,
        input: BrainTurnInput,
        route: IntentRoute,
    ) -> Result<(), BrainError> {
        let _turn_guard = self.turn_lock.lock().await;

        if let Some(frame) = &input.screen {
            *self.latest_screen.lock().unwrap() = Some(frame.clone());
        }

        // Keep the warm `agy acp` process alive across turns (1M-token context easily holds
        // dozens of compressed screenshots without paying a 10s mid-chat cold respawn penalty!).
        self.ensure_connected(input.cwd.as_deref()).await?;

        // Grab short lock on conn for smart rolling context rotation (on the SAME warm process),
        // 3ms hot model switch, and streaming capture setup.
        let (
            stdin_tx,
            pending,
            active_turn,
            session_id,
            include_header,
            cancel_flag,
            cancel_notify,
        ) = {
            let mut guard = self.conn.lock().await;
            let conn = guard
                .as_mut()
                .ok_or(BrainError::NotConnected(BrainProvider::AntigravityAcp))?;

            // Smart rolling context rotation: once >= 8 visual turns have accumulated on a
            // non-continuation/verify turn, rotate cleanly via session/close + session/new (~31ms)
            // on the SAME warm process (NEVER killing child!), preserving conversational continuity
            // automatically via `self.memory.format_full_context()`.
            if conn.visual_turns_in_session >= VISUAL_TURNS_ROTATION_THRESHOLD
                && !is_continuation_or_verify_prompt(input.text.as_deref())
            {
                info!(
                    visual_turns = conn.visual_turns_in_session,
                    "Rotating warm `agy acp` session via session/close + session/new to prevent context bloat"
                );
                if let Err(e) = self
                    .recycle_session_in_place(conn, Some(&route.target_model_id))
                    .await
                {
                    warn!(
                        "Rolling context rotation failed (continuing on existing warm session): {e}"
                    );
                }
            }

            // 3ms hot model switch (with cold avail=0 / Unknown model ID retry safety!)
            self.select_model_with_retry(conn, &route.target_model_id)
                .await;

            let include_header = !conn.system_header_sent;

            let cancel_flag = Arc::new(AtomicBool::new(false));
            let cancel_notify = Arc::new(Notify::new());
            *conn.active_turn.lock().unwrap() = Some(ActiveTurnState {
                filter: StreamingReplyFilter::new(),
                clause_splitter: ClauseSplitter::new(),
                plan_scanner: IncrementalPlanActionScanner::new(),
                accumulated: String::new(),
                cancelled: Arc::clone(&cancel_flag),
                screen_snapshot: input.screen.clone(),
                route_caption_scale: route.caption_scale,
                plan_dispatched: false,
            });

            *self.cancel_handle.lock().unwrap() = Some(CancelHandle {
                stdin_tx: conn.stdin_tx.clone(),
                session_id: conn.session_id.clone(),
                active_cancel: Arc::clone(&cancel_flag),
                cancel_notify: Arc::clone(&cancel_notify),
            });

            (
                conn.stdin_tx.clone(),
                Arc::clone(&conn.pending),
                Arc::clone(&conn.active_turn),
                conn.session_id.clone(),
                include_header,
                cancel_flag,
                cancel_notify,
            )
        };

        self.emit(BrainEvent::Status(AgentState::Thinking));

        // On fresh/reconnected ACP session inject full rolling memory + preferences;
        // on an already-warm ACP session inject ONLY unsynced local/cross-brain turns & new prefs.
        let (memory_ctx, sync_watermark) = if include_header {
            self.memory.format_full_context()
        } else {
            self.memory.format_unsynced_for_acp()
        };

        let screen_ref = input.screen.as_ref();
        let has_audio = input.audio_wav.as_ref().is_some_and(|b| !b.is_empty());
        let prompt_text = build_acp_turn_text(
            input.text.as_deref(),
            screen_ref,
            &route,
            include_header,
            has_audio,
            memory_ctx.as_deref(),
        );

        // Bail out immediately if cancelled right before dispatching `session/prompt`.
        if cancel_flag.load(Ordering::Acquire) {
            *self.cancel_handle.lock().unwrap() = None;
            let _ = active_turn.lock().unwrap().take();
            self.emit(BrainEvent::Status(AgentState::Stopped));
            return Err(BrainError::Cancelled);
        }

        let prompt_id = self.alloc_id();
        let prompt_req = build_prompt_request(
            prompt_id,
            &session_id,
            &prompt_text,
            screen_ref,
            route.attach_image,
            input.audio_wav.as_deref(),
        );

        let rpc_outcome = send_rpc_cancellable(
            &stdin_tx,
            &pending,
            prompt_id,
            &prompt_req,
            Duration::from_secs(120),
            CancelWatch {
                flag: &cancel_flag,
                notify: &cancel_notify,
                grace: POST_CANCEL_GRACE_TIMEOUT,
            },
        )
        .await;

        // Clear cancel handle and extract finished turn buffer.
        *self.cancel_handle.lock().unwrap() = None;
        let finished = active_turn.lock().unwrap().take();

        let result = match rpc_outcome {
            CancellableRpcOutcome::CancelGraceTimedOut => {
                warn!(
                    prompt_id,
                    grace_ms = POST_CANCEL_GRACE_TIMEOUT.as_millis() as u64,
                    "Cancelled `agy acp` session/prompt did not unwind within grace window; recycling stale connection"
                );
                let stale_conn = self.conn.lock().await.take();
                if let Some(conn) = stale_conn {
                    let AcpConnection {
                        alive,
                        mut child,
                        stdin_tx: stale_stdin_tx,
                        ..
                    } = conn;
                    alive.store(false, Ordering::Relaxed);
                    drop(stale_stdin_tx);
                    let _ = child.start_kill();
                    tokio::spawn(async move {
                        let _ = child.wait().await;
                    });
                }
                self.emit(BrainEvent::Status(AgentState::Stopped));
                return Err(BrainError::Cancelled);
            }
            CancellableRpcOutcome::Response(Ok(val)) => val,
            CancellableRpcOutcome::Response(Err(e)) => {
                if cancel_flag.load(Ordering::Acquire) {
                    self.emit(BrainEvent::Status(AgentState::Stopped));
                    return Err(BrainError::Cancelled);
                }
                if let Some(ref state) = finished {
                    if !state.plan_dispatched && state.plan_scanner.was_engaged() {
                        self.emit(BrainEvent::StreamedBatchEnd {
                            batch_id: state
                                .plan_scanner
                                .batch_id()
                                .unwrap_or_default()
                                .to_string(),
                            intent: state
                                .plan_scanner
                                .intent()
                                .unwrap_or("执行桌面操作")
                                .to_string(),
                            continue_after: false,
                        });
                    }
                }
                self.emit(BrainEvent::Error(e.friendly_zh_message()));
                self.emit(BrainEvent::Status(AgentState::Idle));
                return Err(e);
            }
        };

        let stop_reason = result
            .get("stopReason")
            .and_then(Value::as_str)
            .unwrap_or("end_turn");

        if cancel_flag.load(Ordering::Acquire) || stop_reason == "cancelled" {
            self.emit(BrainEvent::Status(AgentState::Stopped));
            return Err(BrainError::Cancelled);
        }

        let attached_visual_image = route.attach_image
            && screen_ref
                .and_then(|s| s.image_base64.as_deref())
                .is_some_and(|b| !b.trim().is_empty());
        if include_header || attached_visual_image {
            if let Some(conn) = self.conn.lock().await.as_mut() {
                if include_header {
                    conn.system_header_sent = true;
                }
                if attached_visual_image {
                    conn.visual_turns_in_session = conn.visual_turns_in_session.saturating_add(1);
                }
            }
        }
        self.memory.mark_synced_to_acp(sync_watermark);

        let mut raw_accumulated = String::new();
        let mut plan_already_dispatched = false;
        let mut finished_scanner = IncrementalPlanActionScanner::new();
        if let Some(mut state) = finished {
            plan_already_dispatched = state.plan_dispatched;
            finished_scanner = state.plan_scanner;
            if let Some(tail) = state.filter.finish() {
                self.emit(BrainEvent::TextDelta(tail.clone()));
                for clause in state.clause_splitter.push(&tail) {
                    self.emit(BrainEvent::SpeakClause(clause));
                }
            }
            if let Some(rem) = state.clause_splitter.finish() {
                self.emit(BrainEvent::SpeakClause(rem));
            }
            raw_accumulated = state.accumulated;
        }

        let parsed = parse_structured_response(&raw_accumulated, screen_ref);

        // Record completed LLM turn into persistent memory (already synced to this ACP session).
        // On audio-only turns, prefer `parsed.heard` so multi-turn memory remembers the real
        // voice request instead of generic `"(语音指令)"`.
        record_completed_acp_turn(
            &self.memory,
            input.text.as_deref(),
            has_audio,
            &parsed,
            screen_ref,
        );

        if !plan_already_dispatched {
            if let Some(scale) = parsed.caption_scale {
                // Avoid double-emitting if router already triggered the same resize locally.
                if route.caption_scale != Some(scale) {
                    self.emit(BrainEvent::ResizeCaption(scale));
                }
            }
        }

        if !parsed.reply.is_empty() {
            self.emit(BrainEvent::FinalReply(parsed.reply.clone()));
        }

        if !plan_already_dispatched {
            let _ = dispatch_plan_events(
                None,
                parsed.overlay_commands,
                parsed.action_batch,
                &finished_scanner,
                route.caption_scale,
                true,
                &mut |ev| self.emit(ev),
            );
        }

        Ok(())
    }

    /// Returns the currently active `agy acp` model ID if connected (useful for diagnostics/tests).
    pub async fn current_model_id(&self) -> Option<String> {
        self.conn
            .lock()
            .await
            .as_ref()
            .map(|c| c.current_model.clone())
    }

    /// Synchronous lock-free cancellation for 1ms Win32 emergency stop hooks.
    pub fn cancel_now(&self) {
        let handle = self.cancel_handle.lock().unwrap().as_ref().map(|h| {
            h.active_cancel.store(true, Ordering::Release);
            h.cancel_notify.notify_one();
            (h.stdin_tx.clone(), h.session_id.clone())
        });
        if let Some((tx, sid)) = handle {
            let notif = build_cancel_notification(&sid);
            if let Ok(line) = serde_json::to_string(&notif) {
                let _ = tx.send(line);
            }
        }
    }
}

#[async_trait]
impl BrainSession for AntigravityAcpBrain {
    fn provider(&self) -> BrainProvider {
        BrainProvider::AntigravityAcp
    }

    async fn is_connected(&self) -> bool {
        self.conn
            .lock()
            .await
            .as_ref()
            .map(|c| c.alive.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    async fn send_turn(&self, input: BrainTurnInput) -> Result<(), BrainError> {
        let cfg = self.config.lock().unwrap().clone();
        let route = route_turn(&input, &cfg);
        if let Some(scale) = route.caption_scale {
            self.emit(BrainEvent::ResizeCaption(scale));
            if route.pure_caption_scale {
                self.emit(BrainEvent::FinalReply(scale.default_reply().to_string()));
                self.emit(BrainEvent::Status(AgentState::Idle));
                return Ok(());
            }
        }
        self.send_turn_with_route(input, route).await
    }

    async fn push_audio_pcm16k(&self, _samples: &[i16]) -> Result<(), BrainError> {
        // `agy acp` consumes complete utterances via `BrainTurnInput::audio_wav`
        // (emitted when Right Alt PTT is released or VAD finishes speech).
        Ok(())
    }

    async fn push_screen_frame(&self, frame: ScreenFrameSummary) -> Result<(), BrainError> {
        *self.latest_screen.lock().unwrap() = Some(frame);
        Ok(())
    }

    async fn cancel(&self) -> Result<(), BrainError> {
        self.cancel_now();
        Ok(())
    }

    async fn update_config(&self, cfg: SkydiveConfig) -> Result<(), BrainError> {
        *self.config.lock().unwrap() = cfg;
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), BrainError> {
        let _ = self.cancel().await;
        let mut guard = self.conn.lock().await;
        if let Some(mut conn) = guard.take() {
            conn.alive.store(false, Ordering::Relaxed);
            let _ = conn.child.kill().await;
        }
        *self.cancel_handle.lock().unwrap() = None;
        Ok(())
    }
}

pub(crate) struct CancelWatch<'a> {
    pub flag: &'a AtomicBool,
    pub notify: &'a Notify,
    pub grace: Duration,
}

#[derive(Debug)]
pub(crate) enum CancellableRpcOutcome {
    Response(Result<Value, BrainError>),
    CancelGraceTimedOut,
}

pub(crate) async fn send_rpc_cancellable(
    stdin_tx: &mpsc::UnboundedSender<String>,
    pending: &PendingRpcMap,
    id: u64,
    payload: &Value,
    timeout: Duration,
    cancel: CancelWatch<'_>,
) -> CancellableRpcOutcome {
    let serialized = match serde_json::to_string(payload) {
        Ok(s) => s,
        Err(e) => {
            return CancellableRpcOutcome::Response(Err(BrainError::Protocol(format!(
                "JSON serialize failed: {e}"
            ))));
        }
    };
    let (tx, mut rx) = oneshot::channel();
    pending.lock().unwrap().insert(id, tx);

    if stdin_tx.send(serialized).is_err() {
        pending.lock().unwrap().remove(&id);
        return CancellableRpcOutcome::Response(Err(BrainError::ProcessIo(
            "agy acp stdin channel closed".into(),
        )));
    }

    if !cancel.flag.load(Ordering::Acquire) {
        let total_sleep = tokio::time::sleep(timeout);
        tokio::pin!(total_sleep);

        tokio::select! {
            biased;
            res = &mut rx => {
                return match res {
                    Ok(r) => CancellableRpcOutcome::Response(r),
                    Err(_) => CancellableRpcOutcome::Response(Err(BrainError::ProcessIo(
                        "agy acp response channel dropped".into(),
                    ))),
                };
            }
            _ = &mut total_sleep => {
                pending.lock().unwrap().remove(&id);
                return CancellableRpcOutcome::Response(Err(BrainError::Timeout(format!(
                    "agy acp RPC id={id} timed out after {}s",
                    timeout.as_secs()
                ))));
            }
            _ = cancel.notify.notified() => {}
        }
    }

    // Cancel was triggered: race the unwinding `session/prompt` RPC against the bounded
    // post-cancel grace window (2.5s) so a slow/stalled cancel NEVER holds `turn_lock`.
    let grace = cancel.grace.min(timeout);
    match tokio::time::timeout(grace, rx).await {
        Ok(Ok(res)) => CancellableRpcOutcome::Response(res),
        Ok(Err(_)) => CancellableRpcOutcome::Response(Err(BrainError::ProcessIo(
            "agy acp response channel dropped".into(),
        ))),
        Err(_) => {
            pending.lock().unwrap().remove(&id);
            CancellableRpcOutcome::CancelGraceTimedOut
        }
    }
}

async fn send_rpc_raw(
    stdin_tx: &mpsc::UnboundedSender<String>,
    pending: &PendingRpcMap,
    id: u64,
    payload: &Value,
    timeout: Duration,
) -> Result<Value, BrainError> {
    let serialized = serde_json::to_string(payload)
        .map_err(|e| BrainError::Protocol(format!("JSON serialize failed: {e}")))?;
    let (tx, rx) = oneshot::channel();
    pending.lock().unwrap().insert(id, tx);

    if stdin_tx.send(serialized).is_err() {
        pending.lock().unwrap().remove(&id);
        return Err(BrainError::ProcessIo("agy acp stdin channel closed".into()));
    }

    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err(BrainError::ProcessIo("agy acp response channel dropped".into())),
        Err(_) => {
            pending.lock().unwrap().remove(&id);
            Err(BrainError::Timeout(format!(
                "agy acp RPC id={id} timed out after {}s",
                timeout.as_secs()
            )))
        }
    }
}

pub(crate) fn build_server_request_reply(id: u64, method: &str, msg: &Value) -> Value {
    if method == "session/request_permission" {
        // Safety-first policy: never silently auto-approve unconfirmed side-effecting ACP
        // permission prompts (file edits / shell commands) behind the user's back. Prefer
        // explicit `reject_once` if offered, otherwise cancel cleanly so the server never stalls.
        let reject_option_id = msg
            .get("params")
            .and_then(|p| p.get("options"))
            .and_then(Value::as_array)
            .and_then(|opts| {
                opts.iter()
                    .find(|o| o.get("kind").and_then(Value::as_str) == Some("reject_once"))
            })
            .and_then(|o| o.get("optionId"))
            .and_then(Value::as_str);

        if let Some(oid) = reject_option_id {
            return json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "outcome": {
                        "outcome": "selected",
                        "optionId": oid
                    }
                }
            });
        }
        return json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "outcome": { "outcome": "cancelled" }
            }
        });
    }

    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32601,
            "message": format!("unsupported client method: {method}")
        }
    })
}

/// Resolves the `user_text` persisted to `MemoryStore` for a completed ACP turn,
/// preferring explicit typed text, then `parsed.heard` on audio-only turns, before
/// falling back to `"(语音指令)"` or `"(观察屏幕)"`.
pub(crate) fn resolve_acp_user_summary(
    input_text: Option<&str>,
    has_audio: bool,
    parsed_heard: Option<&str>,
) -> String {
    if let Some(t) = input_text.map(str::trim).filter(|s| !s.is_empty()) {
        return t.to_string();
    }
    if has_audio {
        if let Some(h) = parsed_heard.map(str::trim).filter(|s| !s.is_empty()) {
            return h.to_string();
        }
        return "(语音指令)".to_string();
    }
    "(观察屏幕)".to_string()
}

/// Persists a completed ACP turn into `MemoryStore` (`synced_to_acp = true`).
pub(crate) fn record_completed_acp_turn(
    memory: &MemoryStore,
    input_text: Option<&str>,
    has_audio: bool,
    parsed: &ParsedBrainResponse,
    screen_ref: Option<&ScreenFrameSummary>,
) {
    let user_summary = resolve_acp_user_summary(input_text, has_audio, parsed.heard.as_deref());
    let actions_summary = parsed
        .action_batch
        .as_ref()
        .map(|b| b.intent.clone())
        .or_else(|| {
            if !parsed.overlay_commands.is_empty() {
                Some("画板标注".to_string())
            } else {
                None
            }
        });
    let active_window = screen_ref
        .map(|s| s.foreground_title.trim().to_string())
        .filter(|s| !s.is_empty());
    memory.record_turn(
        user_summary,
        parsed.reply.clone(),
        actions_summary,
        active_window,
        true,
    );
}

/// Shared plan-completion dispatcher used both when `</skydive_plan>` arrives mid-stream
/// and at end-of-turn fallback.
///
/// - When `scanner.was_engaged()` is `true`: emits any un-emitted tail actions as
///   `BrainEvent::StreamedAction` followed by `BrainEvent::StreamedBatchEnd` (NEVER
///   double-emitting `ExecuteBatch`!). If a mid-stream safety abort or post-array non-safe
///   `risk_hint` was detected, closes the stream with `continue_after: false` and hands
///   only the remaining un-emitted actions to `BrainEvent::ExecuteBatch` for Tier-1 confirmation.
/// - When `scanner.was_engaged()` is `false` (1-action batch or high-risk): emits standard
///   `BrainEvent::ExecuteBatch` / `Overlay` / `Status` unchanged.
pub(crate) fn dispatch_plan_events(
    caption_scale: Option<CaptionScaleDirective>,
    overlay_commands: Vec<OverlayCommand>,
    action_batch: Option<ActionBatch>,
    scanner: &IncrementalPlanActionScanner,
    route_caption_scale: Option<CaptionScaleDirective>,
    emit_idle_if_empty: bool,
    emit: &mut impl FnMut(BrainEvent),
) -> bool {
    let engaged = scanner.was_engaged();
    let has_overlays = !overlay_commands.is_empty();
    let has_batch = action_batch.is_some();

    if !engaged && !has_batch && !has_overlays {
        if emit_idle_if_empty {
            if let Some(scale) = caption_scale {
                if route_caption_scale != Some(scale) {
                    emit(BrainEvent::ResizeCaption(scale));
                }
            }
            emit(BrainEvent::Status(AgentState::Idle));
        }
        return false;
    }

    if let Some(scale) = caption_scale {
        if route_caption_scale != Some(scale) {
            emit(BrainEvent::ResizeCaption(scale));
        }
    }

    for cmd in overlay_commands {
        emit(BrainEvent::Overlay(cmd));
    }

    if engaged {
        let emitted_count = scanner.emitted_count();
        let batch_id = scanner
            .batch_id()
            .map(ToString::to_string)
            .or_else(|| action_batch.as_ref().map(|b| b.batch_id.clone()))
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let intent = scanner
            .intent()
            .map(ToString::to_string)
            .or_else(|| action_batch.as_ref().map(|b| b.intent.clone()))
            .unwrap_or_else(|| "执行桌面操作".to_string());

        if let Some(batch) = action_batch {
            let remaining: Vec<DesktopAction> =
                batch.actions.into_iter().skip(emitted_count).collect();
            let has_high_risk_trigger = scanner.aborted_mid_stream()
                || batch.risk_hint == RiskLevel::HighRisk
                || remaining.iter().any(is_action_high_risk);
            let post_risk_unsafe = has_high_risk_trigger || batch.risk_hint != RiskLevel::Safe;

            if post_risk_unsafe {
                if remaining.is_empty() {
                    emit(BrainEvent::StreamedBatchEnd {
                        batch_id,
                        intent,
                        continue_after: false,
                    });
                } else {
                    // Omit `StreamedBatchEnd` when handing remaining actions to `ExecuteBatch`
                    // (which cancels/replaces the stream directly without racing `StreamStep::End`
                    // against `AwaitingConfirm`), and escalate to `HighRisk` whenever any
                    // high-risk trigger fired (even if `batch.risk_hint` was `Caution`).
                    let escalated_risk = if has_high_risk_trigger {
                        RiskLevel::HighRisk
                    } else {
                        batch.risk_hint
                    };
                    if escalated_risk != RiskLevel::HighRisk {
                        emit(BrainEvent::Status(AgentState::Acting));
                    }
                    emit(BrainEvent::ExecuteBatch(ActionBatch {
                        batch_id,
                        intent,
                        target_window_title: batch.target_window_title,
                        actions: remaining,
                        risk_hint: escalated_risk,
                        continue_after: batch.continue_after,
                    }));
                }
            } else {
                for act in remaining {
                    emit(BrainEvent::StreamedAction {
                        batch_id: batch_id.clone(),
                        intent: intent.clone(),
                        target_window_title: batch.target_window_title.clone(),
                        action: act,
                        is_first: false,
                    });
                }
                emit(BrainEvent::StreamedBatchEnd {
                    batch_id,
                    intent,
                    continue_after: batch.continue_after,
                });
            }
        } else {
            emit(BrainEvent::StreamedBatchEnd {
                batch_id,
                intent,
                continue_after: false,
            });
        }
        return true;
    }

    if let Some(batch) = action_batch {
        emit(BrainEvent::Status(AgentState::Acting));
        emit(BrainEvent::ExecuteBatch(batch));
    } else if has_overlays {
        emit(BrainEvent::Status(AgentState::Guiding));
    }
    true
}

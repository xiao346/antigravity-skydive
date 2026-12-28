//! Modern local bilingual ZH+EN offline ASR powered by `SenseVoice-Small int8` (2024-07-17)
//! running on pinned `sherpa-onnx` v2.0.4 CPU DLLs loaded dynamically via `libloading`.
//!
//! Architecture:
//! - **Storage layout**: `%LOCALAPPDATA%\antigravity-skydive\asr\`
//!   - `runtime-v2.0.4\`: `sherpa-onnx-c-api.dll`, `onnxruntime.dll`, `onnxruntime_providers_shared.dll`
//!   - `sensevoice-small-int8-2024-07-17\`: `model.int8.onnx` (`239,233,841` bytes), `tokens.txt` (`315,894` bytes)
//! - **Atomic auto-provisioner**: downloads missing runtime/model artifacts in the background via
//!   ModelScope primary -> ModelScope backup -> GitHub Releases backup using `.part` staging files
//!   and exact byte-size verification, NEVER blocking app startup.
//! - **Hot-loading dedicated worker**: keeps ONNX Runtime memory arenas hot on a single worker
//!   thread, serializes calls cleanly with bounded timeout, and automatically hot-loads the model
//!   on the next call as soon as background provisioning finishes (zero app restart required!).
//! - **Hallucination & silence gating**: short-circuits `<160ms` or `RMS < 0.003` before FFI,
//!   rejects non-speech `event != "<|Speech|>"`, and filters 1-char low-energy noise (`"그."`).

use crate::dsp::{compute_rms_i16, TARGET_CAPTURE_SAMPLE_RATE};
use crate::extension::OfflineAsrHook;
use crate::sherpa_ffi::{SherpaApi, SherpaOfflineRecognizer};
use crate::VoiceError;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// Canonical engine identifier reported in `RuntimeSnapshot.asr_engine` and `OfflineAsrHook::name`.
pub const SENSEVOICE_ENGINE_NAME: &str = "sensevoice-small-int8";

/// Status string reported while background model/runtime provisioning is actively downloading.
pub const ASR_STATUS_DOWNLOADING: &str = "downloading";

/// Status string reported when offline without a cached model/runtime.
pub const ASR_STATUS_UNAVAILABLE: &str = "unavailable";

/// Pinned `sherpa-onnx` runtime directory name under `%LOCALAPPDATA%\antigravity-skydive\asr\`.
pub const RUNTIME_DIR_NAME: &str = "runtime-v2.0.4";

/// Pinned `SenseVoice-Small int8` model directory name.
pub const MODEL_DIR_NAME: &str = "sensevoice-small-int8-2024-07-17";

/// Exact verified byte size of `sensevoice-small-int8-2024-07-17/model.int8.onnx`.
pub const SENSEVOICE_MODEL_BYTES: u64 = 239_233_841;

/// Exact verified byte size of `sensevoice-small-int8-2024-07-17/tokens.txt`.
pub const SENSEVOICE_TOKENS_BYTES: u64 = 315_894;

/// Minimum PCM length (120ms @ 16kHz = 1920 samples) worth decoding (allows crisp short "sky").
pub const MIN_ASR_SAMPLES_16K: usize = (TARGET_CAPTURE_SAMPLE_RATE as usize * 120) / 1000;

/// Minimum RMS threshold before invoking FFI (<0.1ms silence fast-reject).
pub const MIN_ASR_SIGNAL_RMS: f32 = 0.0015;

/// Default bounded timeout for warm `OfflineAsrHook::transcribe_16k` calls.
pub const DEFAULT_SENSEVOICE_TIMEOUT_MS: u64 = 1_500;

/// Generous first-call budget for `OfflineAsrHook::transcribe_16k` when cold-loading
/// `SenseVoice-Small int8` without an earlier `prewarm()` call.
pub const COLD_LOAD_SENSEVOICE_TIMEOUT_MS: u64 = 6_000;

/// Verified runtime `.tar.bz2` mirrors (`sherpa-onnx` v2.0.4 Win-x64 shared no-tts, 7.42 MB).
pub const RUNTIME_ARCHIVE_URLS: &[&str] = &[
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-win-x64-shared-MD-Release-no-tts-lib.tar.bz2",
    "https://gh-proxy.org/https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-win-x64-shared-MD-Release-no-tts-lib.tar.bz2",
];

/// Verified direct file download mirrors for `model.int8.onnx` (ModelScope primary -> ModelScope backup).
pub const MODEL_ONNX_URLS: &[&str] = &[
    "https://www.modelscope.cn/models/pengzhendong/sherpa-onnx-sense-voice-zh-en-ja-ko-yue/resolve/master/model.int8.onnx",
    "https://www.modelscope.cn/models/gomodels/sherpa/resolve/master/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/model.int8.onnx",
];

/// Verified direct file download mirrors for `tokens.txt` (ModelScope primary -> ModelScope backup).
pub const MODEL_TOKENS_URLS: &[&str] = &[
    "https://www.modelscope.cn/models/pengzhendong/sherpa-onnx-sense-voice-zh-en-ja-ko-yue/resolve/master/tokens.txt",
    "https://www.modelscope.cn/models/gomodels/sherpa/resolve/master/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/tokens.txt",
];

/// Backup GitHub Releases `.tar.bz2` archive containing `model.int8.onnx` + `tokens.txt` (155.45 MB).
pub const MODEL_ARCHIVE_BACKUP_URLS: &[&str] = &[
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17.tar.bz2",
    "https://gh-proxy.org/https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17.tar.bz2",
];

const RUNTIME_REQUIRED_DLLS: &[(&str, u64)] = &[
    ("sherpa-onnx-c-api.dll", 1_000_000),
    ("onnxruntime.dll", 5_000_000),
    ("onnxruntime_providers_shared.dll", 1_000),
];

/// Process-wide guard preventing duplicate concurrent background downloads.
static PROVISION_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

const WORKER_STATE_IDLE: u8 = 0;
const WORKER_STATE_LOADED: u8 = 1;
const WORKER_STATE_DOWNLOADING: u8 = 2;
const WORKER_STATE_UNAVAILABLE: u8 = 3;

/// Provisioning readiness status of the local SenseVoice runtime + model cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProvisionStatus {
    Ready,
    Downloading,
    Unavailable,
}

/// Resolved on-disk paths for `sherpa-onnx` v2.0.4 runtime DLLs and SenseVoice-Small int8 model.
#[derive(Debug, Clone)]
pub struct SenseVoicePaths {
    pub root_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub c_api_dll: PathBuf,
    pub onnxruntime_dll: PathBuf,
    pub providers_shared_dll: PathBuf,
    pub model_dir: PathBuf,
    pub model_onnx: PathBuf,
    pub tokens_txt: PathBuf,
}

impl SenseVoicePaths {
    /// Returns the default storage paths under `%LOCALAPPDATA%\antigravity-skydive\asr\`.
    pub fn default_paths() -> Self {
        Self::from_root(asr_storage_root())
    }

    /// Constructs paths anchored at a custom root directory (useful for isolated tests).
    pub fn from_root(root_dir: PathBuf) -> Self {
        let runtime_dir = root_dir.join(RUNTIME_DIR_NAME);
        let model_dir = root_dir.join(MODEL_DIR_NAME);
        Self {
            c_api_dll: runtime_dir.join("sherpa-onnx-c-api.dll"),
            onnxruntime_dll: runtime_dir.join("onnxruntime.dll"),
            providers_shared_dll: runtime_dir.join("onnxruntime_providers_shared.dll"),
            model_onnx: model_dir.join("model.int8.onnx"),
            tokens_txt: model_dir.join("tokens.txt"),
            root_dir,
            runtime_dir,
            model_dir,
        }
    }

    /// Returns `true` when all 3 pinned `sherpa-onnx` v2.0.4 runtime DLLs exist with valid sizes.
    pub fn is_runtime_ready(&self) -> bool {
        RUNTIME_REQUIRED_DLLS.iter().all(|(name, min_bytes)| {
            file_len(&self.runtime_dir.join(name)).is_some_and(|len| len >= *min_bytes)
        })
    }

    /// Returns `true` when `model.int8.onnx` and `tokens.txt` exist with exact verified byte sizes.
    pub fn is_model_ready(&self) -> bool {
        file_len(&self.model_onnx) == Some(SENSEVOICE_MODEL_BYTES)
            && file_len(&self.tokens_txt) == Some(SENSEVOICE_TOKENS_BYTES)
    }

    /// Returns `true` when both the pinned runtime DLLs and verified SenseVoice model are cached.
    pub fn is_all_ready(&self) -> bool {
        self.is_runtime_ready() && self.is_model_ready()
    }
}

/// Returns `%LOCALAPPDATA%\antigravity-skydive\asr\` (with safe fallbacks when unset).
pub fn asr_storage_root() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let p = PathBuf::from(local);
        if !p.as_os_str().is_empty() {
            return p.join("antigravity-skydive").join("asr");
        }
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let p = PathBuf::from(home);
        if !p.as_os_str().is_empty() {
            return p
                .join("AppData")
                .join("Local")
                .join("antigravity-skydive")
                .join("asr");
        }
    }
    std::env::temp_dir().join("antigravity-skydive").join("asr")
}

fn file_len(path: &Path) -> Option<u64> {
    fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| m.len())
}

/// Returns the current provisioning status for the given paths.
pub fn current_provision_status(paths: &SenseVoicePaths) -> ProvisionStatus {
    if paths.is_all_ready() {
        ProvisionStatus::Ready
    } else if PROVISION_IN_PROGRESS.load(Ordering::Acquire) {
        ProvisionStatus::Downloading
    } else {
        ProvisionStatus::Unavailable
    }
}

/// Computes the optimal CPU thread count for ONNX Runtime ASR inference (`(cpus / 2).clamp(2, 6)`).
pub fn recommended_num_threads() -> i32 {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cpus / 2).clamp(2, 6) as i32
}

/// Returns `true` when `SenseVoice-Small (language="auto")` misfired a full spoken sentence
/// (`>= 700ms`) into Japanese (`<|ja|>`), Korean (`<|ko|>`), or Cantonese (`<|yue|>`), OR
/// returned empty on clearly voiced speech — signaling the worker to run a `language="zh"`
/// rescue pass on the exact same audio!
///
/// - Normal Mandarin (`<|zh|>`) and English (`<|en|>`) utterances return `false` immediately
///   (0ms overhead, 0 extra RAM!).
/// - Short wake words (`< 700ms`) and anything already matching `"sky"` (including Japanese
///   katakana `"スカイ"`) also skip rescue so wake-word latency stays ~40ms!
pub fn needs_zh_language_rescue(
    lang: &str,
    postprocessed: Option<&str>,
    audio_rms: f32,
    num_samples_16k: usize,
) -> bool {
    if num_samples_16k < 11_200 {
        return false;
    }
    if let Some(txt) = postprocessed {
        if crate::wake::match_and_strip_wake_word(txt, "sky") != crate::wake::WakeMatch::NotMatched
        {
            return false;
        }
    }
    let l = lang.trim();
    if matches!(l, "<|ja|>" | "<|ko|>" | "<|yue|>") {
        return true;
    }
    postprocessed.is_none() && audio_rms >= 0.015
}

/// Post-processes raw SenseVoice text + event metadata with audio-energy noise gating:
/// - Strips any stray `<|...|>` metadata tags.
/// - Preserves real human speech even when SenseVoice tags `<|BGM|>` (speaking over light music)
///   or `<|Event_UNK|>`, while still rejecting pure non-speech events (`<|Laughter|>`, `<|Applause|>`,
///   `<|Cough|>`, `<|Sneeze|>`, `<|Cry|>`, `<|Breath|>`) and generic `"bgm"` / `"music"` hallucinations.
/// - Rejects punctuation-only outputs and 1-char noise hallucinations (such as `"그."`)
///   when audio energy is low.
pub fn postprocess_sensevoice_output(text: &str, event: &str, audio_rms: f32) -> Option<String> {
    let cleaned = collapse_cjk_spaces(&strip_sensevoice_tags(text));
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut meaningful_chars = Vec::new();
    for ch in trimmed.chars() {
        if is_lexical_char(ch) {
            meaningful_chars.push(ch);
        }
    }

    if meaningful_chars.is_empty() {
        return None;
    }

    let ev = event.trim();
    if !ev.is_empty() && ev != "<|Speech|>" && ev != "<|Event_UNK|>" {
        if ev == "<|BGM|>" {
            let lower: String = meaningful_chars.iter().flat_map(|c| c.to_lowercase()).collect();
            if meaningful_chars.len() <= 1
                || matches!(lower.as_str(), "bgm" | "music" | "音乐" | "伴奏" | "纯音乐")
            {
                return None;
            }
        } else {
            return None;
        }
    }

    if meaningful_chars.len() == 1 {
        let only = meaningful_chars[0];
        // SenseVoice empirically produces single Hangul syllables like `"그."` or single-char
        // Chinese/English noise glitches (`嗯`, `啊`, `哒`, `咔`, `一`, `a`) on desk/keyboard taps.
        if is_hangul(only) && audio_rms < 0.18 {
            return None;
        }
        const SINGLE_CHAR_NOISE_HALLUCINATIONS: &[char] = &[
            '嗯', '啊', '呃', '哦', '噢', '唉', '哎', '的', '了', '一', '哒', '嗒', '咯', '咔',
            '咚', '砰', '啪', '呵', '哈', '嘿', '唔', '喂', 'a', 'A', 'e', 'E', 'i', 'I', 'o',
            'O', 'u', 'U',
        ];
        if SINGLE_CHAR_NOISE_HALLUCINATIONS.contains(&only) || audio_rms < 0.018 {
            return None;
        }
    }

    Some(trimmed.to_string())
}

fn collapse_cjk_spaces(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    for (i, &ch) in chars.iter().enumerate() {
        if ch == ' ' {
            let prev_cjk = i > 0 && is_cjk(chars[i - 1]);
            let next_cjk = i + 1 < chars.len() && is_cjk(chars[i + 1]);
            if prev_cjk && next_cjk {
                continue;
            }
        }
        out.push(ch);
    }
    out
}

#[inline]
fn is_cjk(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch) || ('\u{3400}'..='\u{4DBF}').contains(&ch)
}

fn strip_sensevoice_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("<|") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("|>") {
            rest = &after[end + 2..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

#[inline]
fn is_hangul(ch: char) -> bool {
    ('\u{AC00}'..='\u{D7A3}').contains(&ch) || ('\u{1100}'..='\u{11FF}').contains(&ch)
}

#[inline]
fn is_lexical_char(ch: char) -> bool {
    ch.is_alphanumeric()
        || ('\u{4E00}'..='\u{9FFF}').contains(&ch)
        || ('\u{3400}'..='\u{4DBF}').contains(&ch)
        || ('\u{3040}'..='\u{30FF}').contains(&ch)
        || is_hangul(ch)
}

// ============================================================================
// Atomic auto-provisioner (ModelScope primary -> backup -> GitHub Releases)
// ============================================================================

#[cfg(windows)]
fn configure_hidden_command(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn configure_hidden_command(_cmd: &mut std::process::Command) {}

fn atomic_replace_file(src_part: &Path, dst: &Path) -> Result<(), VoiceError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            VoiceError::CaptureFailed(format!("failed to create dir {}: {e}", parent.display()))
        })?;
    }
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    fs::rename(src_part, dst).map_err(|e| {
        VoiceError::CaptureFailed(format!(
            "failed to commit {} -> {}: {e}",
            src_part.display(),
            dst.display()
        ))
    })
}

fn download_file_atomic(
    urls: &[&str],
    dest: &Path,
    expected_bytes: Option<u64>,
    min_bytes: u64,
) -> Result<(), VoiceError> {
    if let Some(exact) = expected_bytes {
        if file_len(dest) == Some(exact) {
            return Ok(());
        }
    } else if file_len(dest).is_some_and(|len| len >= min_bytes) {
        return Ok(());
    }

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            VoiceError::CaptureFailed(format!("failed to create dir {}: {e}", parent.display()))
        })?;
    }

    let part_path = dest.with_extension(format!(
        "{}.part",
        dest.extension().and_then(|s| s.to_str()).unwrap_or("bin")
    ));

    let mut last_err = String::from("no download URLs configured");
    for &url in urls {
        let _ = fs::remove_file(&part_path);
        info!(url, dest = %dest.display(), "Downloading SenseVoice ASR artifact");

        let mut cmd = std::process::Command::new("curl.exe");
        configure_hidden_command(&mut cmd);
        cmd.args([
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--retry",
            "2",
            "--retry-delay",
            "2",
            "--connect-timeout",
            "15",
            "--max-time",
            "300",
            "--output",
        ])
        .arg(&part_path)
        .arg(url);

        match cmd.output() {
            Ok(out) if out.status.success() => {
                let got = file_len(&part_path).unwrap_or(0);
                let size_ok = match expected_bytes {
                    Some(exact) => got == exact,
                    None => got >= min_bytes,
                };
                if size_ok {
                    atomic_replace_file(&part_path, dest)?;
                    info!(
                        bytes = got,
                        dest = %dest.display(),
                        "Verified and committed SenseVoice ASR artifact"
                    );
                    return Ok(());
                }
                last_err = format!(
                    "size validation failed for {url}: got {got} bytes (expected {:?}, min {min_bytes})",
                    expected_bytes
                );
                warn!("{last_err}");
                let _ = fs::remove_file(&part_path);
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                last_err = format!("curl failed for {url} ({}): {stderr}", out.status);
                warn!("{last_err}");
                let _ = fs::remove_file(&part_path);
            }
            Err(e) => {
                last_err = format!("failed to invoke curl.exe for {url}: {e}");
                warn!("{last_err}");
                let _ = fs::remove_file(&part_path);
            }
        }
    }

    Err(VoiceError::CaptureFailed(last_err))
}

fn find_file_recursive(root: &Path, file_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            if p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(file_name))
            {
                return Some(p);
            }
        } else if p.is_dir() {
            if let Some(found) = find_file_recursive(&p, file_name) {
                return Some(found);
            }
        }
    }
    None
}

fn extract_tar_bz2(archive: &Path, staging_dir: &Path) -> Result<(), VoiceError> {
    let _ = fs::remove_dir_all(staging_dir);
    fs::create_dir_all(staging_dir).map_err(|e| {
        VoiceError::CaptureFailed(format!(
            "failed to create staging dir {}: {e}",
            staging_dir.display()
        ))
    })?;

    let mut cmd = std::process::Command::new("tar.exe");
    configure_hidden_command(&mut cmd);
    cmd.arg("-xjf").arg(archive).arg("-C").arg(staging_dir);

    let out = cmd.output().map_err(|e| {
        VoiceError::CaptureFailed(format!("failed to invoke Windows tar.exe: {e}"))
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(VoiceError::CaptureFailed(format!(
            "tar.exe -xjf failed ({}): {stderr}",
            out.status
        )));
    }
    Ok(())
}

fn copy_atomic_validated(
    src: &Path,
    dst: &Path,
    expected_bytes: Option<u64>,
    min_bytes: u64,
) -> Result<(), VoiceError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            VoiceError::CaptureFailed(format!("failed to create dir {}: {e}", parent.display()))
        })?;
    }
    let part = dst.with_extension(format!(
        "{}.part",
        dst.extension().and_then(|s| s.to_str()).unwrap_or("bin")
    ));
    let _ = fs::remove_file(&part);
    fs::copy(src, &part).map_err(|e| {
        VoiceError::CaptureFailed(format!(
            "failed to copy {} -> {}: {e}",
            src.display(),
            part.display()
        ))
    })?;
    let got = file_len(&part).unwrap_or(0);
    let ok = match expected_bytes {
        Some(exact) => got == exact,
        None => got >= min_bytes,
    };
    if !ok {
        let _ = fs::remove_file(&part);
        return Err(VoiceError::CaptureFailed(format!(
            "extracted file {} failed size check: got {got} bytes",
            dst.display()
        )));
    }
    atomic_replace_file(&part, dst)
}

fn provision_runtime_blocking(paths: &SenseVoicePaths) -> Result<(), VoiceError> {
    if paths.is_runtime_ready() {
        return Ok(());
    }

    fs::create_dir_all(&paths.runtime_dir).map_err(|e| {
        VoiceError::CaptureFailed(format!(
            "failed to create runtime dir {}: {e}",
            paths.runtime_dir.display()
        ))
    })?;

    let archive_path = paths.root_dir.join("sherpa-onnx-runtime-v2.0.4.tar.bz2");
    let staging_dir = paths.root_dir.join("_staging_runtime_v2.0.4");

    download_file_atomic(RUNTIME_ARCHIVE_URLS, &archive_path, None, 1_000_000)?;
    let res = (|| -> Result<(), VoiceError> {
        extract_tar_bz2(&archive_path, &staging_dir)?;
        for &(dll_name, min_bytes) in RUNTIME_REQUIRED_DLLS {
            let src = find_file_recursive(&staging_dir, dll_name).ok_or_else(|| {
                VoiceError::CaptureFailed(format!(
                    "{dll_name} missing inside sherpa-onnx runtime archive"
                ))
            })?;
            let dst = paths.runtime_dir.join(dll_name);
            copy_atomic_validated(&src, &dst, None, min_bytes)?;
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&staging_dir);
    let _ = fs::remove_file(&archive_path);
    res
}

fn provision_model_blocking(paths: &SenseVoicePaths) -> Result<(), VoiceError> {
    if paths.is_model_ready() {
        return Ok(());
    }

    fs::create_dir_all(&paths.model_dir).map_err(|e| {
        VoiceError::CaptureFailed(format!(
            "failed to create model dir {}: {e}",
            paths.model_dir.display()
        ))
    })?;

    // 1) Primary + backup direct ModelScope downloads (fast ~8-12 MB/s in CN, exact byte-size check).
    let direct_tokens = download_file_atomic(
        MODEL_TOKENS_URLS,
        &paths.tokens_txt,
        Some(SENSEVOICE_TOKENS_BYTES),
        SENSEVOICE_TOKENS_BYTES,
    );
    let direct_model = if direct_tokens.is_ok() {
        download_file_atomic(
            MODEL_ONNX_URLS,
            &paths.model_onnx,
            Some(SENSEVOICE_MODEL_BYTES),
            SENSEVOICE_MODEL_BYTES,
        )
    } else {
        direct_tokens
    };

    if direct_model.is_ok() && paths.is_model_ready() {
        return Ok(());
    }

    // 2) Backup GitHub Releases `.tar.bz2` archive (extracted via built-in `tar.exe -xjf`).
    warn!(
        error = ?direct_model.err(),
        "Direct ModelScope SenseVoice download failed; falling back to GitHub Releases archive"
    );
    let archive_path = paths
        .root_dir
        .join("sensevoice-small-int8-2024-07-17.tar.bz2");
    let staging_dir = paths.root_dir.join("_staging_sensevoice_model");

    download_file_atomic(MODEL_ARCHIVE_BACKUP_URLS, &archive_path, None, 100_000_000)?;
    let res = (|| -> Result<(), VoiceError> {
        extract_tar_bz2(&archive_path, &staging_dir)?;
        let src_model = find_file_recursive(&staging_dir, "model.int8.onnx").ok_or_else(|| {
            VoiceError::CaptureFailed("model.int8.onnx missing inside backup archive".into())
        })?;
        let src_tokens = find_file_recursive(&staging_dir, "tokens.txt").ok_or_else(|| {
            VoiceError::CaptureFailed("tokens.txt missing inside backup archive".into())
        })?;
        copy_atomic_validated(
            &src_tokens,
            &paths.tokens_txt,
            Some(SENSEVOICE_TOKENS_BYTES),
            SENSEVOICE_TOKENS_BYTES,
        )?;
        copy_atomic_validated(
            &src_model,
            &paths.model_onnx,
            Some(SENSEVOICE_MODEL_BYTES),
            SENSEVOICE_MODEL_BYTES,
        )?;
        Ok(())
    })();

    let _ = fs::remove_dir_all(&staging_dir);
    let _ = fs::remove_file(&archive_path);
    res
}

/// Synchronously provisions both `sherpa-onnx` v2.0.4 runtime DLLs and `SenseVoice-Small int8`
/// model files into `paths` atomically via `.part` files and exact byte-size verification.
pub fn provision_sensevoice_blocking(paths: &SenseVoicePaths) -> Result<(), VoiceError> {
    if paths.is_all_ready() {
        return Ok(());
    }
    provision_runtime_blocking(paths)?;
    provision_model_blocking(paths)?;
    if paths.is_all_ready() {
        Ok(())
    } else {
        Err(VoiceError::CaptureFailed(
            "SenseVoice provisioning finished but file verification failed".into(),
        ))
    }
}

/// Ensures SenseVoice runtime + model are provisioned without ever blocking the caller thread.
///
/// - If files are already cached and verified on disk, invokes `on_ready` immediately on a
///   non-blocking trigger (or returns right away).
/// - If files are missing, spawns a single deduplicated background download thread that
///   atomically installs them and calls `on_ready` on completion so hot-loading engages
///   automatically without restarting the app.
pub fn ensure_sensevoice_ready_async(
    paths: SenseVoicePaths,
    on_ready: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    if paths.is_all_ready() {
        if let Some(cb) = on_ready {
            cb();
        }
        return;
    }

    if PROVISION_IN_PROGRESS
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        debug!("SenseVoice provisioning already running in background");
        return;
    }

    let spawn_res = std::thread::Builder::new()
        .name("skydive-asr-provision".into())
        .spawn(move || {
            struct Guard;
            impl Drop for Guard {
                fn drop(&mut self) {
                    PROVISION_IN_PROGRESS.store(false, Ordering::Release);
                }
            }
            let _guard = Guard;

            let t0 = Instant::now();
            match provision_sensevoice_blocking(&paths) {
                Ok(()) => {
                    info!(
                        elapsed_ms = t0.elapsed().as_millis() as u64,
                        root = %paths.root_dir.display(),
                        "Provisioned SenseVoice-Small int8 + sherpa-onnx v2.0.4 runtime cleanly"
                    );
                    if let Some(cb) = on_ready {
                        cb();
                    }
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        "Background SenseVoice ASR provisioning failed (continuing with graceful WAV fallback)"
                    );
                }
            }
        });

    if spawn_res.is_err() {
        PROVISION_IN_PROGRESS.store(false, Ordering::Release);
    }
}

// ============================================================================
// SenseVoiceAsrHook (OfflineAsrHook) backed by dedicated hot worker thread
// ============================================================================

enum AsrWorkerJob {
    Prewarm,
    Transcribe {
        pcm_16k: Vec<i16>,
        audio_rms: f32,
        deadline: Instant,
        reply: mpsc::Sender<Result<String, VoiceError>>,
    },
    Shutdown,
}

/// Offline bilingual ZH+EN ASR hook powered by `SenseVoice-Small int8` via `sherpa-onnx` v2.0.4.
///
/// Backed by a dedicated single worker thread that keeps ONNX Runtime memory arenas hot,
/// serializes recognizer calls, enforces bounded timeouts, and supports zero-restart hot-loading
/// when background provisioning completes.
pub struct SenseVoiceAsrHook {
    paths: SenseVoicePaths,
    auto_provision: bool,
    tx: mpsc::Sender<AsrWorkerJob>,
    busy: Arc<AtomicBool>,
    worker_state: Arc<AtomicU8>,
    thread: Option<JoinHandle<()>>,
}

impl SenseVoiceAsrHook {
    /// Creates a `SenseVoiceAsrHook` using the default `%LOCALAPPDATA%\antigravity-skydive\asr\`
    /// cache directory with background auto-provisioning enabled.
    pub fn new() -> Self {
        Self::with_paths(SenseVoicePaths::default_paths(), true)
    }

    /// Creates a `SenseVoiceAsrHook` targeting custom paths (ideal for isolated tests or custom caches).
    pub fn with_paths(paths: SenseVoicePaths, auto_provision: bool) -> Self {
        let (tx, rx) = mpsc::channel::<AsrWorkerJob>();
        let busy = Arc::new(AtomicBool::new(false));
        let initial_state = if paths.is_all_ready() {
            WORKER_STATE_IDLE
        } else if PROVISION_IN_PROGRESS.load(Ordering::Acquire) {
            WORKER_STATE_DOWNLOADING
        } else {
            WORKER_STATE_UNAVAILABLE
        };
        let worker_state = Arc::new(AtomicU8::new(initial_state));

        let paths_bg = paths.clone();
        let busy_bg = Arc::clone(&busy);
        let state_bg = Arc::clone(&worker_state);
        let thread = std::thread::Builder::new()
            .name("skydive-sensevoice-asr".into())
            .spawn(move || {
                sensevoice_worker_loop(rx, paths_bg, busy_bg, state_bg);
            })
            .ok();

        Self {
            paths,
            auto_provision,
            tx,
            busy,
            worker_state,
            thread,
        }
    }

    /// Returns the resolved paths used by this hook.
    pub fn paths(&self) -> &SenseVoicePaths {
        &self.paths
    }

    /// Non-blocking startup warm-up:
    /// - If files are already cached, loads `sherpa-onnx-c-api.dll` + `model.int8.onnx` on the
    ///   background worker thread (~150–400ms) and primes the ONNX Runtime arena.
    /// - If files are missing and `auto_provision == true`, starts background provisioning and
    ///   automatically hot-loads the recognizer as soon as downloads verify!
    pub fn prewarm(&self) {
        if self.paths.is_all_ready() {
            let _ = self.tx.send(AsrWorkerJob::Prewarm);
            return;
        }
        if self.auto_provision {
            self.worker_state
                .store(WORKER_STATE_DOWNLOADING, Ordering::Release);
            let tx_ready = self.tx.clone();
            let state_ready = Arc::clone(&self.worker_state);
            ensure_sensevoice_ready_async(
                self.paths.clone(),
                Some(Arc::new(move || {
                    state_ready.store(WORKER_STATE_IDLE, Ordering::Release);
                    let _ = tx_ready.send(AsrWorkerJob::Prewarm);
                })),
            );
        } else {
            self.worker_state
                .store(WORKER_STATE_UNAVAILABLE, Ordering::Release);
        }
    }

    /// Returns `true` once the ONNX model and `sherpa-onnx` v2.0.4 runtime are loaded & warmed in RAM.
    pub fn is_loaded(&self) -> bool {
        self.worker_state.load(Ordering::Acquire) == WORKER_STATE_LOADED
    }

    /// Returns `true` if SenseVoice is loaded in memory OR verified on disk ready for hot-load.
    pub fn is_available(&self) -> bool {
        self.is_loaded() || self.paths.is_all_ready()
    }

    /// Returns `"sensevoice-small-int8"` when loaded/ready, `"downloading"` while provisioning,
    /// or `"unavailable"` when offline without cache.
    pub fn engine_status(&self) -> &'static str {
        match self.worker_state.load(Ordering::Acquire) {
            WORKER_STATE_LOADED => SENSEVOICE_ENGINE_NAME,
            _ if self.paths.is_all_ready() => SENSEVOICE_ENGINE_NAME,
            WORKER_STATE_DOWNLOADING => {
                if PROVISION_IN_PROGRESS.load(Ordering::Acquire) {
                    ASR_STATUS_DOWNLOADING
                } else {
                    ASR_STATUS_UNAVAILABLE
                }
            }
            _ => {
                if PROVISION_IN_PROGRESS.load(Ordering::Acquire) {
                    ASR_STATUS_DOWNLOADING
                } else {
                    ASR_STATUS_UNAVAILABLE
                }
            }
        }
    }

    /// Transcribes 16kHz mono `i16` PCM within a strict wall-clock `timeout`.
    ///
    /// Automatically hot-loads the recognizer if background provisioning completed since startup.
    pub fn transcribe_16k_timeout(
        &self,
        pcm_16k: &[i16],
        timeout: Duration,
    ) -> Result<String, VoiceError> {
        if pcm_16k.len() < MIN_ASR_SAMPLES_16K {
            return Ok(String::new());
        }
        let rms = compute_rms_i16(pcm_16k);
        if rms < MIN_ASR_SIGNAL_RMS {
            return Ok(String::new());
        }

        // Fast non-blocking check: if not loaded and files aren't on disk yet, return gracefully
        // (and nudge background provisioning if idle).
        if self.worker_state.load(Ordering::Acquire) != WORKER_STATE_LOADED
            && !self.paths.is_all_ready()
        {
            if self.auto_provision && !PROVISION_IN_PROGRESS.load(Ordering::Acquire) {
                self.prewarm();
            }
            return Err(VoiceError::DeviceUnavailable(
                "SenseVoice model not yet provisioned".into(),
            ));
        }

        if self
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(VoiceError::CaptureFailed(
                "SenseVoice ASR worker busy".into(),
            ));
        }

        let (reply_tx, reply_rx) = mpsc::channel();
        let deadline = Instant::now() + timeout;
        if self
            .tx
            .send(AsrWorkerJob::Transcribe {
                pcm_16k: pcm_16k.to_vec(),
                audio_rms: rms,
                deadline,
                reply: reply_tx,
            })
            .is_err()
        {
            self.busy.store(false, Ordering::Release);
            return Err(VoiceError::CaptureFailed(
                "SenseVoice ASR worker thread unavailable".into(),
            ));
        }

        match reply_rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(_) => {
                debug!(
                    timeout_ms = timeout.as_millis() as u64,
                    "SenseVoice ASR timed out; returning gracefully"
                );
                Err(VoiceError::CaptureFailed(
                    "SenseVoice ASR timed out".into(),
                ))
            }
        }
    }
}

impl Default for SenseVoiceAsrHook {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SenseVoiceAsrHook {
    fn drop(&mut self) {
        let _ = self.tx.send(AsrWorkerJob::Shutdown);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl OfflineAsrHook for SenseVoiceAsrHook {
    fn name(&self) -> &str {
        SENSEVOICE_ENGINE_NAME
    }

    fn transcribe_16k(&self, pcm_16k: &[i16]) -> Result<String, VoiceError> {
        let timeout_ms = if self.is_loaded() {
            DEFAULT_SENSEVOICE_TIMEOUT_MS
        } else {
            COLD_LOAD_SENSEVOICE_TIMEOUT_MS
        };
        self.transcribe_16k_timeout(pcm_16k, Duration::from_millis(timeout_ms))
    }
}

fn try_load_recognizer(
    paths: &SenseVoicePaths,
    language: &str,
) -> Result<(Arc<SherpaApi>, SherpaOfflineRecognizer), VoiceError> {
    if !paths.is_all_ready() {
        return Err(VoiceError::DeviceUnavailable(
            "SenseVoice runtime or model files missing".into(),
        ));
    }
    let t0 = Instant::now();
    let api = SherpaApi::load(&paths.c_api_dll)?;
    let threads = recommended_num_threads();
    let rec = SherpaOfflineRecognizer::new_sense_voice_with_language(
        Arc::clone(&api),
        &paths.model_onnx,
        &paths.tokens_txt,
        threads,
        language,
    )?;

    // Short warmup decode primes ONNX Runtime arenas & thread pool before first live utterance.
    let warmup = vec![0.0f32; 4_800]; // 300ms @ 16kHz
    let _ = rec.decode_f32(TARGET_CAPTURE_SAMPLE_RATE as i32, &warmup);

    info!(
        engine = SENSEVOICE_ENGINE_NAME,
        language,
        version = rec.version(),
        threads,
        load_ms = t0.elapsed().as_millis() as u64,
        "Loaded SenseVoice-Small int8 via sherpa-onnx"
    );
    Ok((api, rec))
}

fn sensevoice_worker_loop(
    rx: mpsc::Receiver<AsrWorkerJob>,
    paths: SenseVoicePaths,
    busy: Arc<AtomicBool>,
    worker_state: Arc<AtomicU8>,
) {
    let mut api_handle: Option<Arc<SherpaApi>> = None;
    let mut recognizer: Option<SherpaOfflineRecognizer> = None;
    // Lazily initialized ONLY on the first `<|ja|>` / `<|ko|>` / `<|yue|>` language misroute
    // (zero extra RAM and zero extra latency on normal Mandarin/English utterances!).
    let mut zh_rescue: Option<SherpaOfflineRecognizer> = None;

    while let Ok(job) = rx.recv() {
        match job {
            AsrWorkerJob::Shutdown => break,
            AsrWorkerJob::Prewarm => {
                if recognizer.is_none() && paths.is_all_ready() {
                    match try_load_recognizer(&paths, "auto") {
                        Ok((api, rec)) => {
                            api_handle = Some(api);
                            recognizer = Some(rec);
                            worker_state.store(WORKER_STATE_LOADED, Ordering::Release);
                        }
                        Err(e) => {
                            warn!(error = %e, "SenseVoice prewarm load failed");
                            worker_state.store(WORKER_STATE_UNAVAILABLE, Ordering::Release);
                        }
                    }
                }
            }
            AsrWorkerJob::Transcribe {
                pcm_16k,
                audio_rms,
                deadline,
                reply,
            } => {
                struct BusyReset(Arc<AtomicBool>);
                impl Drop for BusyReset {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }
                let _guard = BusyReset(Arc::clone(&busy));

                if Instant::now() >= deadline {
                    let _ = reply.send(Err(VoiceError::CaptureFailed(
                        "SenseVoice job expired before decode".into(),
                    )));
                    continue;
                }

                // Hot-load automatically if files arrived from background provisioning!
                if recognizer.is_none() {
                    if !paths.is_all_ready() {
                        let _ = reply.send(Err(VoiceError::DeviceUnavailable(
                            "SenseVoice files not ready".into(),
                        )));
                        continue;
                    }
                    match try_load_recognizer(&paths, "auto") {
                        Ok((api, rec)) => {
                            api_handle = Some(api);
                            recognizer = Some(rec);
                            worker_state.store(WORKER_STATE_LOADED, Ordering::Release);
                        }
                        Err(e) => {
                            warn!(error = %e, "SenseVoice hot-load failed");
                            worker_state.store(WORKER_STATE_UNAVAILABLE, Ordering::Release);
                            let _ = reply.send(Err(e));
                            continue;
                        }
                    }
                }

                let Some(rec) = recognizer.as_ref() else {
                    let _ = reply.send(Err(VoiceError::DeviceUnavailable(
                        "SenseVoice recognizer unavailable".into(),
                    )));
                    continue;
                };

                // Wrap utterances with 100ms leading & 100ms trailing silence (1600 samples each);
                // combined with capture.rs's 140ms trim pad this keeps opening sibilants ("s" in
                // "sky") completely intact while keeping decode around 50-115ms.
                const PAD_SAMPLES: usize = 1_600; // 100ms @ 16kHz
                let mut samples_f32 = Vec::with_capacity(PAD_SAMPLES + pcm_16k.len() + PAD_SAMPLES);
                samples_f32.resize(PAD_SAMPLES, 0.0);
                samples_f32.extend(pcm_16k.iter().map(|&s| s as f32 / 32768.0));
                samples_f32.resize(PAD_SAMPLES + pcm_16k.len() + PAD_SAMPLES, 0.0);

                let res = rec
                    .decode_f32(TARGET_CAPTURE_SAMPLE_RATE as i32, &samples_f32)
                    .map(|out| {
                        let primary =
                            postprocess_sensevoice_output(&out.text, &out.event, audio_rms);
                        debug!(
                            lang = %out.lang,
                            event = %out.event,
                            raw_text = %out.text,
                            rms = audio_rms,
                            "SenseVoice decoded utterance"
                        );

                        // Smart ZH-rescue pass: if `auto` misrouted short/accented Mandarin or
                        // `"sky"` into Japanese/Korean/Cantonese (or dropped clearly voiced speech),
                        // immediately re-decode with `language="zh"` (~50ms) and prefer it when valid!
                        if needs_zh_language_rescue(
                            &out.lang,
                            primary.as_deref(),
                            audio_rms,
                            pcm_16k.len(),
                        ) && Instant::now() + Duration::from_millis(200) < deadline
                        {
                            if zh_rescue.is_none() {
                                if let Some(api) = api_handle.as_ref() {
                                    let threads = recommended_num_threads();
                                    match SherpaOfflineRecognizer::new_sense_voice_with_language(
                                        Arc::clone(api),
                                        &paths.model_onnx,
                                        &paths.tokens_txt,
                                        threads,
                                        "zh",
                                    ) {
                                        Ok(r) => {
                                            info!(
                                                threads,
                                                "Initialized lazy SenseVoice ZH language-misroute rescue"
                                            );
                                            zh_rescue = Some(r);
                                        }
                                        Err(e) => {
                                            debug!(error = %e, "SenseVoice ZH rescue init skipped");
                                        }
                                    }
                                }
                            }
                            if let Some(rescue_rec) = zh_rescue.as_ref() {
                                if let Ok(r_out) = rescue_rec
                                    .decode_f32(TARGET_CAPTURE_SAMPLE_RATE as i32, &samples_f32)
                                {
                                    if let Some(rescued) = postprocess_sensevoice_output(
                                        &r_out.text,
                                        &r_out.event,
                                        audio_rms,
                                    ) {
                                        debug!(
                                            orig_lang = %out.lang,
                                            orig_text = %out.text,
                                            rescued_text = %rescued,
                                            "Rescued non-ZH/EN SenseVoice misroute cleanly"
                                        );
                                        return rescued;
                                    }
                                }
                            }
                        }

                        primary.unwrap_or_default()
                    });
                let _ = reply.send(res);
            }
        }
    }
}

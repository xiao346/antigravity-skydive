//! Persistent configuration storage at `%LOCALAPPDATA%\AntigravitySkydive\config.json`.
//!
//! Uses atomic temp-file writes so abrupt exits never leave a half-written JSON file,
//! and degrades gracefully to defaults if the file is missing or malformed.

use skydive_protocol::{AgentMode, PttHotkeySpec, SkydiveConfig};
use std::path::{Path, PathBuf};
use tracing::warn;

/// Default config path: `%LOCALAPPDATA%\AntigravitySkydive\config.json`.
pub fn default_config_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("AntigravitySkydive").join("config.json")
}

/// Default configuration used on first launch.
pub fn default_runtime_config() -> SkydiveConfig {
    SkydiveConfig {
        mode: AgentMode::Act,
        ..SkydiveConfig::default()
    }
}

/// Load config from disk, returning defaults if the file does not exist or cannot be parsed.
pub fn load_config_from(path: &Path) -> SkydiveConfig {
    let raw = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return default_runtime_config(),
        Err(e) => {
            warn!("Failed to read config {}: {e}; using defaults", path.display());
            return default_runtime_config();
        }
    };

    match serde_json::from_str::<SkydiveConfig>(&raw) {
        Ok(cfg) => cfg,
        Err(e) => {
            warn!(
                "Malformed config at {}: {e}; falling back to defaults",
                path.display()
            );
            default_runtime_config()
        }
    }
}

/// Default Antigravity ACP fast-tier model ID (`agy acp` canonical ID).
const DEFAULT_FAST_MODEL: &str = "gemini-4-hydrogen-low";

/// Upgrade legacy default fast-model IDs (`claude-sonnet-5-5-low` / `gemini-helium-low`)
/// to `gemini-4-hydrogen-low`, leaving any other user-selected custom model untouched.
fn migrate_legacy_fast_model(cfg: &mut SkydiveConfig) -> bool {
    if matches!(
        cfg.agy_fast_model.as_str(),
        "claude-sonnet-5-5-low" | "gemini-helium-low"
    ) {
        cfg.agy_fast_model = DEFAULT_FAST_MODEL.to_string();
        true
    } else {
        false
    }
}

/// Normalizes an optional preferred microphone device name by trimming whitespace and
/// converting empty/whitespace-only strings to `None` (auto-follow system default mic).
pub fn normalize_preferred_input_device(preferred: Option<String>) -> Option<String> {
    preferred
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Sanitize v2.3 Push-to-Talk hotkey and wake-word settings so corrupted or forbidden bindings
/// (such as Left Alt `0xA4`) cleanly revert to Right Alt (`0xA5`) and wake follow-up stays bounded.
fn sanitize_v23_fields(cfg: &mut SkydiveConfig) -> bool {
    let mut changed = false;

    let normalized_hotkey = if cfg.ptt_hotkey.validate().is_ok() {
        cfg.ptt_hotkey.normalized()
    } else {
        warn!(
            vk_code = cfg.ptt_hotkey.vk_code,
            "Invalid persisted ptt_hotkey detected; resetting to default Right Alt (0xA5)"
        );
        PttHotkeySpec::right_alt()
    };
    if cfg.ptt_hotkey != normalized_hotkey {
        cfg.ptt_hotkey = normalized_hotkey;
        changed = true;
    }

    let clamped_followup = cfg.clamped_wake_followup_secs();
    if cfg.wake_followup_secs != clamped_followup {
        cfg.wake_followup_secs = clamped_followup;
        changed = true;
    }

    let effective_wake = cfg.effective_wake_word().to_string();
    if cfg.wake_word != effective_wake {
        cfg.wake_word = effective_wake;
        changed = true;
    }

    let normalized_ds_model = {
        let trimmed = cfg.deepseek_model.trim();
        if trimmed.is_empty() {
            "deepseek-flash".to_string()
        } else {
            trimmed.to_string()
        }
    };
    if cfg.deepseek_model != normalized_ds_model {
        cfg.deepseek_model = normalized_ds_model;
        changed = true;
    }

    if cfg.capture_protected {
        cfg.capture_protected = false;
        changed = true;
    }

    let normalized_mic = normalize_preferred_input_device(cfg.preferred_input_device.clone());
    if cfg.preferred_input_device != normalized_mic {
        cfg.preferred_input_device = normalized_mic;
        changed = true;
    }

    changed
}

/// Load config from `path`, auto-migrating deprecated default fast models and sanitizing v2.3 fields.
pub fn load_and_migrate_config_from(path: &Path) -> SkydiveConfig {
    let existed = path.exists();
    let mut cfg = load_config_from(path);
    let migrated_model = migrate_legacy_fast_model(&mut cfg);
    let sanitized_v23 = sanitize_v23_fields(&mut cfg);
    if !existed || migrated_model || sanitized_v23 {
        let _ = save_config_to(path, &cfg);
    }
    cfg
}

/// Load user configuration from `%LOCALAPPDATA%\AntigravitySkydive\config.json`.
pub fn load_config() -> SkydiveConfig {
    let path = default_config_path();
    load_and_migrate_config_from(&path)
}

/// Persist config atomically to the given path.
pub fn save_config_to(path: &Path, config: &SkydiveConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create config directory {}: {e}", parent.display()))?;
    }

    let raw = serde_json::to_string_pretty(config)
        .map_err(|e| format!("failed to serialize config: {e}"))?;

    let tmp_path = path.with_extension("json.tmp");
    std::fs::write(&tmp_path, raw)
        .map_err(|e| format!("failed to write temp config {}: {e}", tmp_path.display()))?;

    // On Windows, `rename` fails if destination already exists; fall back to copy+remove cleanly.
    if std::fs::rename(&tmp_path, path).is_err() {
        std::fs::copy(&tmp_path, path)
            .map_err(|e| format!("failed to save config {}: {e}", path.display()))?;
        let _ = std::fs::remove_file(&tmp_path);
    }

    Ok(())
}

/// Save user configuration to `%LOCALAPPDATA%\AntigravitySkydive\config.json`.
pub fn save_config(config: &SkydiveConfig) -> Result<(), String> {
    save_config_to(&default_config_path(), config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use skydive_protocol::{BrainProvider, DomesticVendor, VoiceTriggerMode};

    #[test]
    fn config_roundtrips_and_overwrites_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "skydive-config-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("config.json");

        let mut cfg = default_runtime_config();
        cfg.brain_provider = BrainProvider::DomesticRealtime;
        cfg.domestic_vendor = DomesticVendor::GlmRealtime;
        cfg.domestic_api_key = "test-secret-key".into();
        cfg.voice_trigger = VoiceTriggerMode::HandsFreeVad;
        cfg.capture_protected = false;

        save_config_to(&path, &cfg).unwrap();
        let loaded = load_config_from(&path);
        assert_eq!(loaded.brain_provider, BrainProvider::DomesticRealtime);
        assert_eq!(loaded.domestic_vendor, DomesticVendor::GlmRealtime);
        assert_eq!(loaded.domestic_api_key, "test-secret-key");
        assert_eq!(loaded.voice_trigger, VoiceTriggerMode::HandsFreeVad);
        assert!(!loaded.capture_protected);

        // Overwrite existing file cleanly on Windows
        cfg.brain_provider = BrainProvider::DeepSeek;
        cfg.deepseek_api_key = "sk-deepseek-key".into();
        cfg.deepseek_model = "deepseek-flash".into();
        cfg.deepseek_base_url = "https://api.deepseek.com/v1".into();
        save_config_to(&path, &cfg).unwrap();
        let loaded_ds = load_config_from(&path);
        assert_eq!(loaded_ds.brain_provider, BrainProvider::DeepSeek);
        assert_eq!(loaded_ds.deepseek_api_key, "sk-deepseek-key");
        assert_eq!(loaded_ds.deepseek_model, "deepseek-flash");
        assert_eq!(loaded_ds.deepseek_base_url, "https://api.deepseek.com/v1");

        cfg.brain_provider = BrainProvider::GoogleGeminiLive;
        cfg.gemini_api_key = "gemini-key".into();
        save_config_to(&path, &cfg).unwrap();
        let loaded2 = load_config_from(&path);
        assert_eq!(loaded2.brain_provider, BrainProvider::GoogleGeminiLive);
        assert_eq!(loaded2.gemini_api_key, "gemini-key");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_config_falls_back_to_defaults() {
        let dir = std::env::temp_dir().join(format!(
            "skydive-config-corrupt-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "{not valid json").unwrap();

        let loaded = load_config_from(&path);
        assert_eq!(loaded.brain_provider, BrainProvider::AntigravityAcp);
        assert!(!loaded.capture_protected);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrates_legacy_fast_model_and_persists() {
        for legacy_model in ["claude-sonnet-5-5-low", "gemini-helium-low"] {
            let dir = std::env::temp_dir().join(format!(
                "skydive-config-migrate-{}",
                uuid::Uuid::new_v4().simple()
            ));
            let path = dir.join("config.json");

            let mut cfg = default_runtime_config();
            cfg.agy_fast_model = legacy_model.to_string();
            save_config_to(&path, &cfg).unwrap();

            let loaded = load_and_migrate_config_from(&path);
            assert_eq!(
                loaded.agy_fast_model, "gemini-4-hydrogen-low",
                "expected legacy model {legacy_model} to migrate"
            );

            // Verify the upgraded value was actually persisted to disk.
            let persisted = load_config_from(&path);
            assert_eq!(persisted.agy_fast_model, "gemini-4-hydrogen-low");

            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn preserves_explicit_custom_fast_model() {
        let dir = std::env::temp_dir().join(format!(
            "skydive-config-custom-model-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("config.json");

        let mut cfg = default_runtime_config();
        cfg.agy_fast_model = "gemini-helium-high".to_string();
        save_config_to(&path, &cfg).unwrap();

        let loaded = load_and_migrate_config_from(&path);
        assert_eq!(loaded.agy_fast_model, "gemini-helium-high");

        let persisted = load_config_from(&path);
        assert_eq!(persisted.agy_fast_model, "gemini-helium-high");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitizes_invalid_left_alt_hotkey_and_clamps_wake_settings() {
        let dir = std::env::temp_dir().join(format!(
            "skydive-config-v23-sanitize-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("config.json");

        let mut cfg = default_runtime_config();
        cfg.ptt_hotkey = PttHotkeySpec {
            vk_code: 0xA4, // Left Alt — forbidden in v2.3
            modifiers: vec![],
            label: "左 Alt".into(),
        };
        cfg.wake_word = "   ".into();
        cfg.wake_followup_secs = 999;
        save_config_to(&path, &cfg).unwrap();

        let loaded = load_and_migrate_config_from(&path);
        assert_eq!(loaded.ptt_hotkey, PttHotkeySpec::right_alt());
        assert_eq!(loaded.wake_word, "sky");
        assert_eq!(loaded.wake_followup_secs, 60);

        let persisted = load_config_from(&path);
        assert_eq!(persisted.ptt_hotkey, PttHotkeySpec::right_alt());
        assert_eq!(persisted.wake_word, "sky");
        assert_eq!(persisted.wake_followup_secs, 60);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitizes_preferred_input_device_whitespace_and_roundtrips_named_mic() {
        let dir = std::env::temp_dir().join(format!(
            "skydive-config-mic-sanitize-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("config.json");

        // Whitespace-only preferred device must normalize to None and persist as None.
        let mut cfg = default_runtime_config();
        cfg.preferred_input_device = Some("  ".into());
        save_config_to(&path, &cfg).unwrap();

        let loaded = load_and_migrate_config_from(&path);
        assert_eq!(loaded.preferred_input_device, None);
        let persisted = load_config_from(&path);
        assert_eq!(persisted.preferred_input_device, None);

        // Leading/trailing spaces around a real device name are trimmed cleanly.
        cfg.preferred_input_device = Some("  HyperX Virtual Surround Sound  ".into());
        save_config_to(&path, &cfg).unwrap();

        let loaded_trimmed = load_and_migrate_config_from(&path);
        assert_eq!(
            loaded_trimmed.preferred_input_device.as_deref(),
            Some("HyperX Virtual Surround Sound")
        );

        // Exact named mic round-trips untouched without dirtying sanitize_v23_fields.
        let mut exact_cfg = load_config_from(&path);
        assert_eq!(
            exact_cfg.preferred_input_device.as_deref(),
            Some("HyperX Virtual Surround Sound")
        );
        assert!(!sanitize_v23_fields(&mut exact_cfg));
        assert_eq!(
            exact_cfg.preferred_input_device.as_deref(),
            Some("HyperX Virtual Surround Sound")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preserves_custom_deepseek_model_and_vision_mode() {
        use skydive_protocol::DeepSeekVisionMode;

        let dir = std::env::temp_dir().join(format!(
            "skydive-config-ds-model-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("config.json");

        // Custom model with surrounding whitespace is trimmed and preserved.
        let mut cfg = default_runtime_config();
        cfg.deepseek_model = "  group/ds1214  ".into();
        cfg.deepseek_vision_mode = DeepSeekVisionMode::ForceOn;
        save_config_to(&path, &cfg).unwrap();

        let loaded = load_and_migrate_config_from(&path);
        assert_eq!(loaded.deepseek_model, "group/ds1214");
        assert_eq!(loaded.deepseek_vision_mode, DeepSeekVisionMode::ForceOn);
        let persisted = load_config_from(&path);
        assert_eq!(persisted.deepseek_model, "group/ds1214");
        assert_eq!(persisted.deepseek_vision_mode, DeepSeekVisionMode::ForceOn);

        // Explicit official text-only model name is preserved instead of overwritten.
        cfg.deepseek_model = "deepseek-chat".into();
        cfg.deepseek_vision_mode = DeepSeekVisionMode::TextOnly;
        save_config_to(&path, &cfg).unwrap();

        let loaded_chat = load_and_migrate_config_from(&path);
        assert_eq!(loaded_chat.deepseek_model, "deepseek-chat");
        assert_eq!(loaded_chat.deepseek_vision_mode, DeepSeekVisionMode::TextOnly);

        // Blank model name falls back to default `deepseek-flash`.
        cfg.deepseek_model = "   ".into();
        save_config_to(&path, &cfg).unwrap();

        let loaded_blank = load_and_migrate_config_from(&path);
        assert_eq!(loaded_blank.deepseek_model, "deepseek-flash");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

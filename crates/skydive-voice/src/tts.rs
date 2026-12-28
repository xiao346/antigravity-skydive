//! Ultra-fast, zero-key Windows native natural Chinese/English speech synthesis
//! (`Windows.Media.SpeechSynthesis` WinRT OneCore voices: Yaoyao / Xiaoxiao / Huihui / Zira)
//! with sentence-level low-latency streaming chunking and <1ms atomic cancellation.
//!
//! All synthesized WAV audio is decoded directly in memory into PCM16 and routed through
//! [`crate::playback::AudioPlayer`] (`rodio`), guaranteeing unified echo-gate RMS tracking
//! and instant <5ms barge-in cutoff without temporary files or lingering external processes.

use crate::extension::{OfflineTtsHook, SynthesizedAudio};
use crate::VoiceError;
use std::sync::Arc;

/// Configuration for native / extension TTS synthesis.
#[derive(Debug, Clone)]
pub struct TtsConfig {
    /// Preferred voice name substring (e.g. `"Yaoyao"`, `"Xiaoxiao"`, `"Huihui"`, `"Zira"`).
    /// When `None`, automatically chooses the best installed OneCore voice for Chinese or English.
    pub preferred_voice: Option<String>,
    /// Speaking rate multiplier (`0.5..=2.0`, default `1.04` for warm, crisp natural delivery).
    pub speaking_rate: f64,
    /// Maximum characters per streamed clause before splitting to keep first-word latency low.
    pub max_chunk_chars: usize,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            preferred_voice: None,
            speaking_rate: 1.04,
            max_chunk_chars: 64,
        }
    }
}

/// Cleans markdown formatting and splits long AI replies into natural short spoken clauses
/// so the first clause starts speaking within ~60-120ms while remaining clauses synthesize.
pub fn split_for_streaming_tts(raw: &str, max_chunk_chars: usize) -> Vec<String> {
    let cleaned = sanitize_for_speech(raw);
    if cleaned.is_empty() {
        return Vec::new();
    }

    let max_chars = max_chunk_chars.max(16);
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_chars = 0usize;

    let chars: Vec<char> = cleaned.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        current.push(ch);
        current_chars += 1;

        let next_is_space_or_end = i + 1 >= chars.len() || chars[i + 1].is_whitespace();
        let is_hard_break = matches!(ch, '。' | '！' | '？' | '；' | '\n')
            || (matches!(ch, '!' | '?') && next_is_space_or_end)
            || (ch == '.' && next_is_space_or_end && current_chars >= 6);
        let is_soft_break =
            matches!(ch, '，' | ',' | '、' | '：' | ':') && current_chars >= max_chars / 2;

        if is_hard_break || is_soft_break || current_chars >= max_chars {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                chunks.push(trimmed.to_string());
            }
            current.clear();
            current_chars = 0;
        }
        i += 1;
    }

    let trimmed = current.trim();
    if !trimmed.is_empty() {
        chunks.push(trimmed.to_string());
    }
    chunks
}

/// Strips markdown noise (backticks, bold markers, bare URLs) so replies sound natural aloud.
pub fn sanitize_for_speech(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_code_fence = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence || trimmed.is_empty() {
            continue;
        }
        // Strip leading markdown heading / bullet markers and skip bare URLs.
        let body = trimmed.trim_start_matches(['#', '-', '*', '>', ' ']);
        let mut line_clean = String::with_capacity(body.len());
        for token in body.split_whitespace() {
            if token.starts_with("http://") || token.starts_with("https://") {
                continue;
            }
            if !line_clean.is_empty() {
                line_clean.push(' ');
            }
            for ch in token.chars() {
                match ch {
                    '`' | '*' | '_' | '~' | '[' | ']' => {}
                    _ => line_clean.push(ch),
                }
            }
        }
        if !line_clean.is_empty() {
            if !out.is_empty() && !out.ends_with(['。', '！', '？', '!', '?', '.']) {
                out.push('。');
            }
            out.push_str(&line_clean);
        }
    }

    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Returns `true` if the text contains CJK Unified Ideographs.
pub fn contains_cjk(text: &str) -> bool {
    text.chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c))
}

/// Synthesizes a single cleaned clause using optional `OfflineTtsHook` first,
/// then falling back to zero-key Windows 11 native WinRT `SpeechSynthesizer`.
pub fn synthesize_clause(
    text: &str,
    cfg: &TtsConfig,
    offline_hook: Option<&Arc<dyn OfflineTtsHook>>,
) -> Result<SynthesizedAudio, VoiceError> {
    if text.trim().is_empty() {
        return Ok(SynthesizedAudio {
            samples: Vec::new(),
            sample_rate: 16_000,
            channels: 1,
        });
    }

    if let Some(hook) = offline_hook {
        match hook.synthesize(text) {
            Ok(audio) => return Ok(audio),
            Err(e) => {
                tracing::warn!(
                    backend = hook.name(),
                    error = %e,
                    "OfflineTtsHook failed; falling back to Windows native TTS"
                );
            }
        }
    }

    platform::synthesize_native(text, cfg)
}

/// Persistent pre-warmed native TTS session living on the background `TtsWorker` thread
/// so the very first spoken acknowledgment avoids 300-500ms cold WinRT initialization.
pub(crate) struct NativeTtsSession {
    inner: platform::NativeTtsSession,
}

impl NativeTtsSession {
    pub fn new() -> Self {
        Self {
            inner: platform::NativeTtsSession::new(),
        }
    }

    /// Initializes WinRT `SpeechSynthesizer`, caches voice selections, and primes the native
    /// speech engine in RAM without playing any audio.
    pub fn prewarm(&mut self, cfg: &TtsConfig) {
        self.inner.prewarm(cfg);
    }

    /// Synthesizes a single clause using `OfflineTtsHook` if installed, otherwise reuses the
    /// pre-warmed native WinRT `SpeechSynthesizer` session.
    pub fn synthesize_clause(
        &mut self,
        text: &str,
        cfg: &TtsConfig,
        offline_hook: Option<&Arc<dyn OfflineTtsHook>>,
    ) -> Result<SynthesizedAudio, VoiceError> {
        if text.trim().is_empty() {
            return Ok(SynthesizedAudio {
                samples: Vec::new(),
                sample_rate: 16_000,
                channels: 1,
            });
        }

        if let Some(hook) = offline_hook {
            match hook.synthesize(text) {
                Ok(audio) => return Ok(audio),
                Err(e) => {
                    tracing::warn!(
                        backend = hook.name(),
                        error = %e,
                        "OfflineTtsHook failed; falling back to Windows native TTS"
                    );
                }
            }
        }

        self.inner.synthesize(text, cfg)
    }
}

/// Lists installed native OS voice names (e.g., `Microsoft Yaoyao (zh-CN)`).
pub fn list_native_voices() -> Vec<String> {
    platform::list_native_voices()
}

#[cfg(windows)]
mod platform {
    use super::*;
    use crate::dsp::decode_wav_pcm16;
    use windows::core::HSTRING;
    use windows::Media::SpeechSynthesis::{
        SpeechAppendedSilence, SpeechPunctuationSilence, SpeechSynthesizer, VoiceInformation,
    };
    use windows::Storage::Streams::DataReader;
    use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

    struct RoGuard(bool);
    impl RoGuard {
        fn enter() -> Self {
            let ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
            Self(ok)
        }
    }
    impl Drop for RoGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { RoUninitialize() };
            }
        }
    }

    fn find_best_voice_in_list(
        all: &[(VoiceInformation, String, String)],
        want_zh: bool,
        preferred: Option<&str>,
    ) -> Option<VoiceInformation> {
        // 1) Explicit user voice preference match.
        if let Some(pref) = preferred.filter(|p| !p.trim().is_empty()) {
            let pref_lc = pref.to_lowercase();
            if let Some((v, _, _)) = all.iter().find(|(_, name, lang)| {
                name.to_lowercase().contains(&pref_lc) || lang.to_lowercase().contains(&pref_lc)
            }) {
                return Some(v.clone());
            }
        }

        let priority: &[&str] = if want_zh {
            &["xiaoxiao", "yaoyao", "yunxi", "huihui", "kangkang"]
        } else {
            &["aria", "jenny", "zira", "david", "mark", "yaoyao", "huihui"]
        };

        // 2) Named natural voice ranking.
        for kw in priority {
            if let Some((v, _, _)) = all
                .iter()
                .find(|(_, name, _)| name.to_lowercase().contains(kw))
            {
                return Some(v.clone());
            }
        }

        // 3) Language prefix fallback.
        let lang_prefix = if want_zh { "zh" } else { "en" };
        if let Some((v, _, _)) = all
            .iter()
            .find(|(_, _, lang)| lang.to_lowercase().starts_with(lang_prefix))
        {
            return Some(v.clone());
        }

        all.first().map(|(v, _, _)| v.clone())
    }

    fn load_all_voices() -> Vec<(VoiceInformation, String, String)> {
        let Ok(voices) = SpeechSynthesizer::AllVoices() else {
            return Vec::new();
        };
        let Ok(count) = voices.Size() else {
            return Vec::new();
        };
        let mut all = Vec::with_capacity(count as usize);
        for idx in 0..count {
            if let Ok(v) = voices.GetAt(idx) {
                let name = v.DisplayName().map(|s| s.to_string()).unwrap_or_default();
                let lang = v.Language().map(|s| s.to_string()).unwrap_or_default();
                all.push((v, name, lang));
            }
        }
        all
    }

    fn synthesize_with_instance(
        synth: &SpeechSynthesizer,
        text: &str,
    ) -> Result<SynthesizedAudio, VoiceError> {
        let stream = synth
            .SynthesizeTextToStreamAsync(&HSTRING::from(text))
            .map_err(|e| VoiceError::TtsFailed(format!("SynthesizeTextToStreamAsync: {e}")))?
            .get()
            .map_err(|e| VoiceError::TtsFailed(format!("SynthesizeTextToStreamAsync.get: {e}")))?;

        let total_size = stream
            .Size()
            .map_err(|e| VoiceError::TtsFailed(format!("stream.Size: {e}")))? as usize;

        let input_stream = stream
            .GetInputStreamAt(0)
            .map_err(|e| VoiceError::TtsFailed(format!("stream.GetInputStreamAt: {e}")))?;
        let reader = DataReader::CreateDataReader(&input_stream)
            .map_err(|e| VoiceError::TtsFailed(format!("DataReader::CreateDataReader: {e}")))?;

        let mut wav_bytes = Vec::with_capacity(total_size);
        let mut remaining = total_size;
        while remaining > 0 {
            let to_read = remaining.min(64 * 1024) as u32;
            let loaded = reader
                .LoadAsync(to_read)
                .map_err(|e| VoiceError::TtsFailed(format!("DataReader::LoadAsync: {e}")))?
                .get()
                .map_err(|e| VoiceError::TtsFailed(format!("DataReader::LoadAsync.get: {e}")))?
                as usize;
            if loaded == 0 {
                break;
            }
            let start = wav_bytes.len();
            wav_bytes.resize(start + loaded, 0);
            reader
                .ReadBytes(&mut wav_bytes[start..start + loaded])
                .map_err(|e| VoiceError::TtsFailed(format!("DataReader::ReadBytes: {e}")))?;
            remaining = remaining.saturating_sub(loaded);
        }

        let _ = reader.Close();
        let _ = stream.Close();

        let decoded = decode_wav_pcm16(&wav_bytes)?;
        Ok(SynthesizedAudio {
            samples: decoded.samples,
            sample_rate: decoded.sample_rate,
            channels: decoded.channels,
        })
    }

    pub(crate) struct NativeTtsSession {
        _ro: Option<RoGuard>,
        synth: Option<SpeechSynthesizer>,
        zh_voice: Option<VoiceInformation>,
        en_voice: Option<VoiceInformation>,
        active_is_zh: Option<bool>,
        warmed: bool,
    }

    impl NativeTtsSession {
        pub fn new() -> Self {
            Self {
                _ro: None,
                synth: None,
                zh_voice: None,
                en_voice: None,
                active_is_zh: None,
                warmed: false,
            }
        }

        fn ensure_ready(&mut self, cfg: &TtsConfig) -> Result<(), VoiceError> {
            if self._ro.is_none() {
                self._ro = Some(RoGuard::enter());
            }
            if self.synth.is_some() {
                return Ok(());
            }

            let synth = SpeechSynthesizer::new()
                .map_err(|e| VoiceError::TtsFailed(format!("WinRT SpeechSynthesizer::new: {e}")))?;
            if let Ok(opts) = synth.Options() {
                let _ = opts.SetSpeakingRate(cfg.speaking_rate.clamp(0.5, 2.0));
                let _ = opts.SetAppendedSilence(SpeechAppendedSilence::Min);
                let _ = opts.SetPunctuationSilence(SpeechPunctuationSilence::Min);
            }

            let all = load_all_voices();
            self.zh_voice =
                find_best_voice_in_list(&all, true, cfg.preferred_voice.as_deref());
            self.en_voice =
                find_best_voice_in_list(&all, false, cfg.preferred_voice.as_deref());
            self.active_is_zh = None;
            self.synth = Some(synth);
            Ok(())
        }

        fn apply_voice_for_lang(&mut self, want_zh: bool) {
            if self.active_is_zh == Some(want_zh) {
                return;
            }
            let voice = if want_zh {
                self.zh_voice.as_ref().or(self.en_voice.as_ref())
            } else {
                self.en_voice.as_ref().or(self.zh_voice.as_ref())
            };
            if let (Some(synth), Some(v)) = (self.synth.as_ref(), voice) {
                let _ = synth.SetVoice(v);
                self.active_is_zh = Some(want_zh);
            }
        }

        pub fn prewarm(&mut self, cfg: &TtsConfig) {
            if self.warmed {
                return;
            }
            let t0 = std::time::Instant::now();
            if let Err(e) = self.ensure_ready(cfg) {
                tracing::debug!("WinRT TTS prewarm skipped: {e}");
                return;
            }
            self.apply_voice_for_lang(true);
            // Prime OneCore voice engine DLLs in RAM with a tiny discarded synthesis.
            if let Some(synth) = self.synth.as_ref() {
                let _ = synthesize_with_instance(synth, "好");
            }
            self.warmed = true;
            tracing::info!(
                elapsed_ms = t0.elapsed().as_millis() as u64,
                "Pre-warmed WinRT SpeechSynthesizer & OneCore voice cache"
            );
        }

        pub fn synthesize(
            &mut self,
            text: &str,
            cfg: &TtsConfig,
        ) -> Result<SynthesizedAudio, VoiceError> {
            self.ensure_ready(cfg)?;
            let want_zh = contains_cjk(text);
            self.apply_voice_for_lang(want_zh);

            let first_try = self
                .synth
                .as_ref()
                .ok_or_else(|| VoiceError::TtsFailed("synthesizer missing".into()))
                .and_then(|s| synthesize_with_instance(s, text));

            match first_try {
                Ok(audio) => Ok(audio),
                Err(_) => {
                    // Self-heal once if WinRT speech instance became stale.
                    if let Some(old) = self.synth.take() {
                        let _ = old.Close();
                    }
                    self.active_is_zh = None;
                    self.ensure_ready(cfg)?;
                    self.apply_voice_for_lang(want_zh);
                    let synth = self
                        .synth
                        .as_ref()
                        .ok_or_else(|| VoiceError::TtsFailed("synthesizer re-init failed".into()))?;
                    synthesize_with_instance(synth, text)
                }
            }
        }
    }

    impl Drop for NativeTtsSession {
        fn drop(&mut self) {
            if let Some(synth) = self.synth.take() {
                let _ = synth.Close();
            }
        }
    }

    pub fn list_native_voices() -> Vec<String> {
        let _ro = RoGuard::enter();
        load_all_voices()
            .into_iter()
            .map(|(_, name, lang)| format!("{name} ({lang})"))
            .collect()
    }

    pub fn synthesize_native(text: &str, cfg: &TtsConfig) -> Result<SynthesizedAudio, VoiceError> {
        let mut session = NativeTtsSession::new();
        session.synthesize(text, cfg)
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub(crate) struct NativeTtsSession;

    impl NativeTtsSession {
        pub fn new() -> Self {
            Self
        }

        pub fn prewarm(&mut self, _cfg: &TtsConfig) {}

        pub fn synthesize(
            &mut self,
            _text: &str,
            _cfg: &TtsConfig,
        ) -> Result<SynthesizedAudio, VoiceError> {
            synthesize_native("", _cfg)
        }
    }

    pub fn list_native_voices() -> Vec<String> {
        Vec::new()
    }

    pub fn synthesize_native(_text: &str, _cfg: &TtsConfig) -> Result<SynthesizedAudio, VoiceError> {
        Err(VoiceError::TtsFailed(
            "native WinRT SpeechSynthesizer is only available on Windows".into(),
        ))
    }
}

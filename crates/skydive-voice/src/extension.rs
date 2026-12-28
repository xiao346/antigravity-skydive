//! Pluggable extension hooks for optional offline speech packs (e.g., on-demand `sherpa-onnx`
//! Silero neural VAD, SenseVoice/Paraformer offline ASR, or Kokoro/VITS offline neural TTS).
//!
//! Keeping these behind lightweight Rust traits guarantees fast, rock-solid Windows MSVC
//! builds by default with zero C++ ONNX linker breakage, while allowing future/optional
//! offline packs to plug straight into [`crate::VoiceEngine`].

use crate::VoiceError;
use std::sync::Arc;

/// Raw synthesized PCM audio returned by any TTS backend or offline extension hook.
#[derive(Debug, Clone)]
pub struct SynthesizedAudio {
    pub samples: Vec<i16>,
    pub sample_rate: u32,
    pub channels: u16,
}

/// Optional neural VAD extension hook (e.g., `sherpa-onnx` Silero VAD).
pub trait OfflineVadHook: Send + Sync {
    /// Human-readable name (e.g. `"sherpa-onnx-silero-vad"`).
    fn name(&self) -> &str;

    /// Returns speech probability in `0.0..=1.0` for a 16kHz mono PCM frame.
    fn speech_probability(&self, pcm_16k: &[i16]) -> f32;

    /// Resets any internal RNN/LSTM state between utterances.
    fn reset(&self) {}
}

/// Optional offline neural TTS extension hook (e.g., `sherpa-onnx` VITS / Kokoro).
pub trait OfflineTtsHook: Send + Sync {
    /// Human-readable name (e.g. `"sherpa-onnx-kokoro-zh"`).
    fn name(&self) -> &str;

    /// Synthesizes natural speech PCM for the given text segment.
    fn synthesize(&self, text: &str) -> Result<SynthesizedAudio, VoiceError>;
}

/// Optional offline ASR (speech-to-text) extension hook (e.g., `sherpa-onnx` SenseVoice).
pub trait OfflineAsrHook: Send + Sync {
    /// Human-readable name (e.g. `"sherpa-onnx-sensevoice"`).
    fn name(&self) -> &str;

    /// Transcribes a complete 16kHz mono PCM utterance into text.
    fn transcribe_16k(&self, pcm_16k: &[i16]) -> Result<String, VoiceError>;
}

/// Bundle of optional offline speech hooks mounted into [`crate::VoiceEngine`].
#[derive(Clone, Default)]
pub struct SpeechExtensionHooks {
    pub vad: Option<Arc<dyn OfflineVadHook>>,
    pub tts: Option<Arc<dyn OfflineTtsHook>>,
    pub asr: Option<Arc<dyn OfflineAsrHook>>,
}

impl std::fmt::Debug for SpeechExtensionHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeechExtensionHooks")
            .field("vad", &self.vad.as_ref().map(|v| v.name()))
            .field("tts", &self.tts.as_ref().map(|t| t.name()))
            .field("asr", &self.asr.as_ref().map(|a| a.name()))
            .finish()
    }
}

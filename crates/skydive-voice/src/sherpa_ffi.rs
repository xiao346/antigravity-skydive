//! Exact `sherpa-onnx` v2.0.4 C-API FFI bindings loaded dynamically via `libloading`.
//!
//! ABI layout matches `sherpa-onnx/c-api/c-api.h` v2.0.4 (`SherpaOnnxOfflineModelConfig`
//! has 28 fields ending with `kaldi`). On Windows, `sherpa-onnx-c-api.dll` is loaded with
//! `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS` (`0x1100`) so our
//! bundled sibling `onnxruntime.dll` is resolved deterministically and Windows
//! `System32\onnxruntime.dll` can never shadow it.
//!
//! All native handles (`SherpaOfflineRecognizer`, stream, result) are wrapped in RAII `Drop`
//! guards holding an `Arc<SherpaApi>` so native resources are freed deterministically with
//! zero memory leaks and the DLL can never unload while handles are alive.

#![allow(dead_code)]

use crate::VoiceError;
use std::os::raw::{c_char, c_float, c_void};
use std::path::Path;
use std::sync::Arc;

/// Expected pinned `sherpa-onnx` C-API version prefix verified at DLL load time.
pub const EXPECTED_SHERPA_VERSION_PREFIX: &str = "2.0.4";

/// Decoded offline ASR output returned by SenseVoice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SenseVoiceDecodeOutput {
    pub text: String,
    pub lang: String,
    pub emotion: String,
    pub event: String,
}

// ============================================================================
// Exact v2.0.4 #[repr(C)] struct definitions matching sherpa-onnx/c-api/c-api.h
// ============================================================================

#[repr(C)]
#[derive(Default)]
pub(crate) struct SherpaOnnxFeatureConfig {
    pub sample_rate: i32,
    pub feature_dim: i32,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineTransducerModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub joiner: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineParaformerModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineNemoEncDecCtcModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineWhisperModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub language: *const c_char,
    pub task: *const c_char,
    pub tail_paddings: i32,
    pub enable_token_timestamps: i32,
    pub enable_segment_timestamps: i32,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineTdnnModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineSenseVoiceModelConfig {
    pub model: *const c_char,
    pub language: *const c_char,
    pub use_itn: i32,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineMoonshineModelConfig {
    pub preprocessor: *const c_char,
    pub encoder: *const c_char,
    pub uncached_decoder: *const c_char,
    pub cached_decoder: *const c_char,
    pub merged_decoder: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineFireRedAsrModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineDolphinModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineZipformerCtcModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineCanaryModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub src_lang: *const c_char,
    pub tgt_lang: *const c_char,
    pub use_pnc: i32,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineWenetCtcModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineOmnilingualAsrCtcModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineMedAsrCtcModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineFunASRNanoModelConfig {
    pub encoder_adaptor: *const c_char,
    pub llm: *const c_char,
    pub embedding: *const c_char,
    pub tokenizer: *const c_char,
    pub system_prompt: *const c_char,
    pub user_prompt: *const c_char,
    pub max_new_tokens: i32,
    pub temperature: c_float,
    pub top_p: c_float,
    pub seed: i32,
    pub language: *const c_char,
    pub itn: i32,
    pub hotwords: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineFireRedAsrCtcModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineQwen3ASRModelConfig {
    pub conv_frontend: *const c_char,
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub tokenizer: *const c_char,
    pub max_total_len: i32,
    pub max_new_tokens: i32,
    pub temperature: c_float,
    pub top_p: c_float,
    pub seed: i32,
    pub hotwords: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineCohereTranscribeModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub language: *const c_char,
    pub use_punct: i32,
    pub use_itn: i32,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineW2vBertCtcModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxKaldiModelConfig {
    pub model_dir: *const c_char,
}

/// Exact 28-field `SherpaOnnxOfflineModelConfig` for `sherpa-onnx` v2.0.4.
#[repr(C)]
pub(crate) struct SherpaOnnxOfflineModelConfig {
    pub transducer: SherpaOnnxOfflineTransducerModelConfig,
    pub paraformer: SherpaOnnxOfflineParaformerModelConfig,
    pub nemo_ctc: SherpaOnnxOfflineNemoEncDecCtcModelConfig,
    pub whisper: SherpaOnnxOfflineWhisperModelConfig,
    pub tdnn: SherpaOnnxOfflineTdnnModelConfig,
    pub tokens: *const c_char,
    pub num_threads: i32,
    pub debug: i32,
    pub provider: *const c_char,
    pub model_type: *const c_char,
    pub modeling_unit: *const c_char,
    pub bpe_vocab: *const c_char,
    pub telespeech_ctc: *const c_char,
    pub sense_voice: SherpaOnnxOfflineSenseVoiceModelConfig,
    pub moonshine: SherpaOnnxOfflineMoonshineModelConfig,
    pub fire_red_asr: SherpaOnnxOfflineFireRedAsrModelConfig,
    pub dolphin: SherpaOnnxOfflineDolphinModelConfig,
    pub zipformer_ctc: SherpaOnnxOfflineZipformerCtcModelConfig,
    pub canary: SherpaOnnxOfflineCanaryModelConfig,
    pub wenet_ctc: SherpaOnnxOfflineWenetCtcModelConfig,
    pub omnilingual: SherpaOnnxOfflineOmnilingualAsrCtcModelConfig,
    pub medasr: SherpaOnnxOfflineMedAsrCtcModelConfig,
    pub funasr_nano: SherpaOnnxOfflineFunASRNanoModelConfig,
    pub fire_red_asr_ctc: SherpaOnnxOfflineFireRedAsrCtcModelConfig,
    pub qwen3_asr: SherpaOnnxOfflineQwen3ASRModelConfig,
    pub cohere_transcribe: SherpaOnnxOfflineCohereTranscribeModelConfig,
    pub w2v_bert_ctc: SherpaOnnxOfflineW2vBertCtcModelConfig,
    pub kaldi: SherpaOnnxKaldiModelConfig,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineLMConfig {
    pub model: *const c_char,
    pub scale: c_float,
}

#[repr(C)]
pub(crate) struct SherpaOnnxHomophoneReplacerConfig {
    pub dict_dir: *const c_char,
    pub lexicon: *const c_char,
    pub rule_fsts: *const c_char,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineCtcFstDecoderConfig {
    pub graph: *const c_char,
    pub max_active: i32,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineRecognizerConfig {
    pub feat_config: SherpaOnnxFeatureConfig,
    pub model_config: SherpaOnnxOfflineModelConfig,
    pub lm_config: SherpaOnnxOfflineLMConfig,
    pub decoding_method: *const c_char,
    pub max_active_paths: i32,
    pub hotwords_file: *const c_char,
    pub hotwords_score: c_float,
    pub rule_fsts: *const c_char,
    pub rule_fars: *const c_char,
    pub blank_penalty: c_float,
    pub hr: SherpaOnnxHomophoneReplacerConfig,
    pub ctc_fst_decoder_config: SherpaOnnxOfflineCtcFstDecoderConfig,
}

#[repr(C)]
pub(crate) struct SherpaOnnxOfflineRecognizerResult {
    pub text: *const c_char,
    pub timestamps: *mut c_float,
    pub count: i32,
    pub tokens: *const c_char,
    pub tokens_arr: *const *const c_char,
    pub json: *const c_char,
    pub lang: *const c_char,
    pub emotion: *const c_char,
    pub event: *const c_char,
    pub durations: *mut c_float,
    pub ys_log_probs: *mut c_float,
    pub segment_timestamps: *const c_float,
    pub segment_durations: *const c_float,
    pub segment_texts: *const c_char,
    pub segment_texts_arr: *const *const c_char,
    pub segment_count: i32,
}

type FnGetVersionStr = unsafe extern "C" fn() -> *const c_char;
type FnCreateOfflineRecognizer =
    unsafe extern "C" fn(*const SherpaOnnxOfflineRecognizerConfig) -> *const c_void;
type FnDestroyOfflineRecognizer = unsafe extern "C" fn(*const c_void);
type FnCreateOfflineStream = unsafe extern "C" fn(*const c_void) -> *const c_void;
type FnDestroyOfflineStream = unsafe extern "C" fn(*const c_void);
type FnAcceptWaveformOffline = unsafe extern "C" fn(*const c_void, i32, *const c_float, i32);
type FnDecodeOfflineStream = unsafe extern "C" fn(*const c_void, *const c_void);
type FnGetOfflineStreamResult =
    unsafe extern "C" fn(*const c_void) -> *const SherpaOnnxOfflineRecognizerResult;
type FnDestroyOfflineRecognizerResult =
    unsafe extern "C" fn(*const SherpaOnnxOfflineRecognizerResult);

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::{CStr, CString};

    /// `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR (0x0100) | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS (0x1000)`
    /// Ensures sibling `onnxruntime.dll` is always loaded before `System32\onnxruntime.dll`.
    const WINDOWS_DLL_SEARCH_FLAGS: u32 = 0x0000_1100;

    /// Dynamically loaded `sherpa-onnx-c-api.dll` function table.
    pub(crate) struct SherpaApi {
        _lib: libloading::Library,
        version: String,
        create_recognizer: FnCreateOfflineRecognizer,
        destroy_recognizer: FnDestroyOfflineRecognizer,
        create_stream: FnCreateOfflineStream,
        destroy_stream: FnDestroyOfflineStream,
        accept_waveform: FnAcceptWaveformOffline,
        decode_stream: FnDecodeOfflineStream,
        get_result: FnGetOfflineStreamResult,
        destroy_result: FnDestroyOfflineRecognizerResult,
    }

    impl SherpaApi {
        pub fn load(dll_path: &Path) -> Result<Arc<Self>, VoiceError> {
            if !dll_path.exists() {
                return Err(VoiceError::DeviceUnavailable(format!(
                    "sherpa-onnx-c-api.dll not found at {}",
                    dll_path.display()
                )));
            }

            // SAFETY: Loads the pinned sherpa-onnx C-API DLL with safe search flags and
            // verifies its exported version string before resolving recognizer symbols.
            unsafe {
                let lib: libloading::Library = libloading::os::windows::Library::load_with_flags(
                    dll_path,
                    WINDOWS_DLL_SEARCH_FLAGS,
                )
                .map_err(|e| {
                    VoiceError::CaptureFailed(format!(
                        "failed to load {}: {e}",
                        dll_path.display()
                    ))
                })?
                .into();

                let get_version_str: FnGetVersionStr = *lib
                    .get::<FnGetVersionStr>(b"SherpaOnnxGetVersionStr\0")
                    .map_err(|e| {
                        VoiceError::CaptureFailed(format!(
                            "missing SherpaOnnxGetVersionStr symbol: {e}"
                        ))
                    })?;

                let ver_ptr = get_version_str();
                if ver_ptr.is_null() {
                    return Err(VoiceError::CaptureFailed(
                        "SherpaOnnxGetVersionStr returned NULL".into(),
                    ));
                }
                let version = CStr::from_ptr(ver_ptr).to_string_lossy().into_owned();
                if !version.starts_with(EXPECTED_SHERPA_VERSION_PREFIX) {
                    return Err(VoiceError::CaptureFailed(format!(
                        "sherpa-onnx ABI mismatch: expected {EXPECTED_SHERPA_VERSION_PREFIX}*, got {version}"
                    )));
                }

                let create_recognizer: FnCreateOfflineRecognizer = *lib
                    .get::<FnCreateOfflineRecognizer>(b"SherpaOnnxCreateOfflineRecognizer\0")
                    .map_err(|e| {
                        VoiceError::CaptureFailed(format!(
                            "missing SherpaOnnxCreateOfflineRecognizer: {e}"
                        ))
                    })?;
                let destroy_recognizer: FnDestroyOfflineRecognizer = *lib
                    .get::<FnDestroyOfflineRecognizer>(b"SherpaOnnxDestroyOfflineRecognizer\0")
                    .map_err(|e| {
                        VoiceError::CaptureFailed(format!(
                            "missing SherpaOnnxDestroyOfflineRecognizer: {e}"
                        ))
                    })?;
                let create_stream: FnCreateOfflineStream = *lib
                    .get::<FnCreateOfflineStream>(b"SherpaOnnxCreateOfflineStream\0")
                    .map_err(|e| {
                        VoiceError::CaptureFailed(format!(
                            "missing SherpaOnnxCreateOfflineStream: {e}"
                        ))
                    })?;
                let destroy_stream: FnDestroyOfflineStream = *lib
                    .get::<FnDestroyOfflineStream>(b"SherpaOnnxDestroyOfflineStream\0")
                    .map_err(|e| {
                        VoiceError::CaptureFailed(format!(
                            "missing SherpaOnnxDestroyOfflineStream: {e}"
                        ))
                    })?;
                let accept_waveform: FnAcceptWaveformOffline = *lib
                    .get::<FnAcceptWaveformOffline>(b"SherpaOnnxAcceptWaveformOffline\0")
                    .map_err(|e| {
                        VoiceError::CaptureFailed(format!(
                            "missing SherpaOnnxAcceptWaveformOffline: {e}"
                        ))
                    })?;
                let decode_stream: FnDecodeOfflineStream = *lib
                    .get::<FnDecodeOfflineStream>(b"SherpaOnnxDecodeOfflineStream\0")
                    .map_err(|e| {
                        VoiceError::CaptureFailed(format!(
                            "missing SherpaOnnxDecodeOfflineStream: {e}"
                        ))
                    })?;
                let get_result: FnGetOfflineStreamResult = *lib
                    .get::<FnGetOfflineStreamResult>(b"SherpaOnnxGetOfflineStreamResult\0")
                    .map_err(|e| {
                        VoiceError::CaptureFailed(format!(
                            "missing SherpaOnnxGetOfflineStreamResult: {e}"
                        ))
                    })?;
                let destroy_result: FnDestroyOfflineRecognizerResult = *lib
                    .get::<FnDestroyOfflineRecognizerResult>(
                        b"SherpaOnnxDestroyOfflineRecognizerResult\0",
                    )
                    .map_err(|e| {
                        VoiceError::CaptureFailed(format!(
                            "missing SherpaOnnxDestroyOfflineRecognizerResult: {e}"
                        ))
                    })?;

                Ok(Arc::new(Self {
                    _lib: lib,
                    version,
                    create_recognizer,
                    destroy_recognizer,
                    create_stream,
                    destroy_stream,
                    accept_waveform,
                    decode_stream,
                    get_result,
                    destroy_result,
                }))
            }
        }

        pub fn version(&self) -> &str {
            &self.version
        }
    }

    /// Safe RAII guard owning a `SherpaOnnxOfflineStream*`.
    struct OfflineStreamGuard {
        api: Arc<SherpaApi>,
        ptr: *const c_void,
    }

    impl Drop for OfflineStreamGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `self.ptr` was returned by `SherpaOnnxCreateOfflineStream` and
                // `self.api` guarantees the DLL remains loaded until after destruction.
                unsafe {
                    (self.api.destroy_stream)(self.ptr);
                }
            }
        }
    }

    /// Safe RAII guard owning a `SherpaOnnxOfflineRecognizerResult*`.
    struct OfflineResultGuard {
        api: Arc<SherpaApi>,
        ptr: *const SherpaOnnxOfflineRecognizerResult,
    }

    impl Drop for OfflineResultGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `self.ptr` was returned by `SherpaOnnxGetOfflineStreamResult` and
                // `self.api` guarantees the DLL remains loaded until after destruction.
                unsafe {
                    (self.api.destroy_result)(self.ptr);
                }
            }
        }
    }

    /// Safe RAII wrapper around a `SherpaOnnxOfflineRecognizer*` configured for SenseVoice.
    pub(crate) struct SherpaOfflineRecognizer {
        api: Arc<SherpaApi>,
        ptr: *const c_void,
    }

    // SAFETY: The underlying C++ recognizer is owned exclusively by a single dedicated worker
    // thread and never accessed concurrently across threads.
    unsafe impl Send for SherpaOfflineRecognizer {}

    impl Drop for SherpaOfflineRecognizer {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `self.ptr` was returned by `SherpaOnnxCreateOfflineRecognizer` and
                // `self.api` keeps the DLL loaded until after destruction completes.
                unsafe {
                    (self.api.destroy_recognizer)(self.ptr);
                }
            }
        }
    }

    fn path_to_cstring(path: &Path) -> Result<CString, VoiceError> {
        let s = path.to_str().ok_or_else(|| {
            VoiceError::CaptureFailed(format!("non-UTF8 path for sherpa-onnx: {}", path.display()))
        })?;
        CString::new(s).map_err(|_| {
            VoiceError::CaptureFailed(format!(
                "path contains interior NUL byte: {}",
                path.display()
            ))
        })
    }

    unsafe fn c_ptr_to_string(ptr: *const c_char) -> String {
        if ptr.is_null() {
            String::new()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }

    impl SherpaOfflineRecognizer {
        pub fn new_sense_voice(
            api: Arc<SherpaApi>,
            model_path: &Path,
            tokens_path: &Path,
            num_threads: i32,
        ) -> Result<Self, VoiceError> {
            Self::new_sense_voice_with_language(api, model_path, tokens_path, num_threads, "auto")
        }

        pub fn new_sense_voice_with_language(
            api: Arc<SherpaApi>,
            model_path: &Path,
            tokens_path: &Path,
            num_threads: i32,
            language: &str,
        ) -> Result<Self, VoiceError> {
            let model_c = path_to_cstring(model_path)?;
            let tokens_c = path_to_cstring(tokens_path)?;
            let lang_c = CString::new(language).unwrap_or_else(|_| CString::new("auto").unwrap());
            let provider_c = CString::new("cpu").expect("static CString");
            let decoding_c = CString::new("greedy_search").expect("static CString");

            // SAFETY: Zero-initializing the C config struct matches sherpa-onnx's documented
            // `memset(&config, 0, sizeof(config))` convention; all CStrings outlive the call.
            let ptr = unsafe {
                let mut cfg: SherpaOnnxOfflineRecognizerConfig = std::mem::zeroed();
                cfg.feat_config = SherpaOnnxFeatureConfig {
                    sample_rate: 16_000,
                    feature_dim: 80,
                };
                cfg.model_config.sense_voice = SherpaOnnxOfflineSenseVoiceModelConfig {
                    model: model_c.as_ptr(),
                    language: lang_c.as_ptr(),
                    use_itn: 1,
                };
                cfg.model_config.tokens = tokens_c.as_ptr();
                cfg.model_config.num_threads = num_threads.clamp(1, 8);
                cfg.model_config.debug = 0;
                cfg.model_config.provider = provider_c.as_ptr();
                cfg.decoding_method = decoding_c.as_ptr();

                (api.create_recognizer)(&cfg)
            };

            if ptr.is_null() {
                return Err(VoiceError::CaptureFailed(
                    "SherpaOnnxCreateOfflineRecognizer returned NULL".into(),
                ));
            }

            Ok(Self { api, ptr })
        }

        pub fn version(&self) -> &str {
            self.api.version()
        }

        pub fn decode_f32(
            &self,
            sample_rate: i32,
            samples: &[f32],
        ) -> Result<SenseVoiceDecodeOutput, VoiceError> {
            if samples.is_empty() {
                return Ok(SenseVoiceDecodeOutput::default());
            }

            let stream_ptr = unsafe { (self.api.create_stream)(self.ptr) };
            if stream_ptr.is_null() {
                return Err(VoiceError::CaptureFailed(
                    "SherpaOnnxCreateOfflineStream returned NULL".into(),
                ));
            }
            let stream = OfflineStreamGuard {
                api: Arc::clone(&self.api),
                ptr: stream_ptr,
            };

            unsafe {
                (self.api.accept_waveform)(
                    stream.ptr,
                    sample_rate,
                    samples.as_ptr(),
                    samples.len() as i32,
                );
                (self.api.decode_stream)(self.ptr, stream.ptr);
            }

            let res_ptr = unsafe { (self.api.get_result)(stream.ptr) };
            if res_ptr.is_null() {
                return Ok(SenseVoiceDecodeOutput::default());
            }
            let result = OfflineResultGuard {
                api: Arc::clone(&self.api),
                ptr: res_ptr,
            };

            let out = unsafe {
                let r = &*result.ptr;
                SenseVoiceDecodeOutput {
                    text: c_ptr_to_string(r.text),
                    lang: c_ptr_to_string(r.lang),
                    emotion: c_ptr_to_string(r.emotion),
                    event: c_ptr_to_string(r.event),
                }
            };

            Ok(out)
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub(crate) struct SherpaApi;

    impl SherpaApi {
        pub fn load(_dll_path: &Path) -> Result<Arc<Self>, VoiceError> {
            Err(VoiceError::DeviceUnavailable(
                "sherpa-onnx Windows runtime is only supported on Windows".into(),
            ))
        }

        pub fn version(&self) -> &str {
            ""
        }
    }

    pub(crate) struct SherpaOfflineRecognizer;

    impl SherpaOfflineRecognizer {
        pub fn new_sense_voice(
            _api: Arc<SherpaApi>,
            _model_path: &Path,
            _tokens_path: &Path,
            _num_threads: i32,
        ) -> Result<Self, VoiceError> {
            Err(VoiceError::DeviceUnavailable(
                "sherpa-onnx Windows runtime is only supported on Windows".into(),
            ))
        }

        pub fn new_sense_voice_with_language(
            _api: Arc<SherpaApi>,
            _model_path: &Path,
            _tokens_path: &Path,
            _num_threads: i32,
            _language: &str,
        ) -> Result<Self, VoiceError> {
            Err(VoiceError::DeviceUnavailable(
                "sherpa-onnx Windows runtime is only supported on Windows".into(),
            ))
        }

        pub fn version(&self) -> &str {
            ""
        }

        pub fn decode_f32(
            &self,
            _sample_rate: i32,
            _samples: &[f32],
        ) -> Result<SenseVoiceDecodeOutput, VoiceError> {
            Err(VoiceError::DeviceUnavailable(
                "sherpa-onnx Windows runtime is only supported on Windows".into(),
            ))
        }
    }
}

pub(crate) use platform::{SherpaApi, SherpaOfflineRecognizer};

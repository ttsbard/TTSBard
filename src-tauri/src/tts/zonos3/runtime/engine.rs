//! The engine seam between the runtime slot and a concrete synthesis backend
//! (contract §8.5, task 013).
//!
//! Task 006 implements [`SynthEngine`] and [`EngineFactory`] for the real
//! `zonos3` crate in `zonos3/native.rs`; the request, PCM and error mirrors
//! below carry exactly the fields v1 uses, so the adapter can be written
//! without re-negotiating the runtime. The scripted test engine of task 013
//! implements the same seam and is compiled only under `cfg(test)`.
//!
//! The contract sketch also listed a `boxed_clone_self` helper. It is not
//! needed here: the slot keeps the engine inside a shared owned-mutex guard,
//! so an unload that overlaps a call waits for the guard instead of cloning
//! the handle (contract §7.3.5).

use std::fmt;

use crate::tts::zonos3::{Zonos3Error, Zonos3ErrorCode};

/// Local mirror of `zonos3::SynthRequest` (contract §11): only the fields v1
/// fixes or reads. Defaults follow `zonos3::SynthRequest::new`.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineSynthRequest {
    pub text: String,
    /// Language tag such as `"ru"`; the stage-1 scope of the library.
    pub language: String,
    /// `None` lets the engine pick a random seed and nothing is recorded.
    pub seed: Option<u32>,
    /// `None` keeps the checkpoint registry default (0.75).
    pub temperature: Option<f32>,
    /// `None` keeps the engine default frame budget.
    pub max_frames: Option<i32>,
    /// LACI alignment; requires heads for the language. Default `true`.
    pub laci: bool,
    /// Text normalization. Default `true`.
    pub text_normalization: bool,
}

impl EngineSynthRequest {
    /// Registry sampling, LACI and normalization on, Russian language —
    /// the documented defaults of the safe API.
    pub fn new(text: impl Into<String>) -> Self {
        EngineSynthRequest {
            text: text.into(),
            language: "ru".to_string(),
            seed: None,
            temperature: None,
            max_frames: None,
            laci: true,
            text_normalization: true,
        }
    }
}

/// Local mirror of `zonos3::Pcm` (contract §11): the final mono f32 buffer
/// with its sample rate. `eos_frame`, `read_frame` and `laci_record` stay
/// unused in v1 (§11), so the adapter drops them when converting.
#[derive(Debug, Clone, PartialEq)]
pub struct EnginePcm {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

/// Local mirror of the `zonos3::Error` variants (contract §5.1 maps them).
/// `Io` carries the stringified error because the seam is storage-agnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// Invalid argument at the adapter or the ABI itself.
    Arg(String),
    /// Wrong call order (e.g. synthesize before a speaker is set).
    State(String),
    /// Backbone / decoder / encoder failed to load or is incompatible.
    Model(String),
    /// Bad speaker audio (NaN, wrong sample rate, empty).
    Audio(String),
    /// The generation request was rejected (text, language, markers).
    Request(String),
    /// The scheduler reported a failed generation.
    Generation(String),
    /// A panic or an unknown native failure crossed the boundary.
    Internal(String),
    /// File reading or writing failed.
    Io(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Arg(message) => write!(formatter, "invalid argument: {message}"),
            EngineError::State(message) => write!(formatter, "state: {message}"),
            EngineError::Model(message) => write!(formatter, "model: {message}"),
            EngineError::Audio(message) => write!(formatter, "audio: {message}"),
            EngineError::Request(message) => write!(formatter, "request: {message}"),
            EngineError::Generation(message) => write!(formatter, "generation: {message}"),
            EngineError::Internal(message) => write!(formatter, "internal: {message}"),
            EngineError::Io(message) => write!(formatter, "io: {message}"),
        }
    }
}

impl std::error::Error for EngineError {}

/// Which operation hit an engine error; picks the stable §5.1 code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorSite {
    /// `EngineFactory::load` (contract §2.2: `Model`/`Io`/`Arg` → load fail).
    Load,
    /// `set_speaker_pcm` for the selected voice.
    Speaker,
    /// The blocking generation call itself.
    Synthesize,
}

/// Map an engine error to the runtime error contract (§5.1): the code is
/// stable for the UI, the engine text stays in the detail for logs.
pub fn map_engine_error(error: &EngineError, site: ErrorSite) -> Zonos3Error {
    let code = match (site, error) {
        (ErrorSite::Load, EngineError::Model(_) | EngineError::Io(_) | EngineError::Arg(_)) => {
            Zonos3ErrorCode::LoadFailed
        }
        (ErrorSite::Load, _) => Zonos3ErrorCode::RuntimeFailed,
        (ErrorSite::Speaker, EngineError::Audio(_)) => Zonos3ErrorCode::VoiceInvalidWav,
        (ErrorSite::Speaker, _) => Zonos3ErrorCode::RuntimeFailed,
        (ErrorSite::Synthesize, EngineError::Request(_) | EngineError::Arg(_)) => {
            Zonos3ErrorCode::TextInvalid
        }
        (ErrorSite::Synthesize, EngineError::Generation(_) | EngineError::Audio(_)) => {
            Zonos3ErrorCode::GenerationFailed
        }
        (ErrorSite::Synthesize, _) => Zonos3ErrorCode::RuntimeFailed,
    };
    Zonos3Error::new(code, error.to_string())
}

/// One loaded engine instance (contract §8.5).
///
/// `Send` so the slot can move it into `spawn_blocking`; call serialization
/// stays the backend's business — `zonos3::Engine` is `Send` + `!Sync` and
/// serializes its own native calls behind a mutex.
pub trait SynthEngine: Send {
    /// Run one synthesis to completion. Blocks the calling thread; the runtime
    /// invokes it from the blocking pool only.
    fn synthesize(&self, request: &EngineSynthRequest) -> Result<EnginePcm, EngineError>;

    /// Set the current speaker from mono f32 PCM at 44100 or 16000 Hz.
    /// Implementations copy the samples, so the caller may free its buffer
    /// right after (contract §7.2).
    fn set_speaker_pcm(&mut self, samples: &[f32], sample_rate: u32) -> Result<(), EngineError>;
}

/// Builds a fresh engine for the current model kit; the lazy load of §2.2
/// calls this inside the slot. Implementations keep the package paths and
/// report load problems as [`EngineError::Model`]/[`EngineError::Io`].
pub trait EngineFactory: Send + Sync {
    fn load(&self) -> Result<Box<dyn SynthEngine>, EngineError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_mirrors_the_native_error_texts() {
        assert_eq!(
            EngineError::Arg("empty text".to_string()).to_string(),
            "invalid argument: empty text"
        );
        assert_eq!(
            EngineError::Generation("scheduler gave up".to_string()).to_string(),
            "generation: scheduler gave up"
        );
        assert_eq!(
            EngineError::Io("no such file".to_string()).to_string(),
            "io: no such file"
        );
    }

    #[test]
    fn engine_request_defaults_follow_the_safe_api() {
        let request = EngineSynthRequest::new("привет");
        assert_eq!(request.text, "привет");
        assert_eq!(request.language, "ru");
        assert_eq!(request.seed, None);
        assert_eq!(request.temperature, None);
        assert_eq!(request.max_frames, None);
        assert!(request.laci);
        assert!(request.text_normalization);
    }

    /// The §5.1 mapping table, exercised per site.
    #[test]
    fn error_mapping_follows_contract_section_5_1() {
        let cases = [
            (
                ErrorSite::Load,
                EngineError::Model("bad gguf".into()),
                Zonos3ErrorCode::LoadFailed,
            ),
            (
                ErrorSite::Load,
                EngineError::Io("missing".into()),
                Zonos3ErrorCode::LoadFailed,
            ),
            (
                ErrorSite::Load,
                EngineError::Arg("no backbone".into()),
                Zonos3ErrorCode::LoadFailed,
            ),
            (
                ErrorSite::Load,
                EngineError::Internal("panic".into()),
                Zonos3ErrorCode::RuntimeFailed,
            ),
            (
                ErrorSite::Speaker,
                EngineError::Audio("wrong rate".into()),
                Zonos3ErrorCode::VoiceInvalidWav,
            ),
            (
                ErrorSite::Speaker,
                EngineError::State("no engine".into()),
                Zonos3ErrorCode::RuntimeFailed,
            ),
            (
                ErrorSite::Synthesize,
                EngineError::Request("markers".into()),
                Zonos3ErrorCode::TextInvalid,
            ),
            (
                ErrorSite::Synthesize,
                EngineError::Generation("failed".into()),
                Zonos3ErrorCode::GenerationFailed,
            ),
            (
                ErrorSite::Synthesize,
                EngineError::Audio("nan output".into()),
                Zonos3ErrorCode::GenerationFailed,
            ),
            (
                ErrorSite::Synthesize,
                EngineError::Internal("panic".into()),
                Zonos3ErrorCode::RuntimeFailed,
            ),
        ];
        for (site, error, expected) in cases {
            let mapped = map_engine_error(&error, site);
            assert_eq!(mapped.code(), expected, "{error} at {site:?}");
            assert_eq!(mapped.detail(), error.to_string());
        }
    }
}

//! The real `zonos3-rs` adapter (ROADMAP-155, task 006).
//!
//! Compiled only under the `zonos3-native` feature: the optional path
//! dependency `zonos3` (the local Windows x64 checkout of the safe FFI crate,
//! contract §9) then links the native pipeline. Without the feature this
//! module is not built and the provider keeps the unavailable factory, so a
//! build never references the native library.
//!
//! * [`NativeFactory`] builds `zonos3::Engine` from the discovered kit
//!   (`EngineLayout` → `zonos3::EngineConfig`, contract §11): backbone, ZAC
//!   decoder, speaker encoder and the mandatory RU LACI heads, engine-side
//!   warmup on, one scheduler slot (§2.2: one synthesis per engine), native
//!   defaults for the frame budget and the ZAC lanes. `steer.gguf` is not
//!   part of the v1 config (§3). No HTTP anywhere: the pipeline runs fully
//!   in-process.
//! * [`NativeEngine`] implements the [`SynthEngine`](super::runtime::SynthEngine)
//!   seam: `set_speaker_pcm` (mono f32 44.1/16 kHz; the library copies the
//!   samples, §7.2) and the blocking `synthesize` with the v1 parameters of
//!   contract §6 (language of the prepared text, LACI and normalization on,
//!   registry temperature/frame budget unless the caller pinned them).
//!   `zonos3::Pcm` collapses to [`EnginePcm`](super::runtime::EnginePcm);
//!   `eos_frame`/`read_frame`/`laci_record` stay unused in v1 (§11).
//! * [`map_native_error`] mirrors `zonos3::Error` onto the seam
//!   ([`EngineError`](super::runtime::EngineError)); the runtime maps it
//!   further onto the stable §5.1 codes (`map_engine_error`).
//! * The AVX2 guard refuses the load before any native call: the pipeline
//!   requires AVX2 (zonos3-rs README), and a missing CPU feature must
//!   surface as a clean load failure (`zonos3.load_failed`), never as an
//!   illegal instruction inside the loaded graphs.

use super::models::{self, EngineLayout};
use super::runtime::{EngineError, EngineFactory, EnginePcm, EngineSynthRequest, SynthEngine};

/// Version of the connected `zonos3` crate (`crates/zonos3/Cargo.toml`;
/// contract §9.5 asks the 006 report to record it).
pub const ZONOS3_CRATE_VERSION: &str = "0.2.0";

/// Engine config of a discovered kit (contract §6/§11). The v1 values are
/// fixed: one scheduler slot, registry frame budget and ZAC lanes (the `0`
/// native defaults), warmup on, no steering bundle.
fn build_config(layout: &EngineLayout) -> zonos3::EngineConfig {
    zonos3::EngineConfig {
        backbone: layout.backbone.clone(),
        zac: layout.zac.clone(),
        spk_encoder: Some(layout.spk_encoder.clone()),
        laci_heads: vec![(models::LANGUAGE.to_string(), layout.laci_heads_ru.clone())],
        steer: None,
        batch_slots: 1,
        max_frames: 0,
        zac_threads: 0,
        warmup: true,
    }
}

/// The v1 request shape (contract §6): the seam fields pass through, and the
/// steering API of the safe crate stays at its defaults — the seam carries no
/// controls in v1.
fn build_native_request(request: &EngineSynthRequest) -> zonos3::SynthRequest {
    let native = zonos3::SynthRequest::new(request.text.clone())
        .language(request.language.clone())
        .laci(request.laci)
        .text_normalization(request.text_normalization);
    let native = match request.seed {
        Some(seed) => native.seed(seed),
        None => native,
    };
    let native = match request.temperature {
        Some(temperature) => native.temperature(temperature),
        None => native,
    };
    match request.max_frames {
        Some(max_frames) => native.max_frames(max_frames),
        None => native,
    }
}

/// Mirror `zonos3::Error` onto the seam. `Wav` has no seam variant: the v1
/// adapter never reads WAVs through the library (the voice arrives as PCM),
/// so a `Wav` error can only describe a speaker-audio shape problem —
/// [`EngineError::Audio`] keeps the §5.1 mapping (`voice_invalid_wav`).
fn map_native_error(error: zonos3::Error) -> EngineError {
    match error {
        zonos3::Error::Arg(message) => EngineError::Arg(message),
        zonos3::Error::State(message) => EngineError::State(message),
        zonos3::Error::Model(message) => EngineError::Model(message),
        zonos3::Error::Audio(message) => EngineError::Audio(message),
        zonos3::Error::Request(message) => EngineError::Request(message),
        zonos3::Error::Generation(message) => EngineError::Generation(message),
        zonos3::Error::Internal(message) => EngineError::Internal(message),
        zonos3::Error::Io(error) => EngineError::Io(error.to_string()),
        zonos3::Error::Wav(message) => EngineError::Audio(message),
    }
}

/// [`EngineFactory`] over the real in-process engine (task 006). Keeps the
/// package paths of the discovered kit; the load reports problems as
/// `Model`/`Io`/`Arg` per contract §2.2.
pub struct NativeFactory {
    layout: EngineLayout,
}

impl NativeFactory {
    pub fn new(layout: EngineLayout) -> Self {
        Self { layout }
    }
}

impl EngineFactory for NativeFactory {
    fn load(&self) -> Result<Box<dyn SynthEngine>, EngineError> {
        // The pipeline requires AVX2 (zonos3-rs README): refuse before any
        // native call so a missing CPU feature is a clean load failure
        // instead of an illegal instruction while mapping the weights.
        #[cfg(target_arch = "x86_64")]
        if !std::is_x86_feature_detected!("avx2") {
            return Err(EngineError::Model(
                "the CPU lacks AVX2, which the ZONOS3 pipeline requires".to_string(),
            ));
        }
        let engine = zonos3::Engine::load(&build_config(&self.layout))
            .map_err(map_native_error)?;
        Ok(Box::new(NativeEngine { engine }))
    }
}

/// One loaded native engine. `zonos3::Engine` is `Send` + `!Sync` and
/// serializes its native calls behind its own mutex; the runtime slot holds
/// `SynthEngine` inside an owned mutex guard, so the `!Sync` half never
/// surfaces here (contract §7.3.5).
struct NativeEngine {
    engine: zonos3::Engine,
}

impl SynthEngine for NativeEngine {
    fn synthesize(&self, request: &EngineSynthRequest) -> Result<EnginePcm, EngineError> {
        let pcm = self
            .engine
            .synthesize(&build_native_request(request))
            .map_err(map_native_error)?;
        Ok(EnginePcm {
            samples: pcm.samples,
            sample_rate: pcm.sample_rate,
        })
    }

    fn set_speaker_pcm(&mut self, samples: &[f32], sample_rate: u32) -> Result<(), EngineError> {
        // The library validates the rate (44.1/16 kHz mono) and copies the
        // samples (contract §7.2) — the caller's buffer is free right after.
        self.engine
            .set_speaker_pcm(samples, sample_rate)
            .map_err(map_native_error)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::Zonos3ErrorCode;
    use super::super::runtime::{ErrorSite, map_engine_error};
    use super::*;

    fn test_layout() -> EngineLayout {
        EngineLayout {
            backbone: PathBuf::from("kit/backbone/backbone-ptq.gguf"),
            zac: PathBuf::from("kit/codec/zac-keep2.gguf"),
            spk_encoder: PathBuf::from("kit/speaker/spk-encoder.gguf"),
            laci_heads_ru: PathBuf::from("kit/laci_heads/zonos3_mini_heads_ru.json"),
        }
    }

    #[test]
    fn adapter_records_the_connected_library_version() {
        assert_eq!(ZONOS3_CRATE_VERSION, "0.2.0");
    }

    #[test]
    fn engine_config_carries_kit_paths_and_ru_heads() {
        let layout = test_layout();
        let config = build_config(&layout);
        assert_eq!(config.backbone, layout.backbone);
        assert_eq!(config.zac, layout.zac);
        assert_eq!(config.spk_encoder, Some(layout.spk_encoder.clone()));
        assert_eq!(
            config.laci_heads,
            vec![("ru".to_string(), layout.laci_heads_ru.clone())],
            "the mandatory RU LACI heads are registered under the v1 language"
        );
        assert_eq!(config.steer, None, "steer.gguf is not used in v1");
        assert_eq!(config.batch_slots, 1, "one synthesis per engine (§2.2)");
        assert_eq!(config.max_frames, 0, "registry frame budget");
        assert_eq!(config.zac_threads, 0, "native lane default");
        assert!(config.warmup);
    }

    #[test]
    fn native_request_maps_the_v1_fields() {
        let seam = EngineSynthRequest {
            seed: Some(42),
            temperature: Some(0.5),
            max_frames: Some(256),
            laci: false,
            text_normalization: false,
            ..EngineSynthRequest::new("Проверка.")
        };
        let native = build_native_request(&seam);
        assert_eq!(native.text, "Проверка.");
        assert_eq!(native.language, "ru");
        assert_eq!(native.seed, Some(42));
        assert_eq!(native.temperature, Some(0.5));
        assert_eq!(native.max_frames, Some(256));
        assert!(!native.laci);
        assert!(!native.text_normalization);
        assert!(
            native.controls.is_empty() && native.control_spans.is_empty(),
            "the v1 seam carries no steering controls"
        );

        // The documented safe-API defaults stay untouched when the seam uses
        // its own defaults (random seed, registry temperature/budget).
        let defaults = build_native_request(&EngineSynthRequest::new("Привет."));
        assert_eq!(defaults.language, "ru");
        assert_eq!(defaults.seed, None);
        assert_eq!(defaults.temperature, None);
        assert_eq!(defaults.max_frames, None);
        assert!(defaults.laci);
        assert!(defaults.text_normalization);
    }

    /// The §5.1 input of `map_engine_error`: every native variant lands on
    /// the seam, and `Wav` reads as speaker audio (§5.1 `voice_invalid_wav`).
    #[test]
    fn native_errors_mirror_onto_the_seam() {
        let cases = [
            (
                zonos3::Error::Arg("a".into()),
                EngineError::Arg("a".into()),
            ),
            (
                zonos3::Error::State("s".into()),
                EngineError::State("s".into()),
            ),
            (
                zonos3::Error::Model("m".into()),
                EngineError::Model("m".into()),
            ),
            (
                zonos3::Error::Audio("au".into()),
                EngineError::Audio("au".into()),
            ),
            (
                zonos3::Error::Request("r".into()),
                EngineError::Request("r".into()),
            ),
            (
                zonos3::Error::Generation("g".into()),
                EngineError::Generation("g".into()),
            ),
            (
                zonos3::Error::Internal("i".into()),
                EngineError::Internal("i".into()),
            ),
            (
                zonos3::Error::Io(std::io::Error::new(std::io::ErrorKind::NotFound, "gone")),
                EngineError::Io("gone".to_string()),
            ),
            (
                zonos3::Error::Wav("w".into()),
                EngineError::Audio("w".into()),
            ),
        ];
        for (native, seam) in cases {
            assert_eq!(map_native_error(native), seam);
        }
    }

    /// A broken kit surfaces as a clean `load_failed` (§5.1: Model/Io/Arg at
    /// the load site), never as a panic — the runtime keeps the rest of the
    /// app untouched and the next request retries (§2.2).
    #[test]
    fn broken_kit_fails_as_load_failed() {
        let factory = NativeFactory::new(EngineLayout {
            backbone: PathBuf::from("Z:/zonos3-absent/backbone-ptq.gguf"),
            zac: PathBuf::from("Z:/zonos3-absent/zac-keep2.gguf"),
            spk_encoder: PathBuf::from("Z:/zonos3-absent/spk-encoder.gguf"),
            laci_heads_ru: PathBuf::from("Z:/zonos3-absent/zonos3_mini_heads_ru.json"),
        });
        let error = factory.load().err().expect("broken kit must fail");
        let mapped = map_engine_error(&error, ErrorSite::Load);
        assert_eq!(mapped.code(), Zonos3ErrorCode::LoadFailed);
    }

    /// Real-engine smoke (006 acceptance; ignored by default — the lead runs
    /// `cargo test zonos3_native_smoke -- --ignored --nocapture`). Needs an
    /// intact kit on the model search roots (or `ZONOS3_SMOKE_MODELS_ROOT`)
    /// and a permitted voice WAV in `ZONOS3_SMOKE_VOICE`. No network: the
    /// kit, the heads and the voice are read from disk only.
    #[test]
    #[ignore]
    fn zonos3_native_smoke() {
        let mut kits = super::super::provider::scan_kits();
        if kits.is_empty() {
            if let Some(root) = std::env::var_os("ZONOS3_SMOKE_MODELS_ROOT") {
                kits = models::discover_model(std::path::Path::new(&root))
                    .into_iter()
                    .collect();
            }
        }
        let descriptor = kits
            .into_iter()
            .find(|descriptor| descriptor.assets_present())
            .expect("no intact ZONOS3 kit on the model search roots");
        let factory = NativeFactory::new(descriptor.engine_config.clone());

        let voice_path = std::path::PathBuf::from(
            std::env::var("ZONOS3_SMOKE_VOICE")
                .expect("set ZONOS3_SMOKE_VOICE to a permitted WAV"),
        );
        let bytes = std::fs::read(&voice_path).expect("the voice WAV is readable");
        let decoded = crate::audio::decode_audio(&bytes).expect("the voice WAV decodes");
        let samples: Vec<f32> = if decoded.channels <= 1 {
            decoded.samples
        } else {
            decoded
                .samples
                .chunks_exact(decoded.channels)
                .map(|chunk| chunk.iter().sum::<f32>() / decoded.channels as f32)
                .collect()
        };

        let mut engine = factory.load().expect("the native engine loads");
        engine
            .set_speaker_pcm(&samples, decoded.sample_rate)
            .expect("the speaker is accepted");

        // Contract §6 checks: seed 42 for reproducibility, two runs, finite
        // non-empty PCM at the documented rate, no repeats of the request.
        let request = EngineSynthRequest {
            seed: Some(42),
            ..EngineSynthRequest::new("Проверка связи. Раз, два, три.")
        };
        let first = engine.synthesize(&request).expect("the first synthesis");
        let second = engine.synthesize(&request).expect("the second synthesis");
        for pcm in [&first, &second] {
            assert!(!pcm.samples.is_empty(), "the synthesis returned no audio");
            assert!(pcm.samples.iter().all(|sample| sample.is_finite()));
            assert_eq!(pcm.sample_rate, 44_100, "the engine reports its rate");
        }
        println!(
            "zonos3 smoke: {:.2}s and {:.2}s at {} Hz",
            first.samples.len() as f64 / f64::from(first.sample_rate),
            second.samples.len() as f64 / f64::from(second.sample_rate),
            first.sample_rate
        );
    }
}

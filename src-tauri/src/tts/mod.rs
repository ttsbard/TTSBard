pub mod elevenlabs;
pub mod engine;
pub mod fish;
pub mod local_http_server;
pub mod openai;
pub mod piper;
pub mod pocket;
pub mod proxy_utils;
pub mod registry;
pub mod silero;
pub mod zonos3;

// Реэкспорт VoiceModel для использования в других модулях
pub use fish::VoiceModel;
// Реэкспорт ElevenLabsVoice для использования в других модулях
pub use elevenlabs::ElevenLabsVoice;

use crate::tts::engine::TtsEngine;
use std::sync::Arc;
use std::time::Duration;

use crate::tts::piper::runtime::LocalModelTts;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum TtsProviderType {
    #[default]
    OpenAi,
    Silero,
    Local,
    Fish,
    ElevenLabs,
}

#[derive(Clone, Debug)]
pub enum TtsProvider {
    OpenAi(openai::OpenAiTts),
    Silero(silero::SileroTts),
    Local(local_http_server::LocalHttpServerTts),
    Fish(fish::FishTts),
    ElevenLabs(elevenlabs::ElevenLabsTts),
    Piper(Arc<LocalModelTts>),
    Pocket(pocket::PocketTts),
    /// Native ZONOS3-Mini (ROADMAP-155). Registered only when the kit is
    /// discovered AND the native adapter is connected (task 006); the slot is
    /// shared with the status/IPC layer through `AppState::zonos3_runtime`.
    Zonos3(Arc<zonos3::provider::Zonos3Tts>),
}

impl TtsProvider {
    pub fn prepare(&self) -> Result<(), String> {
        match self {
            TtsProvider::Piper(tts) => tts.prepare(),
            TtsProvider::Pocket(tts) => tts.prepare(),
            TtsProvider::Zonos3(tts) => tts.prepare(),
            _ => Ok(()),
        }
    }

    pub async fn synthesize(&self, text: &str) -> Result<Vec<u8>, String> {
        match self {
            TtsProvider::OpenAi(tts) => tts.synthesize(text).await.map_err(|e| e.to_string()),
            TtsProvider::Local(tts) => tts.synthesize(text).await,
            TtsProvider::Silero(tts) => tts.synthesize(text).await,
            TtsProvider::Fish(tts) => tts.synthesize(text).await.map_err(|e| e.to_string()),
            TtsProvider::ElevenLabs(tts) => tts.synthesize(text).await,
            TtsProvider::Piper(tts) => tts.synthesize(text).await,
            TtsProvider::Pocket(tts) => tts.synthesize(text).await,
            TtsProvider::Zonos3(tts) => tts.synthesize(text).await,
        }
    }

    pub fn provider_kind_str(&self) -> &'static str {
        match self {
            TtsProvider::OpenAi(_) => "openai",
            TtsProvider::Silero(_) => "silero",
            TtsProvider::Local(_) => "local",
            TtsProvider::Fish(_) => "fish",
            TtsProvider::ElevenLabs(_) => "elevenlabs",
            TtsProvider::Piper(_) => "piper",
            TtsProvider::Pocket(_) => "pocket",
            TtsProvider::Zonos3(_) => "zonos3",
        }
    }

    pub fn voice_identity(&self) -> String {
        match self {
            TtsProvider::OpenAi(tts) => tts.voice().to_string(),
            TtsProvider::Fish(tts) => tts.reference_id().to_string(),
            TtsProvider::ElevenLabs(tts) => tts.voice_id().to_string(),
            TtsProvider::Silero(tts) => tts.captured_speaker().unwrap_or("").to_string(),
            TtsProvider::Local(_) => "local".to_string(),
            TtsProvider::Piper(_) => "piper".to_string(),
            TtsProvider::Pocket(tts) => tts.voice_identity(),
            TtsProvider::Zonos3(tts) => tts.voice_identity(),
        }
    }

    pub fn voice_identity_or_registry(&self, registry_id: &str) -> String {
        match self {
            TtsProvider::OpenAi(tts) => tts.voice().to_string(),
            TtsProvider::Fish(tts) => tts.reference_id().to_string(),
            TtsProvider::ElevenLabs(tts) => tts.voice_id().to_string(),
            TtsProvider::Silero(tts) => tts.captured_speaker().unwrap_or("").to_string(),
            TtsProvider::Local(_) | TtsProvider::Piper(_) => registry_id.to_string(),
            TtsProvider::Pocket(tts) => {
                format!("{registry_id}:{}", tts.voice_identity())
            }
            TtsProvider::Zonos3(tts) => {
                format!("{registry_id}:{}", tts.voice_identity())
            }
        }
    }

    /// Piper synthesis settings this provider instance will apply to its next
    /// synthesis run; `None` for every non-Piper provider.
    ///
    /// Snapshot builders call [`TtsProvider::piper_with_frozen_synthesis_settings`]
    /// instead of reading this value, so the settings stay consistent between
    /// the cache key and the actual inference.
    pub fn piper_synthesis_settings(
        &self,
    ) -> Option<crate::tts::piper::runtime::PiperSynthesisSettings> {
        match self {
            TtsProvider::Piper(tts) => Some(tts.synthesis_settings()),
            _ => None,
        }
    }

    /// Freeze the current Piper synthesis settings into a provider-level view:
    /// returns a Piper provider sharing the ONNX session but holding fixed
    /// settings. Non-Piper providers are returned unchanged. Used by the
    /// snapshot builder so that a live settings change never alters a job
    /// between its cache lookup and its inference (ROADMAP-146 follow-up).
    pub fn piper_with_frozen_synthesis_settings(&self) -> TtsProvider {
        match self {
            TtsProvider::Piper(tts) => {
                let settings = tts.synthesis_settings();
                TtsProvider::Piper(Arc::new(tts.clone_with_fixed_synthesis_settings(settings)))
            }
            other => other.clone(),
        }
    }

    /// Cloned attempt copy whose internal network timeout is at least
    /// `min_secs` (ROADMAP-147): the fallback mode bounds one primary attempt
    /// with its own limit, so a shorter provider limit must not pre-empt it —
    /// an explicit provider timeout still aborts the attempt immediately,
    /// which is the "explicit failure starts the fallback right away" rule.
    /// Local Piper/Pocket providers have no network timeout and are returned
    /// unchanged (the mode limit governs through the async wrapper).
    pub fn with_raised_synthesis_timeout(&self, min_secs: u64) -> TtsProvider {
        match self {
            TtsProvider::OpenAi(tts) => {
                TtsProvider::OpenAi(tts.clone().with_synthesis_timeout_secs(min_secs))
            }
            TtsProvider::Fish(tts) => {
                TtsProvider::Fish(tts.clone().with_synthesis_timeout_secs(min_secs))
            }
            TtsProvider::ElevenLabs(tts) => {
                TtsProvider::ElevenLabs(tts.clone().with_synthesis_timeout_secs(min_secs))
            }
            TtsProvider::Local(tts) => {
                TtsProvider::Local(tts.clone().with_synthesis_timeout_secs(min_secs))
            }
            TtsProvider::Silero(tts) => {
                let rt = tts.runtime_settings().clone();
                let min_ms = (min_secs.saturating_mul(1000)).min(u32::MAX as u64) as u32;
                let raised = if rt.synthesis_response_timeout < Duration::from_secs(min_secs) {
                    crate::telegram::SileroRuntimeSettings::new(
                        min_ms,
                        rt.download_retry_delay.as_millis().min(u32::MAX as u128) as u32,
                    )
                } else {
                    rt
                };
                TtsProvider::Silero(tts.clone().with_runtime_settings(raised))
            }
            other => other.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn piper_variant_holds_local_model_tts() {
        let tts = LocalModelTts::new("/dummy/model.onnx", "/dummy/model.onnx.json");
        let provider = TtsProvider::Piper(Arc::new(tts));
        assert!(matches!(provider, TtsProvider::Piper(_)));
    }

    #[test]
    fn provider_kind_str_is_type_name() {
        let openai = TtsProvider::OpenAi(openai::OpenAiTts::new("sk-key".into()));
        assert_eq!(openai.provider_kind_str(), "openai");

        let silero = TtsProvider::Silero(silero::SileroTts::new());
        assert_eq!(silero.provider_kind_str(), "silero");

        let local = TtsProvider::Local(local_http_server::LocalHttpServerTts::new());
        assert_eq!(local.provider_kind_str(), "local");

        let fish = TtsProvider::Fish(fish::FishTts::new("fish-key".into()));
        assert_eq!(fish.provider_kind_str(), "fish");

        let piper = TtsProvider::Piper(Arc::new(LocalModelTts::new(
            "/dummy/model.onnx",
            "/dummy/model.onnx.json",
        )));
        assert_eq!(piper.provider_kind_str(), "piper");
    }

    #[test]
    fn openai_voice_identity_changes_with_voice() {
        let mut alloy_tts = openai::OpenAiTts::new("sk-key".into());
        alloy_tts.set_voice("alloy".to_string());
        let alloy = TtsProvider::OpenAi(alloy_tts);

        let mut echo_tts = openai::OpenAiTts::new("sk-key".into());
        echo_tts.set_voice("echo".to_string());
        let echo = TtsProvider::OpenAi(echo_tts);

        assert_eq!(alloy.voice_identity(), "alloy");
        assert_eq!(echo.voice_identity(), "echo");
        assert_ne!(alloy.voice_identity(), echo.voice_identity());
    }

    #[test]
    fn fish_voice_identity_changes_with_reference_id() {
        let mut fish_a = fish::FishTts::new("fish-key".into());
        fish_a.set_reference_id("ref-aaa".to_string());
        let a = TtsProvider::Fish(fish_a);

        let mut fish_b = fish::FishTts::new("fish-key".into());
        fish_b.set_reference_id("ref-bbb".to_string());
        let b = TtsProvider::Fish(fish_b);

        assert_eq!(a.voice_identity(), "ref-aaa");
        assert_eq!(b.voice_identity(), "ref-bbb");
        assert_ne!(a.voice_identity(), b.voice_identity());
    }

    #[test]
    fn elevenlabs_provider_kind_and_voice_identity() {
        let mut tts = elevenlabs::ElevenLabsTts::new("el-key".into());
        tts.set_voice_id("21m00Tcm4TlvDq8ikWAM".to_string());
        let provider = TtsProvider::ElevenLabs(tts);

        assert_eq!(provider.provider_kind_str(), "elevenlabs");
        assert_eq!(provider.voice_identity(), "21m00Tcm4TlvDq8ikWAM");
        assert_eq!(
            provider.voice_identity_or_registry("elevenlabs"),
            "21m00Tcm4TlvDq8ikWAM"
        );
    }

    #[test]
    fn local_and_piper_voice_identity_or_registry_uses_registry_id() {
        let local = TtsProvider::Local(local_http_server::LocalHttpServerTts::new());
        assert_eq!(
            local.voice_identity_or_registry("my-local-id"),
            "my-local-id"
        );

        let piper = TtsProvider::Piper(Arc::new(LocalModelTts::new(
            "/dummy/model.onnx",
            "/dummy/model.onnx.json",
        )));
        assert_eq!(
            piper.voice_identity_or_registry("piper-en_US-amy-low"),
            "piper-en_US-amy-low"
        );
    }

    /// The ZONOS3 provider reports the `zonos3` kind and identifies through
    /// the selected voice id (contract §10), staying `native_unavailable`
    /// until task 006 connects the adapter.
    #[test]
    fn zonos3_provider_kind_and_identity_follow_the_contract() {
        let descriptor = crate::tts::zonos3::models::ModelDescriptor {
            provider_id: crate::tts::zonos3::models::provider_id(),
            package_id: crate::tts::zonos3::models::PACKAGE_ID.to_string(),
            root: std::env::temp_dir(),
            groups: Vec::new(),
            engine_config: crate::tts::zonos3::models::EngineLayout {
                backbone: std::env::temp_dir().join("backbone.gguf"),
                zac: std::env::temp_dir().join("zac.gguf"),
                spk_encoder: std::env::temp_dir().join("spk.gguf"),
                laci_heads_ru: std::env::temp_dir().join("heads.json"),
            },
            asset_paths: Vec::new(),
        };
        let runtime = Arc::new(crate::tts::zonos3::runtime::Zonos3Runtime::new(
            crate::tts::zonos3::provider::engine_factory(&descriptor),
        ));
        let tts = crate::tts::zonos3::provider::Zonos3Tts::new(
            descriptor,
            runtime,
            None,
            Some("zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ".to_string()),
        );
        let provider = TtsProvider::Zonos3(Arc::new(tts));

        assert_eq!(provider.provider_kind_str(), "zonos3");
        assert_eq!(provider.voice_identity(), "zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ");
        assert_eq!(
            provider.voice_identity_or_registry("local-zonos3:zonos3-mini"),
            "local-zonos3:zonos3-mini:zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ"
        );
        // Native adapter gate: not ready and refuses to prepare.
        assert!(provider.prepare().is_err());
    }

    /// ROADMAP-146 follow-up: only Piper exposes synthesis settings, and the
    /// frozen provider view keeps the captured value stable while the source
    /// engine moves on.
    #[test]
    fn piper_synthesis_settings_and_frozen_provider_view() {
        use crate::tts::piper::runtime::PiperSynthesisSettings;

        let local = TtsProvider::Local(local_http_server::LocalHttpServerTts::new());
        assert!(local.piper_synthesis_settings().is_none());
        let unchanged = local.piper_with_frozen_synthesis_settings();
        assert!(matches!(unchanged, TtsProvider::Local(_)));
        assert!(unchanged.piper_synthesis_settings().is_none());

        let engine = LocalModelTts::new("/dummy/model.onnx", "/dummy/model.onnx.json");
        engine.set_synthesis_settings(PiperSynthesisSettings {
            sentence_split: true,
            pause_ms: 500,
        });
        let provider = TtsProvider::Piper(Arc::new(engine));
        assert_eq!(
            provider.piper_synthesis_settings(),
            Some(PiperSynthesisSettings {
                sentence_split: true,
                pause_ms: 500,
            })
        );

        let frozen = provider.piper_with_frozen_synthesis_settings();
        assert_eq!(
            frozen.piper_synthesis_settings(),
            Some(PiperSynthesisSettings {
                sentence_split: true,
                pause_ms: 500,
            }),
            "the frozen view reports the captured snapshot"
        );

        // A live change after freezing must not affect the frozen view.
        if let TtsProvider::Piper(tts) = &provider {
            tts.set_synthesis_settings(PiperSynthesisSettings {
                sentence_split: false,
                pause_ms: 0,
            });
        }
        assert_eq!(
            frozen.piper_synthesis_settings(),
            Some(PiperSynthesisSettings {
                sentence_split: true,
                pause_ms: 500,
            }),
            "live settings change must stay out of the frozen view"
        );
    }

    #[test]
    fn silero_captured_speaker_reflected_in_voice_identity() {
        let default = TtsProvider::Silero(silero::SileroTts::new());
        assert_eq!(default.voice_identity(), "");

        let with_speaker = TtsProvider::Silero(
            silero::SileroTts::new().with_captured_speaker("baya_16".to_string()),
        );
        assert_eq!(with_speaker.voice_identity(), "baya_16");
    }

    #[test]
    fn silero_captured_speaker_preserved_through_clone() {
        let original = silero::SileroTts::new().with_captured_speaker("baya_16".to_string());
        assert_eq!(original.captured_speaker(), Some("baya_16"));

        let cloned = original.clone();
        assert_eq!(cloned.captured_speaker(), Some("baya_16"));
    }

    #[test]
    fn silero_empty_captured_speaker_is_absent_not_silero() {
        let empty_speaker = silero::SileroTts::new().with_captured_speaker(String::new());
        assert_eq!(empty_speaker.captured_speaker(), None);

        let provider = TtsProvider::Silero(empty_speaker);
        assert_eq!(provider.voice_identity(), "");
    }

    /// ROADMAP-147: the attempt copy raises provider network limits to the
    /// mode limit but never lowers them.
    #[test]
    fn raised_synthesis_timeout_only_grows_and_keeps_kind() {
        use crate::telegram::SileroRuntimeSettings;

        let openai = TtsProvider::OpenAi(openai::OpenAiTts::new("sk-key".into()));
        let raised = openai.with_raised_synthesis_timeout(20);
        assert!(matches!(raised, TtsProvider::OpenAi(_)));

        // Silero: a smaller runtime limit grows to the mode limit; an already
        // larger limit never shrinks.
        let small = TtsProvider::Silero(
            silero::SileroTts::new()
                .with_runtime_settings(SileroRuntimeSettings::new(5_000, 1_000)),
        );
        if let TtsProvider::Silero(tts) = small.with_raised_synthesis_timeout(20) {
            assert_eq!(
                tts.runtime_settings()
                    .synthesis_response_timeout
                    .as_millis(),
                20_000
            );
            assert_eq!(
                tts.runtime_settings().download_retry_delay.as_millis(),
                1_000
            );
        } else {
            panic!("expected Silero provider");
        }
        let large = TtsProvider::Silero(
            silero::SileroTts::new()
                .with_runtime_settings(SileroRuntimeSettings::new(60_000, 1_000)),
        );
        if let TtsProvider::Silero(tts) = large.with_raised_synthesis_timeout(10) {
            assert_eq!(
                tts.runtime_settings()
                    .synthesis_response_timeout
                    .as_millis(),
                60_000,
                "an already larger limit must not shrink"
            );
            assert_eq!(
                tts.runtime_settings().download_retry_delay.as_millis(),
                1_000
            );
        } else {
            panic!("expected Silero provider");
        }

        // Local engines have no network timeout: unchanged clone.
        let piper = TtsProvider::Piper(Arc::new(LocalModelTts::new(
            "/dummy/model.onnx",
            "/dummy/model.onnx.json",
        )));
        let same = piper.with_raised_synthesis_timeout(20);
        assert!(matches!(same, TtsProvider::Piper(_)));
    }
}

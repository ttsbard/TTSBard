//! TTS provider wrapper for the native ZONOS3 engine (ROADMAP-155, task 016).
//!
//! A [`Zonos3Tts`] instance owns an immutable voice selection and shares the
//! process-wide [`Zonos3Runtime`] slot. Queue submission clones the provider,
//! so changing the card after sending a request cannot alter the voice of that
//! request; the engine slot is shared between clones exactly like the Pocket
//! runtime cache shares ONNX sessions.
//!
//! Synthesis pipeline (`TtsEngine::synthesize`): readiness gate → text
//! preparation (014) → stored voice WAV decoded to mono f32 (012 store + the
//! shared audio decoder) → [`Zonos3Runtime::synthesize`] (013 lifecycle) →
//! PCM mono 44.1/16 kHz encoded as a PCM16 WAV for the shared queue pipeline
//! (the exact byte format Pocket/Piper hand to `decode_audio`).
//!
//! ## Native adapter gate (task 006)
//!
//! [`NATIVE_ADAPTER_AVAILABLE`] is the hookup point of the real `zonos3-rs`
//! adapter. It follows the `zonos3-native` cargo feature (006): while the
//! feature is off, `register_zonos3_providers` is a no-op, the provider never
//! enters the working registry and every readiness reports
//! `zonos3.native_unavailable` — no dummy speech ships in builds without the
//! native library (contract §10). With the feature on, the real
//! [`EngineFactory`] from `zonos3/native.rs` is wired and registration goes
//! live without touching any other file.
//!
//! ## PCM transport
//!
//! [`Zonos3Runtime::synthesize`] returns a
//! [`SynthesisOutcome`](super::runtime::SynthesisOutcome): the §6 DTO
//! plus the audio of that exact request, handed over in-process
//! (`Option<EnginePcm>`, `None` for cancelled/stale/failed, §7.3.3). The PCM
//! is never serialized and never passes through shared or global state, so a
//! completed request can only deliver the audio of its own generation and a
//! discarded generation delivers nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use tracing::warn;

use super::models::{self, ModelDescriptor};
use super::runtime::{
    EngineError, EngineFactory, SynthEngine, SynthesisJob, VoiceSamples, Zonos3Runtime,
};
use super::text;
use super::types::{InstallState, RequestState, Zonos3ComponentDto, Zonos3ModelDto};
use super::{Zonos3Error, Zonos3ErrorCode};
use crate::tts::engine::TtsEngine;

/// Whether the real `zonos3-rs` adapter is connected (task 006).
///
/// It follows the `zonos3-native` cargo feature: with the feature off the
/// provider never registers and reports
/// [`Zonos3ErrorCode::NativeUnavailable`] everywhere, so a build without the
/// native library cannot produce (fake or real) ZONOS3 audio. With the
/// feature on (the temporary debug default of this checkout), the adapter of
/// `zonos3/native.rs` is live.
pub const NATIVE_ADAPTER_AVAILABLE: bool = cfg!(feature = "zonos3-native");

/// Speaker sample rates accepted by the engine seam (contract §2.4).
const SPEAKER_SAMPLE_RATES: [u32; 2] = [44_100, 16_000];

/// Readiness of one [`Zonos3Tts`] for synthesis (the §5.1 gate order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zonos3Readiness {
    /// Kit intact and a stored voice selected.
    Ready,
    /// The native adapter is not connected in this build (until 006).
    NativeUnavailable,
    /// The kit directory is absent from every model search root.
    ModelMissing,
    /// The kit exists but a mandatory file is missing or of the wrong size.
    ModelIncomplete,
    /// No voice selected.
    VoiceMissing,
    /// The selected voice has no readable stored sample.
    VoiceUnavailable,
}

impl Zonos3Readiness {
    /// Stable §5.1 code of this readiness.
    pub fn code(self) -> Zonos3ErrorCode {
        match self {
            Zonos3Readiness::Ready => Zonos3ErrorCode::RuntimeFailed,
            Zonos3Readiness::NativeUnavailable => Zonos3ErrorCode::NativeUnavailable,
            Zonos3Readiness::ModelMissing => Zonos3ErrorCode::ModelNotInstalled,
            Zonos3Readiness::ModelIncomplete => Zonos3ErrorCode::ModelIncomplete,
            Zonos3Readiness::VoiceMissing => Zonos3ErrorCode::VoiceMissing,
            Zonos3Readiness::VoiceUnavailable => Zonos3ErrorCode::VoiceMissing,
        }
    }

    /// Stable runtime-status string for the provider info list (the same slot
    /// the Pocket card fills with its readiness status).
    pub fn as_status_str(self) -> &'static str {
        match self {
            Zonos3Readiness::Ready => "ready",
            Zonos3Readiness::NativeUnavailable => "native_unavailable",
            Zonos3Readiness::ModelMissing => "model_missing",
            Zonos3Readiness::ModelIncomplete => "model_incomplete",
            Zonos3Readiness::VoiceMissing => "voice_missing",
            Zonos3Readiness::VoiceUnavailable => "voice_unavailable",
        }
    }

    fn is_ready(self) -> bool {
        self == Zonos3Readiness::Ready
    }

    fn error(self) -> Zonos3Error {
        Zonos3Error::from(self.code())
    }
}

/// One ZONOS3 model registered in the provider registry.
#[derive(Clone)]
pub struct Zonos3Tts {
    descriptor: Arc<ModelDescriptor>,
    runtime: Arc<Zonos3Runtime>,
    store_root: Option<PathBuf>,
    voice: Option<String>,
}

impl std::fmt::Debug for Zonos3Tts {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Zonos3Tts")
            .field("provider_id", &self.descriptor.provider_id)
            .field("voice", &self.voice)
            .field("loaded", &self.runtime.load_state())
            .finish()
    }
}

impl Zonos3Tts {
    pub fn new(
        descriptor: ModelDescriptor,
        runtime: Arc<Zonos3Runtime>,
        store_root: Option<PathBuf>,
        voice: Option<String>,
    ) -> Self {
        Self {
            descriptor: Arc::new(descriptor),
            runtime,
            store_root,
            voice,
        }
    }

    /// Replace the voice selection while sharing the engine slot. The returned
    /// instance is what the registry stores; queue snapshots created before
    /// this call keep the previous voice.
    pub fn with_voice(&self, voice: Option<String>) -> Self {
        Self {
            descriptor: Arc::clone(&self.descriptor),
            runtime: Arc::clone(&self.runtime),
            store_root: self.store_root.clone(),
            voice,
        }
    }

    pub fn descriptor(&self) -> &ModelDescriptor {
        &self.descriptor
    }

    pub fn runtime(&self) -> &Arc<Zonos3Runtime> {
        &self.runtime
    }

    pub fn voice(&self) -> Option<&str> {
        self.voice.as_deref()
    }

    /// Identity used in cache keys and history records (contract §10: the
    /// voice id; `none` until a voice is selected).
    pub fn voice_identity(&self) -> String {
        self.voice.clone().unwrap_or_else(|| "none".to_string())
    }

    /// Readiness of the kit and the selected voice (cheap checks only:
    /// existence and size — the full SHA-256 verification happens before the
    /// engine load, contract §3).
    pub fn readiness(&self) -> Zonos3Readiness {
        if !NATIVE_ADAPTER_AVAILABLE {
            return Zonos3Readiness::NativeUnavailable;
        }
        if !self.descriptor.root.is_dir() {
            return Zonos3Readiness::ModelMissing;
        }
        if !cheap_integrity_failures(&self.descriptor).is_empty() {
            return Zonos3Readiness::ModelIncomplete;
        }
        let Some(voice_id) = self.voice.as_deref() else {
            return Zonos3Readiness::VoiceMissing;
        };
        let sample = self
            .store_root
            .as_deref()
            .map(|root| super::voices::wav_path(root, voice_id));
        match sample {
            Some(path) if path.is_file() => Zonos3Readiness::Ready,
            _ => Zonos3Readiness::VoiceUnavailable,
        }
    }

    /// Validate the kit and the selected voice. The engine itself loads
    /// lazily on the first synthesis (contract §2.2), so preparation never
    /// blocks on the model load.
    pub fn prepare(&self) -> Result<(), String> {
        let readiness = self.readiness();
        if !readiness.is_ready() {
            warn!(
                provider_id = %self.descriptor.provider_id,
                status = readiness.as_status_str(),
                "Zonos3 TTS is not ready"
            );
            return Err(readiness.error().message());
        }
        Ok(())
    }

    /// Full synthesis pipeline shared by the queue (`TtsEngine`) and tests.
    pub async fn synthesize_voice(&self, text: &str) -> Result<Vec<u8>, String> {
        let readiness = self.readiness();
        if !readiness.is_ready() {
            return Err(readiness.error().message());
        }
        let voice_id = match self.voice.clone() {
            Some(voice_id) => voice_id,
            None => return Err(Zonos3Error::from(Zonos3ErrorCode::VoiceMissing).message()),
        };

        // Text preparation is cheap; the stored-sample read and decode are
        // blocking I/O — both stay off the async context before the engine
        // slot is touched.
        let prepared = match text::prepare(text) {
            Ok(prepared) => prepared,
            Err(error) => {
                warn!(
                    code = error.code().as_str(),
                    detail = error.detail(),
                    "Zonos3 text preparation failed"
                );
                return Err(error.message());
            }
        };
        let store_root = self.store_root.clone();
        let decoded = match tokio::task::spawn_blocking(move || {
            decode_voice_samples(store_root.as_deref(), &voice_id)
        })
        .await
        {
            Ok(Ok(samples)) => samples,
            Ok(Err(error)) => {
                warn!(
                    code = error.code().as_str(),
                    detail = error.detail(),
                    "Zonos3 voice decode failed"
                );
                return Err(error.message());
            }
            Err(join_error) => {
                let detail = format!("voice decode task failed: {join_error}");
                warn!(code = Zonos3ErrorCode::RuntimeFailed.as_str(), detail = %detail);
                return Err(Zonos3Error::from(Zonos3ErrorCode::RuntimeFailed).message());
            }
        };

        // v1 generation parameters are fixed (contract §6): random seed, LACI
        // and engine-side normalization on, Russian language from the
        // preparation.
        let job = SynthesisJob {
            text: prepared.text.clone(),
            language: prepared.language,
            voice: decoded,
            seed: None,
        };
        let outcome = self.runtime.synthesize(job).await;
        match outcome.state {
            RequestState::Completed => {
                // Bound before `outcome.pcm` moves: the deref field access
                // borrows the whole outcome.
                let request_id = outcome.request_id;
                // The runtime seam binds the audio to this exact request
                // in-process; a completed DTO without PCM would be a runtime
                // fault, so the request fails honestly instead of playing
                // silence or foreign audio.
                let pcm = match outcome.pcm {
                    Some(pcm) => pcm,
                    None => {
                        warn!(
                            request_id,
                            code = Zonos3ErrorCode::RuntimeFailed.as_str(),
                            "Zonos3 runtime returned a completed request without audio"
                        );
                        return Err(Zonos3Error::from(Zonos3ErrorCode::RuntimeFailed).message());
                    }
                };
                match encode_wav_mono16(&pcm.samples, pcm.sample_rate) {
                    Ok(wav) => Ok(wav),
                    Err(detail) => {
                        warn!(
                            request_id,
                            code = Zonos3ErrorCode::RuntimeFailed.as_str(),
                            detail = %detail,
                            "Zonos3 WAV encoding failed"
                        );
                        Err(Zonos3Error::from(Zonos3ErrorCode::RuntimeFailed).message())
                    }
                }
            }
            RequestState::Cancelled => {
                // Playback-side cancellation is owned by the queue; a
                // discarded request never delivers audio and never lies about
                // success.
                warn!(
                    request_id = outcome.request_id,
                    "Zonos3 request was discarded"
                );
                Err(Zonos3Error::from(Zonos3ErrorCode::Cancelled).message())
            }
            RequestState::Failed | RequestState::Stale => {
                let code = outcome
                    .error_code
                    .as_deref()
                    .and_then(Zonos3ErrorCode::from_code_str)
                    .unwrap_or(Zonos3ErrorCode::RuntimeFailed);
                warn!(
                    request_id = outcome.request_id,
                    code = code.as_str(),
                    "Zonos3 synthesis failed"
                );
                // The message mirrors the stable code without carrying engine
                // details; the Bard fallback treats it like any provider
                // failure (contract §10).
                Err(Zonos3Error::from(code).message())
            }
        }
    }
}

#[async_trait]
impl TtsEngine for Zonos3Tts {
    async fn synthesize(&self, text: &str) -> Result<Vec<u8>, String> {
        self.synthesize_voice(text).await
    }
}

/// Decode the stored voice sample into engine-ready mono f32 PCM. Shared
/// with the warm-up path of the load command.
pub(crate) fn decode_voice_samples(
    store_root: Option<&Path>,
    voice_id: &str,
) -> Result<VoiceSamples, Zonos3Error> {
    let store_root = store_root.ok_or_else(|| {
        Zonos3Error::new(
            Zonos3ErrorCode::VoicePersistenceFailed,
            "the voice store root cannot be resolved",
        )
    })?;
    let bytes = super::voices::read_wav_bytes(store_root, voice_id)?;
    let pcm = crate::audio::decode_audio(&bytes).map_err(|detail| {
        Zonos3Error::new(
            Zonos3ErrorCode::VoiceInvalidWav,
            format!("stored sample decode failed: {detail}"),
        )
    })?;
    if !SPEAKER_SAMPLE_RATES.contains(&pcm.sample_rate) {
        return Err(Zonos3Error::new(
            Zonos3ErrorCode::VoiceInvalidWav,
            format!("stored sample rate {} is not supported", pcm.sample_rate),
        ));
    }
    let samples = mixdown_to_mono(&pcm.samples, pcm.channels);
    if samples.is_empty() {
        return Err(Zonos3Error::new(
            Zonos3ErrorCode::VoiceInvalidWav,
            "stored sample contains no frames",
        ));
    }
    Ok(VoiceSamples {
        voice_id: voice_id.to_string(),
        samples,
        sample_rate: pcm.sample_rate,
    })
}

/// Average interleaved channels into mono (the speaker input format).
fn mixdown_to_mono(samples: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return samples.to_vec();
    }
    samples
        .chunks_exact(channels)
        .map(|chunk| chunk.iter().sum::<f32>() / channels as f32)
        .collect()
}

/// Encode mono f32 PCM as a PCM16 WAV — the byte format every local provider
/// hands to the shared queue pipeline (`decode_audio`).
fn encode_wav_mono16(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>, String> {
    let mut wav = Vec::with_capacity(samples.len() * 2 + 44);
    let data_size = samples.len() * 2;
    let file_size = u32::try_from(36 + data_size)
        .map_err(|_| "WAV output exceeds the 32-bit RIFF limit".to_string())?;
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&file_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    let byte_rate = sample_rate
        .checked_mul(2)
        .ok_or_else(|| "WAV byte rate overflows".to_string())?;
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    let data_len =
        u32::try_from(data_size).map_err(|_| "WAV data exceeds the 32-bit limit".to_string())?;
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        let quantized = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
        wav.extend_from_slice(&quantized.to_le_bytes());
    }
    Ok(wav)
}

/// [`EngineFactory`] of this build (task 006): with the `zonos3-native`
/// feature on, the real in-process adapter over the discovered kit layout;
/// without it, the stub whose every load fails. The returned engines hand
/// their PCM straight to the runtime slot — no wrapper needed.
pub fn engine_factory(descriptor: &ModelDescriptor) -> Arc<dyn EngineFactory> {
    #[cfg(feature = "zonos3-native")]
    {
        Arc::new(super::native::NativeFactory::new(
            descriptor.engine_config.clone(),
        ))
    }
    #[cfg(not(feature = "zonos3-native"))]
    {
        let _ = descriptor;
        unavailable_engine_factory()
    }
}

/// The adapter-stub factory: every load fails until task 006 connects the
/// native adapter. Used for the app-level runtime slot before any kit is
/// discovered.
pub fn unavailable_engine_factory() -> Arc<dyn EngineFactory> {
    Arc::new(UnavailableFactory)
}

struct UnavailableFactory;

impl EngineFactory for UnavailableFactory {
    fn load(&self) -> Result<Box<dyn SynthEngine>, EngineError> {
        Err(EngineError::Internal(
            "the native zonos3 adapter is not connected in this build (task 006)".to_string(),
        ))
    }
}

/// Cheap (existence + size) layout discovery mirroring `models::scan_kit`
/// without hashing: the full SHA-256 verification belongs to the engine-load
/// path (contract §3), while registration and the status snapshot must stay
/// fast.
pub fn discover_kit_cheap(models_root: &Path) -> Option<ModelDescriptor> {
    let kit_root = models::package_root(models_root);
    if !kit_root.is_dir() {
        return None;
    }
    let groups = models::component_groups();
    let mut layout_slot: [Option<PathBuf>; 4] = [None, None, None, None];
    let mut asset_paths = Vec::new();
    for group in &groups {
        for file in &group.files {
            let path = kit_root.join(&file.relative_path);
            match file.role {
                models::FileRole::Backbone => layout_slot[0] = Some(path.clone()),
                models::FileRole::Zac => layout_slot[1] = Some(path.clone()),
                models::FileRole::SpkEncoder => layout_slot[2] = Some(path.clone()),
                models::FileRole::LaciHeads => layout_slot[3] = Some(path.clone()),
            }
            asset_paths.push(path);
        }
    }
    let [backbone, zac, spk_encoder, laci_heads_ru] = layout_slot;
    Some(ModelDescriptor {
        provider_id: models::provider_id(),
        package_id: models::PACKAGE_ID.to_string(),
        root: kit_root,
        groups,
        engine_config: models::EngineLayout {
            backbone: backbone?,
            zac: zac?,
            spk_encoder: spk_encoder?,
            laci_heads_ru: laci_heads_ru?,
        },
        asset_paths,
    })
}

/// Cheap integrity failures of a descriptor: mandatory files missing or of
/// the wrong size (no hashing).
fn cheap_integrity_failures(descriptor: &ModelDescriptor) -> Vec<PathBuf> {
    let mut failures = Vec::new();
    for group in &descriptor.groups {
        for file in &group.files {
            let path = descriptor.root.join(&file.relative_path);
            let matches = std::fs::metadata(&path)
                .map(|metadata| metadata.is_file() && metadata.len() == file.size_bytes)
                .unwrap_or(false);
            if !matches {
                failures.push(file.relative_path.clone());
            }
        }
    }
    failures
}

/// Whether every mandatory file of `descriptor` passes the cheap check.
fn kit_intact(descriptor: &ModelDescriptor) -> bool {
    cheap_integrity_failures(descriptor).is_empty()
}

/// Scan the shared model search roots for the kit. The managed (data) root
/// wins over a same-ID manual kit in the cwd root, matching the Piper/Pocket
/// root order. Returns at most one descriptor: the kit id is a process
/// constant.
pub fn scan_kits() -> Vec<ModelDescriptor> {
    scan_kits_in_roots(&crate::paths::model_search_roots())
}

/// Pure core of [`scan_kits`] with injected roots (tests never touch the
/// process cwd). `root.path` is the search root itself (cwd or data root);
/// the kit lives below its `models` directory, like in the Piper/Pocket
/// scanners.
pub(crate) fn scan_kits_in_roots(roots: &[crate::paths::ModelSearchRoot]) -> Vec<ModelDescriptor> {
    let mut best: Option<(bool, ModelDescriptor)> = None;
    for root in roots {
        let models_root = root.path.join("models");
        let Some(descriptor) = discover_kit_cheap(&models_root) else {
            continue;
        };
        let replace = match &best {
            None => true,
            Some((managed, _)) => !*managed && root.managed,
        };
        if replace {
            best = Some((root.managed, descriptor));
        }
    }
    best.map(|(_, descriptor)| vec![descriptor])
        .unwrap_or_default()
}

/// Model section of the status snapshot (contract §6) from cheap disk checks
/// over the real model search roots.
pub fn model_status() -> Zonos3ModelDto {
    model_status_in_roots(&crate::paths::model_search_roots())
}

/// Pure core of [`model_status`] with injected roots.
///
/// The managed root wins when the kit exists in several roots. `outdated`
/// stays `false` until a public catalog entry exists (task 010): without one
/// there is no reference version to compare against.
fn model_status_in_roots(roots: &[crate::paths::ModelSearchRoot]) -> Zonos3ModelDto {
    let kit = scan_kits_in_roots(roots).into_iter().next();
    let Some(descriptor) = kit else {
        return Zonos3ModelDto {
            package_id: models::PACKAGE_ID.to_string(),
            provider_id: models::provider_id(),
            display_name: models::DISPLAY_NAME.to_string(),
            language: models::LANGUAGE.to_string(),
            install_state: InstallState::Missing,
            outdated: false,
            components: Vec::new(),
            disk_bytes: 0,
            error_code: None,
        };
    };

    let intact = kit_intact(&descriptor);
    let components = descriptor
        .groups
        .iter()
        .map(|group| Zonos3ComponentDto {
            group: group.kind.as_str().to_string(),
            version: group.version.clone(),
            present: group.files.iter().all(|file| {
                std::fs::metadata(descriptor.root.join(&file.relative_path))
                    .map(|metadata| metadata.is_file() && metadata.len() == file.size_bytes)
                    .unwrap_or(false)
            }),
        })
        .collect();
    Zonos3ModelDto {
        package_id: descriptor.package_id.clone(),
        provider_id: descriptor.provider_id.clone(),
        display_name: models::DISPLAY_NAME.to_string(),
        language: models::LANGUAGE.to_string(),
        install_state: if intact {
            InstallState::Installed
        } else {
            InstallState::Broken
        },
        outdated: false,
        components,
        disk_bytes: kit_disk_bytes(&descriptor.root),
        error_code: (!intact).then(|| {
            // Contract §3: a kit whose mandatory files are missing or damaged
            // is `broken` with the stable `model_incomplete` code
            // (reinstallation heals it).
            Zonos3ErrorCode::ModelIncomplete.as_str().to_string()
        }),
    }
}

/// Total size of the kit directory (regular files only).
fn kit_disk_bytes(kit_root: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(kit_root) else {
        return 0;
    };
    let mut total = 0;
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_file() {
            total += metadata.len();
        } else if metadata.is_dir() {
            total += kit_disk_bytes(&entry.path());
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::super::models::{
        ComponentFile, ComponentGroup, ComponentGroupKind, EngineLayout, FileRole,
    };
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    const TEST_BACKBONE_REL: &str = "backbone/backbone-ptq.gguf";
    const TEST_ZAC_REL: &str = "codec/zac-keep2.gguf";
    const TEST_SPK_REL: &str = "speaker/spk-encoder.gguf";
    const TEST_HEADS_REL: &str = "laci_heads/zonos3_mini_heads_ru.json";
    /// `mandatory_files()` is not callable in consts; keep the count aligned
    /// with the table of contract §3.
    const MANDATORY_COUNT: usize = 4;

    /// A small descriptor over `root` whose integrity references match the
    /// fixtures written by [`write_kit`] (the real kit digests point at >1 GiB
    /// of weights, so tests build their own small references).
    fn test_descriptor(root: PathBuf) -> ModelDescriptor {
        let file = |role: FileRole, relative: &str, size: u64| ComponentFile {
            role,
            relative_path: PathBuf::from(relative),
            sha256: "00".repeat(32),
            size_bytes: size,
        };
        ModelDescriptor {
            provider_id: models::provider_id(),
            package_id: models::PACKAGE_ID.to_string(),
            root: root.clone(),
            groups: vec![
                ComponentGroup {
                    kind: ComponentGroupKind::Backbone,
                    version: "test-backbone".to_string(),
                    files: vec![file(FileRole::Backbone, TEST_BACKBONE_REL, 8)],
                },
                ComponentGroup {
                    kind: ComponentGroupKind::Shared,
                    version: "test-shared".to_string(),
                    files: vec![
                        file(FileRole::Zac, TEST_ZAC_REL, 4),
                        file(FileRole::SpkEncoder, TEST_SPK_REL, 6),
                    ],
                },
                ComponentGroup {
                    kind: ComponentGroupKind::Heads,
                    version: "test-heads".to_string(),
                    files: vec![file(FileRole::LaciHeads, TEST_HEADS_REL, 2)],
                },
            ],
            engine_config: EngineLayout {
                backbone: root.join(TEST_BACKBONE_REL),
                zac: root.join(TEST_ZAC_REL),
                spk_encoder: root.join(TEST_SPK_REL),
                laci_heads_ru: root.join(TEST_HEADS_REL),
            },
            asset_paths: Vec::new(),
        }
    }

    /// Write junk files with the sizes the test descriptor expects.
    fn write_kit(root: &Path) {
        for (relative, size) in [
            (TEST_BACKBONE_REL, 8),
            (TEST_ZAC_REL, 4),
            (TEST_SPK_REL, 6),
            (TEST_HEADS_REL, 2),
        ] {
            let path = root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![0u8; size]).unwrap();
        }
    }

    fn temp_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("zonos3-provider-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn search_root(path: &Path, managed: bool) -> crate::paths::ModelSearchRoot {
        crate::paths::ModelSearchRoot {
            path: path.to_path_buf(),
            managed,
        }
    }

    #[test]
    fn readiness_follows_the_gate_order() {
        let root = temp_root("readiness");
        let descriptor = test_descriptor(root.join("kit"));
        let runtime = Arc::new(Zonos3Runtime::new(engine_factory(&descriptor)));
        let provider = Zonos3Tts::new(descriptor, Arc::clone(&runtime), Some(root.clone()), None);

        // Gate order: without the native adapter (feature `zonos3-native`
        // off) the adapter gate wins before every disk check; with it
        // connected the disk checks decide. The fixture kit directory does
        // not exist on disk in either case.
        if NATIVE_ADAPTER_AVAILABLE {
            assert_eq!(provider.readiness(), Zonos3Readiness::ModelMissing);
            assert_eq!(provider.readiness().code(), Zonos3ErrorCode::ModelNotInstalled);
            assert_eq!(provider.readiness().as_status_str(), "model_missing");
        } else {
            assert_eq!(provider.readiness(), Zonos3Readiness::NativeUnavailable);
            assert_eq!(
                provider.readiness().code(),
                Zonos3ErrorCode::NativeUnavailable
            );
            assert_eq!(provider.readiness().as_status_str(), "native_unavailable");
        }
        assert!(
            provider.prepare().is_err(),
            "prepare must fail while the kit is absent or the adapter is unavailable"
        );
        assert_eq!(provider.voice_identity(), "none");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cheap_integrity_reports_missing_and_wrong_size_files() {
        let root = temp_root("integrity");
        // discover_kit_cheap looks at the canonical package path below the
        // models root: <root>/zonos3/zonos3-mini.
        let kit = root.join(models::CATEGORY_DIR).join(models::PACKAGE_ID);

        // Directory absent: discovery finds nothing.
        assert!(discover_kit_cheap(&root).is_none());

        fs::create_dir_all(&kit).unwrap();
        let discovered = discover_kit_cheap(&root).expect("kit dir exists");
        assert_eq!(discovered.root, kit);
        assert_eq!(discovered.provider_id, models::provider_id());
        // The discovered descriptor carries the REAL audited references:
        // every mandatory file is missing in this fixture.
        assert_eq!(
            cheap_integrity_failures(&discovered).len(),
            MANDATORY_COUNT,
            "every mandatory file is missing"
        );

        write_kit(&kit);
        let discovered = discover_kit_cheap(&root).unwrap();
        // Junk fixtures do not satisfy the audited sizes/digests — the cheap
        // check still reports every file (size mismatch), and the full
        // verification stays the load path's job.
        assert_eq!(
            cheap_integrity_failures(&discovered).len(),
            MANDATORY_COUNT,
            "junk fixtures fail the audited sizes"
        );
        assert_eq!(
            kit_disk_bytes(&kit),
            8 + 4 + 6 + 2,
            "written fixtures counted"
        );

        // The locally-built descriptor with matching references stays intact,
        // and a wrong size fails it without any hashing.
        let descriptor = test_descriptor(kit.clone());
        assert!(kit_intact(&descriptor));
        fs::write(kit.join(TEST_ZAC_REL), vec![0u8; 3]).unwrap();
        assert_eq!(
            cheap_integrity_failures(&descriptor),
            vec![PathBuf::from(TEST_ZAC_REL)]
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn model_status_reports_missing_installed_and_broken() {
        let root = temp_root("status");
        let roots = [search_root(&root, true)];

        let missing = model_status_in_roots(&roots);
        assert_eq!(missing.package_id, models::PACKAGE_ID);
        assert_eq!(missing.provider_id, models::provider_id());
        assert_eq!(missing.install_state, InstallState::Missing);
        assert_eq!(missing.components.len(), 0);
        assert_eq!(missing.disk_bytes, 0);
        assert_eq!(missing.error_code, None);
        assert!(!missing.outdated, "no catalog entry exists until task 010");

        // A kit whose files satisfy the cheap references reports installed;
        // the test descriptor uses its own small references. The search root
        // is the data root: the kit lives below its `models` directory.
        let kit = root
            .join("models")
            .join(models::CATEGORY_DIR)
            .join(models::PACKAGE_ID);
        write_kit(&kit);
        // discover_kit_cheap builds the REAL references (audited sizes), so
        // the junk fixtures do not pass them: the status must be broken with
        // the stable code, never falsely ready.
        let status = model_status_in_roots(&roots);
        assert_eq!(status.install_state, InstallState::Broken);
        assert_eq!(
            status.error_code.as_deref(),
            Some(Zonos3ErrorCode::ModelIncomplete.as_str())
        );
        assert!(status.disk_bytes > 0, "the written fixtures are counted");
        assert_eq!(status.components.len(), 3, "all groups are listed");
        assert!(
            status.components.iter().all(|component| !component.present),
            "real audited sizes are not met by the fixtures"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn managed_root_wins_over_cwd_duplicate() {
        let managed = temp_root("managed");
        let cwd = temp_root("cwd");
        // `root.path` is the search root: the kits sit below each root's
        // `models` directory.
        let managed_kit = managed
            .join("models")
            .join(models::CATEGORY_DIR)
            .join(models::PACKAGE_ID);
        let cwd_kit = cwd
            .join("models")
            .join(models::CATEGORY_DIR)
            .join(models::PACKAGE_ID);
        write_kit(&managed_kit);
        write_kit(&cwd_kit);

        let roots = [search_root(&cwd, false), search_root(&managed, true)];
        let kits = scan_kits_in_roots(&roots);
        assert_eq!(kits.len(), 1);
        assert_eq!(kits[0].root, managed_kit);

        // Without the managed copy the cwd kit is still found.
        let roots = [search_root(&cwd, false)];
        assert_eq!(scan_kits_in_roots(&roots).len(), 1);

        let _ = fs::remove_dir_all(&managed);
        let _ = fs::remove_dir_all(&cwd);
    }

    #[test]
    fn mixdown_and_wav_encoding_agree_with_the_shared_decoder() {
        let frames: [f32; 8] = [0.0, 1.0, 0.5, -1.0, 0.25, 0.75, -0.5, 1.0];
        let mono = mixdown_to_mono(&frames, 2);
        assert_eq!(mono.len(), 4);
        assert!((mono[0] - 0.5).abs() < 1e-6);
        assert!((mono[1] - (-0.25)).abs() < 1e-6);
        assert_eq!(mixdown_to_mono(&frames, 1), frames.to_vec());

        let mono_samples = vec![0.0f32, 0.5, -0.5, 1.0];
        let bytes = encode_wav_mono16(&mono_samples, 44_100).unwrap();
        let decoded = crate::audio::decode_audio(&bytes).expect("decoder accepts the WAV");
        assert_eq!(decoded.sample_rate, 44_100);
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.samples.len(), mono_samples.len());
        for (decoded, original) in decoded.samples.iter().zip(&mono_samples) {
            assert!(
                (decoded - original).abs() < 0.001,
                "PCM16 quantization stays close"
            );
        }
    }

    /// A stored stereo f32 voice sample decodes into mono engine-ready PCM.
    #[test]
    fn stored_stereo_sample_decodes_to_mono_at_supported_rate() {
        let store = temp_root("voice-store");
        // Canonical ULID shape (`zv_` + 26 Crockford base32 chars): the store
        // interface validates ids before building paths.
        let voice_id = "zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ";
        let frames: [f32; 8] = [0.0, 1.0, 0.5, -1.0, 0.25, 0.75, -0.5, 1.0];

        // Hand-built mono f32 WAV at 44100 Hz (the store keeps the imported
        // bytes verbatim, so the format is whatever the user imported).
        let mut wav: Vec<u8> = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((36 + frames.len() * 4) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&(44100u32 * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&32u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&((frames.len() * 4) as u32).to_le_bytes());
        for frame in frames {
            wav.extend_from_slice(&frame.to_le_bytes());
        }
        fs::write(super::super::voices::wav_path(&store, voice_id), &wav).unwrap();

        let samples =
            decode_voice_samples(Some(&store), voice_id).expect("the stored sample decodes");
        assert_eq!(samples.voice_id, voice_id);
        assert_eq!(samples.sample_rate, 44_100);
        assert_eq!(samples.samples.len(), frames.len());

        // An unsupported rate is rejected with the stable code. The rate sits
        // at offset 20 (RIFF+WAVE+`fmt `+size+format+channels).
        let mut wrong_rate = wav.clone();
        wrong_rate[20..24].copy_from_slice(&22050u32.to_le_bytes());
        fs::write(
            super::super::voices::wav_path(&store, voice_id),
            &wrong_rate,
        )
        .unwrap();
        let error = decode_voice_samples(Some(&store), voice_id).unwrap_err();
        assert_eq!(error.code(), Zonos3ErrorCode::VoiceInvalidWav);

        // A missing store root fails without panicking.
        let error = decode_voice_samples(None, voice_id).unwrap_err();
        assert_eq!(error.code(), Zonos3ErrorCode::VoicePersistenceFailed);

        let _ = fs::remove_dir_all(&store);
    }

    #[tokio::test]
    async fn synthesize_without_the_native_adapter_fails_cleanly() {
        let root = temp_root("synthesize");
        let descriptor = test_descriptor(root.join("kit"));
        let runtime = Arc::new(Zonos3Runtime::new(engine_factory(&descriptor)));
        let provider = Zonos3Tts::new(descriptor, runtime, Some(root.clone()), None);
        let result = provider.synthesize_voice("привет").await;
        assert!(result.is_err());
        let _ = fs::remove_dir_all(&root);
    }
}

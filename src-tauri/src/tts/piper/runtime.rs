use std::collections::BTreeMap;
use std::collections::HashMap;
use std::env;
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use ort::session::Session;
use ort::value::Tensor;
use serde::Deserialize;

use crate::audio::effects::encode_wav;
use crate::tts::engine::TtsEngine;
use crate::tts::piper::scanner::PiperModelDescriptor;
use crate::tts::piper::sentences;

const BOS: char = '^';
const EOS: char = '$';
const PAD: char = '_';

/// Single filterable target for every Piper runtime diagnostic event
/// (ROADMAP-146 task 005): one synthesis filters out with
/// `tts_piper_diag=trace` (or a matching `module_levels` entry), and the
/// `stage` field names the pipeline step. Events carry counts, lengths,
/// frames and identities only — never phonemes, user text, API keys, headers
/// or full settings dumps.
pub const PIPER_DIAG_TARGET: &str = "tts_piper_diag";

/// Stable marker of the diagnostic instrumentation itself, logged at every
/// synthesis start so a captured log proves which binary produced it. Bump
/// when the piper_diag field set changes.
///
/// v2: TASK-147 added the `pre_split_fragments` count to the `phonemized`
/// event (runtime pre-split before native phonemization).
pub const PIPER_DIAG_VERSION: &str = "piper_diag-v2";

static ESPEAKNG_DATA_INIT: OnceLock<()> = OnceLock::new();

#[derive(Debug, thiserror::Error)]
pub enum PiperRuntimeError {
    #[error("Failed to load model: {0}")]
    Load(String),
    #[error("Inference error: {0}")]
    Inference(String),
    #[error("Model not loaded")]
    NotLoaded,
    #[error("Piper is not ready: eSpeak NG phonemization unavailable ({0:?})")]
    NotReady(PiperReadiness),
    #[error("Piper model voice is unavailable: {0}")]
    VoiceUnavailable(String),
}

/// Readiness of eSpeak NG phonemization for Piper, fixed once per app run.
///
/// The espeak-rs dependency initializes eSpeak exactly once into its own
/// internal `OnceLock`, so a failed initialization cannot be retried without
/// restarting the application. The verdict is therefore cached process-wide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiperReadiness {
    /// The real phonemization probe succeeded.
    Ready,
    /// A local `espeak-ng-data` folder is visible to the library lookup, but
    /// the real phonemization probe failed: the folder is empty, incomplete
    /// or damaged.
    DataDamaged,
    /// No local `espeak-ng-data` folder is visible and the system fallback
    /// (registry / `ESPEAK_DATA_PATH`) failed to initialize as well.
    DataNotFound,
}

impl PiperReadiness {
    pub fn is_ready(self) -> bool {
        matches!(self, PiperReadiness::Ready)
    }

    /// Locale key naming the specific known cause; `None` when ready.
    pub fn message_key(self) -> Option<&'static str> {
        match self {
            PiperReadiness::Ready => None,
            PiperReadiness::DataDamaged => Some("tts.piper.espeak_data_damaged"),
            PiperReadiness::DataNotFound => Some("tts.piper.espeak_data_not_found"),
        }
    }

    /// Model-independent process readiness; never use a model voice here.
    pub fn assess_cached() -> PiperReadiness {
        *ESPEAK_READINESS.get_or_init(Self::assess)
    }

    fn assess() -> PiperReadiness {
        let local_data_found = local_espeak_data_visible();
        let probe = espeak_rs::text_to_phonemes(ESPEAK_PROBE_TEXT, ESPEAK_PROBE_VOICE, None);
        classify_readiness(
            local_data_found,
            probe.and_then(|phonemes| {
                if phonemes.iter().all(|text| text.trim().is_empty()) {
                    Err(espeak_rs::ESpeakError(
                        "Empty phonemization probe result".into(),
                    ))
                } else {
                    Ok(())
                }
            }),
        )
    }
}

static ESPEAK_READINESS: OnceLock<PiperReadiness> = OnceLock::new();

fn validate_model_voice(
    readiness: PiperReadiness,
    voice: &str,
    probe: impl FnOnce(&str) -> espeak_rs::ESpeakResult<Vec<String>>,
) -> Result<(), PiperRuntimeError> {
    if !readiness.is_ready() {
        return Err(PiperRuntimeError::NotReady(readiness));
    }
    let phonemes = probe(voice).map_err(|error| {
        tracing::warn!(voice, error = %error, "Piper model voice check failed");
        PiperRuntimeError::VoiceUnavailable(voice.to_string())
    })?;
    if phonemes.iter().all(|text| text.trim().is_empty()) {
        return Err(PiperRuntimeError::VoiceUnavailable(voice.to_string()));
    }
    Ok(())
}

pub fn phonemization_error_key(error: &PiperRuntimeError) -> Option<&'static str> {
    match error {
        PiperRuntimeError::NotReady(_) => Some("tts.piper.espeak_not_ready"),
        PiperRuntimeError::VoiceUnavailable(_) => Some("tts.piper.voice_unavailable"),
        _ => None,
    }
}

const ESPEAK_PROBE_TEXT: &str = "eSpeak readiness probe";
const ESPEAK_PROBE_VOICE: &str = "en";

/// Generic locale key used when the specific cause key is missing from the
/// loaded locale pack.
pub const PIPER_NOT_READY_FALLBACK_KEY: &str = "tts.piper.espeak_not_ready";

/// Hardcoded last-resort message, matching the generic locale key.
pub const PIPER_NOT_READY_FALLBACK_TEXT: &str = "Piper не готов: данные eSpeak NG не найдены или повреждены. Восстановите папку espeak-ng-data или установку eSpeak NG и перезапустите приложение";

/// Build the localized user-facing message for a not-ready verdict. Falls
/// back from the specific cause key to the generic key and then to the
/// hardcoded default, mirroring window-title localization in setup.
pub fn not_ready_message(messages: &BTreeMap<String, String>, readiness: PiperReadiness) -> String {
    if readiness.is_ready() {
        return String::new();
    }
    messages
        .get(
            readiness
                .message_key()
                .unwrap_or(PIPER_NOT_READY_FALLBACK_KEY),
        )
        .or_else(|| messages.get(PIPER_NOT_READY_FALLBACK_KEY))
        .cloned()
        .unwrap_or_else(|| PIPER_NOT_READY_FALLBACK_TEXT.to_string())
}

/// Pure classification of the phonemization probe outcome. `local_data_found`
/// mirrors the library's own folder lookup and only refines the failure
/// reason; readiness itself is always decided by the real probe, so a working
/// system installation (registry / `ESPEAK_DATA_PATH`) stays valid.
fn classify_readiness(
    local_data_found: bool,
    probe: espeak_rs::ESpeakResult<()>,
) -> PiperReadiness {
    match probe {
        Ok(_) => PiperReadiness::Ready,
        Err(error) => {
            tracing::warn!(
                error = %error,
                local_data_found,
                "eSpeak NG phonemization probe failed; Piper runtime is not ready"
            );
            if local_data_found {
                PiperReadiness::DataDamaged
            } else {
                PiperReadiness::DataNotFound
            }
        }
    }
}

/// Mirror of the espeak-rs `locate_espeak_data` lookup: a `PIPER_ESPEAKNG_DATA_DIRECTORY`
/// value pointing at the directory that *contains* `espeak-ng-data`, then the
/// working directory, then the executable directory. Used only to refine the
/// failure reason — the probe itself resolves the path exactly like synthesis.
fn local_espeak_data_visible() -> bool {
    const ENV_KEY: &str = "PIPER_ESPEAKNG_DATA_DIRECTORY";
    const DATA_DIR_NAME: &str = "espeak-ng-data";

    if let Ok(dir) = env::var(ENV_KEY) {
        if PathBuf::from(&dir).join(DATA_DIR_NAME).is_dir() {
            return true;
        }
    }
    if let Ok(cwd) = env::current_dir() {
        if cwd.join(DATA_DIR_NAME).is_dir() {
            return true;
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            if exe_dir.join(DATA_DIR_NAME).is_dir() {
                return true;
            }
        }
    }
    false
}

/// Rewrite a Windows verbatim path (`\\?\C:\...` or `\\?\UNC\server\share\...`)
/// into the ordinary drive / UNC form the C runtime's `stat` accepts.
///
/// The Tauri resource resolver and `std::fs::canonicalize` return verbatim
/// paths on Windows, but the C `stat` used by eSpeak NG rejects the `\\?\`
/// prefix even when the underlying folder exists. Only the verbatim prefix is
/// rewritten; ordinary paths and every non-Windows path pass through unchanged
/// (no filesystem canonicalization is performed).
#[cfg(windows)]
fn normalize_for_clib(path: &Path) -> PathBuf {
    use std::path::{Component, Prefix};

    let mut components = path.components();
    let prefix = match components.next() {
        Some(Component::Prefix(prefix)) => prefix,
        _ => return path.to_path_buf(),
    };

    let mut result = match prefix.kind() {
        Prefix::VerbatimDisk(drive) => format!("{}:", drive as char),
        Prefix::VerbatimUNC(server, share) => {
            format!(
                "\\\\{}\\{}",
                server.to_string_lossy(),
                share.to_string_lossy()
            )
        }
        _ => return path.to_path_buf(),
    };

    let mut pending_separator = false;
    for component in components {
        match component {
            Component::RootDir => {
                result.push('\\');
                pending_separator = false;
            }
            Component::CurDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                if pending_separator {
                    result.push('\\');
                }
                result.push_str("..");
                pending_separator = true;
            }
            Component::Normal(part) => {
                if pending_separator {
                    result.push('\\');
                }
                result.push_str(&part.to_string_lossy());
                pending_separator = true;
            }
        }
    }

    PathBuf::from(result)
}

#[cfg(not(windows))]
fn normalize_for_clib(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// Source of a discovered application-local eSpeak NG data folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EspeakDataSource {
    Resource,
    DataRoot,
    Cwd,
    ExeDir,
}

/// True when `parent` contains a usable `espeak-ng-data` folder: a `voices`
/// subdirectory together with an `en_dict` file.
fn has_espeak_data(parent: &Path) -> bool {
    let data = parent.join("espeak-ng-data");
    data.join("voices").is_dir() && data.join("en_dict").is_file()
}

/// Pure resolution of the application-local eSpeak NG data folder.
///
/// Candidates are tried in order — resource directory, effective data root,
/// process working directory, executable directory — and the first one whose
/// `espeak-ng-data` child is usable wins. The returned value is the directory
/// that *contains* `espeak-ng-data` (the parent form `espeak-rs` expects in
/// `PIPER_ESPEAKNG_DATA_DIRECTORY`). `None` leaves the native/system fallback
/// (registry / `ESPEAK_DATA_PATH`) untouched.
fn resolve_espeak_data_parent(
    resource_dir: Option<&Path>,
    data_root: Option<&Path>,
    cwd: Option<&Path>,
    exe_dir: Option<&Path>,
) -> Option<(EspeakDataSource, PathBuf)> {
    let candidates = [
        (EspeakDataSource::Resource, resource_dir),
        (EspeakDataSource::DataRoot, data_root),
        (EspeakDataSource::Cwd, cwd),
        (EspeakDataSource::ExeDir, exe_dir),
    ];
    for (source, dir) in candidates {
        let Some(dir) = dir else { continue };
        if has_espeak_data(dir) {
            return Some((source, dir.to_path_buf()));
        }
    }
    None
}

#[derive(Deserialize, Clone)]
struct AudioConfig {
    sample_rate: u32,
}

#[derive(Deserialize, Clone)]
struct ESpeakConfig {
    voice: String,
}

#[derive(Deserialize, Clone)]
struct InferenceConfig {
    noise_scale: f32,
    length_scale: f32,
    noise_w: f32,
}

#[derive(Deserialize, Clone)]
struct ModelConfig {
    audio: AudioConfig,
    espeak: ESpeakConfig,
    inference: InferenceConfig,
    num_speakers: u32,
    #[serde(default)]
    #[allow(dead_code)]
    speaker_id_map: HashMap<String, i64>,
    phoneme_id_map: HashMap<String, Vec<i64>>,
}

/// Synthesis options for one Piper model (ROADMAP-146), applied to the live
/// engine without reloading ONNX. Defaults follow the agreed roadmap decision
/// (sentence split ON, extra pause 0 ms) and intentionally change the
/// synthesis granularity for existing profiles; `sentence_split == false`
/// restores the pre-146 path exactly: join with single spaces, one inference
/// call, pause ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PiperSynthesisSettings {
    /// Pre-split the provider text at the sentence boundaries native eSpeak
    /// misses ([`crate::tts::piper::sentences`]) and synthesize each
    /// non-empty segment separately. `false` restores the pre-146 behavior:
    /// single unsplit phonemization, join with single spaces, one inference
    /// call; `pause_ms` is ignored but the stored value is kept.
    pub sentence_split: bool,
    /// Extra silence in milliseconds between sentences, on top of the
    /// model's own inter-sentence silence. 0 adds nothing.
    pub pause_ms: u32,
}

impl Default for PiperSynthesisSettings {
    fn default() -> Self {
        Self {
            sentence_split: crate::config::DEFAULT_PIPER_SENTENCE_SPLIT,
            pause_ms: crate::config::DEFAULT_PIPER_PAUSE_MS,
        }
    }
}

impl PiperSynthesisSettings {
    pub fn from_model_settings(settings: crate::config::PiperModelSettings) -> Self {
        Self {
            sentence_split: settings.sentence_split,
            pause_ms: settings.pause_ms.clamp(
                crate::config::PIPER_PAUSE_MS_MIN,
                crate::config::PIPER_PAUSE_MS_MAX,
            ),
        }
    }
}

/// Frames of extra inter-sentence silence for one synthesis run: rounded
/// sample count of `pause_ms` at `sample_rate`.
fn piper_pause_frames(sample_rate: u32, pause_ms: u32) -> usize {
    (f64::from(sample_rate) * f64::from(pause_ms) / 1000.0).round() as usize
}

/// Synthesize phonemized eSpeak segments into PCM samples.
///
/// Legacy path (`sentence_split == false`): join segments with single spaces
/// and run exactly one inference call. Sentence path: trim and drop empty
/// segments, run one inference per remaining segment, and insert
/// `piper_pause_frames` zeros only between synthesized segments — never
/// leading or trailing. The fixed final post-roll is appended once, in both
/// modes. `infer` is the injectable ONNX call so tests can count and record
/// invocations without a real model.
///
/// Task 005 diagnostics: per-inference and per-gap details are emitted at
/// `trace`, the per-assembly summary at `debug`, all under
/// [`PIPER_DIAG_TARGET`]. Events inherit the caller's request span (the
/// blocking path enters it around this call), so a whole synthesis filters as
/// one correlated trace. Counts only — never segment text or phonemes.
fn synthesize_phoneme_segments(
    segments: &[String],
    sample_rate: u32,
    settings: &PiperSynthesisSettings,
    mut infer: impl FnMut(&str) -> Result<Vec<f32>, PiperRuntimeError>,
) -> Result<Vec<f32>, PiperRuntimeError> {
    let mut samples;
    let mut inference_calls = 0usize;
    let mut gap_count = 0usize;
    let mut inserted_gap_frames = 0usize;
    if settings.sentence_split {
        let pause_frames = piper_pause_frames(sample_rate, settings.pause_ms);
        samples = Vec::new();
        let mut synthesized_any = false;
        for segment in segments {
            let segment = segment.trim();
            if segment.is_empty() {
                continue;
            }
            if synthesized_any {
                let gap_start = samples.len();
                samples.extend(std::iter::repeat_n(0.0f32, pause_frames));
                gap_count += 1;
                inserted_gap_frames += pause_frames;
                tracing::trace!(
                    target: PIPER_DIAG_TARGET,
                    stage = "gap_insert",
                    start_frame = gap_start,
                    frames = pause_frames
                );
            }
            synthesized_any = true;
            let segment_samples = infer(segment)?;
            inference_calls += 1;
            tracing::trace!(
                target: PIPER_DIAG_TARGET,
                stage = "inference",
                index = inference_calls,
                frames = segment_samples.len()
            );
            samples.extend(segment_samples);
        }
    } else {
        let joined = segments.join(" ");
        let joined_samples = infer(&joined)?;
        inference_calls = 1;
        tracing::trace!(
            target: PIPER_DIAG_TARGET,
            stage = "inference",
            index = 1,
            frames = joined_samples.len(),
            legacy = true
        );
        samples = joined_samples;
    }

    const POST_ROLL_MS: u32 = 250;
    let post_roll_frames = (sample_rate as usize * POST_ROLL_MS as usize) / 1000;
    samples.extend(std::iter::repeat_n(0.0f32, post_roll_frames));
    tracing::debug!(
        target: PIPER_DIAG_TARGET,
        stage = "assembly_summary",
        sentence_split = settings.sentence_split,
        pause_ms = settings.pause_ms,
        inference_calls,
        gap_count,
        inserted_gap_frames,
        post_roll_frames,
        final_frames = samples.len(),
        sample_rate,
        "piper_diag pcm assembly summary"
    );
    Ok(samples)
}

/// Phonemize provider text exactly the way synthesis does (TASK-147).
///
/// Sentence mode pre-splits the text with [`sentences::split_provider_text`]
/// and phonemizes every fragment through the wrapper, concatenating the
/// segments in order; legacy mode keeps the single unsplit call. Returns the
/// segments plus the number of pre-split fragments (0 in legacy mode) for the
/// `tts_piper_diag` counts.
fn phonemize_provider_text(
    text: &str,
    voice: &str,
    sentence_split: bool,
) -> Result<(Vec<String>, usize), String> {
    if sentence_split {
        let fragments = sentences::split_provider_text(text);
        let mut collected = Vec::new();
        for fragment in &fragments {
            let mut part = espeak_rs::text_to_phonemes(fragment, voice, None)
                .map_err(|e| format!("Phonemization failed: {}", e))?;
            collected.append(&mut part);
        }
        Ok((collected, fragments.len()))
    } else {
        let segments = espeak_rs::text_to_phonemes(text, voice, None)
            .map_err(|e| format!("Phonemization failed: {}", e))?;
        Ok((segments, 0))
    }
}

struct ModelState {
    session: Session,
    config: ModelConfig,
}

#[derive(Clone)]
pub struct LocalModelTts {
    model_path: std::path::PathBuf,
    config_path: std::path::PathBuf,
    model: Arc<Mutex<Option<ModelState>>>,
    provider_id: String,
    display_name: String,
    /// Live synthesis settings; one snapshot is taken per synthesis run.
    synthesis_settings: Arc<Mutex<PiperSynthesisSettings>>,
}

impl std::fmt::Debug for LocalModelTts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalModelTts")
            .field("model_path", &self.model_path)
            .field("config_path", &self.config_path)
            .field("model", &"<lazy>")
            .field("provider_id", &self.provider_id)
            .field("display_name", &self.display_name)
            .field("synthesis_settings", &"<live>")
            .finish()
    }
}

impl LocalModelTts {
    pub fn init_espeak_data(resource_dir: Option<PathBuf>) {
        ESPEAKNG_DATA_INIT.get_or_init(|| {
            let data_root = crate::paths::data_root().ok();
            let cwd = env::current_dir().ok();
            let exe_dir = env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf));

            let selected = resolve_espeak_data_parent(
                resource_dir.as_deref(),
                data_root.as_deref(),
                cwd.as_deref(),
                exe_dir.as_deref(),
            );

            match selected {
                Some((source, parent)) => {
                    // espeak-rs expects the variable to point at the directory
                    // CONTAINING espeak-ng-data (parent form), not the data dir
                    // itself; it re-validates `<value>/espeak-ng-data` before use.
                    let parent = normalize_for_clib(&parent);
                    env::set_var("PIPER_ESPEAKNG_DATA_DIRECTORY", &parent);
                    tracing::info!(
                        source = ?source,
                        dir = %parent.display(),
                        "espeak-ng data directory set"
                    );
                }
                None => {
                    tracing::warn!(
                        "espeak-ng data directory not found; Piper phonemization may fail"
                    );
                }
            }
        });
    }

    pub fn prepare(&self) -> Result<(), String> {
        self.ensure_loaded().map_err(|e| e.to_string())
    }

    /// Cached shared data readiness, independent of the model voice.
    pub fn espeak_readiness(&self) -> PiperReadiness {
        PiperReadiness::assess_cached()
    }

    /// Validate shared readiness and the model voice before any ONNX load.
    pub fn check_phonemization(&self) -> Result<(), PiperRuntimeError> {
        let readiness = self.espeak_readiness();
        if !readiness.is_ready() {
            return Err(PiperRuntimeError::NotReady(readiness));
        }
        let content = std::fs::read_to_string(&self.config_path)
            .map_err(|error| PiperRuntimeError::Load(error.to_string()))?;
        let config: ModelConfig = serde_json::from_str(&content)
            .map_err(|error| PiperRuntimeError::Load(error.to_string()))?;
        validate_model_voice(readiness, &config.espeak.voice, |voice| {
            espeak_rs::text_to_phonemes(ESPEAK_PROBE_TEXT, voice, None)
        })
    }

    pub fn is_loaded(&self) -> bool {
        self.model.lock().unwrap().is_some()
    }

    #[cfg(test)]
    pub fn new(model_path: impl AsRef<Path>, config_path: impl AsRef<Path>) -> Self {
        Self {
            model_path: model_path.as_ref().to_path_buf(),
            config_path: config_path.as_ref().to_path_buf(),
            model: Arc::new(Mutex::new(None)),
            provider_id: String::new(),
            display_name: String::new(),
            synthesis_settings: Arc::new(Mutex::new(PiperSynthesisSettings::default())),
        }
    }

    pub fn from_descriptor(descriptor: &PiperModelDescriptor) -> Self {
        Self {
            model_path: descriptor.onnx_path.clone(),
            config_path: descriptor.json_path.clone(),
            model: Arc::new(Mutex::new(None)),
            provider_id: descriptor.id.clone(),
            display_name: descriptor.display_name.clone(),
            synthesis_settings: Arc::new(Mutex::new(PiperSynthesisSettings::default())),
        }
    }

    /// Replace the live synthesis settings (ROADMAP-146). The next synthesis
    /// run takes a fresh snapshot, so a change never alters a run already in
    /// progress and requires no ONNX reload or app restart.
    pub fn set_synthesis_settings(&self, settings: PiperSynthesisSettings) {
        *self.synthesis_settings.lock().unwrap() = settings;
    }

    /// Current live synthesis settings. Callers that must keep lookup and
    /// synthesis consistent (the snapshot builder) should prefer
    /// [`LocalModelTts::clone_with_fixed_synthesis_settings`] so the value is
    /// frozen once instead of being re-read under concurrent mutation.
    pub fn synthesis_settings(&self) -> PiperSynthesisSettings {
        *self.synthesis_settings.lock().unwrap()
    }

    /// Derive an engine view whose synthesis settings are frozen at the given
    /// value: the returned instance shares the ONNX session and model paths
    /// with `self`, but carries its own settings cell that nobody mutates, so
    /// a settings change on the live engine (or the registry entry) never
    /// affects jobs already holding this view — one consistent snapshot for
    /// cache lookup and real inference (ROADMAP-146 follow-up).
    pub fn clone_with_fixed_synthesis_settings(&self, settings: PiperSynthesisSettings) -> Self {
        Self {
            model_path: self.model_path.clone(),
            config_path: self.config_path.clone(),
            model: Arc::clone(&self.model),
            provider_id: self.provider_id.clone(),
            display_name: self.display_name.clone(),
            synthesis_settings: Arc::new(Mutex::new(settings)),
        }
    }

    fn ensure_loaded(&self) -> Result<(), PiperRuntimeError> {
        let mut guard = self.model.lock().unwrap();
        if guard.is_some() {
            return Ok(());
        }

        Self::init_espeak_data(None);

        let config_content = std::fs::read_to_string(&self.config_path).map_err(|e| {
            PiperRuntimeError::Load(format!(
                "Failed to read config {}: {}",
                self.config_path.display(),
                e
            ))
        })?;

        let config: ModelConfig = serde_json::from_str(&config_content).map_err(|e| {
            PiperRuntimeError::Load(format!(
                "Failed to parse config {}: {}",
                self.config_path.display(),
                e
            ))
        })?;

        // ROADMAP-119: never create the ONNX session when phonemization
        // cannot work; the probe verdict is cached for the whole app run.
        validate_model_voice(
            PiperReadiness::assess_cached(),
            &config.espeak.voice,
            |voice| espeak_rs::text_to_phonemes(ESPEAK_PROBE_TEXT, voice, None),
        )?;

        let session = Session::builder()
            .map_err(|e| {
                PiperRuntimeError::Load(format!("Failed to create session builder: {}", e))
            })?
            .commit_from_file(&self.model_path)
            .map_err(|e| {
                PiperRuntimeError::Load(format!(
                    "Failed to load model {}: {}",
                    self.model_path.display(),
                    e
                ))
            })?;

        *guard = Some(ModelState { session, config });
        Ok(())
    }

    fn phonemes_to_ids(config: &ModelConfig, phonemes: &str) -> Vec<i64> {
        let map = &config.phoneme_id_map;
        let pad_ids = map
            .get(&PAD.to_string())
            .map(|v| v.as_slice())
            .unwrap_or(&[0]);
        let bos_ids = map
            .get(&BOS.to_string())
            .map(|v| v.as_slice())
            .unwrap_or(&[0]);
        let eos_ids = map
            .get(&EOS.to_string())
            .map(|v| v.as_slice())
            .unwrap_or(&[0]);

        let mut ids = Vec::new();
        ids.extend_from_slice(bos_ids);
        ids.extend_from_slice(pad_ids);

        let char_indices: Vec<(usize, char)> = phonemes.char_indices().collect();
        let mut pos = 0;
        while pos < char_indices.len() {
            let byte_pos = char_indices[pos].0;
            let remaining = &phonemes[byte_pos..];

            let mut best_key: Option<&str> = None;
            let mut best_len = 0;
            for key in map.keys() {
                if remaining.starts_with(key.as_str()) && key.len() > best_len {
                    best_key = Some(key.as_str());
                    best_len = key.len();
                }
            }

            if let Some(key) = best_key {
                if let Some(token_ids) = map.get(key) {
                    ids.extend_from_slice(token_ids);
                    ids.extend_from_slice(pad_ids);
                }
                pos += key.chars().count();
            } else {
                pos += 1;
            }
        }

        ids.extend_from_slice(eos_ids);
        ids
    }

    fn run_inference(
        session: &mut Session,
        config: &ModelConfig,
        phonemes: &str,
        noise_scale: f32,
        length_scale: f32,
        noise_w: f32,
        speaker_id: Option<i64>,
    ) -> Result<Vec<f32>, PiperRuntimeError> {
        let ids = Self::phonemes_to_ids(config, phonemes);
        let input_len = ids.len();

        let input_t =
            Tensor::<i64>::from_array(([1, input_len], ids.into_boxed_slice())).map_err(|e| {
                PiperRuntimeError::Inference(format!("Failed to create input tensor: {}", e))
            })?;

        let lengths_t = Tensor::<i64>::from_array(([1], vec![input_len as i64].into_boxed_slice()))
            .map_err(|e| {
                PiperRuntimeError::Inference(format!("Failed to create lengths tensor: {}", e))
            })?;

        let scales_t = Tensor::<f32>::from_array((
            [3],
            vec![noise_scale, length_scale, noise_w].into_boxed_slice(),
        ))
        .map_err(|e| {
            PiperRuntimeError::Inference(format!("Failed to create scales tensor: {}", e))
        })?;

        let outputs = if config.num_speakers > 1 {
            let sid = speaker_id.unwrap_or(0);
            let sid_t =
                Tensor::<i64>::from_array(([1], vec![sid].into_boxed_slice())).map_err(|e| {
                    PiperRuntimeError::Inference(format!("Failed to create sid tensor: {}", e))
                })?;
            session
                .run(ort::inputs![input_t, lengths_t, scales_t, sid_t])
                .map_err(|e| PiperRuntimeError::Inference(format!("Inference failed: {}", e)))?
        } else {
            session
                .run(ort::inputs![input_t, lengths_t, scales_t])
                .map_err(|e| PiperRuntimeError::Inference(format!("Inference failed: {}", e)))?
        };

        let (_, audio) = outputs[0].try_extract_tensor::<f32>().map_err(|e| {
            PiperRuntimeError::Inference(format!("Failed to extract output: {}", e))
        })?;

        Ok(audio.to_vec())
    }

    fn synthesize_blocking(&self, text: &str) -> Result<Vec<u8>, String> {
        self.ensure_loaded().map_err(|e| e.to_string())?;

        // One settings snapshot per synthesis run (ROADMAP-146): a settings
        // change during synthesis affects only the next run.
        let synthesis_settings = *self.synthesis_settings.lock().unwrap();

        let (voice, noise_scale, length_scale, noise_w, sample_rate) = {
            let guard = self.model.lock().unwrap();
            let state = guard
                .as_ref()
                .ok_or_else(|| PiperRuntimeError::NotLoaded.to_string())?;
            (
                state.config.espeak.voice.clone(),
                state.config.inference.noise_scale,
                state.config.inference.length_scale,
                state.config.inference.noise_w,
                state.config.audio.sample_rate,
            )
        };

        // Task 005: request-scoped runtime start. Logging the current exe once
        // per synthesis is explicitly allowed by the diagnostics task — it
        // distinguishes which build actually runs. The path is sanitized with
        // the secret_log policy (known roots become markers). Identities and
        // lengths only.
        tracing::debug!(
            target: PIPER_DIAG_TARGET,
            stage = "runtime_start",
            diag_version = PIPER_DIAG_VERSION,
            provider_id = %self.provider_id,
            voice = %voice,
            model_file = self
                .model_path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "<unknown>".to_string()),
            sample_rate,
            sentence_split = synthesis_settings.sentence_split,
            pause_ms = synthesis_settings.pause_ms,
            input_chars = text.chars().count(),
            exe = env::current_exe()
                .map(|path| crate::secret_log::safe_path_for_log(&path))
                .unwrap_or_else(|_| "<unknown>".to_string()),
            "piper_diag runtime start"
        );

        // TASK-147: sentence splitting pre-divides the provider text at the
        // boundaries native eSpeak misses (a period followed by a lowercase
        // word is treated as an abbreviation by the native clause reader, so
        // `…елки. как` arrives as one clause). Each fragment is phonemized
        // through the same wrapper call; native boundaries (`?`, `!`,
        // uppercase after a period, newlines) are unaffected, so the
        // segmentation only gains the missing ones. Legacy mode keeps the
        // single unsplit call exactly as before.
        let (segments, pre_split_fragments) =
            phonemize_provider_text(text, &voice, synthesis_settings.sentence_split)?;

        // Task 005: the actual wrapper segmentation result — counts, lengths
        // and terminal punctuation flags only, never the phonemes themselves.
        let nonempty_segments = segments.iter().filter(|s| !s.trim().is_empty()).count();
        let segment_lengths: Vec<usize> = segments.iter().map(|s| s.chars().count()).collect();
        let terminal_flags: Vec<bool> = segments
            .iter()
            .map(|s| {
                let trimmed = s.trim_end();
                trimmed.ends_with('.') || trimmed.ends_with('!') || trimmed.ends_with('?')
            })
            .collect();
        tracing::debug!(
            target: PIPER_DIAG_TARGET,
            stage = "phonemized",
            raw_segment_count = segments.len(),
            pre_split_fragments = pre_split_fragments,
            nonempty_segment_count = nonempty_segments,
            ?segment_lengths,
            ?terminal_flags,
            input_chars = text.chars().count(),
            "piper_diag phonemization done"
        );

        let samples = {
            let mut guard = self.model.lock().unwrap();
            let state = guard
                .as_mut()
                .ok_or_else(|| PiperRuntimeError::NotLoaded.to_string())?;
            synthesize_phoneme_segments(&segments, sample_rate, &synthesis_settings, |phonemes| {
                Self::run_inference(
                    &mut state.session,
                    &state.config,
                    phonemes,
                    noise_scale,
                    length_scale,
                    noise_w,
                    None,
                )
            })
            .map_err(|e| e.to_string())?
        };

        let wav = encode_wav(&samples, sample_rate, 1)
            .map_err(|e| format!("Failed to encode WAV: {}", e))?;
        tracing::debug!(
            target: PIPER_DIAG_TARGET,
            stage = "wav_encoded",
            frames = samples.len(),
            wav_bytes = wav.len(),
            sample_rate,
            "piper_diag wav encoded"
        );
        Ok(wav)
    }
}

async fn run_on_blocking_pool<F>(job: F) -> Result<Vec<u8>, String>
where
    F: FnOnce() -> Result<Vec<u8>, String> + Send + 'static,
{
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|e| format!("Piper worker failed: {}", e))?
}

#[async_trait]
impl TtsEngine for LocalModelTts {
    async fn synthesize(&self, text: &str) -> Result<Vec<u8>, String> {
        // Task 005: join the caller's request span when one is current (the
        // snapshot pipeline creates it for Piper submissions and holds it
        // current during the instrumented synthesize poll). The span is
        // captured on the async side and re-entered inside the blocking
        // closure — never held across an await. Without a caller span the
        // events stay detached but keep the same target.
        let request_span = tracing::Span::current();
        let worker = self.clone();
        let text = text.to_string();
        run_on_blocking_pool(move || {
            request_span.in_scope(|| {
                let result = worker.synthesize_blocking(&text);
                if let Err(error) = &result {
                    // Task 005: load errors embed absolute model/config paths —
                    // replace exactly those known occurrences with the
                    // secret_log policy markers; the rest of the message (the
                    // underlying cause) stays useful.
                    let mut safe_error = error.clone();
                    for path in [&worker.config_path, &worker.model_path] {
                        let raw = path.to_string_lossy().to_string();
                        if !raw.is_empty() && safe_error.contains(&raw) {
                            safe_error = safe_error
                                .replace(&raw, &crate::secret_log::safe_path_for_log(path));
                        }
                    }
                    tracing::warn!(
                        target: PIPER_DIAG_TARGET,
                        stage = "synthesize_error",
                        provider_id = %worker.provider_id,
                        error = %safe_error,
                        "piper_diag synthesis failed"
                    );
                }
                result
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    /// Isolated temporary directory that removes itself on drop.
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "ttsbard-espeak-{tag}-{}-{}",
                std::process::id(),
                TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TestDir(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_valid_espeak_data(parent: &Path) {
        std::fs::create_dir_all(parent.join("espeak-ng-data").join("voices")).unwrap();
        std::fs::write(parent.join("espeak-ng-data").join("en_dict"), b"x").unwrap();
    }

    #[tokio::test]
    #[ignore = "set TTSBARD_PIPER_TEST_MODEL and TTSBARD_PIPER_TEST_CONFIG to run real inference"]
    async fn test_local_model_tts_synthesize_with_fixture() {
        let model_path = env::var("TTSBARD_PIPER_TEST_MODEL")
            .expect("TTSBARD_PIPER_TEST_MODEL must point to a Piper ONNX fixture");
        let config_path = env::var("TTSBARD_PIPER_TEST_CONFIG")
            .expect("TTSBARD_PIPER_TEST_CONFIG must point to its JSON config");
        assert!(
            PathBuf::from(&model_path).is_file(),
            "model fixture is missing"
        );
        assert!(
            PathBuf::from(&config_path).is_file(),
            "config fixture is missing"
        );

        let tts = LocalModelTts::new(model_path, config_path);
        assert!(!tts.is_loaded());

        let audio = tts
            .synthesize("Привет мир")
            .await
            .expect("synthesize should succeed");

        assert!(tts.is_loaded());
        assert!(!audio.is_empty(), "synthesized audio should not be empty");

        let pcm = crate::audio::effects::decode_audio(&audio).expect("output should be valid WAV");

        assert!(pcm.sample_rate > 0);
        assert!(pcm.channels == 1);
        assert!(pcm.frame_count() > 0);

        eprintln!(
            "Synthesized: {} frames, {} Hz, {:.2}s",
            pcm.frame_count(),
            pcm.sample_rate,
            pcm.duration_secs()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn blocking_worker_keeps_async_executor_responsive() {
        let mut worker = tokio::spawn(run_on_blocking_pool(|| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            Ok(vec![1])
        }));
        let timer = tokio::time::sleep(std::time::Duration::from_millis(10));
        tokio::pin!(timer);

        tokio::select! {
            _ = &mut timer => assert!(!worker.is_finished()),
            result = &mut worker => panic!("blocking job completed before timer: {result:?}"),
        }

        assert_eq!(worker.await.unwrap().unwrap(), vec![1]);
    }

    #[test]
    fn new_model_is_discovered_but_not_loaded() {
        let tts = LocalModelTts::new("/dummy/model.onnx", "/dummy/model.onnx.json");
        assert!(!tts.is_loaded());
    }

    // ── ROADMAP-146: sentence synthesis and per-model pause ──

    const TEST_SAMPLE_RATE: u32 = 22050;
    /// Integer-division post-roll length of the preserved fixed tail.
    fn test_post_roll_frames() -> usize {
        (TEST_SAMPLE_RATE as usize * 250) / 1000
    }

    /// Serializes every test that exercises the `piper_diag` callsites of
    /// [`synthesize_phoneme_segments`]: callsite interest is cached
    /// process-wide, so a parallel test evaluating the same callsites under
    /// the no-op global dispatch can disable them for the capturing test
    /// (observed as a flaky empty/partial capture). Holding this mutex makes
    /// the interest evaluation of the capturing test deterministic.
    static DIAG_CALLSITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Recording inference double: returns a distinct non-zero marker per
    /// call so order and silence placement are observable without ONNX.
    #[derive(Default)]
    struct FakeInference {
        calls: Vec<String>,
        fail_on: Option<String>,
    }

    impl FakeInference {
        fn call(&mut self, phonemes: &str) -> Result<Vec<f32>, PiperRuntimeError> {
            self.calls.push(phonemes.to_string());
            if self.fail_on.as_deref() == Some(phonemes) {
                return Err(PiperRuntimeError::Inference("boom".into()));
            }
            // Two non-zero frames per call, tagged with the call index.
            Ok(vec![self.calls.len() as f32, 7.0])
        }
    }

    fn split_settings(pause_ms: u32) -> PiperSynthesisSettings {
        PiperSynthesisSettings {
            sentence_split: true,
            pause_ms,
        }
    }

    fn legacy_settings() -> PiperSynthesisSettings {
        PiperSynthesisSettings {
            sentence_split: false,
            pause_ms: 0,
        }
    }

    fn zero_run(samples: &[f32]) -> bool {
        samples.iter().all(|sample| *sample == 0.0)
    }

    // ── Task 005: piper_diag capture (correlation + no-text leak) ──

    /// Shared captured buffer acting as a `MakeWriter` for a scoped or global
    /// test subscriber (same pattern as the editor_submit_diagnostics tests).
    #[derive(Clone, Default)]
    struct DiagBuf(Arc<Mutex<Vec<u8>>>);

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for DiagBuf {
        type Writer = DiagBufWriter;

        fn make_writer(&'a self) -> Self::Writer {
            DiagBufWriter(self.0.clone())
        }
    }

    struct DiagBufWriter(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for DiagBufWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn diag_buf_string(buf: &DiagBuf) -> String {
        String::from_utf8(buf.0.lock().unwrap().clone()).expect("capture must be UTF-8")
    }

    /// Assembly diagnostics attach to the caller's span, carry counts only,
    /// and never leak segment text — even when a subscriber captures every
    /// detail field at trace level.
    #[test]
    fn assembly_diag_events_correlate_without_segment_text() {
        let _callsite_lock = DIAG_CALLSITE_LOCK.lock().unwrap();
        let buf = DiagBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("tts_piper_diag=trace"))
            .with_ansi(false)
            .with_writer(buf.clone())
            .finish();
        let _dispatch_guard = tracing::dispatcher::set_default(&tracing::Dispatch::new(subscriber));
        // Callsite interest is cached per-callsite across the whole process:
        // parallel plain tests (no dispatcher) may evaluate the
        // `assembly_summary` debug! callsite as disabled before this test
        // runs, which would silently drop the event from the capture.
        // Rebuilding forces re-evaluation under THIS thread's dispatcher.
        tracing::callsite::rebuild_interest_cache();

        // The test span must carry the diag target itself: the EnvFilter only
        // enables `tts_piper_diag`, so a span with the default module target
        // would be disabled and its context would not be rendered.
        let request_span = tracing::info_span!(
            target: PIPER_DIAG_TARGET,
            "piper_request_test"
        );
        let segments = [
            "сегмент-секрет-один".to_string(),
            "сегмент-секрет-два".to_string(),
        ];
        let mut fake = FakeInference::default();
        let samples = request_span
            .in_scope(|| {
                synthesize_phoneme_segments(
                    &segments,
                    TEST_SAMPLE_RATE,
                    &split_settings(500),
                    |p| fake.call(p),
                )
            })
            .unwrap();

        let captured = diag_buf_string(&buf);
        // Correlation: every captured diag line belongs to the caller's span.
        let diag_lines: Vec<&str> = captured
            .lines()
            .filter(|line| line.contains("piper_diag"))
            .collect();
        assert!(
            !diag_lines.is_empty(),
            "diag events must be captured, got: {captured}"
        );
        for line in &diag_lines {
            assert!(
                line.contains("piper_request_test"),
                "diag line must carry the request span: {line}"
            );
        }
        // Details: two trace inference events, one trace 500 ms gap insert.
        // Field values render quoted by the fmt layer, hence the inner quotes.
        assert_eq!(
            diag_lines
                .iter()
                .filter(|l| l.contains("stage=\"inference\""))
                .count(),
            2,
            "one trace event per inference: {captured}"
        );
        assert_eq!(
            diag_lines
                .iter()
                .filter(|l| l.contains("stage=\"gap_insert\""))
                .count(),
            1,
            "one trace event per inserted gap: {captured}"
        );
        assert!(
            captured.contains("stage=\"assembly_summary\"")
                && captured.contains("inference_calls=2"),
            "debug assembly summary must report the call count: {captured}"
        );
        // Privacy: segment strings never appear; output stays counts-only ASCII.
        assert!(
            !captured.contains("сегмент"),
            "segment text leaked: {captured}"
        );
        assert!(
            captured.is_ascii(),
            "piper_diag output must stay counts-only ASCII: {captured}"
        );
        // PCM unchanged: two calls × two frames + one 500 ms gap + post-roll.
        assert_eq!(samples.len(), 2 * 2 + 11025 + test_post_roll_frames());
    }

    #[test]
    fn sentence_mode_runs_one_inference_per_nonempty_segment_in_order() {
        let _callsite_lock = DIAG_CALLSITE_LOCK.lock().unwrap();
        let segments = ["a".to_string(), "b".to_string(), "c".to_string()];
        let mut fake = FakeInference::default();

        let samples =
            synthesize_phoneme_segments(&segments, TEST_SAMPLE_RATE, &split_settings(0), |p| {
                fake.call(p)
            })
            .unwrap();

        assert_eq!(
            fake.calls,
            vec!["a".to_string(), "b".to_string(), "c".to_string()],
            "one inference per segment, in order"
        );
        // No leading pause, no inter-segment pause at 0 ms, single post-roll.
        assert_eq!(
            samples,
            vec![1.0, 7.0, 2.0, 7.0, 3.0, 7.0]
                .into_iter()
                .chain(std::iter::repeat_n(0.0, test_post_roll_frames()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn legacy_mode_joins_with_single_spaces_and_runs_exactly_one_inference() {
        let _callsite_lock = DIAG_CALLSITE_LOCK.lock().unwrap();
        let segments = ["a b".to_string(), " c ".to_string(), "d".to_string()];
        let mut fake = FakeInference::default();

        let samples =
            synthesize_phoneme_segments(&segments, TEST_SAMPLE_RATE, &legacy_settings(), |p| {
                fake.call(p)
            })
            .unwrap();

        assert_eq!(
            fake.calls,
            vec!["a b  c  d".to_string()],
            "legacy path joins every segment with single spaces, no trim"
        );
        assert_eq!(
            samples,
            vec![1.0, 7.0]
                .into_iter()
                .chain(std::iter::repeat_n(0.0, test_post_roll_frames()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn legacy_mode_ignores_pause_setting_but_keeps_stored_value() {
        let _callsite_lock = DIAG_CALLSITE_LOCK.lock().unwrap();
        let segments = ["a".to_string(), "b".to_string()];
        let mut fake = FakeInference::default();

        let samples = synthesize_phoneme_segments(
            &segments,
            TEST_SAMPLE_RATE,
            &PiperSynthesisSettings {
                sentence_split: false,
                pause_ms: 500,
            },
            |p| fake.call(p),
        )
        .unwrap();

        assert_eq!(fake.calls, vec!["a b".to_string()]);
        assert_eq!(
            samples.len(),
            2 + test_post_roll_frames(),
            "no pause gap is inserted in legacy mode"
        );
        assert!(!zero_run(&samples[..2]));
    }

    #[test]
    fn sentence_mode_filters_empty_segments_without_leading_or_trailing_pause() {
        let _callsite_lock = DIAG_CALLSITE_LOCK.lock().unwrap();
        let segments = [
            "".to_string(),
            "  ".to_string(),
            "a".to_string(),
            "b".to_string(),
            "\t".to_string(),
        ];
        let mut fake = FakeInference::default();
        let pause_frames = piper_pause_frames(TEST_SAMPLE_RATE, 300);

        let samples =
            synthesize_phoneme_segments(&segments, TEST_SAMPLE_RATE, &split_settings(300), |p| {
                fake.call(p)
            })
            .unwrap();

        assert_eq!(fake.calls, vec!["a".to_string(), "b".to_string()]);
        let out_a = [1.0f32, 7.0];
        let out_b = [2.0f32, 7.0];
        assert_eq!(
            samples,
            out_a
                .into_iter()
                .chain(std::iter::repeat_n(0.0, pause_frames))
                .chain(out_b)
                .chain(std::iter::repeat_n(0.0, test_post_roll_frames()))
                .collect::<Vec<_>>(),
            "silence only between synthesized segments; none leading or trailing"
        );
    }

    #[test]
    fn zero_pause_adds_no_gap_between_segments() {
        let _callsite_lock = DIAG_CALLSITE_LOCK.lock().unwrap();
        let segments = ["a".to_string(), "b".to_string()];
        let mut fake = FakeInference::default();

        let samples =
            synthesize_phoneme_segments(&segments, TEST_SAMPLE_RATE, &split_settings(0), |p| {
                fake.call(p)
            })
            .unwrap();

        assert_eq!(samples.len(), 4 + test_post_roll_frames());
    }

    #[test]
    fn all_empty_segments_run_no_inference_and_keep_only_post_roll() {
        let _callsite_lock = DIAG_CALLSITE_LOCK.lock().unwrap();
        let segments = [" ".to_string(), "".to_string()];
        let mut fake = FakeInference::default();

        let samples =
            synthesize_phoneme_segments(&segments, TEST_SAMPLE_RATE, &split_settings(200), |p| {
                fake.call(p)
            })
            .unwrap();

        assert!(fake.calls.is_empty(), "nothing to synthesize, no calls");
        assert_eq!(samples.len(), test_post_roll_frames());
        assert!(zero_run(&samples));

        // Legacy path keeps its historical behavior: still one joined
        // inference call, with the join semantics unchanged — no trim, so
        // [" ", ""] joins into two spaces and still runs the call.
        let mut legacy = FakeInference::default();
        let legacy_samples =
            synthesize_phoneme_segments(&segments, TEST_SAMPLE_RATE, &legacy_settings(), |p| {
                legacy.call(p)
            })
            .unwrap();
        assert_eq!(legacy.calls, vec!["  ".to_string()]);
        assert_eq!(legacy_samples.len(), 2 + test_post_roll_frames());
    }

    #[test]
    fn inference_error_stops_remaining_segments_and_propagates() {
        let _callsite_lock = DIAG_CALLSITE_LOCK.lock().unwrap();
        let segments = ["a".to_string(), "b".to_string(), "c".to_string()];
        let mut fake = FakeInference {
            fail_on: Some("b".to_string()),
            ..Default::default()
        };

        let result =
            synthesize_phoneme_segments(&segments, TEST_SAMPLE_RATE, &split_settings(100), |p| {
                fake.call(p)
            });

        assert!(matches!(result, Err(PiperRuntimeError::Inference(_))));
        assert_eq!(
            fake.calls,
            vec!["a".to_string(), "b".to_string()],
            "no inference after the failing segment"
        );
    }

    #[test]
    fn post_roll_is_appended_once_in_both_modes() {
        let _callsite_lock = DIAG_CALLSITE_LOCK.lock().unwrap();
        let segments = ["a".to_string(), "b".to_string()];
        let post_roll = test_post_roll_frames();

        let mut split = FakeInference::default();
        let split_samples =
            synthesize_phoneme_segments(&segments, TEST_SAMPLE_RATE, &split_settings(50), |p| {
                split.call(p)
            })
            .unwrap();
        let pause_frames = piper_pause_frames(TEST_SAMPLE_RATE, 50);
        // Two calls × two marker frames, then the pause gap, then one tail.
        let tail = &split_samples[2 * 2 + pause_frames..];
        assert_eq!(tail.len(), post_roll);
        assert!(zero_run(tail), "single zero post-roll tail");
        assert!(
            split_samples[..split_samples.len() - tail.len()]
                .iter()
                .any(|sample| *sample != 0.0),
            "the synthesized part itself is not silent"
        );

        let mut legacy = FakeInference::default();
        let legacy_samples =
            synthesize_phoneme_segments(&segments, TEST_SAMPLE_RATE, &legacy_settings(), |p| {
                legacy.call(p)
            })
            .unwrap();
        let legacy_tail = &legacy_samples[2..];
        assert_eq!(legacy_tail.len(), post_roll);
        assert!(zero_run(legacy_tail));
    }

    #[test]
    fn pause_frames_use_rounding_of_sample_rate_times_ms() {
        assert_eq!(piper_pause_frames(TEST_SAMPLE_RATE, 0), 0);
        assert_eq!(piper_pause_frames(TEST_SAMPLE_RATE, 1000), 22050);
        assert_eq!(piper_pause_frames(TEST_SAMPLE_RATE, 1), 22, "22.05 → 22");
        assert_eq!(piper_pause_frames(TEST_SAMPLE_RATE, 2), 44, "44.1 → 44");
        assert_eq!(piper_pause_frames(44100, 1), 44, "44.1 → 44");
        assert_eq!(
            piper_pause_frames(44100, 5),
            221,
            "220.5 rounds away from zero"
        );
        assert_eq!(piper_pause_frames(48000, 3), 144, "exact value stays exact");
    }

    #[test]
    fn synthesis_settings_snapshot_follows_setter_and_clamps() {
        let tts = LocalModelTts::new("/dummy/model.onnx", "/dummy/model.onnx.json");
        assert_eq!(tts.synthesis_settings(), PiperSynthesisSettings::default());

        tts.set_synthesis_settings(PiperSynthesisSettings {
            sentence_split: false,
            pause_ms: 300,
        });
        assert!(!tts.synthesis_settings().sentence_split);
        assert_eq!(tts.synthesis_settings().pause_ms, 300);

        let from_config =
            PiperSynthesisSettings::from_model_settings(crate::config::PiperModelSettings {
                sentence_split: true,
                pause_ms: 99_999,
            });
        assert_eq!(
            from_config,
            PiperSynthesisSettings {
                sentence_split: true,
                pause_ms: crate::config::PIPER_PAUSE_MS_MAX,
            },
            "runtime conversion clamps a damaged pause value"
        );
    }

    /// The snapshot-builder freeze: a derived engine view keeps its settings
    /// while the live engine keeps accepting changes, and both share the ONNX
    /// session slot so no reload happens (ROADMAP-146 follow-up).
    #[test]
    fn frozen_settings_view_survives_live_changes_and_shares_model() {
        let tts = LocalModelTts::new("/dummy/model.onnx", "/dummy/model.onnx.json");
        tts.set_synthesis_settings(split_settings(500));

        let frozen = tts.clone_with_fixed_synthesis_settings(tts.synthesis_settings());
        assert_eq!(
            frozen.synthesis_settings(),
            split_settings(500),
            "the view starts from the captured snapshot"
        );

        tts.set_synthesis_settings(legacy_settings());
        assert_eq!(
            tts.synthesis_settings(),
            legacy_settings(),
            "the live engine still accepts changes"
        );
        assert_eq!(
            frozen.synthesis_settings(),
            split_settings(500),
            "the frozen view must not follow live changes"
        );

        // Load state flows both ways: a model loaded through one instance is
        // visible to the other (single shared session slot, no reload).
        assert!(!tts.is_loaded() && !frozen.is_loaded());
    }

    #[test]
    fn test_phonemes_to_ids() {
        let config = ModelConfig {
            audio: AudioConfig { sample_rate: 22050 },
            espeak: ESpeakConfig {
                voice: "ru".to_string(),
            },
            inference: InferenceConfig {
                noise_scale: 0.667,
                length_scale: 1.0,
                noise_w: 0.8,
            },
            num_speakers: 1,
            speaker_id_map: HashMap::new(),
            phoneme_id_map: {
                let mut map = HashMap::new();
                map.insert("_".to_string(), vec![0]);
                map.insert("^".to_string(), vec![1]);
                map.insert("$".to_string(), vec![2]);
                map.insert("a".to_string(), vec![4]);
                map.insert("b".to_string(), vec![5]);
                map.insert("c".to_string(), vec![6]);
                map
            },
        };

        let ids = LocalModelTts::phonemes_to_ids(&config, "a b c");
        assert_eq!(ids, vec![1, 0, 4, 0, 5, 0, 6, 0, 2]);
    }

    #[test]
    fn test_phonemes_to_ids_unknown_skipped() {
        let config = ModelConfig {
            audio: AudioConfig { sample_rate: 22050 },
            espeak: ESpeakConfig {
                voice: "ru".to_string(),
            },
            inference: InferenceConfig {
                noise_scale: 0.667,
                length_scale: 1.0,
                noise_w: 0.8,
            },
            num_speakers: 1,
            speaker_id_map: HashMap::new(),
            phoneme_id_map: {
                let mut map = HashMap::new();
                map.insert("_".to_string(), vec![0]);
                map.insert("^".to_string(), vec![1]);
                map.insert("$".to_string(), vec![2]);
                map.insert("a".to_string(), vec![4]);
                map
            },
        };

        let ids = LocalModelTts::phonemes_to_ids(&config, "a x z");
        assert_eq!(ids, vec![1, 0, 4, 0, 2]);
    }

    #[test]
    fn test_phonemes_to_ids_single_char_ipa() {
        let config = ModelConfig {
            audio: AudioConfig { sample_rate: 22050 },
            espeak: ESpeakConfig {
                voice: "en".to_string(),
            },
            inference: InferenceConfig {
                noise_scale: 0.667,
                length_scale: 1.0,
                noise_w: 0.8,
            },
            num_speakers: 1,
            speaker_id_map: HashMap::new(),
            phoneme_id_map: {
                let mut map = HashMap::new();
                map.insert("_".to_string(), vec![0]);
                map.insert("^".to_string(), vec![1]);
                map.insert("$".to_string(), vec![2]);
                map.insert("b".to_string(), vec![5]);
                map
            },
        };

        let ids = LocalModelTts::phonemes_to_ids(&config, "b");
        assert_eq!(ids, vec![1, 0, 5, 0, 2]);
    }

    #[test]
    fn test_phonemes_to_ids_two_char_ipa_greedy_match() {
        let config = ModelConfig {
            audio: AudioConfig { sample_rate: 22050 },
            espeak: ESpeakConfig {
                voice: "en".to_string(),
            },
            inference: InferenceConfig {
                noise_scale: 0.667,
                length_scale: 1.0,
                noise_w: 0.8,
            },
            num_speakers: 1,
            speaker_id_map: HashMap::new(),
            phoneme_id_map: {
                let mut map = HashMap::new();
                map.insert("_".to_string(), vec![0]);
                map.insert("^".to_string(), vec![1]);
                map.insert("$".to_string(), vec![2]);
                map.insert("tʃ".to_string(), vec![7]);
                map.insert("t".to_string(), vec![8]);
                map.insert("ʃ".to_string(), vec![9]);
                map
            },
        };

        let ids = LocalModelTts::phonemes_to_ids(&config, "tʃ");
        assert_eq!(
            ids,
            vec![1, 0, 7, 0, 2],
            "two-char IPA key should match as one token, not t + ʃ"
        );
    }

    #[test]
    fn test_phonemes_to_ids_whitespace_between_phonemes() {
        let config = ModelConfig {
            audio: AudioConfig { sample_rate: 22050 },
            espeak: ESpeakConfig {
                voice: "en".to_string(),
            },
            inference: InferenceConfig {
                noise_scale: 0.667,
                length_scale: 1.0,
                noise_w: 0.8,
            },
            num_speakers: 1,
            speaker_id_map: HashMap::new(),
            phoneme_id_map: {
                let mut map = HashMap::new();
                map.insert("_".to_string(), vec![0]);
                map.insert("^".to_string(), vec![1]);
                map.insert("$".to_string(), vec![2]);
                map.insert("a".to_string(), vec![4]);
                map.insert("ɪ".to_string(), vec![10]);
                map
            },
        };

        let ids = LocalModelTts::phonemes_to_ids(&config, "a   ɪ");
        assert_eq!(ids, vec![1, 0, 4, 0, 10, 0, 2]);
    }

    #[test]
    fn test_phonemes_to_ids_unknown_char_skipped() {
        let config = ModelConfig {
            audio: AudioConfig { sample_rate: 22050 },
            espeak: ESpeakConfig {
                voice: "en".to_string(),
            },
            inference: InferenceConfig {
                noise_scale: 0.667,
                length_scale: 1.0,
                noise_w: 0.8,
            },
            num_speakers: 1,
            speaker_id_map: HashMap::new(),
            phoneme_id_map: {
                let mut map = HashMap::new();
                map.insert("_".to_string(), vec![0]);
                map.insert("^".to_string(), vec![1]);
                map.insert("$".to_string(), vec![2]);
                map.insert("a".to_string(), vec![4]);
                map
            },
        };

        let ids = LocalModelTts::phonemes_to_ids(&config, "q");
        assert_eq!(
            ids,
            vec![1, 0, 2],
            "unknown char should be skipped, only BOS/PAD/EOS remain"
        );
    }

    #[test]
    fn test_phonemes_to_ids_multi_id_mapping() {
        let config = ModelConfig {
            audio: AudioConfig { sample_rate: 22050 },
            espeak: ESpeakConfig {
                voice: "en".to_string(),
            },
            inference: InferenceConfig {
                noise_scale: 0.667,
                length_scale: 1.0,
                noise_w: 0.8,
            },
            num_speakers: 1,
            speaker_id_map: HashMap::new(),
            phoneme_id_map: {
                let mut map = HashMap::new();
                map.insert("_".to_string(), vec![0]);
                map.insert("^".to_string(), vec![1]);
                map.insert("$".to_string(), vec![2]);
                map.insert("a".to_string(), vec![4, 14]);
                map
            },
        };

        let ids = LocalModelTts::phonemes_to_ids(&config, "a");
        assert_eq!(ids, vec![1, 0, 4, 14, 0, 2]);
    }

    #[test]
    fn test_phonemes_to_ids_empty_string() {
        let config = ModelConfig {
            audio: AudioConfig { sample_rate: 22050 },
            espeak: ESpeakConfig {
                voice: "en".to_string(),
            },
            inference: InferenceConfig {
                noise_scale: 0.667,
                length_scale: 1.0,
                noise_w: 0.8,
            },
            num_speakers: 1,
            speaker_id_map: HashMap::new(),
            phoneme_id_map: {
                let mut map = HashMap::new();
                map.insert("_".to_string(), vec![0]);
                map.insert("^".to_string(), vec![1]);
                map.insert("$".to_string(), vec![2]);
                map
            },
        };

        let ids = LocalModelTts::phonemes_to_ids(&config, "");
        assert_eq!(ids, vec![1, 0, 2]);
    }

    #[test]
    fn from_descriptor_lazy_loading() {
        use std::path::PathBuf;

        let desc = PiperModelDescriptor {
            id: "local-piper:test-model".into(),
            display_name: "Test Model".into(),
            onnx_path: PathBuf::from("/nonexistent/model.onnx"),
            json_path: PathBuf::from("/nonexistent/model.onnx.json"),
            sample_rate: 22050,
            phoneme_id_map: serde_json::json!({}),
        };

        let tts = LocalModelTts::from_descriptor(&desc);
        assert!(
            tts.model.lock().unwrap().is_none(),
            "model must not be loaded during construction"
        );
        assert_eq!(tts.provider_id, "local-piper:test-model");
        assert_eq!(tts.display_name, "Test Model");
    }

    #[test]
    fn readiness_model_voice_failures_do_not_poison_other_models() {
        for voices in [["invalid", "en"], ["en", "invalid"]] {
            for voice in voices {
                let result = validate_model_voice(PiperReadiness::Ready, voice, |name| {
                    if name == "invalid" {
                        Err(espeak_rs::ESpeakError("Unknown voice".into()))
                    } else {
                        Ok(vec!["phonemes".into()])
                    }
                });
                assert_eq!(result.is_ok(), voice == "en");
                if let Err(error) = result {
                    assert!(matches!(error, PiperRuntimeError::VoiceUnavailable(_)));
                }
            }
        }
    }

    #[test]
    fn readiness_unavailable_data_blocks_voice_probe() {
        let result = validate_model_voice(PiperReadiness::DataNotFound, "en", |_| {
            panic!("Voice probe must not run after shared initialization failed")
        });
        assert!(matches!(result, Err(PiperRuntimeError::NotReady(_))));
    }

    #[test]
    fn readiness_empty_voice_result_is_not_ready() {
        for phonemes in [vec![], vec![" ".into()]] {
            assert!(matches!(
                validate_model_voice(PiperReadiness::Ready, "en", |_| Ok(phonemes)),
                Err(PiperRuntimeError::VoiceUnavailable(_))
            ));
        }
    }

    #[test]
    fn readiness_classifies_probe_outcomes() {
        let ok: espeak_rs::ESpeakResult<()> = Ok(());
        let failed: espeak_rs::ESpeakResult<()> = Err(espeak_rs::ESpeakError(
            "Failed to initialize eSpeak-ng".into(),
        ));

        assert_eq!(classify_readiness(true, ok), PiperReadiness::Ready);
        assert_eq!(classify_readiness(false, Ok(())), PiperReadiness::Ready);
        assert_eq!(
            classify_readiness(true, failed.clone()),
            PiperReadiness::DataDamaged,
            "a visible local data folder that fails the probe is damaged"
        );
        assert_eq!(
            classify_readiness(false, failed),
            PiperReadiness::DataNotFound,
            "no visible local folder and a failed probe means data not found"
        );
    }

    #[test]
    fn readiness_message_uses_specific_cause_key() {
        let mut messages = BTreeMap::new();
        messages.insert(
            "tts.piper.espeak_data_damaged".to_string(),
            "damaged-specific".to_string(),
        );
        messages.insert(
            "tts.piper.espeak_data_not_found".to_string(),
            "not-found-specific".to_string(),
        );
        messages.insert(
            PIPER_NOT_READY_FALLBACK_KEY.to_string(),
            "generic".to_string(),
        );

        assert_eq!(
            not_ready_message(&messages, PiperReadiness::DataDamaged),
            "damaged-specific"
        );
        assert_eq!(
            not_ready_message(&messages, PiperReadiness::DataNotFound),
            "not-found-specific"
        );
    }

    #[test]
    fn readiness_message_falls_back_to_generic_key_then_default_text() {
        let mut messages = BTreeMap::new();
        messages.insert(
            PIPER_NOT_READY_FALLBACK_KEY.to_string(),
            "generic".to_string(),
        );
        assert_eq!(
            not_ready_message(&messages, PiperReadiness::DataDamaged),
            "generic"
        );

        let empty = BTreeMap::new();
        assert_eq!(
            not_ready_message(&empty, PiperReadiness::DataNotFound),
            PIPER_NOT_READY_FALLBACK_TEXT
        );
        assert!(not_ready_message(&empty, PiperReadiness::Ready).is_empty());
    }

    #[test]
    fn not_ready_error_keeps_verdict_for_logs() {
        let error = PiperRuntimeError::NotReady(PiperReadiness::DataDamaged);
        assert!(error.to_string().contains("not ready"));
        assert!(!PiperReadiness::DataDamaged.is_ready());
        assert!(PiperReadiness::Ready.is_ready());
    }

    #[cfg(windows)]
    #[test]
    fn normalize_verbatim_drive_path_for_clib() {
        let verbatim = PathBuf::from(r"\\?\E:\cargo-target\app tts v2\espeak-ng-data");
        assert_eq!(
            normalize_for_clib(&verbatim),
            PathBuf::from(r"E:\cargo-target\app tts v2\espeak-ng-data")
        );

        let root = PathBuf::from(r"\\?\E:\");
        assert_eq!(normalize_for_clib(&root), PathBuf::from(r"E:\"));
    }

    #[cfg(windows)]
    #[test]
    fn normalize_verbatim_unc_path_for_clib() {
        let verbatim = PathBuf::from(r"\\?\UNC\server\share\folder with space");
        assert_eq!(
            normalize_for_clib(&verbatim),
            PathBuf::from(r"\\server\share\folder with space")
        );
    }

    #[cfg(windows)]
    #[test]
    fn normalize_ordinary_paths_unchanged_for_clib() {
        let drive = PathBuf::from(r"E:\cargo-target\app-tts-v2");
        assert_eq!(normalize_for_clib(&drive), drive);

        let unc = PathBuf::from(r"\\server\share\folder with space");
        assert_eq!(normalize_for_clib(&unc), unc);

        let spaced = PathBuf::from(r"C:\Program Files\App TTS");
        assert_eq!(normalize_for_clib(&spaced), spaced);

        let relative = PathBuf::from(r"relative\path");
        assert_eq!(normalize_for_clib(&relative), relative);
    }

    #[test]
    fn resolver_valid_resource_beats_data_root() {
        let resource = TestDir::new("resource");
        write_valid_espeak_data(resource.path());
        let root = TestDir::new("root");
        write_valid_espeak_data(root.path());

        let selected =
            resolve_espeak_data_parent(Some(resource.path()), Some(root.path()), None, None)
                .expect("a valid resource candidate must be selected");

        assert_eq!(selected.0, EspeakDataSource::Resource);
        assert_eq!(selected.1, resource.path().to_path_buf());
    }

    #[test]
    fn resolver_valid_data_root_selected_when_resource_missing() {
        let root = TestDir::new("root");
        write_valid_espeak_data(root.path());

        let selected = resolve_espeak_data_parent(None, Some(root.path()), None, None)
            .expect("a valid data root candidate must be selected");

        assert_eq!(selected.0, EspeakDataSource::DataRoot);
        assert_eq!(selected.1, root.path().to_path_buf());
    }

    #[test]
    fn resolver_incomplete_data_root_falls_through_to_cwd() {
        let root = TestDir::new("root-incomplete");
        std::fs::create_dir_all(root.path().join("espeak-ng-data")).unwrap();
        let cwd = TestDir::new("cwd");
        write_valid_espeak_data(cwd.path());

        let selected = resolve_espeak_data_parent(None, Some(root.path()), Some(cwd.path()), None)
            .expect("cwd candidate must be selected after an incomplete data root");

        assert_eq!(selected.0, EspeakDataSource::Cwd);
        assert_eq!(selected.1, cwd.path().to_path_buf());
    }

    #[test]
    fn resolver_absent_data_root_and_cwd_falls_through_to_exe_dir() {
        let cwd = TestDir::new("cwd-incomplete");
        std::fs::create_dir_all(cwd.path().join("espeak-ng-data")).unwrap();
        let exe = TestDir::new("exe");
        write_valid_espeak_data(exe.path());

        let selected = resolve_espeak_data_parent(None, None, Some(cwd.path()), Some(exe.path()))
            .expect("exe candidate must be selected after absent data root and cwd");

        assert_eq!(selected.0, EspeakDataSource::ExeDir);
        assert_eq!(selected.1, exe.path().to_path_buf());
    }

    #[test]
    fn resolver_no_candidate_when_none_usable() {
        let empty = TestDir::new("empty");
        assert!(resolve_espeak_data_parent(
            None,
            Some(empty.path()),
            Some(empty.path()),
            Some(empty.path()),
        )
        .is_none());
        assert!(resolve_espeak_data_parent(None, None, None, None).is_none());
    }

    #[test]
    fn resolver_returns_parent_not_data_dir() {
        let parent = TestDir::new("parent");
        write_valid_espeak_data(parent.path());

        let selected = resolve_espeak_data_parent(None, Some(parent.path()), None, None)
            .expect("a valid data root candidate must be selected");

        assert_eq!(selected.1, parent.path().to_path_buf());
        assert_ne!(selected.1, parent.path().join("espeak-ng-data"));
    }

    #[test]
    #[ignore = "set TTSBARD_ESPEAK_TEST_DATA_PARENT to a parent dir containing espeak-ng-data; run alone in a fresh process"]
    fn espeak_real_phonemization_with_data_root() {
        let parent = env::var("TTSBARD_ESPEAK_TEST_DATA_PARENT").expect(
            "TTSBARD_ESPEAK_TEST_DATA_PARENT must point to a directory containing espeak-ng-data",
        );
        let parent = PathBuf::from(&parent);

        let data_dir = parent.join("espeak-ng-data");
        assert!(
            data_dir.join("voices").is_dir() && data_dir.join("en_dict").is_file(),
            "espeak-ng-data (voices dir + en_dict file) must exist under the supplied parent"
        );

        let canonical =
            std::fs::canonicalize(&parent).expect("supplied parent must be canonicalizable");

        // Exercise the data-root branch directly: resource directory is missing.
        let selected = resolve_espeak_data_parent(None, Some(&canonical), None, None)
            .expect("supplied parent must be selected as the data-root candidate");
        assert_eq!(selected.0, EspeakDataSource::DataRoot);

        // Export via the production normalization path.
        let normalized = normalize_for_clib(&selected.1);
        env::set_var("PIPER_ESPEAKNG_DATA_DIRECTORY", &normalized);

        #[cfg(windows)]
        {
            assert!(
                !normalized.to_string_lossy().starts_with(r"\\?\"),
                "exported data directory must not be a verbatim path: {}",
                normalized.display()
            );
            assert_eq!(
                normalized.to_string_lossy().into_owned(),
                normalize_for_clib(&canonical)
                    .to_string_lossy()
                    .into_owned()
            );
        }

        let readiness = PiperReadiness::assess_cached();
        assert!(
            readiness.is_ready(),
            "real eSpeak phonemization readiness must succeed, got {readiness:?}"
        );

        let phonemes = espeak_rs::text_to_phonemes("hello world", "en", None)
            .expect("neutral English phonemization must succeed");
        assert!(
            phonemes.iter().any(|text| !text.trim().is_empty()),
            "neutral English phonemization must return non-empty text"
        );
    }

    // ── Task 002: real-model sentence acceptance probe ──
    //
    // Ignored by default; run alone in a fresh process with the explicit env
    // fixture (no user settings or cache are touched; WAVs are written only
    // when the output dir env is set):
    //   TTSBARD_PIPER_PROBE_ESPEAK_PARENT — dir containing espeak-ng-data
    //   TTSBARD_PIPER_PROBE_MODEL         — real ONNX model path
    //   TTSBARD_PIPER_PROBE_CONFIG        — its .onnx.json config
    //   TTSBARD_PIPER_PROBE_OUTPUT_DIR    — optional, existing or creatable
    //
    // Task 005: the probe installs a process-wide capturing subscriber for
    // the `tts_piper_diag` target (a thread-local dispatch would miss the
    // engine's blocking-pool threads) and verifies the real piper_diag trace:
    // correlated stages, sentence-mode call/gap counts, and a counts-only
    // ASCII capture with no phonemes or user text. The trace is written to
    // `piper-diag-trace.log` in the output dir when that env is set.
    //
    // The sentence-split expectations require the patched espeak-rs wrapper
    // (task 002 scratch [patch]); against the stock wrapper the segmentation
    // assertions fail by design (the stock wrapper joins every clause into
    // one element without punctuation).

    const PROBE_EXACT_TEXT: &str = "Сегодня утром я открыла окно и услышала, как во дворе разговаривают соседи. На улице было прохладно, но уже светило солнце. Я решила немного прогуляться, зайти в магазин за хлебом, а потом вернуться домой и спокойно заняться своими делами.";
    const PROBE_SHORT_RU: &str = "Первое предложение. Второе предложение.";
    const PROBE_SHORT_EN: &str = "First sentence. Second sentence.";

    fn probe_output_dir() -> Option<PathBuf> {
        env::var("TTSBARD_PIPER_PROBE_OUTPUT_DIR")
            .ok()
            .map(PathBuf::from)
    }

    fn write_probe_artifact(dir: &Path, name: &str, bytes: &[u8]) {
        std::fs::create_dir_all(dir).expect("probe output dir must be creatable");
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("probe artifact must be writable");
        eprintln!("probe artifact: {}", path.display());
    }

    #[tokio::test]
    #[ignore = "set TTSBARD_PIPER_PROBE_* env vars (real model + espeak data); run alone in a fresh process"]
    async fn real_model_sentence_probe() {
        let parent = env::var("TTSBARD_PIPER_PROBE_ESPEAK_PARENT").expect(
            "TTSBARD_PIPER_PROBE_ESPEAK_PARENT must point to a dir containing espeak-ng-data",
        );
        let model_path = env::var("TTSBARD_PIPER_PROBE_MODEL")
            .expect("TTSBARD_PIPER_PROBE_MODEL must point to a real Piper ONNX model");
        let config_path = env::var("TTSBARD_PIPER_PROBE_CONFIG")
            .expect("TTSBARD_PIPER_PROBE_CONFIG must point to its JSON config");
        assert!(PathBuf::from(&model_path).is_file(), "model missing");
        assert!(PathBuf::from(&config_path).is_file(), "config missing");

        // Task 005: capture the real piper_diag trace from ALL threads — the
        // engine synthesizes on the blocking pool, so a thread-local dispatch
        // would miss it. The probe runs alone in a dedicated process (espeak
        // initializes once), so owning the global subscriber is safe.
        let diag_buf = DiagBuf::default();
        let probe_subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("tts_piper_diag=trace"))
            .with_ansi(false)
            .with_writer(diag_buf.clone())
            .finish();
        tracing::subscriber::set_global_default(probe_subscriber)
            .expect("the ignored probe runs alone and must own the global subscriber");

        // Production init path with the fixture parent; espeak initializes
        // once per process, so this test must run alone.
        LocalModelTts::init_espeak_data(Some(PathBuf::from(&parent)));
        let readiness = PiperReadiness::assess_cached();
        assert!(
            readiness.is_ready(),
            "real eSpeak readiness must succeed with the fixture data, got {readiness:?}"
        );

        let config: ModelConfig = {
            let content =
                std::fs::read_to_string(&config_path).expect("probe model config must be readable");
            serde_json::from_str(&content).expect("probe model config must parse")
        };
        assert_eq!(config.num_speakers, 1, "single-speaker probe model");
        let voice = config.espeak.voice.clone();
        let sample_rate = config.audio.sample_rate;
        eprintln!("probe voice={voice} sample_rate={sample_rate}");

        // ── Phonemization: native clause boundaries and punctuation ──
        let exact_segments = espeak_rs::text_to_phonemes(PROBE_EXACT_TEXT, &voice, None)
            .expect("exact text must phonemize");
        eprintln!("exact text segments = {}", exact_segments.len());
        for (idx, segment) in exact_segments.iter().enumerate() {
            eprintln!("  [{idx}] {segment}");
        }
        assert_eq!(
            exact_segments.len(),
            3,
            "the user's three sentences must arrive as three segments"
        );
        for (idx, segment) in exact_segments.iter().enumerate() {
            assert!(
                segment.trim_end().ends_with('.'),
                "segment {idx} must keep the restored period: {segment:?}"
            );
        }
        // Commas stay inside their sentence and are restored for the model.
        assert!(
            exact_segments[0].contains(','),
            "comma clauses must stay inside sentence 1: {:?}",
            exact_segments[0]
        );

        let short_ru = espeak_rs::text_to_phonemes(PROBE_SHORT_RU, &voice, None)
            .expect("short RU text must phonemize");
        eprintln!("short RU segments = {} :: {short_ru:?}", short_ru.len());
        assert_eq!(short_ru.len(), 2, "short RU text must split into two");
        assert!(short_ru.iter().all(|s| s.trim_end().ends_with('.')));

        let short_en = espeak_rs::text_to_phonemes(PROBE_SHORT_EN, "en-US", None)
            .expect("short EN text must phonemize");
        eprintln!("short EN segments = {} :: {short_en:?}", short_en.len());
        assert_eq!(short_en.len(), 2, "short EN text must split into two");

        let unpunctuated = espeak_rs::text_to_phonemes("привет мир", &voice, None)
            .expect("unpunctuated text must phonemize");
        eprintln!("unpunctuated segments = {unpunctuated:?}");
        assert_eq!(unpunctuated.len(), 1);
        assert!(
            !unpunctuated[0].contains('.'),
            "end of input must not invent a period"
        );

        if let Some(out_dir) = probe_output_dir() {
            let report = format!(
                "voice={voice} sample_rate={sample_rate}\n\
                 exact segments={} \n{:?}\n\
                 short RU segments={} \n{:?}\n\
                 short EN segments={} \n{:?}\n\
                 unpunctuated={unpunctuated:?}\n",
                exact_segments.len(),
                exact_segments,
                short_ru.len(),
                short_ru,
                short_en.len(),
                short_en,
            );
            write_probe_artifact(&out_dir, "phonemes-report.txt", report.as_bytes());
        }

        // ── Real ONNX: one inference per sentence, controlled 0/500 ms ──
        let mut session = Session::builder()
            .expect("session builder")
            .commit_from_file(&model_path)
            .expect("probe model must load");
        let inference_cfg = config.inference.clone();

        // Memoized inference: identical per-segment outputs are reused for
        // both pause variants, so the only difference between the two runs is
        // the inserted silence — never ONNX randomness. RefCell keeps the
        // counter observable between assembly runs without overlapping
        // mutable borrows of the closure.
        let memo: std::cell::RefCell<HashMap<String, Vec<f32>>> =
            std::cell::RefCell::new(HashMap::new());
        let infer_calls: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
        let mut infer = |phonemes: &str| -> Result<Vec<f32>, PiperRuntimeError> {
            if let Some(cached) = memo.borrow().get(phonemes) {
                return Ok(cached.clone());
            }
            infer_calls.borrow_mut().push(phonemes.to_string());
            let samples = LocalModelTts::run_inference(
                &mut session,
                &config,
                phonemes,
                inference_cfg.noise_scale,
                inference_cfg.length_scale,
                inference_cfg.noise_w,
                None,
            )?;
            memo.borrow_mut()
                .insert(phonemes.to_string(), samples.clone());
            Ok(samples)
        };

        let split_0 = synthesize_phoneme_segments(
            &exact_segments,
            sample_rate,
            &PiperSynthesisSettings {
                sentence_split: true,
                pause_ms: 0,
            },
            &mut infer,
        )
        .expect("sentence mode 0 ms must assemble");
        let split_500 = synthesize_phoneme_segments(
            &exact_segments,
            sample_rate,
            &PiperSynthesisSettings {
                sentence_split: true,
                pause_ms: 500,
            },
            &mut infer,
        )
        .expect("sentence mode 500 ms must assemble");

        assert_eq!(
            infer_calls.borrow().len(),
            3,
            "N=3 sentences must reach the model as exactly three inference runs"
        );

        // Both assemblies share the same per-segment inference outputs and
        // the same post-roll; the entire difference is two inserted pauses.
        // Gap offsets come from the actual per-segment output lengths, not
        // from assumed positions inside the audio.
        let pause_frames = piper_pause_frames(sample_rate, 500);
        assert_eq!(
            split_500.len() - split_0.len(),
            2 * pause_frames,
            "500 ms mode must insert exactly 2 × pause frames of extra silence"
        );
        // Both guards live only inside this block so they are provably
        // dropped before the awaits further down (clippy
        // await_holding_refcell_ref does not track manual drop() calls).
        let seg_lens: Vec<usize> = {
            let memo_snapshot = memo.borrow();
            infer_calls
                .borrow()
                .iter()
                .map(|phonemes| memo_snapshot[phonemes].len())
                .collect()
        };
        assert_eq!(seg_lens.len(), 3, "three per-segment outputs expected");
        let (first_len, second_len) = (seg_lens[0], seg_lens[1]);
        let gap1 = first_len..first_len + pause_frames;
        let gap2 = first_len + pause_frames + second_len
            ..first_len + pause_frames + second_len + pause_frames;
        assert!(
            split_500[gap1.clone()].iter().all(|sample| *sample == 0.0),
            "the first inserted 500 ms gap must be pure silence"
        );
        assert!(
            split_500[gap2.clone()].iter().all(|sample| *sample == 0.0),
            "the second inserted 500 ms gap must be pure silence"
        );
        // Everything outside the two gaps is byte-identical to the 0 ms
        // assembly over the same outputs — order around the gaps included.
        assert_eq!(
            &split_500[..gap1.start],
            &split_0[..gap1.start],
            "audio before the first gap must match the 0 ms assembly"
        );
        assert_eq!(
            &split_500[gap1.end..gap2.start],
            &split_0[first_len..first_len + second_len],
            "second sentence must follow the first gap unchanged"
        );
        assert_eq!(
            &split_500[gap2.end..],
            &split_0[first_len + second_len..],
            "tail after the second gap must match the 0 ms assembly"
        );

        // Legacy path over the same outputs: one joined inference call.
        infer_calls.borrow_mut().clear();
        let legacy = synthesize_phoneme_segments(
            &exact_segments,
            sample_rate,
            &PiperSynthesisSettings {
                sentence_split: false,
                pause_ms: 0,
            },
            &mut infer,
        )
        .expect("legacy mode must assemble");
        assert_eq!(
            infer_calls.borrow().len(),
            1,
            "legacy mode runs exactly one joined inference call"
        );

        if let Some(out_dir) = probe_output_dir() {
            let wav_0 = encode_wav(&split_0, sample_rate, 1).expect("0 ms WAV must encode");
            let wav_500 = encode_wav(&split_500, sample_rate, 1).expect("500 ms WAV must encode");
            let wav_legacy = encode_wav(&legacy, sample_rate, 1).expect("legacy WAV must encode");
            write_probe_artifact(&out_dir, "exacttext_sentence_0ms.wav", &wav_0);
            write_probe_artifact(&out_dir, "exacttext_sentence_500ms.wav", &wav_500);
            write_probe_artifact(&out_dir, "exacttext_legacy.wav", &wav_legacy);
            eprintln!(
                "0 ms: {} frames ({:.2}s), 500 ms: {} frames ({:.2}s), legacy: {} frames ({:.2}s)",
                split_0.len(),
                split_0.len() as f64 / f64::from(sample_rate),
                split_500.len(),
                split_500.len() as f64 / f64::from(sample_rate),
                legacy.len(),
                legacy.len() as f64 / f64::from(sample_rate),
            );
        }

        // ── End-to-end through the engine: settings snapshot drives synthesis ──
        // Task 005: run the engine under a request span like the real pipeline
        // does, so the captured trace also demonstrates the span correlation.
        use tracing::Instrument;
        let engine = LocalModelTts::new(&model_path, &config_path);
        engine.set_synthesis_settings(PiperSynthesisSettings {
            sentence_split: true,
            pause_ms: 500,
        });
        let request_span = tracing::info_span!(
            target: PIPER_DIAG_TARGET,
            "piper_request",
            provider = "probe-local",
            voice = %voice,
            sentence_split = true,
            pause_ms = 500
        );
        let e2e_500 = engine
            .synthesize(PROBE_EXACT_TEXT)
            .instrument(request_span.clone())
            .await
            .expect("end-to-end sentence synthesis must succeed");
        engine.set_synthesis_settings(PiperSynthesisSettings {
            sentence_split: false,
            pause_ms: 0,
        });
        let e2e_legacy = engine
            .synthesize(PROBE_EXACT_TEXT)
            .instrument(request_span.clone())
            .await
            .expect("end-to-end legacy synthesis must succeed");

        let pcm_500 = crate::audio::effects::decode_audio(&e2e_500)
            .expect("end-to-end sentence output must be valid WAV");
        let pcm_legacy = crate::audio::effects::decode_audio(&e2e_legacy)
            .expect("end-to-end legacy output must be valid WAV");
        assert_eq!(pcm_500.sample_rate, sample_rate);
        assert_eq!(pcm_500.channels, 1);
        assert!(pcm_500.frame_count() > 0 && pcm_legacy.frame_count() > 0);
        assert!(
            pcm_500.samples.iter().any(|sample| *sample != 0.0),
            "end-to-end sentence output must contain speech"
        );
        assert!(
            pcm_legacy.samples.iter().any(|sample| *sample != 0.0),
            "end-to-end legacy output must contain speech"
        );
        // The strict length comparison already ran on the memoized outputs;
        // here the e2e check stays at validity/content level: the sentence
        // output must contain at least two INTERNAL (not tail) exact-zero
        // runs of at least the configured pause length. Frame counts are
        // diagnostics only — independent ONNX runs are not comparable.
        let speech_end = pcm_500
            .samples
            .iter()
            .rposition(|sample| *sample != 0.0)
            .expect("speech presence checked above");
        let mut internal_gap_runs = 0usize;
        let mut current_run = 0usize;
        for sample in &pcm_500.samples[..speech_end] {
            if *sample == 0.0 {
                current_run += 1;
            } else {
                if current_run >= pause_frames {
                    internal_gap_runs += 1;
                }
                current_run = 0;
            }
        }
        if current_run >= pause_frames {
            internal_gap_runs += 1;
        }
        assert!(
            internal_gap_runs >= 2,
            "end-to-end sentence output must contain two internal silence gaps >= 500 ms"
        );
        eprintln!(
            "e2e durations (diagnostic, independent ONNX runs): sentence 500 ms = {} frames ({:.2}s), legacy = {} frames ({:.2}s)",
            pcm_500.frame_count(),
            pcm_500.frame_count() as f64 / f64::from(sample_rate),
            pcm_legacy.frame_count(),
            pcm_legacy.frame_count() as f64 / f64::from(sample_rate),
        );
        if let Some(out_dir) = probe_output_dir() {
            write_probe_artifact(&out_dir, "exacttext_e2e_sentence_500ms.wav", &e2e_500);
            write_probe_artifact(&out_dir, "exacttext_e2e_legacy.wav", &e2e_legacy);
        }

        // ── Task 005: verify the real captured piper_diag trace ──
        let captured = diag_buf_string(&diag_buf);
        if let Some(out_dir) = probe_output_dir() {
            write_probe_artifact(&out_dir, "piper-diag-trace.log", captured.as_bytes());
        }
        // Field values render quoted by the fmt layer, hence the inner quotes.
        // The message text is "piper_diag runtime start" (with a space); the
        // assertions below use the stable stage field, not the message string.
        for stage in [
            "stage=\"runtime_start\"",
            "stage=\"phonemized\"",
            "stage=\"inference\"",
            "stage=\"gap_insert\"",
            "stage=\"assembly_summary\"",
            "stage=\"wav_encoded\"",
        ] {
            assert!(
                captured.contains(stage),
                "captured trace must contain {stage}:\n{captured}"
            );
        }
        // Two engine-level e2e runs (sentence 500 ms + legacy) each log a start.
        assert_eq!(
            captured.matches("stage=\"runtime_start\"").count(),
            2,
            "one runtime_start per engine synthesis:\n{captured}"
        );
        // The sentence e2e assembles 3 segments -> 3 inference calls, 2 gaps.
        assert!(
            captured.contains("raw_segment_count=3"),
            "real wrapper must deliver 3 segments for the exact text:\n{captured}"
        );
        assert!(
            captured.contains("inference_calls=3") && captured.contains("gap_count=2"),
            "sentence e2e summary must show 3 calls and 2 gaps:\n{captured}"
        );
        // Correlation: the instrumented e2e runs join the request span.
        assert!(
            captured
                .lines()
                .any(|line| line.contains("runtime_start") && line.contains("piper_request")),
            "engine events must carry the request span under instrumentation:\n{captured}"
        );
        // Privacy: counts only — no user text, no phonemes, pure ASCII.
        assert!(
            captured.is_ascii(),
            "piper_diag trace must stay counts-only ASCII:\n{captured}"
        );
        eprintln!(
            "captured piper_diag events: {} lines",
            captured.lines().count()
        );
    }

    // ── TASK-147: real pre-split probe ──
    //
    // Ignored; run alone in a fresh process with the same env fixtures as
    // `real_model_sentence_probe`:
    //   TTSBARD_PIPER_PROBE_ESPEAK_PARENT — dir containing espeak-ng-data
    //   TTSBARD_PIPER_PROBE_MODEL         — real ONNX model path
    //   TTSBARD_PIPER_PROBE_CONFIG        — its .onnx.json config
    //   TTSBARD_PIPER_PROBE_OUTPUT_DIR    — optional, existing or creatable
    //
    // Proves on the real dependency:
    // (a) the shared runtime phonemization path (`phonemize_provider_text`)
    //     turns the lowercase phrase into two segments with the restored
    //     period, while protected inputs keep their baseline segmentation
    //     byte-for-byte (no new pauses anywhere else);
    // (b) memoized real ONNX outputs give +0/+4410/+22050 zero frames for
    //     0/200/1000 ms pauses on the SAME outputs, post-roll appended once;
    // (c) end-to-end engine runs show 2 inferences (split) vs 1 (legacy)
    //     with the real piper_diag trace and the pause present in the
    //     decoded PCM.

    const PRE_SPLIT_LOWER_RU: &str = "гномы любят хлеб и елки. как же палки копалки";

    /// (text, voice, expected helper cuts, expected final sentences).
    ///
    /// `expected helper cuts` is the LOCAL helper policy (fragment count);
    /// `expected final sentences` is the segmentation the runtime must feed
    /// the model. The two are checked separately because for some shapes
    /// (e.g. a dot before a closing quote) native already ends the clause at
    /// the same place: the helper cut is redundant there, and the sentence
    /// count must NOT grow beyond the native result.
    const PRE_SPLIT_INTENDED: &[(&str, &str, usize, usize)] = &[
        (PRE_SPLIT_LOWER_RU, "ru", 1, 2),
        (
            "гномы любят хле\u{0301}б и елки. как же палки копалки",
            "ru",
            1,
            2,
        ),
        ("версия 1.9.3 вышла. а число 3.14 осталось", "ru", 1, 2),
        (
            "адрес example.ru работает. а завтра проверим снова",
            "ru",
            1,
            2,
        ),
        (
            "в г. москва на ул. ленина тепло. а завтра дождь",
            "ru",
            1,
            2,
        ),
        ("т. е. это пример. а это второй", "ru", 1, 2),
        ("красиво\u{0301}. а дальше нет", "ru", 1, 2),
        ("он сказал «слово.» и замолчал", "ru", 1, 2),
        ("он сказал «слово». и замолчал", "ru", 1, 2),
        ("первое (второе). третье", "ru", 1, 2),
        ("см. ниже). подробнее", "ru", 1, 2),
        ("сайт yo.ru. а завтра проверим", "ru", 1, 2),
        ("gnomes love bread. and neighbors love trees", "en", 1, 2),
    ];

    /// Rows where the helper must add nothing: the new segmentation must be
    /// byte-identical to the unsplit baseline.
    const PRE_SPLIT_PROTECTED: &[(&str, &str)] = &[
        ("Ну... я не знаю", "ru"),
        ("Ему 25. а тебе", "ru"),
        ("Цена пять руб. за штуку.", "ru"),
        ("л. н. толстой писал", "ru"),
        ("А. С. Пушкин писал", "ru"),
        ("адрес example.ru работает", "ru"),
        ("он сказал слово. «Дальше» пошло", "ru"),
        ("первая строка.\nвторая строка", "ru"),
        ("гномы любят хлеб и елки. Как же палки копалки", "ru"),
        ("гномы любят хлеб и елки? как же палки копалки", "ru"),
        ("сказал, что придёт", "ru"),
        ("привет мир", "ru"),
    ];

    /// Longest internal (non-tail) exact-zero run in frames.
    fn longest_internal_zero_run(samples: &[f32]) -> usize {
        let Some(speech_end) = samples.iter().rposition(|sample| *sample != 0.0) else {
            return samples.len();
        };
        let mut longest = 0usize;
        let mut current = 0usize;
        for sample in &samples[..speech_end] {
            if *sample == 0.0 {
                current += 1;
                longest = longest.max(current);
            } else {
                current = 0;
            }
        }
        longest
    }

    #[tokio::test]
    #[ignore = "set TTSBARD_PIPER_PROBE_* env vars (real model + espeak data); run alone in a fresh process"]
    async fn real_model_pre_split_probe() {
        let parent = env::var("TTSBARD_PIPER_PROBE_ESPEAK_PARENT").expect(
            "TTSBARD_PIPER_PROBE_ESPEAK_PARENT must point to a dir containing espeak-ng-data",
        );
        let model_path = env::var("TTSBARD_PIPER_PROBE_MODEL")
            .expect("TTSBARD_PIPER_PROBE_MODEL must point to a real Piper ONNX model");
        let config_path = env::var("TTSBARD_PIPER_PROBE_CONFIG")
            .expect("TTSBARD_PIPER_PROBE_CONFIG must point to its JSON config");
        assert!(PathBuf::from(&model_path).is_file(), "model missing");
        assert!(PathBuf::from(&config_path).is_file(), "config missing");

        let diag_buf = DiagBuf::default();
        let probe_subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("tts_piper_diag=trace"))
            .with_ansi(false)
            .with_writer(diag_buf.clone())
            .finish();
        tracing::subscriber::set_global_default(probe_subscriber)
            .expect("the ignored probe runs alone and must own the global subscriber");

        LocalModelTts::init_espeak_data(Some(PathBuf::from(&parent)));
        let readiness = PiperReadiness::assess_cached();
        assert!(
            readiness.is_ready(),
            "real eSpeak readiness must succeed with the fixture data, got {readiness:?}"
        );

        let config: ModelConfig = {
            let content =
                std::fs::read_to_string(&config_path).expect("probe model config must be readable");
            serde_json::from_str(&content).expect("probe model config must parse")
        };
        let voice = config.espeak.voice.clone();
        let sample_rate = config.audio.sample_rate;
        eprintln!("probe voice={voice} sample_rate={sample_rate}");

        // ── (a) Matrix: intended splits, protected identity, recorded junk ──
        for &(text, row_voice, expected_cuts, expected_sentences) in PRE_SPLIT_INTENDED {
            let (baseline, _) = phonemize_provider_text(text, row_voice, false)
                .unwrap_or_else(|e| panic!("baseline phonemization failed: {e}"));
            let (new_segments, fragments) = phonemize_provider_text(text, row_voice, true)
                .unwrap_or_else(|e| panic!("pre-split phonemization failed: {e}"));
            // Local helper policy: exactly this many fragment boundaries.
            assert_eq!(
                fragments,
                expected_cuts + 1,
                "helper must add exactly {expected_cuts} cut(s): {text:?}"
            );
            // Final segmentation: the expected sentence count, which for
            // quote-adjacent shapes equals the native baseline (the helper
            // cut lands where native already ended the clause).
            assert_eq!(
                new_segments.len(),
                expected_sentences,
                "unexpected sentence count: {text:?}"
            );
            assert!(
                new_segments[0].trim_end().ends_with('.'),
                "the first new segment must keep the restored period: {:?}",
                new_segments[0]
            );
            eprintln!(
                "intended: baseline={} new={} cuts={expected_cuts} expected={expected_sentences} :: {text:?}",
                baseline.len(),
                new_segments.len()
            );
        }
        for (text, row_voice) in PRE_SPLIT_PROTECTED {
            let (baseline, _) = phonemize_provider_text(text, row_voice, false)
                .unwrap_or_else(|e| panic!("baseline phonemization failed: {e}"));
            let (new_segments, fragments) = phonemize_provider_text(text, row_voice, true)
                .unwrap_or_else(|e| panic!("pre-split phonemization failed: {e}"));
            assert_eq!(
                fragments, 1,
                "protected row must not be split by the helper: {text:?}"
            );
            assert_eq!(
                new_segments, baseline,
                "protected row must keep the baseline segmentation byte-for-byte: {text:?}"
            );
            eprintln!("protected: segments={} :: {text:?}", baseline.len());
        }
        for junk in ["", ".", "«.»", "..."] {
            let (segments, fragments) = phonemize_provider_text(junk, "ru", true)
                .unwrap_or_else(|e| panic!("junk phonemization failed for {junk:?}: {e}"));
            eprintln!(
                "junk: {junk:?} -> fragments={fragments} segments={}",
                segments.len()
            );
        }

        // ── (b) Memoized real ONNX: 0/200/1000 ms on the SAME outputs ──
        let mut session = Session::builder()
            .expect("session builder")
            .commit_from_file(&model_path)
            .expect("probe model must load");
        let inference_cfg = config.inference.clone();
        let memo: std::cell::RefCell<HashMap<String, Vec<f32>>> =
            std::cell::RefCell::new(HashMap::new());
        // Two separate counters (TASK-147 probe review): every closure
        // invocation is an assembly request (2 per synthesized run), while
        // only memo misses reach the real ONNX session (2 across ALL three
        // pause variants — the identical per-segment outputs are reused).
        let assembly_requests: std::cell::Cell<usize> = std::cell::Cell::new(0);
        let real_onnx_runs: std::cell::Cell<usize> = std::cell::Cell::new(0);
        let mut infer = |phonemes: &str| -> Result<Vec<f32>, PiperRuntimeError> {
            assembly_requests.set(assembly_requests.get() + 1);
            if let Some(cached) = memo.borrow().get(phonemes) {
                return Ok(cached.clone());
            }
            real_onnx_runs.set(real_onnx_runs.get() + 1);
            let samples = LocalModelTts::run_inference(
                &mut session,
                &config,
                phonemes,
                inference_cfg.noise_scale,
                inference_cfg.length_scale,
                inference_cfg.noise_w,
                None,
            )?;
            memo.borrow_mut()
                .insert(phonemes.to_string(), samples.clone());
            Ok(samples)
        };

        let (segments, fragments) = phonemize_provider_text(PRE_SPLIT_LOWER_RU, &voice, true)
            .expect("matrix phonemization");
        assert_eq!(
            fragments, 2,
            "the lowercase phrase must pre-split into two fragments"
        );
        let post_roll = (sample_rate as usize * 250) / 1000;
        let mut assembled = Vec::new();
        for pause_ms in [0u32, 200, 1000] {
            let requests_before = assembly_requests.get();
            let pcm = synthesize_phoneme_segments(
                &segments,
                sample_rate,
                &PiperSynthesisSettings {
                    sentence_split: true,
                    pause_ms,
                },
                &mut infer,
            )
            .expect("assembly must succeed");
            assert_eq!(
                assembly_requests.get() - requests_before,
                2,
                "each assembly must request exactly 2 segment inferences at pause {pause_ms}"
            );
            assembled.push(pcm);
        }
        assert_eq!(
            real_onnx_runs.get(),
            2,
            "all three pause variants must share the SAME two real ONNX outputs"
        );
        let pcm_0 = assembled[0].clone();
        let pcm_200 = assembled[1].clone();
        let pcm_1000 = assembled[2].clone();
        let pause_200 = piper_pause_frames(sample_rate, 200);
        let pause_1000 = piper_pause_frames(sample_rate, 1000);
        assert_eq!(pause_200, 4410, "200 ms at 22050 Hz = 4410 frames");
        assert_eq!(pause_1000, 22050, "1000 ms at 22050 Hz = 22050 frames");
        assert_eq!(
            pcm_200.len() - pcm_0.len(),
            pause_200,
            "200 ms run adds exactly one pause of frames over the 0 ms run"
        );
        assert_eq!(
            pcm_1000.len() - pcm_0.len(),
            pause_1000,
            "1000 ms run adds exactly one pause of frames over the 0 ms run"
        );
        // Every added frame is silence and sits exactly between the segments.
        let seg_lens: Vec<usize> = {
            let memo_snapshot = memo.borrow();
            segments
                .iter()
                .filter(|s| !s.trim().is_empty())
                .map(|s| memo_snapshot[s.as_str()].len())
                .collect()
        };
        assert_eq!(seg_lens.len(), 2, "two non-empty segments expected");
        let gap = seg_lens[0]..seg_lens[0] + pause_200;
        assert!(
            pcm_200[gap.clone()].iter().all(|sample| *sample == 0.0),
            "the inserted 200 ms gap must be pure silence"
        );
        assert_eq!(
            &pcm_200[..gap.start],
            &pcm_0[..gap.start],
            "audio before the gap must match the 0 ms assembly"
        );
        assert_eq!(
            &pcm_200[gap.end..],
            &pcm_0[seg_lens[0]..],
            "audio after the gap must match the 0 ms assembly"
        );
        let gap_1000 = seg_lens[0]..seg_lens[0] + pause_1000;
        assert!(pcm_1000[gap_1000].iter().all(|sample| *sample == 0.0));
        assert_eq!(
            pcm_0.len(),
            seg_lens[0] + seg_lens[1] + post_roll,
            "0 ms run is segments + exactly one post-roll"
        );
        eprintln!(
            "memoized: 0ms={} 200ms={} (+{}) 1000ms={} (+{}) frames",
            pcm_0.len(),
            pcm_200.len(),
            pcm_200.len() - pcm_0.len(),
            pcm_1000.len(),
            pcm_1000.len() - pcm_0.len()
        );

        // ── (c) End-to-end through the engine ──
        let engine = LocalModelTts::new(&model_path, &config_path);
        engine.set_synthesis_settings(PiperSynthesisSettings {
            sentence_split: true,
            pause_ms: 200,
        });
        let e2e_split = engine
            .synthesize(PRE_SPLIT_LOWER_RU)
            .await
            .expect("end-to-end split synthesis must succeed");
        let pcm_split = crate::audio::effects::decode_audio(&e2e_split)
            .expect("split output must be valid WAV");
        assert_eq!(pcm_split.sample_rate, sample_rate);
        assert_eq!(pcm_split.channels, 1);
        let longest_gap = longest_internal_zero_run(&pcm_split.samples);
        assert!(
            longest_gap >= pause_200,
            "split PCM must contain an internal silence run >= 200 ms, longest {longest_gap}"
        );
        eprintln!(
            "e2e split: frames={} longest internal zero run={longest_gap}",
            pcm_split.frame_count()
        );

        engine.set_synthesis_settings(PiperSynthesisSettings {
            sentence_split: false,
            pause_ms: 0,
        });
        let e2e_legacy = engine
            .synthesize(PRE_SPLIT_LOWER_RU)
            .await
            .expect("end-to-end legacy synthesis must succeed");
        let pcm_legacy = crate::audio::effects::decode_audio(&e2e_legacy)
            .expect("legacy output must be valid WAV");
        assert!(
            pcm_legacy.samples.iter().any(|sample| *sample != 0.0),
            "legacy output must contain speech"
        );
        eprintln!(
            "e2e legacy: frames={} (no inserted silence)",
            pcm_legacy.frame_count()
        );

        // ── Real piper_diag trace assertions ──
        let captured = diag_buf_string(&diag_buf);
        if let Some(out_dir) = probe_output_dir() {
            write_probe_artifact(
                &out_dir,
                "presplit_0ms.wav",
                &encode_wav(&pcm_0, sample_rate, 1).expect("wav 0"),
            );
            write_probe_artifact(
                &out_dir,
                "presplit_200ms.wav",
                &encode_wav(&pcm_200, sample_rate, 1).expect("wav 200"),
            );
            write_probe_artifact(
                &out_dir,
                "presplit_1000ms.wav",
                &encode_wav(&pcm_1000, sample_rate, 1).expect("wav 1000"),
            );
            write_probe_artifact(&out_dir, "presplit_e2e_split_200ms.wav", &e2e_split);
            write_probe_artifact(&out_dir, "presplit_e2e_legacy.wav", &e2e_legacy);
            write_probe_artifact(&out_dir, "presplit-diag-trace.log", captured.as_bytes());
        }
        assert!(
            captured.contains("pre_split_fragments=2"),
            "the phonemized event must report the pre-split fragment count:\n{captured}"
        );
        assert!(
            captured.contains("sentence_split=true") && captured.contains("pause_ms=200"),
            "the split run must log its settings:\n{captured}"
        );
        assert!(
            captured.contains("inference_calls=2") && captured.contains("gap_count=1"),
            "split assembly summary must show 2 calls and 1 gap:\n{captured}"
        );
        assert!(
            captured.contains("stage=\"gap_insert\"") && captured.contains("frames=4410"),
            "the gap insert event must show 4410 silence frames:\n{captured}"
        );
        assert!(
            captured.contains("legacy=true") && captured.contains("inference_calls=1"),
            "legacy assembly summary must show one joined call:\n{captured}"
        );
        assert!(
            captured.contains("diag_version=\"piper_diag-v2\""),
            "the trace must carry the v2 diagnostics marker:\n{captured}"
        );
        assert!(
            captured.is_ascii(),
            "piper_diag trace must stay counts-only ASCII:\n{captured}"
        );
        eprintln!(
            "captured piper_diag events: {} lines",
            captured.lines().count()
        );
    }
}

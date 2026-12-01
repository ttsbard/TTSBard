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

const BOS: char = '^';
const EOS: char = '$';
const PAD: char = '_';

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
    /// Synthesize each non-empty eSpeak segment separately. `false` restores
    /// the pre-146 behavior: join with single spaces, one inference call;
    /// `pause_ms` is ignored but the stored value is kept.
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
fn synthesize_phoneme_segments(
    segments: &[String],
    sample_rate: u32,
    settings: &PiperSynthesisSettings,
    mut infer: impl FnMut(&str) -> Result<Vec<f32>, PiperRuntimeError>,
) -> Result<Vec<f32>, PiperRuntimeError> {
    let mut samples;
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
                samples.extend(std::iter::repeat_n(0.0f32, pause_frames));
            }
            synthesized_any = true;
            samples.extend(infer(segment)?);
        }
    } else {
        let joined = segments.join(" ");
        samples = infer(&joined)?;
    }

    const POST_ROLL_MS: u32 = 250;
    let post_roll_frames = (sample_rate as usize * POST_ROLL_MS as usize) / 1000;
    samples.extend(std::iter::repeat_n(0.0f32, post_roll_frames));
    Ok(samples)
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

    /// Current live synthesis settings (test/inspection helper).
    #[cfg(test)]
    pub fn synthesis_settings(&self) -> PiperSynthesisSettings {
        *self.synthesis_settings.lock().unwrap()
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

        let segments = espeak_rs::text_to_phonemes(text, &voice, None)
            .map_err(|e| format!("Phonemization failed: {}", e))?;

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

        encode_wav(&samples, sample_rate, 1).map_err(|e| format!("Failed to encode WAV: {}", e))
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
        let worker = self.clone();
        let text = text.to_string();
        run_on_blocking_pool(move || worker.synthesize_blocking(&text)).await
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

    #[test]
    fn sentence_mode_runs_one_inference_per_nonempty_segment_in_order() {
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
}

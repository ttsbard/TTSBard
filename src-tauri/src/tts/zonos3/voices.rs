//! Imported WAV voice storage (contract §2.4, §7.2, §8.4).
//!
//! Voices live in a managed directory outside the model package
//! (`<data_root>/voices/zonos3/`, contract Q4), so deleting the model never
//! removes user voices. The store keeps the imported WAV verbatim under
//! `<voice_id>.wav` plus an atomically replaced [`VOICE_INDEX_FILE`] index;
//! imports are copies and nothing here ever touches the user's source file
//! (§7.2). Voice data is never logged: logs carry opaque `voice_id`s and
//! `secret_log`-safe paths only.
//!
//! The frontend never receives store paths: it addresses voices by the
//! stable `voice_id` and reads samples through [`read_wav_bytes`] (task 016
//! wires it into the preview IPC command). [`wav_path`] stays backend-only
//! (`set_speaker_wav` in 006/013).

mod ulid;
mod wav;

use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::types::Zonos3VoiceDto;
use super::{Zonos3Error, Zonos3ErrorCode};

/// Index file of the store, kept next to the `<voice_id>.wav` samples.
pub const VOICE_INDEX_FILE: &str = "voices.json";

/// Schema version of [`VOICE_INDEX_FILE`]; a newer file is ignored rather
/// than misread.
const INDEX_VERSION: u32 = 1;
/// Bound on the imported file size, mirroring the Pocket reference limit;
/// guards the memory of the parser against accidental multi-gigabyte picks.
const MAX_SOURCE_BYTES: u64 = 200 * 1024 * 1024;
/// Display names are free-form but bounded; the UI enforces the same cap.
const MAX_DISPLAY_NAME_CHARS: usize = 200;
/// Fallback name when the source file name carries no usable stem.
const FALLBACK_DISPLAY_NAME: &str = "Голос";

/// Serializes every load-modify-save transaction of this process. The store
/// is one directory shared by all callers, so concurrent imports or a rename
/// racing a delete could otherwise lose updates between `load_index` and
/// `save_index` (same pattern as the Pocket voice store lock).
static STORE_LOCK: Mutex<()> = Mutex::new(());

/// One imported voice (contract §8.4).
///
/// `voice_id` is permanent; `display_name` is freely renameable. The record
/// doubles as the storage schema of the index file, so new fields must stay
/// deserialization-compatible (defaults) or bump [`INDEX_VERSION`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceRecord {
    /// Stable `zv_<ULID>` identifier, independent of file and folder names.
    pub voice_id: String,
    /// User-facing name shown in the voice list.
    pub display_name: String,
    /// Duration of the sample in seconds (after the stereo mixdown).
    pub duration_seconds: f32,
    /// Source sample rate: 44100 or 16000.
    pub sample_rate: u32,
    /// SHA-256 identity of the stored audio: canonical mono f32 samples in
    /// little-endian form (library mixdown). Until the engine computes the
    /// actual speaker embedding (006/013) this content hash is the closest
    /// import-time identity and the future cache-key basis (contract §1.3).
    pub embedding_sha256: String,
}

/// Default store root: `<data_root>/voices/zonos3/` (contract Q4).
///
/// `None` when the data root cannot be resolved (the caller reports its own
/// error); resolution never creates directories.
pub fn default_store_root() -> Option<PathBuf> {
    crate::paths::local_root()
        .ok()
        .map(|root| root.join("voices").join("zonos3"))
}

/// Whether `voice_id` is a canonical `zv_<ULID>` identifier.
pub fn is_valid_voice_id(voice_id: &str) -> bool {
    ulid::is_valid(voice_id)
}

/// Copy a WAV file into the store and return the created record.
///
/// The source is only read: an invalid or unreadable file fails with
/// [`Zonos3ErrorCode::VoiceInvalidWav`] and never modifies the original.
/// Same-name sources and duplicate display names are fine — every import
/// gets a fresh `voice_id`. Persistence failures roll the store back to the
/// previous state and surface as
/// [`Zonos3ErrorCode::VoicePersistenceFailed`].
pub fn import_wav(store_root: &Path, source: &Path) -> Result<VoiceRecord, Zonos3Error> {
    let _guard = STORE_LOCK.lock();
    let mut voices = load_index(store_root);

    // Read + validate the source before touching the store.
    let bytes = read_source(source)?;
    let audio = wav::parse(&bytes)
        .map_err(|detail| Zonos3Error::new(Zonos3ErrorCode::VoiceInvalidWav, detail))?;

    let record = VoiceRecord {
        voice_id: fresh_voice_id(&voices),
        display_name: display_name_from_source(source),
        duration_seconds: audio.samples.len() as f32 / audio.sample_rate as f32,
        sample_rate: audio.sample_rate,
        embedding_sha256: content_hash(&audio.samples),
    };

    // Sample first, index second: a crash in between leaves an orphan file
    // without a record, never a record without a sample.
    let destination = sample_path(store_root, &record.voice_id);
    write_sample(store_root, &destination, &bytes)?;
    voices.push(record.clone());
    if let Err(error) = save_index(store_root, &voices) {
        let _ = std::fs::remove_file(&destination);
        return Err(error);
    }
    Ok(record)
}

/// All stored voices, oldest import first (ULIDs are time-ordered).
pub fn list(store_root: &Path) -> Vec<VoiceRecord> {
    let _guard = STORE_LOCK.lock();
    let mut voices = load_index(store_root);
    voices.sort_by(|left, right| left.voice_id.cmp(&right.voice_id));
    voices
}

/// Change only the `display_name` of a voice (contract §1.3).
///
/// The name is trimmed; an empty or overlong name is a caller bug and fails
/// with [`Zonos3ErrorCode::RuntimeFailed`] (the UI validates earlier).
pub fn rename(
    store_root: &Path,
    voice_id: &str,
    display_name: &str,
) -> Result<VoiceRecord, Zonos3Error> {
    let _guard = STORE_LOCK.lock();
    if !ulid::is_valid(voice_id) {
        return Err(Zonos3Error::new(
            Zonos3ErrorCode::VoiceNotFound,
            format!("unknown voice id shape: {voice_id}"),
        ));
    }
    let cleaned = display_name.trim();
    if cleaned.is_empty() {
        return Err(Zonos3Error::new(
            Zonos3ErrorCode::RuntimeFailed,
            "display_name must not be empty",
        ));
    }
    if cleaned.chars().count() > MAX_DISPLAY_NAME_CHARS {
        return Err(Zonos3Error::new(
            Zonos3ErrorCode::RuntimeFailed,
            format!("display_name exceeds {MAX_DISPLAY_NAME_CHARS} characters"),
        ));
    }

    let mut voices = load_index(store_root);
    let record = voices
        .iter_mut()
        .find(|voice| voice.voice_id == voice_id)
        .ok_or_else(|| unknown_voice(voice_id))?;
    record.display_name = cleaned.to_string();
    let updated = record.clone();
    save_index(store_root, &voices)?;
    Ok(updated)
}

/// Remove a voice: the index record first, then the stored sample (§7.2).
///
/// The user's original WAV is never touched — the store only holds a copy.
/// A sample file that cannot be removed (locked by a reader) leaves a
/// harmless orphan: the record is already gone, so no operation can reach
/// the voice again, and removal is retried best-effort only.
pub fn delete(store_root: &Path, voice_id: &str) -> Result<(), Zonos3Error> {
    let _guard = STORE_LOCK.lock();
    if !ulid::is_valid(voice_id) {
        return Err(unknown_voice(voice_id));
    }
    let mut voices = load_index(store_root);
    let Some(position) = voices.iter().position(|voice| voice.voice_id == voice_id) else {
        return Err(unknown_voice(voice_id));
    };
    voices.remove(position);
    save_index(store_root, &voices)?;

    let sample = sample_path(store_root, voice_id);
    if let Err(error) = std::fs::remove_file(&sample) {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(
                path = %crate::secret_log::safe_path_for_log(&sample),
                error = %error,
                "Failed to remove the stored voice sample; the record is already gone"
            );
        }
    }
    Ok(())
}

/// Stored WAV bytes of a voice for prelistening (contract §2.4 `ready` →
/// `read`).
///
/// This is the path-free preview interface for the frontend: it accepts only
/// a `voice_id`, never a filesystem path, and returns the stored bytes
/// verbatim (the import keeps mono/stereo and 16-bit/f32 exactly as
/// imported). Unknown IDs and missing samples fail with
/// [`Zonos3ErrorCode::VoiceNotFound`].
pub fn read_wav_bytes(store_root: &Path, voice_id: &str) -> Result<Vec<u8>, Zonos3Error> {
    if !ulid::is_valid(voice_id) {
        return Err(unknown_voice(voice_id));
    }
    let sample = sample_path(store_root, voice_id);
    match std::fs::read(&sample) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(unknown_voice(voice_id)),
        Err(error) => {
            tracing::warn!(
                path = %crate::secret_log::safe_path_for_log(&sample),
                error = %error,
                "Failed to read the stored voice sample"
            );
            Err(Zonos3Error::new(
                Zonos3ErrorCode::VoicePersistenceFailed,
                format!("failed to read the stored sample: {error}"),
            ))
        }
    }
}

/// Path of the stored sample inside the store (backend-only: prelistening
/// bytes go through [`read_wav_bytes`], `set_speaker_wav` uses this path in
/// 006/013).
///
/// Total and containment-safe: a non-canonical `voice_id` yields a fixed
/// name inside the store that can never exist (`zv_invalid.wav`), so the
/// result can never point outside the store directory.
pub fn wav_path(store_root: &Path, voice_id: &str) -> PathBuf {
    if ulid::is_valid(voice_id) {
        store_root.join(format!("{voice_id}.wav"))
    } else {
        store_root.join("zv_invalid.wav")
    }
}

/// Internal alias of [`wav_path`] for store operations.
fn sample_path(store_root: &Path, voice_id: &str) -> PathBuf {
    wav_path(store_root, voice_id)
}

/// UI DTO for a record (`available` reflects a readable stored sample).
pub fn dto(record: &VoiceRecord, store_root: &Path) -> Zonos3VoiceDto {
    Zonos3VoiceDto {
        voice_id: record.voice_id.clone(),
        display_name: record.display_name.clone(),
        duration_seconds: record.duration_seconds,
        available: sample_path(store_root, &record.voice_id).is_file(),
    }
}

fn unknown_voice(voice_id: &str) -> Zonos3Error {
    Zonos3Error::new(
        Zonos3ErrorCode::VoiceNotFound,
        format!("voice {voice_id} is not in the store"),
    )
}

/// Read the source file for the import; any failure is an invalid source.
fn read_source(source: &Path) -> Result<Vec<u8>, Zonos3Error> {
    let metadata = std::fs::metadata(source).map_err(|error| {
        Zonos3Error::new(
            Zonos3ErrorCode::VoiceInvalidWav,
            format!("source is unreadable: {error}"),
        )
    })?;
    if !metadata.is_file() {
        return Err(Zonos3Error::new(
            Zonos3ErrorCode::VoiceInvalidWav,
            "source is not a file".to_string(),
        ));
    }
    if metadata.len() > MAX_SOURCE_BYTES {
        return Err(Zonos3Error::new(
            Zonos3ErrorCode::VoiceInvalidWav,
            format!("source exceeds the {MAX_SOURCE_BYTES}-byte limit"),
        ));
    }
    std::fs::read(source).map_err(|error| {
        Zonos3Error::new(
            Zonos3ErrorCode::VoiceInvalidWav,
            format!("source is unreadable: {error}"),
        )
    })
}

/// Default display name from the source file stem, trimmed and bounded.
fn display_name_from_source(source: &Path) -> String {
    let stem = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::trim)
        .unwrap_or_default();
    let mut name: String = stem.chars().take(MAX_DISPLAY_NAME_CHARS).collect();
    if name.is_empty() {
        name = FALLBACK_DISPLAY_NAME.to_string();
    }
    name
}

/// A ULID that is not yet present in the index (collision guard).
fn fresh_voice_id(voices: &[VoiceRecord]) -> String {
    loop {
        let candidate = ulid::generate();
        if voices.iter().all(|voice| voice.voice_id != candidate) {
            return candidate;
        }
    }
}

/// SHA-256 over the canonical mono f32 samples, little-endian.
fn content_hash(samples: &[f32]) -> String {
    let mut hasher = Sha256::new();
    for sample in samples {
        hasher.update(sample.to_le_bytes());
    }
    hex::encode(hasher.finalize())
}

fn write_sample(store_root: &Path, destination: &Path, bytes: &[u8]) -> Result<(), Zonos3Error> {
    std::fs::create_dir_all(store_root).map_err(|error| {
        Zonos3Error::new(
            Zonos3ErrorCode::VoicePersistenceFailed,
            format!("cannot create the voice store directory: {error}"),
        )
    })?;
    crate::config::replace_file_atomically(destination, bytes).map_err(|error| {
        Zonos3Error::new(
            Zonos3ErrorCode::VoicePersistenceFailed,
            format!("cannot write the stored sample: {error}"),
        )
    })
}

/// Parse `voices.json`; a missing, corrupted or newer file means an empty
/// store (same policy as the Pocket preference file).
///
/// A corrupted index loses the records but not the samples; imports after it
/// rewrite the file from scratch. Orphan adoption of sample files without
/// records is deliberately out of scope for v1.
fn load_index(store_root: &Path) -> Vec<VoiceRecord> {
    let path = store_root.join(VOICE_INDEX_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            tracing::warn!(
                path = %crate::secret_log::safe_path_for_log(&path),
                error = %error,
                "Failed to read the zonos3 voice index"
            );
            return Vec::new();
        }
    };
    match serde_json::from_str::<VoiceIndex>(&text) {
        Ok(index) if index.version <= INDEX_VERSION => index.voices,
        Ok(index) => {
            tracing::warn!(
                version = index.version,
                "Unsupported zonos3 voice index version; ignoring it"
            );
            Vec::new()
        }
        Err(error) => {
            tracing::warn!(
                path = %crate::secret_log::safe_path_for_log(&path),
                error = %error,
                "Ignoring a corrupted zonos3 voice index"
            );
            Vec::new()
        }
    }
}

/// Replace the index atomically; the store root must already exist.
fn save_index(store_root: &Path, voices: &[VoiceRecord]) -> Result<(), Zonos3Error> {
    let index = VoiceIndex {
        version: INDEX_VERSION,
        voices: voices.to_vec(),
    };
    let text = serde_json::to_string_pretty(&index).map_err(|error| {
        Zonos3Error::new(
            Zonos3ErrorCode::VoicePersistenceFailed,
            format!("cannot serialize the voice index: {error}"),
        )
    })?;
    let path = store_root.join(VOICE_INDEX_FILE);
    crate::config::replace_file_atomically(&path, text.as_bytes()).map_err(|error| {
        tracing::warn!(
            path = %crate::secret_log::safe_path_for_log(&path),
            error = %error,
            "Atomic zonos3 voice index save failed"
        );
        Zonos3Error::new(
            Zonos3ErrorCode::VoicePersistenceFailed,
            format!("cannot persist the voice index: {error}"),
        )
    })
}

/// On-disk schema of [`VOICE_INDEX_FILE`].
#[derive(Debug, Serialize, Deserialize)]
struct VoiceIndex {
    version: u32,
    voices: Vec<VoiceRecord>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tts::zonos3::voices::wav::wav_bytes;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "ttsbard-zonos3-voices-{}-{}-{name}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    /// Canonical mono 16-bit WAV bytes.
    fn pcm16_mono(sample_rate: u32, samples: &[i16]) -> Vec<u8> {
        let mut data = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            data.extend_from_slice(&sample.to_le_bytes());
        }
        wav_bytes(1, sample_rate, 1, 16, &data)
    }

    /// Canonical interleaved float32 WAV bytes.
    fn f32_wav(sample_rate: u32, channels: u16, samples: &[f32]) -> Vec<u8> {
        let mut data = Vec::with_capacity(samples.len() * 4);
        for sample in samples {
            data.extend_from_slice(&sample.to_le_bytes());
        }
        wav_bytes(3, sample_rate, channels, 32, &data)
    }

    fn write_source(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn import_mono(store: &Path, sources: &Path, name: &str, samples: &[i16]) -> VoiceRecord {
        let source = write_source(sources, name, &pcm16_mono(44100, samples));
        import_wav(store, &source).expect("import must succeed")
    }

    /// A well-formed but unknown identifier.
    fn unknown_id() -> String {
        ulid::generate()
    }

    #[test]
    fn import_stores_sample_and_persists_across_restart() {
        let store = temp_dir("store-restart");
        let sources = temp_dir("sources-restart");
        // 4410 samples at 44100 Hz = exactly 0.1 s.
        let samples: Vec<i16> = (0..4410).map(|i| ((i % 100) * 100) as i16).collect();
        let original = write_source(&sources, "запись один.wav", &pcm16_mono(44100, &samples));

        let record = import_wav(&store, &original).expect("import must succeed");
        assert!(is_valid_voice_id(&record.voice_id));
        assert_eq!(record.display_name, "запись один");
        assert!((record.duration_seconds - 0.1).abs() < 1e-6);
        assert_eq!(record.sample_rate, 44100);
        assert_eq!(record.embedding_sha256.len(), 64);
        assert!(record
            .embedding_sha256
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));

        // The store keeps an exact copy under the stable ID.
        let sample = wav_path(&store, &record.voice_id);
        assert!(sample.parent().unwrap().starts_with(&store));
        assert_eq!(std::fs::read(&sample).unwrap(), pcm16_mono(44100, &samples));
        assert_eq!(
            read_wav_bytes(&store, &record.voice_id).unwrap(),
            pcm16_mono(44100, &samples)
        );
        assert!(dto(&record, &store).available);
        assert_eq!(dto(&record, &store).duration_seconds, 0.1);

        // A "restart" is just a fresh load from disk; the index on disk is
        // the only state, so the record must survive it unchanged.
        let reloaded = list(&store);
        assert_eq!(reloaded, vec![record.clone()]);
        let index_text = std::fs::read_to_string(store.join(VOICE_INDEX_FILE)).unwrap();
        assert!(index_text.contains(&record.voice_id));
        assert_eq!(
            serde_json::from_str::<VoiceIndex>(&index_text)
                .unwrap()
                .voices,
            vec![record]
        );

        std::fs::remove_dir_all(&store).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn invalid_sources_are_rejected_without_store_changes_or_original_damage() {
        let store = temp_dir("store-invalid");
        let sources = temp_dir("sources-invalid");
        let mut truncated = pcm16_mono(44100, &[1, 2, 3, 4]);
        truncated.truncate(truncated.len() - 3);
        let cases: Vec<Vec<u8>> = vec![
            b"not a riff wave at all".to_vec(),
            truncated,
            pcm16_mono(22050, &[1, 2, 3]),
            wav_bytes(1, 44100, 1, 8, &[0; 4]),
            pcm16_mono(44100, &[]),
        ];
        for (index, bytes) in cases.iter().enumerate() {
            let source = write_source(&sources, &format!("bad-{index}.wav"), bytes);
            let before = std::fs::read(&source).unwrap();

            let error = import_wav(&store, &source).expect_err("invalid WAV must fail");

            assert_eq!(error.code(), Zonos3ErrorCode::VoiceInvalidWav);
            assert_eq!(error.code().as_str(), "zonos3.voice_invalid_wav");
            assert!(
                !error.message().contains("bad-"),
                "message must stay path-free: {:?}",
                error.message()
            );
            assert_eq!(list(&store), Vec::new(), "store must stay empty");
            assert!(
                !store.join(VOICE_INDEX_FILE).exists(),
                "a failed import must not create the index"
            );
            assert_eq!(
                std::fs::read(&source).unwrap(),
                before,
                "the original file must stay untouched"
            );
        }

        // A missing and a non-file source are the same user-visible error.
        let missing = import_wav(&store, &sources.join("nope.wav")).unwrap_err();
        assert_eq!(missing.code(), Zonos3ErrorCode::VoiceInvalidWav);
        let directory = import_wav(&store, &sources).unwrap_err();
        assert_eq!(directory.code(), Zonos3ErrorCode::VoiceInvalidWav);
        assert_eq!(list(&store), Vec::new());

        std::fs::remove_dir_all(&store).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn same_names_and_duplicate_display_names_get_distinct_voices() {
        let store = temp_dir("store-duplicates");
        let left = temp_dir("sources-left");
        let right = temp_dir("sources-right");
        // Same file name in two folders, different audio.
        let first = import_mono(&store, &left, "voice.wav", &[100, 200, 300]);
        let second = import_mono(&store, &right, "voice.wav", &[-100, -200, -300]);
        assert_ne!(first.voice_id, second.voice_id);
        assert_ne!(first.embedding_sha256, second.embedding_sha256);

        // Imports derive the name from the file stem.
        assert_eq!(first.display_name, "voice");
        assert_eq!(second.display_name, "voice");

        // Display names are free-form: duplicates are allowed and the IDs
        // stay the only identity.
        let renamed = rename(&store, &second.voice_id, "voice.wav").unwrap();
        assert_eq!(renamed.display_name, "voice.wav");
        assert_eq!(renamed.voice_id, second.voice_id);
        let voices = list(&store);
        assert_eq!(voices.len(), 2);
        assert_eq!(voices[0].voice_id, first.voice_id);
        assert_eq!(voices[0].display_name, "voice");
        assert_eq!(voices[1].display_name, "voice.wav");
        assert_ne!(voices[0].voice_id, voices[1].voice_id);

        std::fs::remove_dir_all(&store).ok();
        std::fs::remove_dir_all(&left).ok();
        std::fs::remove_dir_all(&right).ok();
    }

    #[test]
    fn rename_trims_and_survives_restart_but_rejects_bad_names_and_ids() {
        let store = temp_dir("store-rename");
        let sources = temp_dir("sources-rename");
        let record = import_mono(&store, &sources, "old.wav", &[1, 2, 3]);

        let renamed = rename(&store, &record.voice_id, "  Новое имя  ").unwrap();
        assert_eq!(renamed.display_name, "Новое имя");
        assert_eq!(
            renamed,
            VoiceRecord {
                voice_id: record.voice_id.clone(),
                display_name: "Новое имя".to_string(),
                duration_seconds: record.duration_seconds,
                sample_rate: record.sample_rate,
                embedding_sha256: record.embedding_sha256.clone(),
            }
        );
        // Only the name changed: the ID, the sample and the rest are intact.
        assert!(wav_path(&store, &record.voice_id).is_file());
        assert_eq!(list(&store)[0].display_name, "Новое имя");

        for bad_name in ["", "   ", &"длинное ".repeat(30)] {
            let error = rename(&store, &record.voice_id, bad_name).unwrap_err();
            assert_eq!(error.code(), Zonos3ErrorCode::RuntimeFailed);
            // A rejected rename leaves the stored name in place.
            assert_eq!(list(&store)[0].display_name, "Новое имя");
        }

        let foreign = unknown_id();
        assert_eq!(
            rename(&store, &foreign, "что угодно").unwrap_err().code(),
            Zonos3ErrorCode::VoiceNotFound
        );
        assert_eq!(
            rename(&store, "../escape", "x").unwrap_err().code(),
            Zonos3ErrorCode::VoiceNotFound
        );

        std::fs::remove_dir_all(&store).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn missing_and_malformed_ids_are_rejected_and_cannot_escape_the_store() {
        let store = temp_dir("store-escape");
        let sources = temp_dir("sources-escape");
        let record = import_mono(&store, &sources, "safe.wav", &[1, 2, 3]);

        // Unknown but well-formed: explicit not-found, no side effects.
        let foreign = unknown_id();
        assert_eq!(
            read_wav_bytes(&store, &foreign).unwrap_err().code(),
            Zonos3ErrorCode::VoiceNotFound
        );
        assert_eq!(
            delete(&store, &foreign).unwrap_err().code(),
            Zonos3ErrorCode::VoiceNotFound
        );
        assert_eq!(list(&store).len(), 1);

        // Malformed shapes — including traversal attempts — are rejected
        // before any path is built.
        let mutated = format!("{}/", &record.voice_id[..ulid::VOICE_ID_LEN - 1]);
        for hostile in [
            "",
            "zv_..",
            "../victim.wav",
            "..\\victim.wav",
            "zv_/../../../victim.wav",
            "zv_0123456789ABCDEFGHJKMNPQRSTVW/..",
            // A real ID with a swapped-out final character: same length, but
            // the separator can never pass the alphabet check.
            mutated.as_str(),
        ] {
            assert_eq!(
                read_wav_bytes(&store, hostile).unwrap_err().code(),
                Zonos3ErrorCode::VoiceNotFound,
                "read must reject {hostile:?}"
            );
            assert_eq!(
                delete(&store, hostile).unwrap_err().code(),
                Zonos3ErrorCode::VoiceNotFound,
                "delete must reject {hostile:?}"
            );
            assert_eq!(list(&store).len(), 1, "nothing must be deleted");
        }

        // Whatever the ID, the resolved path stays inside the store.
        for hostile in ["../victim", "zv_../../victim", "C:\\victim.wav", ""] {
            let path = wav_path(&store, hostile);
            assert_eq!(path.parent(), Some(store.as_path()));
            assert_eq!(path.extension(), Some("wav".as_ref()));
            assert!(!path.exists(), "fallback path must not exist");
        }
        assert_eq!(
            wav_path(&store, &record.voice_id),
            store.join(format!("{}.wav", record.voice_id))
        );

        std::fs::remove_dir_all(&store).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn delete_removes_record_and_sample_but_never_the_original() {
        let store = temp_dir("store-delete");
        let sources = temp_dir("sources-delete");
        let record = import_mono(&store, &sources, "оригинал.wav", &[7, 8, 9, 10]);
        let original = sources.join("оригинал.wav");
        let original_bytes = std::fs::read(&original).unwrap();

        delete(&store, &record.voice_id).expect("delete must succeed");
        assert_eq!(list(&store), Vec::new());
        assert!(!wav_path(&store, &record.voice_id).exists());
        assert_eq!(
            read_wav_bytes(&store, &record.voice_id).unwrap_err().code(),
            Zonos3ErrorCode::VoiceNotFound
        );
        // The user's source file is untouched.
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
        // Deleting again is an explicit not-found, not a silent success.
        assert_eq!(
            delete(&store, &record.voice_id).unwrap_err().code(),
            Zonos3ErrorCode::VoiceNotFound
        );

        std::fs::remove_dir_all(&store).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    /// Contract §7.2: a voice occupied by an active synthesis or a preview
    /// read is removed immediately — the store only holds a copy, and the
    /// record must disappear so no new request can pick it.
    #[test]
    fn delete_of_a_busy_voice_removes_the_record_at_once() {
        let store = temp_dir("store-busy");
        let sources = temp_dir("sources-busy");
        let record = import_mono(&store, &sources, "busy.wav", &[5, 6, 7]);
        let sample = wav_path(&store, &record.voice_id);
        // A reader holding the sample (preview or set_speaker_wav).
        let open = std::fs::File::open(&sample).unwrap();

        delete(&store, &record.voice_id).expect("delete must not wait for readers");
        assert_eq!(list(&store), Vec::new());
        assert_eq!(
            read_wav_bytes(&store, &record.voice_id).unwrap_err().code(),
            Zonos3ErrorCode::VoiceNotFound
        );
        drop(open);
        assert!(
            !sample.exists(),
            "the sample must be gone once the reader closed it"
        );

        std::fs::remove_dir_all(&store).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn corrupted_index_is_ignored_and_store_stays_usable() {
        let store = temp_dir("store-corrupt");
        let sources = temp_dir("sources-corrupt");
        let first = import_mono(&store, &sources, "first.wav", &[1, 1, 1]);
        std::fs::write(store.join(VOICE_INDEX_FILE), "{not json").unwrap();

        assert_eq!(list(&store), Vec::new(), "corrupt index reads as empty");

        // The store keeps working: a new import rewrites the index cleanly.
        let second = import_mono(&store, &sources, "second.wav", &[2, 2, 2]);
        let voices = list(&store);
        assert_eq!(voices, vec![second.clone()]);
        assert_ne!(first.voice_id, second.voice_id);

        // A future-version index is ignored the same way, not misread.
        std::fs::write(
            store.join(VOICE_INDEX_FILE),
            r#"{"version": 99, "voices": []}"#,
        )
        .unwrap();
        assert_eq!(list(&store), Vec::new());

        std::fs::remove_dir_all(&store).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn f32_and_stereo_sources_keep_shape_and_distinct_identity() {
        let store = temp_dir("store-formats");
        let sources = temp_dir("sources-formats");

        let float = write_source(&sources, "float.wav", &f32_wav(16000, 1, &[0.5, -0.5]));
        let record = import_wav(&store, &float).unwrap();
        assert_eq!(record.sample_rate, 16000);
        assert!((record.duration_seconds - 2.0 / 16000.0).abs() < 1e-7);

        // Stereo 44100: the stored copy stays stereo for the preview; the
        // duration counts frames, and the identity hash uses the mixdown.
        let mut stereo_samples = Vec::new();
        for i in 0..4410 {
            stereo_samples.push(i as f32 * 0.5);
            stereo_samples.push(i as f32 * 0.25);
        }
        let stereo = write_source(&sources, "стерео.wav", &f32_wav(44100, 2, &stereo_samples));
        let stereo_record = import_wav(&store, &stereo).unwrap();
        assert_eq!(stereo_record.sample_rate, 44100);
        assert!((stereo_record.duration_seconds - 0.1).abs() < 1e-6);
        assert_eq!(
            read_wav_bytes(&store, &stereo_record.voice_id).unwrap(),
            f32_wav(44100, 2, &stereo_samples),
            "the stored copy must stay verbatim"
        );
        assert_ne!(record.embedding_sha256, stereo_record.embedding_sha256);

        // Mono f32 at the same rate: different samples and a different
        // hash than the stereo mixdown.
        let mut mono_samples = Vec::with_capacity(4410);
        for i in 0..4410 {
            mono_samples.push(i as f32 * 0.5);
        }
        let mono = write_source(&sources, "mono.wav", &f32_wav(44100, 1, &mono_samples));
        let mono_record = import_wav(&store, &mono).unwrap();
        assert_ne!(mono_record.embedding_sha256, stereo_record.embedding_sha256);
        assert_ne!(record.voice_id, stereo_record.voice_id);

        std::fs::remove_dir_all(&store).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn default_store_root_sits_under_the_data_root() {
        let root = default_store_root().expect("the data root resolves in tests");
        assert!(root.ends_with(std::path::Path::new("voices").join("zonos3")));
        assert!(root.is_absolute(), "the data root must be absolute");
    }
}

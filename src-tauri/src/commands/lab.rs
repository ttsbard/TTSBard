//! IPC surface for the Lab panel (TASK-130).
//!
//! Persistence of the modular Lab settings, the managed storage of chosen
//! sound files (ROADMAP-148) and the local-output preview of a cue. Cues and
//! previews play through a validated local output (the speaker device or the
//! system default) only — the virtual microphone is refused explicitly and
//! VBAN is never consulted.
//!
//! Managed storage: a picked file is decoded first, then copied into
//! `sounds/background-input/` under the effective data root; the original
//! name and the relative managed path are stored. Any failure keeps the
//! previous selection, and only confirmed app-owned copies inside the managed
//! directory are ever deleted — user sources and legacy absolute paths stay.

use crate::config::{
    is_managed_sound_path, managed_sound_file_name, LabSettings, SettingsManager,
    MANAGED_SOUNDS_DIR,
};
use cpal::traits::DeviceTrait;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Manager, State};
use tracing::{debug, warn};

/// Preview stop slot: starting a new preview cancels the previous one.
struct PreviewState {
    stop_flag: Arc<AtomicBool>,
}

impl PreviewState {
    fn new() -> Self {
        Self {
            stop_flag: Arc::new(AtomicBool::new(false)),
        }
    }
}

fn preview_state() -> &'static Mutex<PreviewState> {
    static STATE: OnceLock<Mutex<PreviewState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(PreviewState::new()))
}

/// Swap in a fresh stop flag for a new preview and cancel the old playback.
fn next_preview_stop_flag() -> Result<Arc<AtomicBool>, String> {
    let mut guard = preview_state()
        .lock()
        .map_err(|e| format!("Ошибка блокировки плеера: {}", e))?;
    guard.stop_flag.store(true, Ordering::SeqCst);
    let next = Arc::new(AtomicBool::new(false));
    guard.stop_flag = Arc::clone(&next);
    Ok(next)
}

/// Validate a cue id from the frontend; `lab_sound_*` codes localize on the
/// frontend without raw backend text.
fn parse_cue_kind(cue: &str) -> Result<&'static str, String> {
    match cue.trim() {
        "ready" => Ok("ready"),
        "done" => Ok("done"),
        _ => Err("lab_sound_unknown_cue".to_string()),
    }
}

/// Read the current Lab settings from the manager (sync snapshot); the
/// anyhow error fits the persist_blocking closure signature.
fn load_lab(manager: &SettingsManager) -> anyhow::Result<LabSettings> {
    Ok(manager.load()?.lab)
}

/// Merge a `save_lab_settings` payload into the stored Lab section: only the
/// fields the panel edits through this command — the two enable switches and
/// the common volume — are taken from the payload. The sound selections
/// (`path`/`display_name`) stay as stored: they are owned exclusively by
/// `lab_pick_sound`/`lab_reset_sound`, so a save racing a delayed
/// `settings-changed` on the frontend cannot resurrect a stale selection
/// whose managed copy is already deleted.
fn merge_saved_fields(mut stored: LabSettings, incoming: LabSettings) -> LabSettings {
    let incoming = incoming.background_input;
    let background = &mut stored.background_input;
    background.ready.enabled = incoming.ready.enabled;
    background.done.enabled = incoming.done.enabled;
    background.volume_percent = incoming.volume_percent;
    stored
}

/// Content hash of a copied file: FNV-1a, rendered as 16 hex digits. Not a
/// security primitive — only a stable name part so repeated picks of the same
/// file keep one copy and different files differ.
fn content_hash_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    format!("{hash:016x}")
}

/// Whether any cue of the current settings still references `path`.
fn managed_copy_still_in_use(lab: &LabSettings, path: &str) -> bool {
    let normalized = path.trim();
    [&lab.background_input.ready, &lab.background_input.done]
        .iter()
        .any(|cue| cue.path.as_deref().map(str::trim) == Some(normalized))
}

/// Best-effort delete of a confirmed app-owned managed copy. Legacy absolute
/// paths and anything outside the managed directory are never touched.
fn delete_managed_copy_if_unused(lab: &LabSettings, path: &str) {
    if let Ok(root) = crate::paths::data_root() {
        delete_managed_copy_at_root(lab, path, &root);
    }
}

/// Pure-root variant of [`delete_managed_copy_if_unused`] for tests.
fn delete_managed_copy_at_root(lab: &LabSettings, path: &str, root: &Path) {
    if !is_managed_sound_path(path) || managed_copy_still_in_use(lab, path) {
        return;
    }
    let full = root.join(path.trim());
    match std::fs::remove_file(&full) {
        Ok(()) => debug!(
            path = %crate::secret_log::safe_path_for_log(&full),
            "Removed an unused managed lab sound copy"
        ),
        Err(e) => warn!(
            path = %crate::secret_log::safe_path_for_log(&full),
            error = %e,
            "Failed to remove an unused managed lab sound copy"
        ),
    }
}

/// Copy a picked file into the managed storage. Returns the relative path of
/// the managed copy. The decode check has already happened by the time this
/// runs; copy failures keep the previous selection untouched.
fn copy_into_managed_storage(cue: &str, source: &str) -> Result<String, String> {
    let bytes = std::fs::read(source).map_err(|_| "lab_sound_file_unreadable".to_string())?;
    let extension = Path::new(source)
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .unwrap_or_default();
    let relative = format!(
        "{MANAGED_SOUNDS_DIR}/{}",
        managed_sound_file_name(cue, &extension, &content_hash_hex(&bytes))
    );
    let Ok(root) = crate::paths::data_root() else {
        return Err("lab_sound_storage_unavailable".to_string());
    };
    let target = root.join(&relative);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("lab_sound_storage_unavailable: {e}"))?;
    }
    // Write through a temp file so a failed copy cannot leave a half-written
    // managed copy under the final name.
    let mut temp = target.clone();
    temp.as_mut_os_string().push(".part");
    std::fs::write(&temp, &bytes).map_err(|e| format!("lab_sound_storage_unavailable: {e}"))?;
    std::fs::rename(&temp, &target).map_err(|e| format!("lab_sound_storage_unavailable: {e}"))?;
    debug!(
        cue,
        managed = %crate::secret_log::safe_path_for_log(&target),
        "Lab sound copied into managed storage"
    );
    Ok(relative)
}

/// Persist the panel-editable fields of the Lab section: the enable switches
/// and the common volume come from the payload, the sound selections stay as
/// stored (see [`merge_saved_fields`]). Future Lab experiments reuse this
/// command or add their own beside it — background-input settings stay
/// untouched.
#[tauri::command]
pub async fn save_lab_settings(
    settings: LabSettings,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<(), String> {
    super::persist_blocking(settings_manager.inner(), move |manager| {
        let stored = load_lab(manager)?;
        manager.set_lab_settings(merge_saved_fields(stored, settings).sanitized())
    })
    .await
    .map_err(|e| format!("Не удалось сохранить настройки Lab: {}", e))?;

    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Pick a sound file for one cue (ROADMAP-148): decode the original, copy it
/// into the managed storage under the data root, store the relative path plus
/// the original name and free the cue's previous managed copy once the new
/// selection is confirmed. Any failure returns before any settings mutation,
/// so the previous selection stays. On success the relative managed path is
/// returned so the frontend can sync its local state immediately instead of
/// waiting for `settings-changed` with the previous selection still applied.
#[tauri::command]
pub async fn lab_pick_sound(
    cue: String,
    path: String,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<String, String> {
    let cue = parse_cue_kind(&cue)?;
    let source = path.trim().to_string();
    if source.is_empty() {
        return Err("lab_sound_file_unreadable".to_string());
    }
    // Проверка декодированием до любой работы с хранилищем и настройками —
    // вместе с копированием на blocking-потоке, чтобы не задерживать runtime.
    let managed_cue = cue.to_string();
    let managed_source = source.clone();
    let copied = tauri::async_runtime::spawn_blocking(move || {
        let decode_probe = AtomicBool::new(false);
        crate::audio::prepare_local_cue_source(&decode_probe, &managed_source)
            .map_err(|failure| format!("lab_sound_{}", failure.as_str()))?;
        copy_into_managed_storage(&managed_cue, &managed_source)
    })
    .await
    .map_err(|e| format!("lab_sound_thread_failed: {e}"))??;

    let display_name = Path::new(&source)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| "lab_sound_file_unreadable".to_string())?;
    let managed_path = copied.clone();
    let pick_cue = cue.to_string();
    // The closure returns the cue's previously referenced path so the freed
    // managed copy can be deleted after the save is confirmed.
    let previous_copy: Option<String> =
        super::persist_blocking(settings_manager.inner(), move |manager| {
            let mut lab = load_lab(manager)?;
            let slot = match pick_cue.as_str() {
                "ready" => &mut lab.background_input.ready,
                _ => &mut lab.background_input.done,
            };
            let enabled = slot.enabled;
            let previous = slot.path.clone();
            *slot = crate::config::LabSoundCue {
                enabled,
                path: Some(copied.clone()),
                display_name: Some(display_name.clone()),
            };
            manager.set_lab_settings(lab.sanitized())?;
            Ok(previous)
        })
        .await
        .map_err(|e| format!("Не удалось сохранить настройки Lab: {}", e))?;

    // The new selection is confirmed: the previous managed copy (if any and
    // unused by the other cue) is deleted after the successful save.
    if let Some(previous) = previous_copy {
        let lab = load_lab(&settings_manager).map_err(|e| e.to_string())?;
        delete_managed_copy_if_unused(&lab, &previous);
    }
    super::emit_settings_changed(&app_handle);
    Ok(managed_path)
}

/// Reset one cue back to the built-in sound: the selection fields are cleared,
/// the settings are persisted and only then the confirmed app-owned managed
/// copy is removed (when the other cue does not reference it). The enable
/// switch is preserved, legacy absolute paths and user sources stay on disk.
#[tauri::command]
pub async fn lab_reset_sound(
    cue: String,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<(), String> {
    let cue = parse_cue_kind(&cue)?;
    let reset_cue = cue.to_string();
    // The closure returns the previously referenced path; the freed managed
    // copy is deleted only after the reset save is confirmed.
    let freed_copy: Option<String> =
        super::persist_blocking(settings_manager.inner(), move |manager| {
            let mut lab = load_lab(manager)?;
            let slot = match reset_cue.as_str() {
                "ready" => &mut lab.background_input.ready,
                _ => &mut lab.background_input.done,
            };
            let previous = slot.path.clone();
            slot.path = None;
            slot.display_name = None;
            manager.set_lab_settings(lab.sanitized())?;
            Ok(previous)
        })
        .await
        .map_err(|e| format!("Не удалось сохранить настройки Lab: {}", e))?;

    if let Some(previous) = freed_copy {
        let lab = load_lab(&settings_manager).map_err(|e| e.to_string())?;
        delete_managed_copy_if_unused(&lab, &previous);
    }
    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Preview a cue sound chosen in the Lab panel (ROADMAP-148). The source is
/// resolved from the current settings — the built-in sound for an empty
/// selection, a managed copy or a legacy file otherwise — and played on the
/// validated local output with the common Lab volume. The final output is
/// validated before any file work: a device matching the virtual microphone,
/// an obvious virtual system default or an unavailable device is refused with
/// a stable `lab_sound_*` code. A repeated call stops the previous preview; a
/// cancelled playback (stop, reset, file change, leaving the Lab) is a silent
/// success, not an error.
#[tauri::command]
pub async fn lab_preview_sound(cue: String, app_handle: AppHandle) -> Result<(), String> {
    let cue = parse_cue_kind(&cue)?;
    let (source, output) = {
        let state = app_handle
            .try_state::<crate::state::AppState>()
            .ok_or_else(|| "lab_sound_device_unavailable".to_string())?;
        let cache = state.settings_cache.read();
        let slot = match cue {
            "ready" => &cache.lab.background_input.ready,
            _ => &cache.lab.background_input.done,
        };
        let source = crate::capture::cues::resolve_cue_sound_source(cue, slot.path.as_deref());
        let output = crate::capture::cues::resolve_cue_output(&app_handle)
            .map_err(|failure| format!("lab_sound_{}", failure.as_str()))?;
        (source, output)
    };
    debug!(cue, device_name = ?output.device.name().ok(), "Lab sound preview requested");
    let stop_flag = next_preview_stop_flag()?;
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let prepared = match &source {
            crate::capture::cues::CueSoundSource::File(path) => {
                crate::audio::prepare_local_cue_source(&stop_flag, path)?
            }
            crate::capture::cues::CueSoundSource::Embedded(bytes) => {
                crate::audio::prepare_embedded_cue_source(&stop_flag, bytes)?
            }
        };
        crate::audio::play_prepared_cue_source(&stop_flag, prepared, &output.device, output.volume)
    })
    .await
    .map_err(|e| format!("lab_sound_thread_failed: {e}"))?;

    match outcome {
        Err(crate::audio::LocalCueError::Cancelled) => Ok(()),
        Err(failure) => Err(format!("lab_sound_{}", failure.as_str())),
        Ok(()) => Ok(()),
    }
}

/// Stop the current Lab preview playback.
#[tauri::command]
pub fn lab_stop_preview() -> Result<(), String> {
    let guard = preview_state()
        .lock()
        .map_err(|e| format!("Ошибка блокировки плеера: {}", e))?;
    guard.stop_flag.store(true, Ordering::SeqCst);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MANAGED_SOUNDS_DIR;

    #[test]
    fn preview_stop_flag_swap_cancels_previous_playback() {
        let first = next_preview_stop_flag().unwrap();
        let second = next_preview_stop_flag().unwrap();
        assert!(first.load(Ordering::SeqCst));
        assert!(!second.load(Ordering::SeqCst));
    }

    #[test]
    fn cue_kind_parses_only_ready_and_done() {
        assert_eq!(parse_cue_kind("ready").unwrap(), "ready");
        assert_eq!(parse_cue_kind(" done ").unwrap(), "done");
        assert!(parse_cue_kind("other").is_err());
        assert!(parse_cue_kind("").is_err());
    }

    #[test]
    fn content_hash_is_stable_and_differs_per_content() {
        let a = content_hash_hex(b"ready-bytes");
        assert_eq!(a, content_hash_hex(b"ready-bytes"));
        assert_ne!(a, content_hash_hex(b"done-bytes"));
        assert_eq!(a.len(), 16);
    }

    #[test]
    fn managed_copy_in_use_checks_both_cues_after_mutation() {
        let shared = format!("{MANAGED_SOUNDS_DIR}/ready-1a2b.wav");
        let mut lab = LabSettings::default();
        lab.background_input.ready.path = Some(shared.clone());
        assert!(managed_copy_still_in_use(&lab, &shared));
        lab.background_input.ready.path = None;
        assert!(!managed_copy_still_in_use(&lab, &shared));
    }

    /// Пользователь правит переключатели и громкость до прихода
    /// `settings-changed`: в payload остаются устаревшие выделения, включая
    /// уже удалённую managed-копию. Мердж берёт из payload только
    /// переключатели и громкость, выделения остаются из хранилища.
    #[test]
    fn lab_save_merge_takes_only_switches_and_volume() {
        let mut stored = LabSettings::default();
        stored.background_input.ready.enabled = true;
        stored.background_input.ready.path =
            Some("sounds/background-input/ready-1a2b3c4d5e6f7a8b.wav".to_string());
        stored.background_input.ready.display_name = Some("ready.wav".to_string());
        // Legacy-абсолютный путь второго сигнала тоже не трогается.
        stored.background_input.done.path = Some(r"D:\Sounds\legacy.mp3".to_string());
        stored.background_input.done.display_name = None;
        stored.background_input.volume_percent = 55;

        let mut incoming = LabSettings::default();
        incoming.background_input.ready = crate::config::LabSoundCue {
            enabled: false,
            // Устаревший путь удалённой managed-копии не воскресает.
            path: Some("sounds/background-input/removed-9c8d7e6f5a4b3c2d.wav".to_string()),
            display_name: Some("removed.wav".to_string()),
        };
        incoming.background_input.done.enabled = true;
        incoming.background_input.volume_percent = 40;

        let merged = merge_saved_fields(stored, incoming).sanitized();
        assert!(!merged.background_input.ready.enabled);
        assert_eq!(
            merged.background_input.ready.path.as_deref(),
            Some("sounds/background-input/ready-1a2b3c4d5e6f7a8b.wav")
        );
        assert_eq!(
            merged.background_input.ready.display_name.as_deref(),
            Some("ready.wav")
        );
        assert!(merged.background_input.done.enabled);
        assert_eq!(
            merged.background_input.done.path.as_deref(),
            Some(r"D:\Sounds\legacy.mp3")
        );
        assert_eq!(merged.background_input.done.display_name, None);
        assert_eq!(merged.background_input.volume_percent, 40);
    }

    /// Громкость из payload санитизируется, как и при прямом сохранении.
    #[test]
    fn lab_save_merge_sanitizes_volume_from_payload() {
        let mut incoming = LabSettings::default();
        incoming.background_input.volume_percent = 255;
        incoming.background_input.ready.enabled = true;
        let merged = merge_saved_fields(LabSettings::default(), incoming).sanitized();
        assert!(merged.background_input.ready.enabled);
        assert_eq!(merged.background_input.ready.path, None);
        assert_eq!(merged.background_input.volume_percent, 100);
    }

    /// Удаление затрагивает только подтверждённые собственные копии: legacy
    /// абсолютный путь и путь, на который ссылается второй сигнал, остаются.
    #[test]
    fn deletion_skips_legacy_paths_and_shared_copies() {
        let dir = std::env::temp_dir().join(format!(
            "ttsbard-lab-cmd-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join(MANAGED_SOUNDS_DIR)).unwrap();
        let legacy = dir.join("legacy.wav");
        std::fs::write(&legacy, b"keep").unwrap();
        let shared_rel = format!("{MANAGED_SOUNDS_DIR}/shared-1a2b.wav");
        let shared = dir.join(&shared_rel);
        std::fs::write(&shared, b"keep").unwrap();

        // Legacy-путь не удаляется никогда.
        let mut lab = LabSettings::default();
        lab.background_input.done.path = Some(legacy.to_string_lossy().into_owned());
        delete_managed_copy_at_root(&lab, legacy.to_string_lossy().as_ref(), &dir);
        assert!(legacy.exists(), "a legacy user file must stay");

        // Копия, на которую ссылается другой сигнал, остаётся.
        lab.background_input.ready.path = Some(shared_rel.clone());
        delete_managed_copy_at_root(&lab, &shared_rel, &dir);
        assert!(shared.exists(), "a copy in use by the other cue must stay");

        // Свободная управляемая копия удаляется.
        lab.background_input.ready.path = None;
        delete_managed_copy_at_root(&lab, &shared_rel, &dir);
        assert!(!shared.exists(), "an unused managed copy must be removed");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lab_sound_cue_keeps_defaults_for_legacy_profiles() {
        let cue: crate::config::LabSoundCue =
            serde_json::from_str(r#"{"enabled":true,"path":null}"#).unwrap();
        assert_eq!(cue.display_name, None);
    }
}

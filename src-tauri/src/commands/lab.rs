//! IPC surface for the Lab panel (TASK-130) plus the «Занять очередь в
//! разговоре» command (TASK-131).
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
//! The turn-taking clip (TASK-131) shares the same managed directory under
//! its own `turn-taking-` name prefix and never mixes with the `ready`/`done`
//! selections.
//!
//! The turn-taking battle call (`fire_turn_taking`) sends the clip through
//! the regular speech tract (`PlaybackManager`) with the enabled speech
//! outputs and their volumes. It never writes to the audio cache, history or
//! a TTS provider; reading and decoding the file happen on a background
//! worker, never in a keyboard hook or a shortcut callback.

use crate::config::{
    is_managed_sound_path, managed_sound_file_name, LabSettings, SettingsManager,
    TurnTakingSettings, MANAGED_SOUNDS_DIR,
};
use crate::playback::{EnqueueOutcome, PlaybackManager, TURN_TAKING_CLIP_ID_PREFIX};
use cpal::traits::DeviceTrait;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Manager, State};
use tracing::{debug, info, warn};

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
/// fields the panel edits through this command — the two enable switches, the
/// turn-taking switch and the common volume — are taken from the payload. The
/// sound selections (`path`/`display_name`) stay as stored: they are owned
/// exclusively by the pick/reset commands, so a save racing a delayed
/// `settings-changed` on the frontend cannot resurrect a stale selection
/// whose managed copy is already deleted.
fn merge_saved_fields(mut stored: LabSettings, incoming: LabSettings) -> LabSettings {
    let turn_taking_enabled = incoming.turn_taking.enabled;
    let incoming = incoming.background_input;
    let background = &mut stored.background_input;
    background.ready.enabled = incoming.ready.enabled;
    background.done.enabled = incoming.done.enabled;
    background.volume_percent = incoming.volume_percent;
    stored.turn_taking.enabled = turn_taking_enabled;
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

/// Whether any cue of the current settings — or the turn-taking clip — still
/// references `path`.
fn managed_copy_still_in_use(lab: &LabSettings, path: &str) -> bool {
    let normalized = path.trim();
    [&lab.background_input.ready, &lab.background_input.done]
        .iter()
        .any(|cue| cue.path.as_deref().map(str::trim) == Some(normalized))
        || lab.turn_taking.path.as_deref().map(str::trim) == Some(normalized)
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
    copy_bytes_into_managed_storage(cue, &bytes, source)
}

/// Copy already-read bytes into the managed storage under the data root. The
/// bytes are the same ones the caller validated, so what was checked is
/// exactly what gets stored (ревью 002: выбор клипа проверяется тем же
/// декодером, что боевой вызов, и на тех же байтах). A failed rename removes
/// the temp file, so no orphan copy is left behind.
fn copy_bytes_into_managed_storage(
    cue: &str,
    bytes: &[u8],
    source: &str,
) -> Result<String, String> {
    let extension = Path::new(source)
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .unwrap_or_default();
    let relative = format!(
        "{MANAGED_SOUNDS_DIR}/{}",
        managed_sound_file_name(cue, &extension, &content_hash_hex(bytes))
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
    let write_result = std::fs::write(&temp, bytes);
    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("lab_sound_storage_unavailable: {e}"));
    }
    if let Err(e) = std::fs::rename(&temp, &target) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("lab_sound_storage_unavailable: {e}"));
    }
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
    // Снимок настроек в короткой области: guard кэша освобождается до второго
    // чтения (ревью 002). resolve_cue_output снова читает тот же
    // parking_lot::RwLock, а он отдаёт чтение ждущему писателю — guard,
    // доживший до второго чтения, означал бы взаимную блокировку при
    // одновременном обновлении настроек.
    let source = {
        let state = app_handle
            .try_state::<crate::state::AppState>()
            .ok_or_else(|| "lab_sound_device_unavailable".to_string())?;
        let cache = state.settings_cache.read();
        let slot = match cue {
            "ready" => &cache.lab.background_input.ready,
            _ => &cache.lab.background_input.done,
        };
        crate::capture::cues::resolve_cue_sound_source(cue, slot.path.as_deref())
    };
    // Выход резолвится после снятия guard'а: защита от виртуального
    // микрофона и VBAN сохраняется, но без вложенного чтения кэша.
    let output = crate::capture::cues::resolve_cue_output(&app_handle)
        .map_err(|failure| format!("lab_sound_{}", failure.as_str()))?;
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

// ==================== Занять очередь в разговоре (TASK-131) ====================

/// Managed-copy name prefix of the turn-taking clip: the same managed
/// directory as the Lab cues, never mixed with the `ready`/`done` names.
const TURN_TAKING_CUE: &str = "turn-taking";

/// Display text of the clip inside the regular playback queue/`current` readout.
/// The clip carries no editor text; this marker is the only visible trace.
const TURN_TAKING_QUEUE_TEXT: &str = "Занять очередь в разговоре";

/// Monotonic part of the clip's playback id: two conscious presses never dedup
/// against each other, and the non-UUID id keeps the speech queue untouched.
/// Префикс общий с [`crate::playback`]: повтор транспорта и старт-лог
/// распознают клип по нему.
static TURN_TAKING_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Resolve the stored turn-taking clip path against the data root. A managed
/// relative path joins the root; a legacy absolute path is kept as is. `None`
/// means the command has no playable clip.
fn resolve_turn_taking_source(path: Option<&str>) -> Option<String> {
    let path = path.map(str::trim).filter(|p| !p.is_empty())?;
    if is_managed_sound_path(path) {
        let root = crate::paths::data_root().ok()?;
        return Some(root.join(path).to_string_lossy().into_owned());
    }
    Some(path.to_string())
}

/// Проверка клипа тем же декодером, что при боевом вызове (ревью 002):
/// `decode_audio` полностью декодирует байты в PCM, а Rodio Decoder
/// (`prepare_local_cue_source`) создаётся лениво — заголовок без полезных
/// сэмплов он пропускает, и его набор форматов не обязан совпадать с
/// боевым. Проверка одинаковым декодером делает множества форматов выбора
/// и вызова совпадающими по построению. Пустой PCM тоже отказ: клип без
/// сэмплов не звучит никогда. Код ошибки совпадает с категориями
/// `lab_sound_*`, знакомыми фронтенду.
fn validate_turn_taking_clip_bytes(bytes: &[u8]) -> Result<(), &'static str> {
    let audio = crate::audio::decode_audio(bytes).map_err(|_| "lab_sound_decode_failed")?;
    if audio.samples.is_empty() {
        return Err("lab_sound_decode_failed");
    }
    Ok(())
}

/// Pick a clip file for the turn-taking command: decode the original, copy it
/// into the managed storage under the data root and store the relative path
/// plus the original name. Any failure returns before any settings mutation,
/// so the previous selection stays; the freed previous copy is deleted only
/// after the new selection is confirmed. The enable switch is preserved.
#[tauri::command]
pub async fn lab_turn_taking_pick_sound(
    path: String,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<String, String> {
    let source = path.trim().to_string();
    if source.is_empty() {
        return Err("lab_sound_file_unreadable".to_string());
    }
    // Проверка тем же декодером, что при боевом вызове, на тех же байтах,
    // которые будут сохранены, — до любой работы с хранилищем и настройками
    // (ревью 002). Ошибка оставляет прошлую рабочую запись и исходник
    // пользователя нетронутыми и не оставляет бесхозной копии. Работа на
    // blocking-потоке, чтобы не задерживать runtime.
    let managed_source = source.clone();
    let copied = tauri::async_runtime::spawn_blocking(move || {
        let bytes =
            std::fs::read(&managed_source).map_err(|_| "lab_sound_file_unreadable".to_string())?;
        validate_turn_taking_clip_bytes(&bytes).map_err(str::to_string)?;
        copy_bytes_into_managed_storage(TURN_TAKING_CUE, &bytes, &managed_source)
    })
    .await
    .map_err(|e| format!("lab_sound_thread_failed: {e}"))??;

    let display_name = Path::new(&source)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| "lab_sound_file_unreadable".to_string())?;
    let managed_path = copied.clone();
    // The closure returns the previously referenced path so the freed managed
    // copy can be deleted after the save is confirmed.
    let previous_copy: Option<String> =
        super::persist_blocking(settings_manager.inner(), move |manager| {
            let mut lab = load_lab(manager)?;
            let previous = lab.turn_taking.path.clone();
            lab.turn_taking = TurnTakingSettings {
                enabled: lab.turn_taking.enabled,
                path: Some(copied),
                display_name: Some(display_name),
            };
            manager.set_lab_settings(lab.sanitized())?;
            Ok(previous)
        })
        .await
        .map_err(|e| format!("Не удалось сохранить настройки Lab: {}", e))?;

    // The new selection is confirmed: the previous managed copy (if any and
    // unused) is deleted after the successful save.
    if let Some(previous) = previous_copy {
        let lab = load_lab(&settings_manager).map_err(|e| e.to_string())?;
        delete_managed_copy_if_unused(&lab, &previous);
    }
    super::emit_settings_changed(&app_handle);
    Ok(managed_path)
}

/// Reset the turn-taking clip: the selection fields are cleared and the
/// settings are persisted; only then the confirmed app-owned managed copy is
/// removed. The enable switch is preserved, the user's original file and
/// legacy absolute paths stay on disk. There is no built-in sound: a cleared
/// clip simply stays silent until a new file is picked.
#[tauri::command]
pub async fn lab_turn_taking_reset_sound(
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<(), String> {
    // The closure returns the previously referenced path; the freed managed
    // copy is deleted only after the reset save is confirmed.
    let freed_copy: Option<String> =
        super::persist_blocking(settings_manager.inner(), move |manager| {
            let mut lab = load_lab(manager)?;
            let previous = lab.turn_taking.path.clone();
            lab.turn_taking.path = None;
            lab.turn_taking.display_name = None;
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

/// Preview the turn-taking clip in the Lab panel: the clip resolves like the
/// battle call but plays only on the validated local output (the speaker
/// device or the system default) — a device matching the virtual microphone
/// is refused, VBAN and the virtual microphone are never consulted. The
/// preview volume is full scale: the section has no volume control, and the
/// battle call follows the speech volume instead. A repeated call stops the
/// previous preview; a cancelled playback is a silent success.
#[tauri::command]
pub async fn lab_turn_taking_preview_sound(app_handle: AppHandle) -> Result<(), String> {
    // Снимок источника в короткой области: guard кэша настроек освобождается
    // до второго чтения (ревью 002). resolve_cue_output снова читает тот же
    // parking_lot::RwLock — писатель, вставший между чтениями, при живом
    // guard'е дал бы взаимную блокировку.
    let source = {
        let state = app_handle
            .try_state::<crate::state::AppState>()
            .ok_or_else(|| "lab_sound_device_unavailable".to_string())?;
        let cache = state.settings_cache.read();
        resolve_turn_taking_source(cache.lab.turn_taking.path.as_deref())
            .ok_or_else(|| "turn_taking_no_clip".to_string())?
    };
    // Выход резолвится после снятия guard'а: предпросмотр по-прежнему идёт
    // только в проверенные локальные динамики, виртуальный микрофон и VBAN
    // не затрагиваются.
    let output = crate::capture::cues::resolve_cue_output(&app_handle)
        .map_err(|failure| format!("lab_sound_{}", failure.as_str()))?;
    let device = output.device;
    debug!(device_name = ?device.name().ok(), "Turn-taking preview requested");
    let stop_flag = next_preview_stop_flag()?;
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let prepared = crate::audio::prepare_local_cue_source(&stop_flag, &source)?;
        crate::audio::play_prepared_cue_source(&stop_flag, prepared, &device, 1.0)
    })
    .await
    .map_err(|e| format!("lab_sound_thread_failed: {e}"))?;

    match outcome {
        Err(crate::audio::LocalCueError::Cancelled) => Ok(()),
        Err(failure) => Err(format!("lab_sound_{}", failure.as_str())),
        Ok(()) => Ok(()),
    }
}

/// One pending battle call: everything the background worker needs, resolved
/// under one short read of the settings cache so the keyboard event source
/// never blocks on file or device work.
struct TurnTakingJob {
    id: String,
    source_path: String,
    speaker: Option<crate::audio::OutputConfig>,
    mic: Option<crate::audio::OutputConfig>,
    vban_gain: Option<f32>,
    playback: Arc<PlaybackManager>,
}

/// Гейт «хоть один выход речи включён» (ревью 002): спикер уже отражает свой
/// переключатель (`None` — выключен), микрофон считается только при
/// включённом переключателе и настроенном непустом устройстве —
/// eligible-кандидат ([`crate::commands::tts_pipeline::replay_output_configs`])
/// бывает `Some` и при выключенном переключателе, живой гейт остаётся на
/// фактическом старте, VBAN — по собственному флагу. Когда все выходы
/// выключены, клип не занимает очередь: слушателей нет ни на одном выходе.
fn has_any_enabled_output(
    speaker: Option<&crate::audio::OutputConfig>,
    mic_candidate: Option<&crate::audio::OutputConfig>,
    mic_enabled: bool,
    vban_enabled: bool,
) -> bool {
    let mic_configured = mic_candidate
        .and_then(|mic| mic.device_id.as_deref())
        .is_some_and(|id| !id.trim().is_empty());
    speaker.is_some() || (mic_enabled && mic_configured) || vban_enabled
}

/// Resolve the current turn-taking job from the settings cache: the gate
/// (`enabled` + a non-empty path), the resolved clip source and the standard
/// speech output configuration (`replay_output_configs`: speaker follows the
/// current switch, the virtual microphone is the eligible candidate gated
/// live at start, VBAN carries the speech DSP-gain). `None` — the command
/// must stay silent (disabled, no clip, unresolvable source or no possible
/// output).
fn resolve_turn_taking_job(app: &AppHandle) -> Option<TurnTakingJob> {
    let state = app.try_state::<crate::state::AppState>()?;
    let playback_state = app.try_state::<crate::commands::playback::PlaybackState>()?;
    let settings = state.settings_cache.read();
    let configured = &settings.lab.turn_taking;
    if !configured.is_configured() {
        debug!(
            target: "turn_taking",
            enabled = configured.enabled,
            has_path = configured.path.is_some(),
            "Turn-taking fire ignored: not configured"
        );
        return None;
    }
    let source_path = match resolve_turn_taking_source(configured.path.as_deref()) {
        Some(path) => path,
        None => {
            warn!(target: "turn_taking", "Turn-taking fire ignored: the managed copy is unresolvable");
            return None;
        }
    };
    let (speaker, mic, vban_gain) = crate::commands::tts_pipeline::replay_output_configs(
        &settings.audio,
        &settings.audio_effects,
    );
    let mic_enabled = settings.audio.virtual_mic_enabled;
    let vban_enabled = settings.audio.vban.enabled;
    drop(settings);

    // Не включать выходы автоматически: когда ни один выход речи не включён
    // (нет динамиков, микрофон выключен или без устройства, VBAN выключен),
    // клип ставить в тракт бессмысленно — он занял бы очередь без единого
    // слушателя (ревью 002). Для принятого клипа микрофон остаётся
    // eligible-кандидатом: включённость проверяет живой гейт на фактическом
    // старте, поэтому переключение при ожидании в очереди работает.
    if !has_any_enabled_output(speaker.as_ref(), mic.as_ref(), mic_enabled, vban_enabled) {
        warn!(target: "turn_taking", "Turn-taking fire ignored: no speech output is enabled");
        return None;
    }

    Some(TurnTakingJob {
        id: format!(
            "{TURN_TAKING_CLIP_ID_PREFIX}{}",
            TURN_TAKING_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ),
        source_path,
        speaker,
        mic,
        vban_gain,
        playback: Arc::clone(&playback_state.0),
    })
}

/// Battle call of the «Занять очередь в разговоре» command (TASK-131): play
/// the configured clip through the regular speech tract.
///
/// Called from the global-shortcut handler and the intercept dispatcher —
/// both keyboard-adjacent, so this function only reads the settings cache and
/// spawns: the file read and the decode run on a blocking worker thread and
/// the enqueue lands on the regular `PlaybackManager` queue with the ordinary
/// pause/stop/order rules. The clip is never cached for replay, never sent to
/// a TTS provider, history or chat.
///
/// Диагностика задержки (ревью 002): три записи в логе `turn_taking`,
/// связанные по `id` клипа — запрос (здесь, при нажатии), результат
/// постановки (`enqueue_latency_ms` — время до постановки в очередь, не до
/// звука) и старт первого выхода (`start_latency_ms`, playback.rs, от
/// передачи фразы аудиопотоку). В логе нет ни текста, ни пути к файлу, ни
/// нажатых клавиш.
pub fn fire_turn_taking(app_handle: &AppHandle) {
    let Some(job) = resolve_turn_taking_job(app_handle) else {
        return;
    };
    let fired = std::time::Instant::now();
    debug!(target: "turn_taking", id = %job.id, "Turn-taking clip requested");
    tauri::async_runtime::spawn(async move {
        let path = job.source_path.clone();
        let decoded = tauri::async_runtime::spawn_blocking(move || {
            let bytes = std::fs::read(&path).map_err(|_| "file_unreadable")?;
            crate::audio::decode_audio(&bytes).map_err(|_| "decode_failed")
        })
        .await;
        let audio = match decoded {
            Ok(Ok(audio)) => audio,
            Ok(Err(code)) => {
                warn!(target: "turn_taking", id = %job.id, code, "Turn-taking clip dropped before enqueue");
                return;
            }
            Err(e) => {
                warn!(target: "turn_taking", id = %job.id, error = %e, "Turn-taking decode task failed");
                return;
            }
        };
        let outcome = job.playback.enqueue_without_cache(
            job.id.clone(),
            TURN_TAKING_QUEUE_TEXT.to_string(),
            audio,
            job.speaker.clone(),
            job.mic.clone(),
            job.vban_gain,
        );
        // Время до постановки: название явное, потому что «Started» здесь —
        // «стала текущей и передана аудиопотоку», а не «звучит». О фактическом
        // старте сообщает playback.rs после обработки аудиопотоком.
        let enqueue_latency_ms = u64::try_from(fired.elapsed().as_millis()).unwrap_or(u64::MAX);
        match outcome {
            EnqueueOutcome::Started => {
                info!(target: "turn_taking", id = %job.id, enqueue_latency_ms, tract = "free", "Turn-taking clip enqueued on a free tract; the audible start is pending on the audio thread");
            }
            EnqueueOutcome::Queued => {
                info!(target: "turn_taking", id = %job.id, enqueue_latency_ms, tract = "busy", "Turn-taking clip enqueued behind active speech; the start waits for the queue");
            }
            EnqueueOutcome::Rejected => {
                warn!(target: "turn_taking", id = %job.id, enqueue_latency_ms, tract = "rejected", "Turn-taking clip rejected: playback queue is full");
            }
        }
    });
}

/// Gate helper for the main-window-local turn-taking shortcut: only fires when
/// no background-input capture session owns the keyboard and the main window
/// itself is focused.
fn should_trigger_local_turn_taking(capture_active: bool, main_window_focused: bool) -> bool {
    !capture_active && main_window_focused
}

/// Trigger the turn-taking clip from a main-window-local hotkey
/// (ROADMAP-149, stage 2). Uses [`fire_turn_taking`] with its enable/clip/output
/// gates and never opens preview or passes a file path from the frontend.
#[tauri::command]
pub fn lab_turn_taking_trigger_local(app_handle: AppHandle) {
    let main_focused = app_handle
        .get_webview_window("main")
        .and_then(|w| w.is_focused().ok())
        .unwrap_or(false);
    if !should_trigger_local_turn_taking(crate::capture::is_active(), main_focused) {
        return;
    }
    fire_turn_taking(&app_handle);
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

    /// Управляемая копия клипа «Занять очередь» тоже защищает файл от
    /// преждевременного удаления и считается ссылкой при замене сигнала.
    #[test]
    fn managed_copy_in_use_checks_turn_taking_clip() {
        let clip = format!("{MANAGED_SOUNDS_DIR}/turn-taking-1a2b.wav");
        let mut lab = LabSettings::default();
        lab.turn_taking.path = Some(clip.clone());
        assert!(managed_copy_still_in_use(&lab, &clip));
        lab.turn_taking.path = None;
        assert!(!managed_copy_still_in_use(&lab, &clip));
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
        stored.turn_taking.enabled = false;
        stored.turn_taking.path =
            Some("sounds/background-input/turn-taking-3c4d5e6f7a8b1a2b.mp3".to_string());
        stored.turn_taking.display_name = Some("one-sec.mp3".to_string());

        let mut incoming = LabSettings::default();
        incoming.background_input.ready = crate::config::LabSoundCue {
            enabled: false,
            // Устаревший путь удалённой managed-копии не воскресает.
            path: Some("sounds/background-input/removed-9c8d7e6f5a4b3c2d.wav".to_string()),
            display_name: Some("removed.wav".to_string()),
        };
        incoming.background_input.done.enabled = true;
        incoming.background_input.volume_percent = 40;
        // Переключатель turn_taking берётся из payload, выделение — из хранилища.
        incoming.turn_taking.enabled = true;
        incoming.turn_taking.path =
            Some("sounds/background-input/removed-9c8d7e6f5a4b3c2d.wav".to_string());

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
        assert!(
            merged.turn_taking.enabled,
            "the turn-taking switch comes from the payload"
        );
        assert_eq!(
            merged.turn_taking.path,
            Some("sounds/background-input/turn-taking-3c4d5e6f7a8b1a2b.mp3".to_string()),
            "the stale payload path must not overwrite the stored selection"
        );
        // Выключенный переключатель сохранения не воскрешает выделение.
        let mut stored_off = LabSettings::default();
        stored_off.turn_taking.enabled = true;
        stored_off.turn_taking.path = Some("sounds/background-input/turn-taking-1a2b.wav".into());
        let incoming_off = LabSettings::default();
        let merged_off = merge_saved_fields(stored_off, incoming_off).sanitized();
        assert!(!merged_off.turn_taking.enabled);
        assert_eq!(
            merged_off.turn_taking.path.as_deref(),
            Some("sounds/background-input/turn-taking-1a2b.wav"),
            "the stored selection stays as-is"
        );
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

    // ── Занять очередь в разговоре (TASK-131) ──

    /// Источник клипа: управляемая копия решается против корня данных, legacy
    /// абсолютный путь остаётся как есть, пустое/отсутствующее значение —
    /// `None` (команда молчит).
    #[test]
    fn turn_taking_source_resolves_managed_legacy_and_empty() {
        assert_eq!(resolve_turn_taking_source(None), None);
        assert_eq!(resolve_turn_taking_source(Some("")), None);
        assert_eq!(resolve_turn_taking_source(Some("   ")), None);
        assert_eq!(
            resolve_turn_taking_source(Some(r"C:\Sounds\one-sec.wav")),
            Some(r"C:\Sounds\one-sec.wav".to_string()),
            "a legacy absolute selection keeps its old meaning"
        );
        let managed = resolve_turn_taking_source(Some(
            "sounds/background-input/turn-taking-1a2b3c4d5e6f7a8b.wav",
        ))
        .expect("managed copy resolves");
        assert!(
            managed.contains("background-input"),
            "managed copy must resolve under the data root: {managed}"
        );
        // Обход каталогов не является управляемой копией и не решается.
        assert_eq!(
            resolve_turn_taking_source(Some("../sounds/background-input/x.wav")),
            Some("../sounds/background-input/x.wav".to_string())
        );
    }

    /// Копия клипа получает собственный префикс в общем управляемом каталоге —
    /// не смешивается с `ready`/`done`.
    #[test]
    fn turn_taking_copy_keeps_its_own_prefix() {
        assert_eq!(
            managed_sound_file_name(TURN_TAKING_CUE, "wav", "1a2b3c4d5e6f7a8b"),
            "turn-taking-1a2b3c4d5e6f7a8b.wav"
        );
        assert_ne!(
            managed_sound_file_name(TURN_TAKING_CUE, "wav", "1a2b"),
            managed_sound_file_name("ready", "wav", "1a2b")
        );
    }

    /// Идентификатор фразы не является UUID: очередь речи, история и повтор
    /// его не трогают, а последовательность делает два осознанных нажатия
    /// разными записями очереди. Префикс совпадает с playback-константой,
    /// по которой повтор транспорта и старт-лог узнают клип.
    #[test]
    fn turn_taking_ids_are_unique_and_not_uuids() {
        let a = format!(
            "{TURN_TAKING_CLIP_ID_PREFIX}{}",
            TURN_TAKING_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let b = format!(
            "{TURN_TAKING_CLIP_ID_PREFIX}{}",
            TURN_TAKING_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        assert_ne!(a, b);
        assert!(uuid::Uuid::parse_str(&a).is_err());
        assert!(a.starts_with(crate::playback::TURN_TAKING_CLIP_ID_PREFIX));
    }

    // ── Проверка клипа тем же декодером, что при боевом вызове (ревью 002) ──

    /// Минимальный валидный WAV (PCM16, моно 8 кГц, 16 сэмплов).
    fn tiny_valid_wav_bytes() -> Vec<u8> {
        let sample_rate = 8000u32;
        let samples: Vec<i16> = (0..16).map(|i| (i as i16) * 100).collect();
        let data_len = (samples.len() * 2) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    /// WAV с заголовком, но без данных: провал декодирования боевого вызова
    /// или пустой PCM — выбор отклоняется в обоих случаях.
    fn header_only_wav_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&36u32.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&8000u32.to_le_bytes());
        bytes.extend_from_slice(&16000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes
    }

    #[test]
    fn turn_taking_clip_validation_accepts_valid_wav_mp3_and_ogg() {
        assert!(
            validate_turn_taking_clip_bytes(&tiny_valid_wav_bytes()).is_ok(),
            "a valid wav must decode to non-empty PCM"
        );
        // Реальный mp3 из ресурсов приложения.
        const TEST_MP3: &[u8] = include_bytes!("../assets/test_sound.mp3");
        assert!(
            validate_turn_taking_clip_bytes(TEST_MP3).is_ok(),
            "a valid mp3 must decode to non-empty PCM"
        );
        // Реальный ogg/vorbis из тестовых данных: выбор и боевой вызов теперь
        // декодируют одним и тем же декодером, поэтому формат не может
        // пройти выбор и не прозвучать.
        const OGG: &[u8] = include_bytes!("../tts/testdata/silero-vorbis.ogg");
        assert!(
            validate_turn_taking_clip_bytes(OGG).is_ok(),
            "a valid ogg must decode to non-empty PCM"
        );
    }

    #[test]
    fn turn_taking_clip_validation_rejects_empty_and_corrupt_files() {
        assert_eq!(
            validate_turn_taking_clip_bytes(b""),
            Err("lab_sound_decode_failed"),
            "an empty file must be rejected"
        );
        assert_eq!(
            validate_turn_taking_clip_bytes(b"definitely not an audio file"),
            Err("lab_sound_decode_failed"),
            "a corrupt file must be rejected"
        );
    }

    #[test]
    fn turn_taking_clip_validation_rejects_header_only_wav() {
        // Rodio-зонд первой итерации пропускал такой файл (Decoder создаётся
        // лениво); боевой декодер либо падает, либо даёт пустой PCM — выбор
        // должен отклонить оба исхода до замены настройки.
        assert_eq!(
            validate_turn_taking_clip_bytes(&header_only_wav_bytes()),
            Err("lab_sound_decode_failed"),
            "a header without samples must be rejected"
        );
    }

    #[test]
    fn turn_taking_clip_validation_rejects_corrupt_flac() {
        // Реального flac-фикстуры в репозитории нет; мусор с магическими
        // байтами FLAC проверяет путь отказа probe — то же декодирование
        // отклонит повреждённый flac при выборе.
        let mut fake_flac = Vec::new();
        fake_flac.extend_from_slice(b"fLaC");
        fake_flac.extend_from_slice(&[0u8, 1, 2, 3]);
        assert_eq!(
            validate_turn_taking_clip_bytes(&fake_flac),
            Err("lab_sound_decode_failed")
        );
    }

    // ── Гейт «хоть один выход речи включён» (ревью 002) ──

    fn speaker_cfg() -> Option<crate::audio::OutputConfig> {
        Some(crate::audio::OutputConfig {
            device_id: None,
            volume: 1.0,
        })
    }

    fn mic_cfg(device: Option<&str>) -> Option<crate::audio::OutputConfig> {
        Some(crate::audio::OutputConfig {
            device_id: device.map(str::to_string),
            volume: 1.0,
        })
    }

    #[test]
    fn output_gate_counts_only_enabled_outputs() {
        // Сохранённый, но выключенный микрофон не считается: кандидат есть,
        // а переключатель выключен — очередь не занимаем.
        assert!(!has_any_enabled_output(
            None,
            mic_cfg(Some("mic_x")).as_ref(),
            false,
            false
        ));
        // Включённый микрофон без устройства — тоже нет.
        assert!(!has_any_enabled_output(None, None, true, false));
        // Пустой идентификатор устройства приравнивается к «нет устройства».
        assert!(!has_any_enabled_output(
            None,
            mic_cfg(Some("  ")).as_ref(),
            true,
            false
        ));
        // Только динамики, только микрофон, только VBAN — каждый случай
        // даёт хотя бы один слушатель и занимает очередь.
        assert!(has_any_enabled_output(
            speaker_cfg().as_ref(),
            None,
            false,
            false
        ));
        assert!(has_any_enabled_output(
            None,
            mic_cfg(Some("mic_x")).as_ref(),
            true,
            false
        ));
        assert!(has_any_enabled_output(None, None, false, true));
        // Все выходы выключены — клип молчит.
        assert!(!has_any_enabled_output(None, None, false, false));
    }

    /// Переключение микрофона при ожидании: принятый клип сохраняет
    /// eligible-кандидата независимо от переключателя на момент вызова
    /// (`replay_output_configs`), а живой гейт на фактическом старте решает
    /// по актуальным настройкам — та же цепочка, что у replay-речи.
    #[test]
    fn accepted_clip_keeps_mic_candidate_for_the_live_start_gate() {
        let mut audio = crate::config::AppSettings::default().audio;
        // Спикер включён по умолчанию: сценарий «только микрофон».
        audio.speaker_enabled = false;
        audio.virtual_mic_device = Some("mic_x".into());
        audio.virtual_mic_enabled = false;
        let (speaker, mic, _gain) =
            crate::commands::tts_pipeline::replay_output_configs(&audio, &Default::default());
        assert!(speaker.is_none());
        assert_eq!(
            mic.as_ref().and_then(|c| c.device_id.as_deref()),
            Some("mic_x"),
            "the candidate must survive a call-time disable so the queued clip can gain the mic"
        );
        // Гейт постановки при выключенном микрофоне и без динамиков — отказ.
        assert!(!has_any_enabled_output(None, mic.as_ref(), false, false));
        // Включение до старта: кандидат проходит живой гейт.
        let cache = Arc::new(parking_lot::RwLock::new(
            crate::config::AppSettings::default(),
        ));
        cache.write().audio.virtual_mic_enabled = true;
        assert!(crate::playback::mic_start_allowed(mic.as_ref(), &cache));
        cache.write().audio.virtual_mic_enabled = false;
        assert!(!crate::playback::mic_start_allowed(mic.as_ref(), &cache));
    }

    /// Локальная команда главного окна срабатывает только при фокусе главного
    /// окна и отсутствии активного фонового захвата текста.
    #[test]
    fn local_turn_taking_gate_requires_main_focus_and_inactive_capture() {
        assert!(should_trigger_local_turn_taking(false, true));
        assert!(!should_trigger_local_turn_taking(false, false));
        assert!(!should_trigger_local_turn_taking(true, true));
        assert!(!should_trigger_local_turn_taking(true, false));
    }
}

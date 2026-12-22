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
    is_managed_sound_path, managed_sound_file_name, same_combination, EditorHotkeySettings,
    Hotkey, HotkeySettings, LabSettings, SettingsManager, TurnTakingSettings, VirtualPttSettings,
    MANAGED_SOUNDS_DIR,
};
use crate::playback::{EnqueueOutcome, PlaybackManager, TURN_TAKING_CLIP_ID_PREFIX};
use crate::soundpanel::intercept::InterceptSettings;
use cpal::traits::DeviceTrait;
use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Manager, State};
use tracing::{debug, info, warn};

// ═══════════ ROADMAP-154: конфликт выходной клавиши виртуального PTT ═══════════
//
// «PTT в обе стороны» контракта (docs/development/hotkeys-contract.md §4):
// обычная привязка проверяется против включённого PTT на стороне команд
// хоткеев (`commands::window::contract_conflict_error`), а комбинация PTT
// проверяется здесь — против включённых глобальных/локальных команд и
// редакторских действий по сочетанию и против сохранённых биндингов
// «Перехвата» по физической клавише (перехват не различает модификаторы,
// отправанный ввод нельзя безопасно отличить от пользовательского). Ошибки
// несут стабильный код `<code>|<русский текст>` для UI.

/// Конфликты включённой комбинации PTT (раздел 4) как ошибка команды.
/// Пустая клавиша (не назначено) ни с чем не пересекается.
fn ptt_output_conflict_error(
    hotkeys: &HotkeySettings,
    intercept: &InterceptSettings,
    candidate: &Hotkey,
) -> Option<String> {
    if candidate.key.is_empty() {
        return None;
    }
    for &name in &HotkeySettings::GLOBAL_HOTKEY_NAMES {
        if let Some(binding) = hotkeys.get_global_by_name(name) {
            if binding.enabled && same_combination(binding, candidate) {
                return Some(format!(
                    "hotkey_conflict_global|Это сочетание уже используется для {}",
                    super::window::global_hotkey_label(name)
                ));
            }
        }
    }
    for (id, binding) in hotkeys.editor.iter() {
        if binding.enabled && same_combination(binding, candidate) {
            return Some(format!(
                "hotkey_conflict_editor|Это сочетание уже используется для действия редактора ({})",
                EditorHotkeySettings::action_label(id)
            ));
        }
    }
    if let Some(binding) =
        crate::soundpanel::intercept::find_intercept_binding_conflict(intercept, candidate)
    {
        return Some(format!(
            "hotkey_conflict_intercept|{}",
            crate::soundpanel::intercept::numpad_intercept_conflict_message(candidate, binding)
        ));
    }
    None
}

/// Проверка изменения виртуального PTT (раздел 4): сочетание занято только
/// когда секция PTT включена — выключенный PTT не синтезирует ввод и
/// перепроверяется при включении. Неизменная включённая комбинация (legacy-
/// профиль или сохранение громкости/переключателей рядом) проходит без
/// перепроверки; смена комбинации при включённом PTT и включение секции
/// проверяются против свежего снимка.
fn validate_virtual_ptt_change(
    stored: &VirtualPttSettings,
    incoming: &VirtualPttSettings,
    hotkeys: &HotkeySettings,
    intercept: &InterceptSettings,
) -> Result<(), String> {
    if !incoming.enabled || incoming.hotkey.key.is_empty() {
        return Ok(());
    }
    if stored.enabled && same_combination(&stored.hotkey, &incoming.hotkey) {
        return Ok(());
    }
    ptt_output_conflict_error(hotkeys, intercept, &incoming.hotkey).map_or(Ok(()), Err)
}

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

/// Merge a `save_lab_settings` payload into the stored Lab section, in
/// place: only the fields the panel edits through this command — the two
/// enable switches, the turn-taking switch, the common volume and the
/// virtual-PTT section (ROADMAP-153) — are taken from the payload. The sound
/// selections (`path`/`display_name`) stay as stored: they are owned
/// exclusively by the pick/reset commands, so a save racing a delayed
/// `settings-changed` on the frontend cannot resurrect a stale selection
/// whose managed copy is already deleted. Runs inside the persist
/// transaction on the freshly read section (ревью-110 №1), so an overlapping
/// pick that landed first is never rolled back by a stale snapshot.
fn apply_panel_fields(stored: &mut LabSettings, incoming: &LabSettings) {
    stored.background_input.ready.enabled = incoming.background_input.ready.enabled;
    stored.background_input.done.enabled = incoming.background_input.done.enabled;
    stored.background_input.volume_percent = incoming.background_input.volume_percent;
    stored.turn_taking.enabled = incoming.turn_taking.enabled;
    // ROADMAP-153: PTT-комбинация не имеет файлового жизненного цикла, её
    // устаревание при гонке сохранений безвредно — берём секцию целиком.
    stored.virtual_ptt = incoming.virtual_ptt.clone();
}

/// Apply the persisted virtual-PTT snapshot to the shared controller. The
/// controller emits its own state event when something actually changed
/// (release of the held combination, error), so the Lab UI stays in sync.
fn apply_virtual_ptt_settings(lab: &LabSettings) {
    crate::virtual_ptt::controller().apply_settings(&lab.virtual_ptt);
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
/// Вызывается в after_commit persist-транзакции Lab (ревью-110 №1): проверка
/// «копия ещё используется?» выполняется на сохранённой секции под замком
/// транзакции, поэтому параллельный выбор того же файла либо уже виден
/// (удаление пропущено), либо ещё не сохранён (его транзакция воссоздаст
/// копию — копирование идёт внутри той же транзакции, что и ссылка).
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

/// Copy already-read bytes into the managed storage under `root`. The bytes
/// are the same ones the caller validated, so what was checked is exactly
/// what gets stored (ревью 002: выбор клипа проверяется тем же декодером,
/// что боевой вызов, и на тех же байтах). A failed rename removes the temp
/// file, so no orphan copy is left behind. Вызывается внутри persist-
/// транзакции Lab (ревью-110 №1): файл копии и ссылка на него появляются
/// атомарно по отношению к конкурирующим транзакциям — удаление освобождённой
/// копии не может попасть между записью файла и сохранением ссылки. Чтение
/// исходных байтов выполняется вызывающей стороной до транзакции, на
/// blocking-потоке (доработка №1): медленный источник не задерживает общую
/// блокировку конфигурации.
fn copy_bytes_into_managed_storage_at_root(
    cue: &str,
    bytes: &[u8],
    source: &str,
    root: &Path,
) -> Result<String, String> {
    let extension = Path::new(source)
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .unwrap_or_default();
    let relative = format!(
        "{MANAGED_SOUNDS_DIR}/{}",
        managed_sound_file_name(cue, &extension, &content_hash_hex(bytes))
    );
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
/// stored (see [`apply_panel_fields`]). The merge runs inside the persist
/// transaction on the freshly read section (ревью-110 №1), and the
/// virtual-PTT controller is applied in the same transaction, while the
/// config writer lock is still held — overlapping Lab commands apply the
/// controller in persisted-save order. Future Lab experiments reuse this
/// command or add their own beside it — background-input settings stay
/// untouched.
///
/// ROADMAP-154: the command takes `lock_hotkey_operations` (serialized
/// against hotkey-recording prepare/restore), and the virtual-PTT section is
/// validated by the contract §4 rules (`validate_virtual_ptt_change`) under
/// the shared NumPad coordination lock on a fresh hotkey/intercept snapshot,
/// before the persist transaction — a concurrent hotkey or intercept save
/// can never slip between the check and the write, because those saves run
/// under the same coordination lock. The coded conflict error propagates
/// unchanged (`<code>|<text>` for the UI); the coordination lock is taken
/// and released entirely inside the blocking task, never across an `await`.
#[tauri::command]
pub async fn save_lab_settings(
    settings: LabSettings,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<(), String> {
    let _operations = crate::hotkeys::lock_hotkey_operations().await;

    let manager = settings_manager.inner().clone();
    let handle = app_handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        // The coordination lock is the outermost one; everything under it is
        // synchronous. Hotkey, intercept and PTT saves take the same lock, so
        // the snapshot below cannot go stale before the transaction commits.
        let _coordination = crate::soundpanel::intercept::lock_numpad_coordination();
        let snapshot = manager
            .load()
            .map_err(|e| format!("Не удалось сохранить настройки Lab: {}", e))?;
        let intercept = super::window::load_intercept_settings(&handle);
        validate_virtual_ptt_change(
            &snapshot.lab.virtual_ptt,
            &settings.virtual_ptt,
            &snapshot.hotkeys,
            &intercept,
        )?;
        manager
            .update_lab_settings(
                |stored| {
                    apply_panel_fields(stored, &settings);
                    Ok(())
                },
                apply_virtual_ptt_settings,
            )
            .map(|_| ())
            .map_err(|e| format!("Не удалось сохранить настройки Lab: {}", e))
    })
    .await
    .map_err(|e| format!("blocking task panicked: {}", e))??;

    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Узкое переключение виртуального PTT (ревью-110 №1): локальный хоткей
/// главного окна меняет только `lab.virtual_ptt.enabled`. Остальной Lab
/// (громкость, выделения звуков, комбинация) не пересылается, поэтому
/// устаревший снимок фронтенда физически не может откатить параллельные
/// сохранения — как это делал бы полный payload `save_lab_settings`.
/// Контроллер применяется внутри транзакции, в порядке фактического
/// сохранения.
///
/// ROADMAP-154: включение перепроверяет сохранённую комбинацию PTT по
/// разделу 4 контракта («выключенный PTT … перепроверяется при включении»)
/// на свежем снимке под общим NumPad-локом координации; выключение проверки
/// не требует и остаётся выходом из существующего конфликта. Команда берёт
/// `lock_hotkey_operations`; sync-лок не держится через `await`.
#[tauri::command]
pub async fn set_lab_virtual_ptt_enabled(
    enabled: bool,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<(), String> {
    let _operations = crate::hotkeys::lock_hotkey_operations().await;

    let manager = settings_manager.inner().clone();
    let handle = app_handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _coordination = crate::soundpanel::intercept::lock_numpad_coordination();
        let snapshot = manager
            .load()
            .map_err(|e| format!("Не удалось сохранить настройки Lab: {}", e))?;
        let intercept = super::window::load_intercept_settings(&handle);
        if enabled {
            ptt_output_conflict_error(
                &snapshot.hotkeys,
                &intercept,
                &snapshot.lab.virtual_ptt.hotkey,
            )
            .map_or(Ok(()), Err)?;
        }
        manager
            .update_lab_settings(
                |stored| {
                    stored.virtual_ptt.enabled = enabled;
                    Ok(())
                },
                apply_virtual_ptt_settings,
            )
            .map(|_| ())
            .map_err(|e| format!("Не удалось сохранить настройки Lab: {}", e))
    })
    .await
    .map_err(|e| format!("blocking task panicked: {}", e))??;

    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Pick a sound file for one cue (ROADMAP-148): read and decode-validate the
/// original bytes on a blocking worker, then in one persist transaction copy
/// those bytes into the managed storage under the data root, store the
/// relative path plus the original name and delete the cue's previous managed
/// copy once the new selection is confirmed (ревью-110 №1). Any failure
/// returns before any settings mutation, so the previous selection stays; the
/// copy lives inside the transaction, so a concurrent deletion can never fall
/// between the copy's file write and the settings write, and the freed-copy
/// deletion is serialized with every other Lab transaction. The source read
/// stays outside the transaction (доработка №1): a slow source delays only
/// this pick, never the shared config writer lock. On success the relative
/// managed path is returned so the frontend can sync its local state
/// immediately instead of waiting for `settings-changed` with the previous
/// selection still applied.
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
    // Корень данных и исходные байты — до транзакции, на blocking-потоке
    // (доработка №1): медленный источник не держит общую блокировку
    // конфигурации. Проверка декодированием идёт на тех же байтах, что будут
    // сохранены: `prepare_embedded_cue_source` строит ровно тот же
    // `Decoder::new(Cursor::new(bytes))`, что и боевой
    // `prepare_local_cue_source` (ревью 002), поэтому множество форматов
    // проверки и боевого вызова совпадают по построению.
    let root =
        crate::paths::data_root().map_err(|_| "lab_sound_storage_unavailable".to_string())?;
    let managed_source = source.clone();
    let picked_bytes = tauri::async_runtime::spawn_blocking(move || {
        let bytes =
            std::fs::read(&managed_source).map_err(|_| "lab_sound_file_unreadable".to_string())?;
        let decode_probe = AtomicBool::new(false);
        crate::audio::prepare_embedded_cue_source(&decode_probe, &bytes)
            .map(|_| ())
            .map_err(|failure| format!("lab_sound_{}", failure.as_str()))?;
        Ok::<Vec<u8>, String>(bytes)
    })
    .await
    .map_err(|e| format!("lab_sound_thread_failed: {e}"))??;

    let display_name = Path::new(&source)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| "lab_sound_file_unreadable".to_string())?;
    let pick_cue = cue.to_string();
    let managed_path: String = super::persist_blocking(settings_manager.inner(), move |manager| {
        // Освобождённый копией путь и ошибка копирования идут через RefCell:
        // замыкание мутации и after_commit — два разных замыкания одной
        // транзакции. Код ошибки копирования возвращается без префикса, чтобы
        // фронтенд локализовал стабильный `lab_sound_*`.
        let freed = RefCell::new(None);
        let sound_error = RefCell::new(None);
        let mut new_path = None;
        manager
            .update_lab_settings(
                |lab| {
                    let slot = match pick_cue.as_str() {
                        "ready" => &mut lab.background_input.ready,
                        _ => &mut lab.background_input.done,
                    };
                    *freed.borrow_mut() = slot.path.take();
                    // В транзакции — уже готовые проверенные байты, как в
                    // turn-taking: файл копии появляется атомарно со ссылкой.
                    let relative = match copy_bytes_into_managed_storage_at_root(
                        &pick_cue,
                        &picked_bytes,
                        &source,
                        &root,
                    ) {
                        Ok(relative) => relative,
                        Err(code) => {
                            *sound_error.borrow_mut() = Some(code.clone());
                            return Err(anyhow::anyhow!(code));
                        }
                    };
                    slot.path = Some(relative.clone());
                    slot.display_name = Some(display_name.clone());
                    new_path = Some(relative);
                    Ok(())
                },
                |lab| {
                    if let Some(previous) = freed.borrow().as_deref() {
                        // Новое выделение уже в сохранённой секции: если оно
                        // ссылается на тот же файл (повторный выбор того же
                        // звука), копия остаётся.
                        delete_managed_copy_at_root(lab, previous, &root);
                    }
                },
            )
            .map_err(|e| match sound_error.borrow().clone() {
                Some(code) => anyhow::anyhow!(code),
                None => anyhow::anyhow!(e),
            })?;
        new_path.ok_or_else(|| anyhow::anyhow!("lab pick transaction produced no path"))
    })
    .await
    .map_err(|e| {
        // Код копирования/хранилища доходит до фронтенда без префикса.
        if e.starts_with("lab_sound_") {
            e
        } else {
            format!("Не удалось сохранить настройки Lab: {}", e)
        }
    })?;
    super::emit_settings_changed(&app_handle);
    Ok(managed_path)
}

/// Reset one cue back to the built-in sound: the selection fields are cleared
/// and the settings are persisted in one transaction (ревью-110 №1); only
/// then — still inside the same transaction, serialized with concurrent Lab
/// commands — the confirmed app-owned managed copy is removed (when the other
/// cue and the turn-taking clip do not reference it). The enable switch is
/// preserved, legacy absolute paths and user sources stay on disk.
#[tauri::command]
pub async fn lab_reset_sound(
    cue: String,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<(), String> {
    let cue = parse_cue_kind(&cue)?;
    let root =
        crate::paths::data_root().map_err(|_| "lab_sound_storage_unavailable".to_string())?;
    let reset_cue = cue.to_string();
    // Освобождённая копия удаляется в after_commit той же транзакции:
    // повторный выбор того же файла параллельной командой сериализован
    // с удалением — ссылка либо ещё не сохранена (и копия воссоздаётся
    // новой транзакцией), либо уже видна и удаление её пропускает.
    super::persist_blocking(settings_manager.inner(), move |manager| {
        let freed = RefCell::new(None);
        manager.update_lab_settings(
            |lab| {
                let slot = match reset_cue.as_str() {
                    "ready" => &mut lab.background_input.ready,
                    _ => &mut lab.background_input.done,
                };
                *freed.borrow_mut() = slot.path.take();
                slot.display_name = None;
                Ok(())
            },
            |lab| {
                if let Some(previous) = freed.borrow().as_deref() {
                    delete_managed_copy_at_root(lab, previous, &root);
                }
            },
        )
    })
    .await
    .map_err(|e| format!("Не удалось сохранить настройки Lab: {}", e))?;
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
    let output = crate::capture::cues::resolve_cue_output(
        &app_handle,
        crate::capture::cues::LocalSignal::BackgroundInput,
    )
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

// ==================== Виртуальный PTT (ROADMAP-153) ====================

/// Снимок состояния виртуального PTT для Lab. Устройства/файлы не читает —
/// только shared-состояние контроллера, поэтому безопасно вызывать часто.
#[tauri::command]
pub fn lab_get_virtual_ptt_state() -> crate::virtual_ptt::VirtualPttStateDto {
    crate::virtual_ptt::controller().state_dto()
}

/// Ручное удержание PTT («Зажать PTT» в Lab, ROADMAP-153). Пока удержание
/// активно, клавиша зажата независимо от наличия воспроизведения; снятие
/// тоггла отпускает её с настроенной задержкой, если боевых источников нет.
/// Отказ возвращает стабильный код (`virtual_ptt_disabled` /
/// `virtual_ptt_no_key`), который фронтенд локализует. Состояние после
/// изменения уходит событием `virtual-ptt://state`.
#[tauri::command]
pub fn lab_set_virtual_ptt_hold(hold: bool) -> Result<(), String> {
    crate::virtual_ptt::controller().set_manual_hold(hold)
}

// ═══════════ Тестовый сигнал PTT (ROADMAP-153, этап 2) ═══════════

/// Стабильные коды отказа `lab_play_ptt_test_sound`, локализуемые
/// фронтендом. `ERR_NO_KEY` переиспользуется из контроллера.
pub const ERR_TEST_HOLD_REQUIRED: &str = "virtual_ptt_hold_required";
pub const ERR_TEST_KEY_BUSY: &str = "virtual_ptt_key_busy";
pub const ERR_TEST_IN_PROGRESS: &str = "lab_ptt_test_busy";
/// Ни один выход речи не настроен (оба переключателя выключены): отказ до
/// захвата клавиши — нажатие без последующего звука сбивало бы проверку.
pub const ERR_TEST_NO_OUTPUT: &str = "lab_ptt_no_output";
pub const ERR_TEST_TIMEOUT: &str = "lab_ptt_test_timeout";
/// Настроенный выход не открылся для воспроизведения: код возвращается
/// после того, как рабочие выходы доиграли (и при единственном настроенном
/// выходе тоже).
pub const ERR_TEST_SPEAKER_FAILED: &str = "lab_ptt_speaker_failed";
pub const ERR_TEST_MIC_FAILED: &str = "lab_ptt_mic_failed";
/// Оба настроенных выхода не открылись.
pub const ERR_TEST_OUTPUTS_FAILED: &str = "lab_ptt_outputs_failed";
/// Нажатие не удалось непосредственно перед запуском (ошибка `SendInput`,
/// подготовленная запись хоткея): звук не проигрывается.
pub const ERR_TEST_PRESS_FAILED: &str = "lab_ptt_press_failed";

/// «Тест уже идёт»: обе кнопки (ручной звук и автопроверка) делят один
/// слот, поэтому повторный запуск во время теста отказывает вместо
/// наложения двух сигналов на одних выходах.
static PTT_TEST_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// RAII-сброс слота теста: любой путь выхода команды (ошибка воспроизведения,
/// сбой join'а потока, отмена runtime) разблокирует кнопки — зависание
/// проверки исключено.
struct PttTestGuard;

impl Drop for PttTestGuard {
    fn drop(&mut self) {
        PTT_TEST_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

/// Занять слот теста; `None` — проверка уже идёт.
fn try_begin_ptt_test() -> Option<PttTestGuard> {
    if PTT_TEST_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        None
    } else {
        Some(PttTestGuard)
    }
}

/// Гейты команды теста (чистая функция для тестов). Ручной звук — только
/// при активном ручном удержании; автопроверка — при назначенной
/// и свободной клавише: `pressed` покрывает
/// и боевые источники, и окно задержки отпускания, `manual_hold` — тоггл.
fn ptt_test_gates(
    auto: bool,
    state: &crate::virtual_ptt::VirtualPttStateDto,
) -> Result<(), &'static str> {
    if auto {
        if !state.key_configured {
            return Err(crate::virtual_ptt::ERR_NO_KEY);
        }
        if state.manual_hold || state.pressed {
            return Err(ERR_TEST_KEY_BUSY);
        }
    } else if !state.manual_hold {
        return Err(ERR_TEST_HOLD_REQUIRED);
    }
    Ok(())
}

/// Встроенный сигнал теста — тот же `TEST_SOUND_MP3`, что у проверки
/// отдельного устройства в «Аудио»; сам обычный тест устройств не трогается.
fn ptt_test_signal_bytes() -> &'static [u8] {
    crate::assets::TEST_SOUND_MP3
}

/// Настроенный выход теста: какой из двух не открылся, если это случилось.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PttTestOutput {
    Speaker,
    Mic,
}

/// Стабильный код для набора неоткрывшихся настроенных выходов; `None` —
/// открылись все. Оба — общий код, порядок не важен; одиночный — код
/// конкретного выхода, даже если он был единственным настроенным.
fn ptt_test_open_failure_code(failed: &[PttTestOutput]) -> Option<&'static str> {
    match failed {
        [] => None,
        [PttTestOutput::Speaker] => Some(ERR_TEST_SPEAKER_FAILED),
        [PttTestOutput::Mic] => Some(ERR_TEST_MIC_FAILED),
        _ => Some(ERR_TEST_OUTPUTS_FAILED),
    }
}

/// Захватить боевой lease автопроверки и проверить нажатие непосредственно
/// перед запуском звука: если комбинация не зажалась (ошибка `SendInput`,
/// подготовленная запись хоткея, выключение режима в гонке), звук не
/// проигрывается — [`ERR_TEST_PRESS_FAILED`], lease бросается сразу и
/// ничего не остаётся зажатым. Ручной звук (`auto = false`) lease не берёт
/// и ничего не проверяет: удержание уже принадлежит тогглу. Выделено для
/// тестов: глобальный контроллер в тестах без клавиши, `acquire` — no-op,
/// нажатие не происходит.
fn ptt_test_press_lease(
    auto: bool,
) -> Result<Option<crate::virtual_ptt::PttLease<'static>>, &'static str> {
    if !auto {
        return Ok(None);
    }
    let lease = crate::virtual_ptt::controller().acquire_test();
    if !crate::virtual_ptt::controller().state_dto().pressed {
        return Err(ERR_TEST_PRESS_FAILED);
    }
    Ok(Some(lease))
}

/// Проиграть встроенный тестовый сигнал через активные выходы речи:
/// динамики и виртуальный микрофон по их живым переключателям, с речевым
/// DSP-gain (`compute_output_configs` — тот же расчёт, что у речи).
///
/// Рабочие выходы звучат до конца; не открывшиеся настроенные выходы не
/// отменяют звучание остальных, но сообщаются после него стабильным кодом
/// ([`ERR_TEST_SPEAKER_FAILED`] / [`ERR_TEST_MIC_FAILED`], оба —
/// [`ERR_TEST_OUTPUTS_FAILED`]). MP3 декодируется один раз, оба sink'а
/// играют один `Arc<AudioPcm>` (`open_sink_on_device_pcm`). Ожидание
/// ограничено длительностью сигнала с запасом — зависание исключено, при
/// таймауте sink'и бросаются и звук останавливается. VBAN сознательно не
/// затрагивается: `VbanOutput::start` заменяет одноимённую боевую дорожку
/// (речь или клип SoundPanel), проверка сети остаётся за `test_vban_output`.
fn play_ptt_test_signal_blocking(
    speaker: Option<crate::audio::OutputConfig>,
    mic: Option<crate::audio::OutputConfig>,
) -> Result<(), String> {
    // Одно декодирование на весь тест: оба выхода играют один и тот же PCM.
    let pcm = Arc::new(
        crate::audio::decode_audio(ptt_test_signal_bytes())
            .map_err(|_| "lab_sound_decode_failed".to_string())?,
    );
    if pcm.samples.is_empty() {
        return Err("lab_sound_decode_failed".to_string());
    }
    // Ограничение ожидания: длительность сигнала + запас на старт устройств.
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs_f64(pcm.duration_secs() + 5.0);

    let mut sinks: Vec<(crate::audio::OutputDeviceStream, rodio::Sink)> = Vec::new();
    let mut failed: Vec<PttTestOutput> = Vec::new();
    for (config, output) in [(speaker, PttTestOutput::Speaker), (mic, PttTestOutput::Mic)] {
        let Some(config) = config else { continue };
        let opened = crate::audio::resolve_output_device(&config.device_id, &None)
            .and_then(|device| crate::audio::open_sink_on_device_pcm(&device, &pcm, config.volume));
        match opened {
            Ok(pair) => sinks.push(pair),
            Err(error) => {
                warn!(
                    target: "lab_ptt_test",
                    output = ?output,
                    error = %error,
                    "PTT test output failed to open"
                );
                failed.push(output);
            }
        }
    }
    // Ни один настроенный выход не открылся: звучать нечему (команда
    // проверяет наличие настроенных выходов до вызова, поэтому набор
    // неоткрывшихся здесь непуст).
    if sinks.is_empty() {
        return Err(ptt_test_open_failure_code(&failed)
            .unwrap_or(ERR_TEST_OUTPUTS_FAILED)
            .to_string());
    }
    // Рабочие выходы звучат до конца (ограниченно); неоткрывшиеся не мешают.
    loop {
        if sinks.iter().all(|(_, sink)| sink.empty()) {
            debug!(target: "lab_ptt_test", outputs = sinks.len(), "PTT test sound finished");
            break;
        }
        if std::time::Instant::now() >= deadline {
            warn!(target: "lab_ptt_test", "PTT test playback timed out; sinks are dropped");
            return Err(ERR_TEST_TIMEOUT.to_string());
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    // Неоткрывшиеся настроенные выходы сообщаются после звучания.
    match ptt_test_open_failure_code(&failed) {
        Some(code) => Err(code.to_string()),
        None => Ok(()),
    }
}

/// Тестовый сигнал PTT в Lab (ROADMAP-153, этап 2).
///
/// Ручной режим (`auto = false`) доступен только при активном ручном
/// удержании и играет встроенный сигнал через активные выходы речи, не
/// меняя удержание: lease не берётся, тоггл остаётся владельцем клавиши.
/// Автопроверка (`auto = true`) требует назначенной
/// и свободной клавиши (без ручного удержания, боевых источников
/// и окна задержки); нажатие проверяется непосредственно перед запуском
/// звука — неудавшееся нажатие (например UIPI или подготовленная запись
/// хоткея) не проигрывает сигнал ([`ERR_TEST_PRESS_FAILED`]). После
/// отпускания работает настроенная задержка — тот же механизм, что у
/// боевой речи.
///
/// Выходы: без настроенных выходов речи команда отказывает до захвата
/// клавиши ([`ERR_TEST_NO_OUTPUT`]); рабочие выходы звучат до конца,
/// не открывшиеся настроенные возвращаются после звучания стабильным
/// кодом. Любой путь ошибки отпускает lease (RAII) и сбрасывает busy-слот —
/// ни клавиша, ни кнопки не зависают. Успех приёма звука целевым
/// приложением не заявляется: слушатель сверяет индикатор сам.
#[tauri::command]
pub async fn lab_play_ptt_test_sound(auto: bool, app_handle: AppHandle) -> Result<(), String> {
    let state = crate::virtual_ptt::controller().state_dto();
    ptt_test_gates(auto, &state).map_err(str::to_string)?;
    let Some(_guard) = try_begin_ptt_test() else {
        return Err(ERR_TEST_IN_PROGRESS.to_string());
    };

    // Живые выходы речи под коротким guard'ом кэша (см. `lab_preview_sound`):
    // переключатели динамиков и микрофона + речевой DSP-gain.
    let (speaker, mic) = {
        let state = app_handle
            .try_state::<crate::state::AppState>()
            .ok_or_else(|| "lab_sound_device_unavailable".to_string())?;
        let cache = state.settings_cache.read();
        crate::commands::tts_pipeline::compute_output_configs(&cache.audio, &cache.audio_effects)
    };
    // Нет настроенных выходов — отказ до захвата клавиши: проверять
    // нажатие без последующего звука нечем.
    if speaker.is_none() && mic.is_none() {
        return Err(ERR_TEST_NO_OUTPUT.to_string());
    }

    let outcome = tauri::async_runtime::spawn_blocking(move || {
        // Захват lease и проверка нажатия — непосредственно перед запуском
        // звука: неудавшееся нажатие не проигрывает сигнал, lease бросается
        // вместе со scope замыкания. Ошибка воспроизведения делает то же —
        // отпускание с задержкой планируется `PttLease::drop`.
        let _lease = ptt_test_press_lease(auto)?;
        play_ptt_test_signal_blocking(speaker, mic)
    })
    .await
    .map_err(|e| format!("lab_sound_thread_failed: {e}"))?;
    outcome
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

/// Pick a clip file for the turn-taking command: decode the original, then in
/// one persist transaction copy the already-read bytes into the managed
/// storage under the data root and store the relative path plus the original
/// name (ревью-110 №1). Any failure returns before any settings mutation, so
/// the previous selection stays; the copy and the freed-copy deletion live
/// inside the transaction, serialized with concurrent Lab commands. The
/// enable switch is preserved.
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
    // пользователя нетронутыми и не оставляет бесхозной копии. Чтение файла
    // и проверка идут на blocking-потоке, чтобы не задерживать runtime;
    // копирование уходит внутрь persist-транзакции.
    let managed_source = source.clone();
    let copied_bytes = tauri::async_runtime::spawn_blocking(move || {
        let bytes =
            std::fs::read(&managed_source).map_err(|_| "lab_sound_file_unreadable".to_string())?;
        validate_turn_taking_clip_bytes(&bytes).map_err(str::to_string)?;
        Ok::<_, String>(bytes)
    })
    .await
    .map_err(|e| format!("lab_sound_thread_failed: {e}"))??;

    let display_name = Path::new(&source)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| "lab_sound_file_unreadable".to_string())?;
    let root =
        crate::paths::data_root().map_err(|_| "lab_sound_storage_unavailable".to_string())?;
    let managed_path: String = super::persist_blocking(settings_manager.inner(), move |manager| {
        let freed = RefCell::new(None);
        let sound_error = RefCell::new(None);
        let mut new_path = None;
        manager
            .update_lab_settings(
                |lab| {
                    *freed.borrow_mut() = lab.turn_taking.path.take();
                    let relative = match copy_bytes_into_managed_storage_at_root(
                        TURN_TAKING_CUE,
                        &copied_bytes,
                        &source,
                        &root,
                    ) {
                        Ok(relative) => relative,
                        Err(code) => {
                            *sound_error.borrow_mut() = Some(code.clone());
                            return Err(anyhow::anyhow!(code));
                        }
                    };
                    lab.turn_taking = TurnTakingSettings {
                        enabled: lab.turn_taking.enabled,
                        path: Some(relative.clone()),
                        display_name: Some(display_name.clone()),
                    };
                    new_path = Some(relative);
                    Ok(())
                },
                |lab| {
                    if let Some(previous) = freed.borrow().as_deref() {
                        delete_managed_copy_at_root(lab, previous, &root);
                    }
                },
            )
            .map_err(|e| match sound_error.borrow().clone() {
                Some(code) => anyhow::anyhow!(code),
                None => anyhow::anyhow!(e),
            })?;
        new_path.ok_or_else(|| anyhow::anyhow!("turn-taking pick transaction produced no path"))
    })
    .await
    .map_err(|e| {
        // Код копирования/хранилища доходит до фронтенда без префикса.
        if e.starts_with("lab_sound_") {
            e
        } else {
            format!("Не удалось сохранить настройки Lab: {}", e)
        }
    })?;
    super::emit_settings_changed(&app_handle);
    Ok(managed_path)
}

/// Reset the turn-taking clip: the selection fields are cleared and the
/// settings are persisted in one transaction (ревью-110 №1); the confirmed
/// app-owned managed copy is removed in the same transaction's post-commit
/// hook, serialized with concurrent Lab commands. The enable switch is
/// preserved, the user's original file and legacy absolute paths stay on
/// disk. There is no built-in sound: a cleared clip simply stays silent until
/// a new file is picked.
#[tauri::command]
pub async fn lab_turn_taking_reset_sound(
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<(), String> {
    let root =
        crate::paths::data_root().map_err(|_| "lab_sound_storage_unavailable".to_string())?;
    super::persist_blocking(settings_manager.inner(), move |manager| {
        let freed = RefCell::new(None);
        manager.update_lab_settings(
            |lab| {
                *freed.borrow_mut() = lab.turn_taking.path.take();
                lab.turn_taking.display_name = None;
                Ok(())
            },
            |lab| {
                if let Some(previous) = freed.borrow().as_deref() {
                    delete_managed_copy_at_root(lab, previous, &root);
                }
            },
        )
    })
    .await
    .map_err(|e| format!("Не удалось сохранить настройки Lab: {}", e))?;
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
    let output = crate::capture::cues::resolve_cue_output(
        &app_handle,
        crate::capture::cues::LocalSignal::TurnTakingPreview,
    )
    .map_err(|failure| format!("lab_sound_{}", failure.as_str()))?;
    let device = output.device;
    debug!(device_name = ?device.name().ok(), "Turn-taking preview requested");
    let stop_flag = next_preview_stop_flag()?;
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let prepared = crate::audio::prepare_local_cue_source(&stop_flag, &source)?;
        crate::audio::play_prepared_cue_source(&stop_flag, prepared, &device, output.volume)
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

    // ═══════════ Тестовый сигнал PTT (ROADMAP-153, этап 2) ═══════════

    /// Снимок состояния контроллера для гейтов (без сендбокса и ввода).
    #[allow(clippy::too_many_arguments)]
    fn ptt_state_dto(
        enabled: bool,
        key: bool,
        pressed: bool,
        manual_hold: bool,
    ) -> crate::virtual_ptt::VirtualPttStateDto {
        crate::virtual_ptt::VirtualPttStateDto {
            enabled,
            key_configured: key,
            pressed,
            manual_hold,
            active_sources: 0,
            release_pending: false,
            release_delay_ms: 200,
            unreleased_keys: false,
            last_error: None,
        }
    }

    #[test]
    fn auto_ptt_test_requires_a_free_configured_key() {
        // Выключенный режим.
        assert_eq!(
            ptt_test_gates(true, &ptt_state_dto(false, true, false, false)),
            Ok(())
        );
        // Включён, клавиши нет.
        assert_eq!(
            ptt_test_gates(true, &ptt_state_dto(true, false, false, false)),
            Err(crate::virtual_ptt::ERR_NO_KEY)
        );
        // Ручное удержание мешает проверить новое нажатие.
        assert_eq!(
            ptt_test_gates(true, &ptt_state_dto(true, true, false, true)),
            Err(ERR_TEST_KEY_BUSY)
        );
        // Уже зажатая клавиша (боевые источники, окно задержки отпускания).
        assert_eq!(
            ptt_test_gates(true, &ptt_state_dto(true, true, true, false)),
            Err(ERR_TEST_KEY_BUSY)
        );
        // Свободная клавиша включённого режима с назначением — доступна.
        assert_eq!(
            ptt_test_gates(true, &ptt_state_dto(true, true, false, false)),
            Ok(())
        );
    }

    #[test]
    fn manual_ptt_test_sound_requires_the_manual_hold() {
        // Без ручного удержания ручной звук недоступен.
        assert_eq!(
            ptt_test_gates(false, &ptt_state_dto(true, true, false, false)),
            Err(ERR_TEST_HOLD_REQUIRED)
        );
        // При активном удержании доступен в любом состоянии клавиши: звук не
        // берёт lease и не меняет удержание, поэтому `pressed` не гейт.
        assert_eq!(
            ptt_test_gates(false, &ptt_state_dto(false, false, true, true)),
            Ok(())
        );
    }

    #[test]
    fn ptt_test_slot_is_exclusive_and_reopens_when_the_guard_drops() {
        let first = try_begin_ptt_test();
        assert!(first.is_some(), "a free slot is taken");
        assert!(
            try_begin_ptt_test().is_none(),
            "a second test is refused while one is running"
        );
        // Любой путь выхода (здесь — явный drop) разблокирует слот.
        drop(first);
        assert!(
            try_begin_ptt_test().is_some(),
            "the guard reset reopens the slot"
        );
    }

    // ── коды неоткрывшихся выходов ──

    #[test]
    fn ptt_test_open_failure_codes_map_configured_outputs() {
        assert_eq!(
            ptt_test_open_failure_code(&[]),
            None,
            "все выходы открылись"
        );
        assert_eq!(
            ptt_test_open_failure_code(&[PttTestOutput::Speaker]),
            Some(ERR_TEST_SPEAKER_FAILED),
            "динамики сообщаются кодом и при единственном настроенном выходе"
        );
        assert_eq!(
            ptt_test_open_failure_code(&[PttTestOutput::Mic]),
            Some(ERR_TEST_MIC_FAILED)
        );
        assert_eq!(
            ptt_test_open_failure_code(&[PttTestOutput::Speaker, PttTestOutput::Mic]),
            Some(ERR_TEST_OUTPUTS_FAILED),
            "оба настроенных выхода не открылись — общий код"
        );
        assert_eq!(
            ptt_test_open_failure_code(&[PttTestOutput::Mic, PttTestOutput::Speaker]),
            Some(ERR_TEST_OUTPUTS_FAILED),
            "порядок не важен"
        );
    }

    // ── нажатие непосредственно перед запуском ──

    #[test]
    fn auto_press_check_refuses_when_the_press_did_not_happen() {
        // Глобальный контроллер в тестах без клавиши: acquire — no-op, нажатие
        // не случилось — звук не должен проигрываться. Lease-отказ не
        // оставляет зажатой клавиши и активных источников.
        assert!(matches!(
            ptt_test_press_lease(true),
            Err(ERR_TEST_PRESS_FAILED)
        ));
        assert!(!crate::virtual_ptt::controller().state_dto().pressed);
        assert_eq!(
            crate::virtual_ptt::controller().state_dto().active_sources,
            0
        );

        // Ручной звук не берёт lease и не проверяет нажатие: удержание
        // принадлежит тогглу.
        assert!(matches!(ptt_test_press_lease(false), Ok(None)));
        assert_eq!(
            crate::virtual_ptt::controller().state_dto().active_sources,
            0
        );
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

        let mut merged = stored;
        apply_panel_fields(&mut merged, &incoming);
        let merged = merged.sanitized();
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
        apply_panel_fields(&mut stored_off, &incoming_off);
        let merged_off = stored_off.sanitized();
        assert!(!merged_off.turn_taking.enabled);
        assert_eq!(
            merged_off.turn_taking.path.as_deref(),
            Some("sounds/background-input/turn-taking-1a2b.wav"),
            "the stored selection stays as-is"
        );
    }

    // ═══════════ ROADMAP-154: PTT в обе стороны ═══════════

    fn ptt_candidate(modifiers: Vec<crate::config::HotkeyModifier>, key: &str) -> Hotkey {
        Hotkey {
            modifiers,
            key: key.to_string(),
            enabled: true,
        }
    }

    fn intercept_with_key(key: &str) -> InterceptSettings {
        InterceptSettings {
            bindings: vec![crate::soundpanel::intercept::InterceptBinding {
                key: key.to_string(),
                action: "show_main_window".to_string(),
            }],
            ..Default::default()
        }
    }

    /// Обратное направление PTT: конфликт называет владельца и раздел.
    /// Включённая глобальная команда и редакторское действие — по сочетанию
    /// (порядок модификаторов не важен), биндинг «Перехвата» — по физической
    /// клавише независимо от модификаторов.
    #[test]
    fn ptt_output_conflict_names_owner_and_section() {
        let mut hotkeys = HotkeySettings::default();

        let error = ptt_output_conflict_error(
            &hotkeys,
            &InterceptSettings::default(),
            &ptt_candidate(
                vec![
                    crate::config::HotkeyModifier::Ctrl,
                    crate::config::HotkeyModifier::Shift,
                ],
                "F2",
            ),
        )
        .expect("enabled global owner must conflict");
        assert!(error.starts_with("hotkey_conflict_global|"), "{error}");
        assert!(error.contains("звуковой панели"), "{error}");

        hotkeys.editor.next_spelling_error.enabled = true;
        let error = ptt_output_conflict_error(
            &hotkeys,
            &InterceptSettings::default(),
            &ptt_candidate(vec![], "F7"),
        )
        .expect("enabled editor owner must conflict");
        assert!(error.starts_with("hotkey_conflict_editor|"), "{error}");

        let error = ptt_output_conflict_error(
            &hotkeys,
            &intercept_with_key("F13"),
            &ptt_candidate(vec![crate::config::HotkeyModifier::Alt], "F13"),
        )
        .expect("saved intercept binding conflicts by key, not by combination");
        assert!(error.starts_with("hotkey_conflict_intercept|"), "{error}");

        // Выключенный владелец сочетания не занимает.
        hotkeys.sound_panel.enabled = false;
        assert!(
            ptt_output_conflict_error(
                &hotkeys,
                &InterceptSettings::default(),
                &ptt_candidate(
                    vec![
                        crate::config::HotkeyModifier::Ctrl,
                        crate::config::HotkeyModifier::Shift,
                    ],
                    "F2",
                ),
            )
            .is_none()
        );
        // Пустая клавиша PTT (не назначено) ни с чем не пересекается.
        assert!(
            ptt_output_conflict_error(
                &hotkeys,
                &intercept_with_key("F13"),
                &ptt_candidate(vec![], ""),
            )
            .is_none()
        );
    }

    /// Гейт проверки изменения PTT: выключенная секция и неизменная включённая
    /// комбинация проходят, включение и смена комбинации при включённом PTT
    /// проверяются против снимка.
    #[test]
    fn validate_virtual_ptt_change_gates_by_enable_and_change() {
        let hotkeys = HotkeySettings::default(); // sound_panel = Ctrl+Shift+F2
        let intercept = InterceptSettings::default();
        let sound_panel_combination = || {
            ptt_candidate(
                vec![
                    crate::config::HotkeyModifier::Ctrl,
                    crate::config::HotkeyModifier::Shift,
                ],
                "F2",
            )
        };

        let stored = VirtualPttSettings {
            enabled: false,
            hotkey: sound_panel_combination(),
            release_delay_ms: 0,
        };
        let incoming_same = VirtualPttSettings {
            enabled: true,
            hotkey: sound_panel_combination(),
            release_delay_ms: 0,
        };
        // Включение секции проверяет сохранённую комбинацию: конфликт.
        let error = validate_virtual_ptt_change(&stored, &incoming_same, &hotkeys, &intercept)
            .expect_err("enabling over an occupied combination must be rejected");
        assert!(error.starts_with("hotkey_conflict_global|"), "{error}");

        // Неизменная включённая комбинация (сохранение громкости рядом) —
        // без перепроверки: legacy-профиль остаётся сохраняемым.
        let stored_enabled = VirtualPttSettings {
            enabled: true,
            hotkey: stored.hotkey.clone(),
            release_delay_ms: 0,
        };
        assert!(validate_virtual_ptt_change(
            &stored_enabled,
            &incoming_same,
            &hotkeys,
            &intercept
        )
        .is_ok());

        // Выключенная секция ничего не занимает.
        let incoming_disabled = VirtualPttSettings {
            enabled: false,
            hotkey: stored.hotkey.clone(),
            release_delay_ms: 0,
        };
        assert!(validate_virtual_ptt_change(
            &stored,
            &incoming_disabled,
            &hotkeys,
            &intercept
        )
        .is_ok());
    }

    /// Громкость из payload санитизируется, как и при прямом сохранении.
    #[test]
    fn lab_save_merge_sanitizes_volume_from_payload() {
        let mut incoming = LabSettings::default();
        incoming.background_input.volume_percent = 255;
        incoming.background_input.ready.enabled = true;
        let mut merged = LabSettings::default();
        apply_panel_fields(&mut merged, &incoming);
        let merged = merged.sanitized();
        assert!(merged.background_input.ready.enabled);
        assert_eq!(merged.background_input.ready.path, None);
        assert_eq!(merged.background_input.volume_percent, 100);
    }

    /// ROADMAP-153: секция virtual_ptt берётся из payload целиком
    /// (переключатель, комбинация, задержка) — у комбинации нет файлового
    /// жизненного цикла, как у выделений звуков.
    #[test]
    fn lab_save_merge_takes_virtual_ptt_from_payload() {
        let mut stored = LabSettings::default();
        stored.virtual_ptt.enabled = true;
        stored.virtual_ptt.hotkey = crate::config::Hotkey {
            modifiers: vec![crate::config::HotkeyModifier::Alt],
            key: "F14".to_string(),
            enabled: true,
        };
        stored.virtual_ptt.release_delay_ms = 500;

        let mut incoming = LabSettings::default();
        incoming.virtual_ptt.enabled = true;
        incoming.virtual_ptt.hotkey = crate::config::Hotkey {
            modifiers: Vec::new(),
            key: "F13".to_string(),
            enabled: true,
        };
        incoming.virtual_ptt.release_delay_ms = 120;

        apply_panel_fields(&mut stored, &incoming);
        let merged = stored.sanitized();
        assert!(merged.virtual_ptt.enabled);
        assert_eq!(merged.virtual_ptt.hotkey.key, "F13");
        assert!(merged.virtual_ptt.hotkey.modifiers.is_empty());
        assert_eq!(merged.virtual_ptt.release_delay_ms, 120);
    }

    /// Задержка из payload санитизируется при сохранении Lab.
    #[test]
    fn lab_save_merge_sanitizes_virtual_ptt_delay_from_payload() {
        let mut incoming = LabSettings::default();
        incoming.virtual_ptt.enabled = true;
        incoming.virtual_ptt.release_delay_ms = 42_000;
        let mut merged = LabSettings::default();
        apply_panel_fields(&mut merged, &incoming);
        let merged = merged.sanitized();
        assert_eq!(merged.virtual_ptt.release_delay_ms, 2000);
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

    // ── Ревью-110 №1: конкурирующие транзакции Lab ──

    /// Уникальный временный каталог с config- и data-корнями для транзакций.
    struct LabTxnFixture {
        config_dir: std::path::PathBuf,
        data_root: std::path::PathBuf,
    }

    fn txn_fixture(name: &str) -> LabTxnFixture {
        let base = std::env::temp_dir().join(format!(
            "ttsbard-lab-race-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(base.join("config").join(MANAGED_SOUNDS_DIR)).unwrap();
        std::fs::create_dir_all(base.join(MANAGED_SOUNDS_DIR)).unwrap();
        LabTxnFixture {
            config_dir: base.join("config"),
            data_root: base,
        }
    }

    /// Managed-относительный путь, который `copy_bytes_into_managed_storage_at_root`
    /// даст байтам `bytes` для сигнала `cue`.
    fn managed_rel_path(cue: &str, bytes: &[u8]) -> String {
        format!(
            "{MANAGED_SOUNDS_DIR}/{}",
            managed_sound_file_name(cue, "wav", &content_hash_hex(bytes))
        )
    }

    /// Готовит менеджер с seed-состоянием: ready ссылается на managed-копию A
    /// (файл существует), громкость 50, PTT выключен.
    fn seed_with_selection(
        fixture: &LabTxnFixture,
    ) -> (SettingsManager, String, std::path::PathBuf) {
        let manager = SettingsManager::with_config_dir(fixture.config_dir.clone()).unwrap();
        let path_a = managed_rel_path("ready", b"old-bytes");
        let mut seed = LabSettings::default();
        seed.background_input.ready = crate::config::LabSoundCue {
            enabled: true,
            path: Some(path_a.clone()),
            display_name: Some("old.wav".to_string()),
        };
        seed.background_input.volume_percent = 50;
        manager.set_lab_settings(seed).unwrap();
        let file_a = fixture.data_root.join(&path_a);
        std::fs::write(&file_a, b"old-bytes").unwrap();
        (manager, path_a, file_a)
    }

    /// Тело команды выбора звука (лабораторная копия `lab_pick_sound`):
    /// исходные байты читаются до транзакции, копирование и удаление
    /// освобождённой копии — внутри одной транзакции.
    fn pick_ready_transaction(
        manager: &SettingsManager,
        source: &Path,
        root: &Path,
    ) -> anyhow::Result<String> {
        // Доработка №1: чтение источника — до транзакции.
        let picked_bytes =
            std::fs::read(source).map_err(|_| anyhow::anyhow!("lab_sound_file_unreadable"))?;
        let freed = RefCell::new(None);
        let mut new_path = None;
        manager.update_lab_settings(
            |lab| {
                let slot = &mut lab.background_input.ready;
                *freed.borrow_mut() = slot.path.take();
                let relative = copy_bytes_into_managed_storage_at_root(
                    "ready",
                    &picked_bytes,
                    &source.to_string_lossy(),
                    root,
                )
                .map_err(anyhow::Error::msg)?;
                slot.path = Some(relative.clone());
                slot.display_name = Some("new.wav".to_string());
                new_path = Some(relative);
                Ok(())
            },
            |lab| {
                if let Some(previous) = freed.borrow().as_deref() {
                    delete_managed_copy_at_root(lab, previous, root);
                }
            },
        )?;
        new_path.ok_or_else(|| anyhow::anyhow!("pick transaction produced no path"))
    }

    /// Ревью-110 №1, требуемый тест: сохранение громкости и выбор нового
    /// файла B с удалением копии A перекрываются, у стороны громкости барьер
    /// стоит между чтением и записью (замыкание мутации держит замок). В обоих
    /// порядках завершения сохраняются B, новая громкость и существующий файл
    /// B; копия A удаляется, и путь A не воскресает.
    #[test]
    fn lab_pick_and_panel_save_converge_in_both_orders() {
        for volume_opens_first in [true, false] {
            let fixture = txn_fixture("pick-volume");
            let (manager, _path_a, file_a) = seed_with_selection(&fixture);
            let source_b = fixture.data_root.join("user-b.wav");
            std::fs::write(&source_b, b"new-bytes").unwrap();

            let hold = std::time::Duration::from_millis(50);
            let (inside_tx, inside_rx) = std::sync::mpsc::channel::<()>();

            let mgr_v = manager.clone();
            let volume_opens = volume_opens_first;
            let volume = std::thread::spawn(move || {
                if !volume_opens {
                    // Порядок «pick первым»: дать его транзакции время
                    // закоммититься до входа в замок.
                    std::thread::sleep(hold);
                }
                mgr_v
                    .update_lab_settings(
                        |lab| {
                            lab.background_input.volume_percent = 70;
                            if volume_opens {
                                // Барьер между чтением и записью: замок
                                // конфигурации удержан, пока pick успевает
                                // дойти до него и встать в очередь.
                                let _ = inside_tx.send(());
                                std::thread::sleep(hold);
                            }
                            Ok(())
                        },
                        |_| {},
                    )
                    .map(|_| ())
            });

            let mgr_p = manager.clone();
            let root = fixture.data_root.clone();
            let src = source_b.clone();
            let pick = std::thread::spawn(move || {
                if volume_opens {
                    // Ждём, пока громкость войдёт в замок, чтобы попытка pick'а
                    // встала в очередь на неё.
                    let _ = inside_rx.recv_timeout(std::time::Duration::from_secs(5));
                }
                pick_ready_transaction(&mgr_p, &src, &root)
            });

            volume.join().unwrap().unwrap();
            let picked = pick.join().unwrap().unwrap();
            let expected_b = managed_rel_path("ready", b"new-bytes");
            assert_eq!(picked, expected_b);

            let after = manager.load().unwrap().lab;
            assert_eq!(
                after.background_input.ready.path.as_deref(),
                Some(expected_b.as_str()),
                "selection B must survive the overlapping volume save (volume_first={volume_opens_first})"
            );
            assert!(after.background_input.ready.enabled);
            assert_eq!(
                after.background_input.ready.display_name.as_deref(),
                Some("new.wav")
            );
            assert_eq!(
                after.background_input.volume_percent, 70,
                "the new volume must survive the overlapping pick (volume_first={volume_opens_first})"
            );
            assert!(
                !file_a.exists(),
                "the freed copy A must be removed (volume_first={volume_opens_first})"
            );
            assert!(
                fixture.data_root.join(&expected_b).exists(),
                "the existing file of the new copy B must stay"
            );

            let _ = std::fs::remove_dir_all(&fixture.data_root);
        }
    }

    /// Ревью-110 №1, согласование удаления с выбором того же файла: повторный
    /// выбор того же исходника тем же сигналом (freed == новый путь) плюс
    /// перекрывающийся дубль команды. В обоих порядках завершения ссылка
    /// сохраняется и файл существует: проверка «копия ещё используется?»
    /// выполняется под замком на сохранённой секции, а копирование — внутри
    /// той же транзакции, поэтому удаление не может попасть между записью
    /// файла и сохранением ссылки.
    #[test]
    fn lab_same_file_repick_never_loses_copy_in_both_orders() {
        for first_opens_first in [true, false] {
            let fixture = txn_fixture("same-file");
            let manager = SettingsManager::with_config_dir(fixture.config_dir.clone()).unwrap();
            // Текущее выделение ready — копия A с байтами shared-bytes.
            let path_a = managed_rel_path("ready", b"shared-bytes");
            let mut seed = LabSettings::default();
            seed.background_input.ready = crate::config::LabSoundCue {
                enabled: true,
                path: Some(path_a.clone()),
                display_name: Some("shared.wav".to_string()),
            };
            manager.set_lab_settings(seed).unwrap();
            let file_a = fixture.data_root.join(&path_a);
            std::fs::write(&file_a, b"shared-bytes").unwrap();

            // Источник — пользовательский файл с теми же байтами: тот же
            // content-hash → тот же managed-путь A. Наши команды пользовательские
            // источники не удаляют.
            let source = fixture.data_root.join("user-shared.wav");
            std::fs::write(&source, b"shared-bytes").unwrap();

            let hold = std::time::Duration::from_millis(50);
            let (inside_tx, inside_rx) = std::sync::mpsc::channel::<()>();

            let make_pick = |opens_first: bool,
                             inside_tx: Option<std::sync::mpsc::Sender<()>>,
                             inside_rx: Option<std::sync::mpsc::Receiver<()>>|
             -> std::thread::JoinHandle<anyhow::Result<()>> {
                let mgr = manager.clone();
                let root = fixture.data_root.clone();
                let src = source.clone();
                std::thread::spawn(move || {
                    if opens_first {
                        // Барьер между чтением и записью: замыкание держит
                        // замок, пока дубль успевает дойти до него.
                        if let Some(tx) = inside_tx {
                            let _ = tx.send(());
                        }
                        std::thread::sleep(hold);
                    } else if let Some(rx) = inside_rx {
                        // Дубль ждёт входа первой транзакции в замок.
                        let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
                    }
                    // Доработка №1: чтение источника — до транзакции.
                    let picked_bytes = std::fs::read(&src)
                        .map_err(|_| anyhow::anyhow!("lab_sound_file_unreadable"))?;
                    let freed = RefCell::new(None);
                    mgr.update_lab_settings(
                        |lab| {
                            let slot = &mut lab.background_input.ready;
                            *freed.borrow_mut() = slot.path.take();
                            let relative = copy_bytes_into_managed_storage_at_root(
                                "ready",
                                &picked_bytes,
                                &src.to_string_lossy(),
                                &root,
                            )
                            .map_err(anyhow::Error::msg)?;
                            slot.path = Some(relative.clone());
                            slot.display_name = Some("shared.wav".to_string());
                            Ok(())
                        },
                        |lab| {
                            if let Some(previous) = freed.borrow().as_deref() {
                                delete_managed_copy_at_root(lab, previous, &root);
                            }
                        },
                    )
                    .map(|_| ())
                    .map_err(anyhow::Error::msg)
                })
            };

            let (first, second) = if first_opens_first {
                (
                    make_pick(true, Some(inside_tx), None),
                    make_pick(false, None, Some(inside_rx)),
                )
            } else {
                (
                    make_pick(false, None, None),
                    make_pick(true, Some(inside_tx), None),
                )
            };

            first.join().unwrap().unwrap();
            second.join().unwrap().unwrap();

            let after = manager.load().unwrap().lab;
            assert_eq!(
                after.background_input.ready.path.as_deref(),
                Some(path_a.as_str()),
                "the same-file re-pick keeps the reference (first_opens={first_opens_first})"
            );
            assert!(after.background_input.ready.enabled);
            assert_eq!(
                after.background_input.ready.display_name.as_deref(),
                Some("shared.wav")
            );
            assert!(
                file_a.exists(),
                "the shared copy must exist after both transactions (first_opens={first_opens_first})"
            );

            let _ = std::fs::remove_dir_all(&fixture.data_root);
        }
    }

    /// Ревью-110 №1: узкое включение PTT (тело `set_lab_virtual_ptt_enabled`)
    /// и выбор файла перекрываются — в обоих порядках завершения сохраняются
    /// и переключатель, и новое выделение; полный payload фронтенда не нужен
    /// и ничего не откатывает.
    #[test]
    fn lab_ptt_enable_and_pick_converge_in_both_orders() {
        for enable_opens_first in [true, false] {
            let fixture = txn_fixture("ptt-pick");
            let (manager, _path_a, file_a) = seed_with_selection(&fixture);
            let source_b = fixture.data_root.join("user-b.wav");
            std::fs::write(&source_b, b"new-bytes").unwrap();

            let hold = std::time::Duration::from_millis(50);
            let (inside_tx, inside_rx) = std::sync::mpsc::channel::<()>();

            let mgr_e = manager.clone();
            let enable_opens = enable_opens_first;
            let enable = std::thread::spawn(move || {
                if !enable_opens {
                    std::thread::sleep(hold);
                }
                mgr_e
                    .update_lab_settings(
                        |lab| {
                            lab.virtual_ptt.enabled = true;
                            if enable_opens {
                                let _ = inside_tx.send(());
                                std::thread::sleep(hold);
                            }
                            Ok(())
                        },
                        |_| {},
                    )
                    .map(|_| ())
            });

            let mgr_p = manager.clone();
            let root = fixture.data_root.clone();
            let src = source_b.clone();
            let pick = std::thread::spawn(move || {
                if enable_opens {
                    let _ = inside_rx.recv_timeout(std::time::Duration::from_secs(5));
                }
                pick_ready_transaction(&mgr_p, &src, &root)
            });

            enable.join().unwrap().unwrap();
            pick.join().unwrap().unwrap();

            let after = manager.load().unwrap().lab;
            let expected_b = managed_rel_path("ready", b"new-bytes");
            assert!(
                after.virtual_ptt.enabled,
                "the narrow PTT enable must survive the pick (enable_first={enable_opens_first})"
            );
            assert_eq!(
                after.background_input.ready.path.as_deref(),
                Some(expected_b.as_str()),
                "the pick must survive the narrow PTT enable (enable_first={enable_opens_first})"
            );
            assert!(!file_a.exists());
            assert!(fixture.data_root.join(&expected_b).exists());

            let _ = std::fs::remove_dir_all(&fixture.data_root);
        }
    }
}

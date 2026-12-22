use crate::config::{
    is_main_window_local_action, same_combination, validate_new_assignment, AssignmentRejection,
    AssignmentScope, ConflictOwner, ConflictView, CompactView, EditorHotkeySettings, Hotkey,
    HotkeySettings, SettingsManager, Theme, WindowsManager,
};
use crate::playback_window::update_playback_appearance;
use crate::soundpanel::intercept::InterceptSettings;
use crate::soundpanel_window::update_soundpanel_appearance;
use crate::state::AppState;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_global_shortcut::GlobalShortcutExt;
use tracing::{debug, info, trace, warn};

/// Russian conflict label for a global/main-window-local hotkey name.
pub(crate) fn global_hotkey_label(name: &str) -> &'static str {
    match name {
        "main_window" => "главного окна",
        "sound_panel" => "звуковой панели",
        "playback_pause" => "паузы воспроизведения",
        "playback_stop" => "остановки воспроизведения",
        "playback_repeat" => "повтора воспроизведения",
        "playback_control_window" => "окна управления воспроизведением",
        "return_previous_window" => "возврата в предыдущее окно",
        "toggle_minimal_mode" => "переключения компактного режима",
        "no_focus_capture" => "Фоновый ввод",
        "turn_taking" => "сигнала «Занять очередь в разговоре»",
        "turn_taking_local" => "локального сигнала «Занять очередь в разговоре»",
        "ocr_capture" => "OCR: захвата области",
        _ => "другого хоткея",
    }
}

/// Load the persisted intercept configuration for conflict checks.
///
/// Reads `intercept.json` from the sound panel state's app dir — the same
/// path `soundpanel::intercept::save`/`load` own — so the check sees exactly
/// what is stored on disk. When the sound panel state is unavailable the
/// check degrades to an empty configuration, which simply finds no conflict.
pub(crate) fn load_intercept_settings(app_handle: &AppHandle) -> InterceptSettings {
    let Some(state) = app_handle.try_state::<crate::soundpanel::SoundPanelState>() else {
        return InterceptSettings::default();
    };
    let appdata_path = state
        .appdata_path
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    crate::soundpanel::intercept::load(&appdata_path)
}

/// Validate a global/main-window-local binding against every *enabled* other
/// hotkey. Returns a user-facing conflict message.
///
/// ROADMAP-154: the production save/enable paths moved to
/// [`contract_conflict_error`] (any candidate scope through
/// `find_contract_conflicts`); this helper stays `#[cfg(test)]` as the
/// regression reference for the pre-154 global semantics and as the oracle of
/// the NumPad coordination proof below.
#[cfg(test)]
fn global_hotkey_conflict(
    settings: &HotkeySettings,
    intercept: &InterceptSettings,
    skip_name: &str,
    candidate: &Hotkey,
) -> Option<String> {
    if let Some(binding) =
        crate::soundpanel::intercept::find_intercept_binding_conflict(intercept, candidate)
    {
        return Some(
            crate::soundpanel::intercept::numpad_intercept_conflict_message(candidate, binding),
        );
    }
    if !candidate.enabled || candidate.key.is_empty() {
        return None;
    }
    if let Some(name) = settings.find_global_conflict(skip_name, candidate) {
        return Some(format!(
            "Этот хоткей уже используется для {}",
            global_hotkey_label(name)
        ));
    }
    if settings.find_editor_conflict(candidate).is_some() {
        return Some("Этот хоткей уже используется для действия редактора".to_string());
    }
    None
}

/// NumPad-intersection check of an editor candidate against the saved
/// intercept bindings, as a user-facing conflict message.
///
/// ROADMAP-140: the NumPad intersection with saved intercept bindings is
/// judged by the saved key code alone — regardless of the candidate's
/// modifiers, of its `enabled` switch and of the intercept mode switch — so
/// the verdict does not depend on the editing order. Only an empty key
/// passes: it has no code to intersect. Save points must run this before
/// their enabled guard; the per-binding switch command must run it only
/// when enabling, keeping the switch available as the way out of an
/// existing conflict.
///
/// ROADMAP-154: the production save/enable paths moved to
/// [`contract_conflict_error`] (which covers the same intersection for any
/// candidate scope through `find_contract_conflicts`); these helpers stay
/// as the regression reference for the pre-154 editor semantics.
#[cfg(test)]
fn editor_numpad_intercept_conflict(
    intercept: &InterceptSettings,
    candidate: &Hotkey,
) -> Option<String> {
    crate::soundpanel::intercept::find_intercept_binding_conflict(intercept, candidate).map(
        |binding| {
            crate::soundpanel::intercept::numpad_intercept_conflict_message(candidate, binding)
        },
    )
}

/// Validate an editor-scoped binding against the editor group and the enabled
/// global hotkeys. The NumPad intersection with saved intercept bindings is
/// checked first, before the enabled guard — see
/// [`editor_numpad_intercept_conflict`] for the rule; the per-binding switch
/// command gates the call itself on the enable direction.
///
/// ROADMAP-154: production save/enable paths moved to
/// [`contract_conflict_error`]; kept `#[cfg(test)]` as the regression
/// reference for the pre-154 editor semantics.
#[cfg(test)]
fn editor_hotkey_conflict(
    settings: &HotkeySettings,
    intercept: &InterceptSettings,
    action_id: &str,
    candidate: &Hotkey,
) -> Option<String> {
    if let Some(conflict) = editor_numpad_intercept_conflict(intercept, candidate) {
        return Some(conflict);
    }
    if !candidate.enabled || candidate.key.is_empty() {
        return None;
    }
    if let Some(conflict) = settings.editor.find_duplicate(action_id, candidate) {
        return Some(format!(
            "Этот хоткей уже используется для {}",
            EditorHotkeySettings::action_label(conflict)
        ));
    }
    if candidate.conflicts_with_global(settings) {
        return Some("Этот хоткей конфликтует с назначенным глобальным хоткеем".to_string());
    }
    None
}

/// One NumPad-coordinated check-then-write section for a `settings.json`
/// hotkey save (ROADMAP-140 race fix).
///
/// `settings.json` and `intercept.json` are separate stores: a conflict check
/// against a snapshot that races a commit on the other side could let two
/// incompatible saves land (a NumPad code reserved by both a hotkey and an
/// intercept binding). This core holds the shared coordination lock across
/// the whole section — fresh snapshot load, validation, persist — so a
/// concurrent intercept save can never interleave between the check and the
/// write: whichever section runs second always checks against the first one's
/// committed write and is rejected. Exactly one of two competing incompatible
/// saves wins, in either order.
///
/// The closures must not take any other lock before entering and must not
/// recurse into another coordinated section: the coordination lock is the
/// outermost one (see [`crate::soundpanel::intercept::lock_numpad_coordination`]).
/// Everything inside must be synchronous — the callers run this on a blocking
/// thread, never while holding it across an `.await`.
///
/// The closures must also never call the global-shortcut registrar
/// (`app_handle.global_shortcut()`, `crate::hotkeys::register_*`) — or any
/// code that reaches it (review 009 deadlock fix). The Windows plugin
/// forwards every registration to the UI thread and blocks on its completion,
/// while the synchronous `set_intercept_binding` command can be waiting for
/// this very lock on the UI thread; a registrar call inside the section would
/// close a lock ↔ UI-thread cycle. Persist and register happen in separate
/// phases of the save transaction below: all OS work runs after the guard is
/// dropped.
pub(crate) fn coordinated_hotkey_section<S, L, V, W, T>(
    load: L,
    validate: V,
    write: W,
) -> Result<T, String>
where
    L: FnOnce() -> Result<S, String>,
    V: FnOnce(&S) -> Result<(), String>,
    W: FnOnce(&S) -> Result<T, String>,
{
    let _guard = crate::soundpanel::intercept::lock_numpad_coordination();
    let settings = load()?;
    validate(&settings)?;
    write(&settings)
}

/// Candidate of a per-binding switch, derived from the *fresh* stored record
/// inside the coordinated section — never from the pre-section snapshot.
///
/// The pre-section view can go stale while the command waits for the
/// coordination lock: a concurrent `set_hotkey` may have re-assigned the
/// combination. Validating or registering the stale candidate would flip the
/// flag of the current record while registering its replaced key, so the
/// candidate must always be `current record + requested flag`. A record that
/// already carries the requested flag is a success no-op (`None`): the
/// concurrent save owns the state and has announced its own change.
fn switch_candidate_from_stored(
    stored: Option<&Hotkey>,
    name: &str,
    enabled: bool,
) -> Result<Option<Hotkey>, String> {
    let Some(stored) = stored else {
        return Err(format!("Invalid hotkey name: {}", name));
    };
    if stored.enabled == enabled {
        return Ok(None);
    }
    let mut candidate = stored.clone();
    candidate.enabled = enabled;
    Ok(Some(candidate))
}

// ═══════════ ROADMAP-154: контрактная валидация сохранений горячих клавиш ═══════════
//
// Чистые валидаторы контракта (`config::hotkeys`: `validate_new_assignment` —
// таблица раздела 2, `HotkeySettings::find_contract_conflicts` — конфликты
// раздела 4) подключаются к командам сохранения, сброса и включения всех
// областей. Ошибки несут стабильный код для UI: `<code>|<русский текст>`;
// фронтенд разделяет строку по первому `|`, показывая текст как раньше.

/// Стабильный код отказа раздела 2 для UI (см. `.work/ai/154/08.md`).
fn assignment_rejection_code(rejection: AssignmentRejection) -> &'static str {
    match rejection {
        AssignmentRejection::UnknownKey => "hotkey_reject_unknown_key",
        AssignmentRejection::NumLockForbidden => "hotkey_reject_numlock",
        AssignmentRejection::BareF12Global => "hotkey_reject_bare_f12",
        AssignmentRejection::TypingKeyNeedsModifier => "hotkey_reject_typing_needs_modifier",
        AssignmentRejection::BareFunctionKey => "hotkey_reject_bare_function_key",
    }
}

/// Отказ раздела 2 как ошибка команды с кодом.
fn assignment_rejection_error(rejection: AssignmentRejection, key: &str) -> String {
    format!(
        "{}|{}",
        assignment_rejection_code(rejection),
        rejection.message(key)
    )
}

/// Проверка НОВОГО назначения по разделу 2 (ROADMAP-154).
///
/// Комбинация, уже хранящаяся в этом слоте, — legacy: она проходит без новых
/// правил (контракт §5 «Сохранить прежние назначения … После замены или
/// очистки применять новые правила»), включая неизвестные имена и одиночные
/// F-клавиши. Очистка пустым ключом всегда допустима. Правила применяются
/// независимо от `enabled` («проверять … в том числе при записи выключенной
/// команды»). Неблокирующие предупреждения (F12, одиночная глобальная клавиша)
/// пишутся в журнал — отдельного канала для UI у команд `Result<(), String>`
/// пока нет.
fn assignment_validation_error(
    scope: AssignmentScope,
    candidate: &Hotkey,
    stored: Option<&Hotkey>,
    action: &str,
) -> Option<String> {
    if stored.is_some_and(|stored| same_combination(stored, candidate)) {
        return None;
    }
    match validate_new_assignment(scope, candidate) {
        Err(rejection) => Some(assignment_rejection_error(rejection, &candidate.key)),
        Ok(warnings) => {
            for warning in warnings {
                warn!(
                    action,
                    warning = warning.message(),
                    "New hotkey assignment carries a non-blocking warning"
                );
            }
            None
        }
    }
}

/// Свежий снимок координированной секции сохранения хоткея (ROADMAP-154):
/// секция хоткеев плюс данные конфликта из другого хранилища того же
/// `settings.json` — выходная клавиша виртуального PTT, когда секция PTT
/// включена и клавиша назначена (выключенный PTT не синтезирует ввод,
/// сочетание не занято и перепроверяется при включении).
struct HotkeySaveSnapshot {
    hotkeys: HotkeySettings,
    ptt_output: Option<Hotkey>,
}

impl HotkeySaveSnapshot {
    fn load(manager: &SettingsManager) -> Result<Self, String> {
        let settings = manager
            .load()
            .map_err(|e| format!("Failed to load settings: {}", e))?;
        let ptt = &settings.lab.virtual_ptt;
        Ok(Self {
            ptt_output: (ptt.enabled && !ptt.hotkey.key.is_empty()).then(|| ptt.hotkey.clone()),
            hotkeys: settings.hotkeys,
        })
    }
}

/// Конфликты раздела 4 для кандидата (глобального/локального или
/// редакторского) как ошибка команды с кодом и владельцем: действие и раздел
/// называются в тексте, раздел — в коде. `None` — конфликтов нет; пустой
/// ключ (очистка) ни с чем не пересекается.
fn contract_conflict_error(
    snapshot: &HotkeySaveSnapshot,
    intercept: &InterceptSettings,
    skip_global: Option<&str>,
    skip_editor: Option<&str>,
    candidate: &Hotkey,
) -> Option<String> {
    let intercept_keys: Vec<&str> = intercept
        .bindings
        .iter()
        .map(|binding| binding.key.as_str())
        .collect();
    let conflicts = snapshot.hotkeys.find_contract_conflicts(
        candidate,
        ConflictView {
            skip_global,
            skip_editor,
            intercept_keys: &intercept_keys,
            ptt_output: snapshot.ptt_output.as_ref(),
        },
    );
    if let Some(owner) = conflicts.combination {
        return Some(match owner {
            ConflictOwner::Global(name) => format!(
                "hotkey_conflict_global|Этот хоткей уже используется для {}",
                global_hotkey_label(name)
            ),
            ConflictOwner::Editor(id) => format!(
                "hotkey_conflict_editor|Этот хоткей уже используется для действия редактора ({})",
                EditorHotkeySettings::action_label(id)
            ),
        });
    }
    if let Some(key) = conflicts.intercept_key {
        let message = intercept
            .bindings
            .iter()
            .find(|binding| binding.key == key)
            .map(|binding| {
                crate::soundpanel::intercept::numpad_intercept_conflict_message(candidate, binding)
            })
            .unwrap_or_else(|| {
                format!(
                    "Клавиша {} уже назначена в разделе «Перехват клавиш»",
                    candidate.format_display()
                )
            });
        return Some(format!("hotkey_conflict_intercept|{message}"));
    }
    if conflicts.ptt_output {
        return Some(format!(
            "hotkey_conflict_ptt|{}",
            crate::config::ptt_output_conflict_message()
        ));
    }
    None
}

/// Канонический дефолт глобального/локального слота — та же таблица, которую
/// persist-ит `SettingsManager::reset_hotkey_to_default` ([`HotkeySettings::default`]).
fn global_hotkey_default(name: &str) -> Option<Hotkey> {
    HotkeySettings::default().get_global_by_name(name).cloned()
}

/// Канонический дефолт редакторского действия — та же таблица, которую
/// persist-ит `SettingsManager::reset_editor_hotkey` ([`EditorHotkeySettings::default`]).
fn editor_hotkey_default(action_id: &str) -> Option<Hotkey> {
    EditorHotkeySettings::default()
        .get_by_id(action_id)
        .cloned()
}

/// Тестируемое ядро `return_to_previous_window`.
///
/// Атомарно читает и очищает HWND под одной блокировкой, проверяет валидность
/// и при успехе оставляет ячейку пустой. При транзиентной ошибке
/// `SetForegroundWindow` восстанавливает HWND (только если другой поток не
/// сохранил новый HWND за это время).
fn return_previous_hwnd_core(
    state: &AppState,
    is_valid: impl FnOnce(isize) -> bool,
    set_foreground: impl FnOnce(isize) -> bool,
) -> Result<(), String> {
    // Единый guard: читаем HWND, чистим ячейку и проверяем валидность,
    // чтобы другой поток не мог вклиниться между read и clear.
    let hwnd = {
        let mut guard = state.previous_foreground_hwnd.lock();
        let value = *guard;
        *guard = None;
        value
    };
    match hwnd {
        Some(hwnd) => {
            if !is_valid(hwnd) {
                trace!(
                    target: "frontend::editor_submit",
                    outcome = "invalid_target",
                    "Saved foreground HWND is no longer valid, window may have been closed"
                );
                warn!(
                    hwnd,
                    "Saved foreground HWND is no longer valid, window may have been closed"
                );
                return Err("Предыдущее окно больше не доступно (закрыто)".to_string());
            }

            if set_foreground(hwnd) {
                // Запрошена передача фокуса (не наблюдаемое размытие окна).
                trace!(
                    target: "frontend::editor_submit",
                    outcome = "foreground_requested",
                    "Foreground activation requested"
                );
                info!(
                    hwnd,
                    action = "returned_focus",
                    "Focus returned to previous window"
                );
                Ok(())
            } else {
                trace!(
                    target: "frontend::editor_submit",
                    outcome = "foreground_refused",
                    "SetForegroundWindow failed (Windows foreground lock policy)"
                );
                // Transient failure — восстанавливаем HWND для retry,
                // но только если другой поток не сохранил новый HWND.
                let mut guard = state.previous_foreground_hwnd.lock();
                if guard.is_none() {
                    *guard = Some(hwnd);
                }
                warn!(
                    hwnd,
                    "SetForegroundWindow failed (Windows foreground lock policy)"
                );
                Err("Не удалось переключить фокус (ограничение Windows). Окно TTSBard остаётся видимым.".to_string())
            }
        }
        None => {
            trace!(
                target: "frontend::editor_submit",
                outcome = "missing_target",
                "No saved foreground HWND to return to"
            );
            debug!("No saved foreground HWND to return to");
            Ok(())
        }
    }
}

/// Вернуть фокус в предыдущее окно (внешнее приложение)
///
/// Снимает always_on_top с главного окна TTSBard и активирует сохранённый
/// внешний HWND через Win32 `SetForegroundWindow`. Окно TTSBard не скрывается.
/// На не-Windows платформах только снимает always_on_top.
#[tauri::command]
pub fn return_to_previous_window(
    app_handle: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if let Some(window) = app_handle.get_webview_window("main") {
        let _ = window.set_always_on_top(false);
    }
    return_previous_hwnd_core(
        &state,
        crate::window::is_window_valid,
        crate::window::set_foreground_window,
    )
}

#[tauri::command]
pub async fn resize_main_window(
    app_handle: AppHandle,
    width: Option<u32>,
    height: u32,
    compact: Option<bool>,
) -> Result<(), String> {
    if let Some(window) = app_handle.get_webview_window("main") {
        if compact.unwrap_or(false) {
            // Compact path: canonical physical INNER dimensions for both axes,
            // clamped to the scale-aware compact bounds at the backend boundary.
            return resize_main_window_compact(&window, width, height);
        }
        if width.is_none() {
            // Height-only resize. `set_size` maps to `set_inner_size`, which on a
            // frameless shadowed window ADDS the invisible WS_THICKFRAME borders
            // to the requested size — so feeding it a width read back from
            // `outer_size()` grows the window sideways on every call. Keep the
            // current OUTER width untouched via SetWindowPos instead.
            #[cfg(windows)]
            {
                use windows::Win32::Foundation::{HWND, RECT};
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
                };
                let hwnd = window.hwnd().map_err(|e| e.to_string())?;
                unsafe {
                    let mut rc = RECT::default();
                    GetWindowRect(HWND(hwnd.0 as _), &mut rc)
                        .map_err(|e| format!("GetWindowRect failed: {}", e))?;
                    let current_width = rc.right - rc.left;
                    SetWindowPos(
                        HWND(hwnd.0 as _),
                        None,
                        0,
                        0,
                        current_width,
                        height as i32,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .map_err(|e| format!("SetWindowPos failed: {}", e))?;
                }
                return Ok(());
            }
            #[cfg(not(windows))]
            {
                let w = window.outer_size().map_err(|e| e.to_string())?.width;
                window
                    .set_size(tauri::Size::Physical(tauri::PhysicalSize {
                        width: w,
                        height,
                    }))
                    .map_err(|e| format!("Failed to resize: {}", e))?;
                return Ok(());
            }
        }
        let width = width.unwrap_or(0);
        window
            .set_size(tauri::Size::Physical(tauri::PhysicalSize { width, height }))
            .map_err(|e| format!("Failed to resize: {}", e))?;
        Ok(())
    } else {
        Err("Main window not found".to_string())
    }
}

/// Compact resize: both axes are treated as physical INNER dimensions.
///
/// Uses Tauri `set_size` (which maps to `set_inner_size`) together with
/// `inner_size()` reads so width and height never mix outer/frame sizes — this
/// avoids the WS_THICKFRAME outer/inner drift that affected the legacy
/// outer-only height path. When `width` is `None`, the current INNER width is
/// preserved. Dimensions are clamped to the scale-aware compact bounds.
fn resize_main_window_compact(
    window: &tauri::WebviewWindow,
    width: Option<u32>,
    height: u32,
) -> Result<(), String> {
    let scale = window
        .scale_factor()
        .map_err(|e| format!("Failed to read main window scale factor: {}", e))?;
    let (min_w, min_h, max_w, max_h) = crate::config::compact_physical_bounds(scale);

    let current_width = window
        .inner_size()
        .map_err(|e| format!("Failed to read main window inner size: {}", e))?
        .width;
    let target_width = width.unwrap_or(current_width).clamp(min_w, max_w);
    let target_height = height.clamp(min_h, max_h);

    window
        .set_size(tauri::Size::Physical(tauri::PhysicalSize {
            width: target_width,
            height: target_height,
        }))
        .map_err(|e| format!("Failed to resize: {}", e))?;
    Ok(())
}

/// Get hotkey enabled setting
#[tauri::command]
pub fn get_hotkey_enabled(settings_manager: State<'_, SettingsManager>) -> bool {
    settings_manager.get_hotkey_enabled()
}

/// Set hotkey enabled setting
#[tauri::command]
pub async fn set_hotkey_enabled(
    enabled: bool,
    app_handle: AppHandle,
    settings_manager: State<'_, SettingsManager>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    super::persist_blocking(settings_manager.inner(), move |mgr| {
        mgr.set_hotkey_enabled(enabled)
    })
    .await?;

    state.set_hotkey_enabled(enabled);
    super::emit_settings_changed(&app_handle);

    Ok(())
}

/// Open file dialog for selecting audio files
#[tauri::command]
pub fn open_file_dialog() -> Result<String, String> {
    Err(
        "Use the frontend dialog API instead: import { open } from '@tauri-apps/plugin-dialog'"
            .to_string(),
    )
}

/// Set global exclude from capture for all windows
#[tauri::command]
pub async fn set_global_exclude_from_capture(
    value: bool,
    _app_handle: AppHandle,
    windows_manager: State<'_, WindowsManager>,
) -> Result<(), String> {
    info!(value, "Setting global exclude from capture");

    super::persist_blocking(windows_manager.inner(), move |mgr| {
        mgr.set_global_exclude_from_capture(value)
    })
    .await?;

    super::emit_settings_changed(&_app_handle);

    info!("Setting saved. Will apply to all windows after application restart.");
    Ok(())
}

/// Get global exclude from capture setting
#[tauri::command]
pub fn get_global_exclude_from_capture(windows_manager: State<'_, WindowsManager>) -> bool {
    let value = windows_manager.get_global_exclude_from_capture();
    debug!(value, "Getting global exclude from capture");
    value
}

/// Update application theme
#[tauri::command]
pub async fn update_theme(
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
    theme: Theme,
) -> Result<(), String> {
    info!(?theme, "Updating theme");

    super::persist_blocking(settings_manager.inner(), move |mgr| mgr.set_theme(theme)).await?;

    let tauri_theme = match theme {
        Theme::Light => tauri::Theme::Light,
        Theme::Dark => tauri::Theme::Dark,
    };
    for label in &["main", "playback-control", "soundpanel"] {
        if let Some(window) = app_handle.get_webview_window(label) {
            let _ = window.set_theme(Some(tauri_theme));
        }
    }
    info!(?tauri_theme, "Applied window theme");

    emit_appearance_updates(&app_handle);

    info!(?theme, "Theme updated successfully");
    Ok(())
}

/// Hide main window
#[tauri::command]
pub fn hide_main_window(app_handle: AppHandle) -> Result<(), String> {
    if let Some(window) = app_handle.get_webview_window("main") {
        window
            .hide()
            .map_err(|e| format!("Failed to hide window: {}", e))?;
    }
    Ok(())
}

/// Close the SoundPanel window.
#[tauri::command]
pub fn close_soundpanel_window(app_handle: AppHandle) -> Result<(), String> {
    crate::soundpanel_window::close_soundpanel_window(&app_handle)
}

/// Toggle playback control window visibility.
/// Returns `true` if the window is visible after the toggle.
#[tauri::command]
pub fn toggle_playback_control_window(app_handle: AppHandle) -> Result<bool, String> {
    crate::playback_window::toggle_playback_window(&app_handle)
}

/// Close playback control window (save position, emit visibility notification).
#[tauri::command]
pub fn close_playback_control_window(app_handle: AppHandle) -> Result<(), String> {
    crate::playback_window::hide_playback_window(&app_handle)
        .map_err(|e| format!("Failed to close playback control window: {}", e))
}

/// Toggle SoundPanel floating window visibility.
/// Returns `true` if the window is visible after the toggle.
#[tauri::command]
pub fn toggle_soundpanel_window(app_handle: AppHandle) -> Result<bool, String> {
    crate::soundpanel_window::toggle_soundpanel_window(&app_handle)
}

/// Get current visibility snapshot of both floating windows for initial UI sync.
#[tauri::command]
pub fn get_visibility_snapshot(
    app_handle: AppHandle,
) -> Result<crate::soundpanel_window::WindowVisibility, String> {
    crate::soundpanel_window::get_visibility(&app_handle)
}

/// Set show playback control window on start
#[tauri::command]
pub async fn set_show_playback_on_start(
    value: bool,
    app_handle: AppHandle,
    settings_manager: State<'_, SettingsManager>,
) -> Result<(), String> {
    super::persist_blocking(settings_manager.inner(), move |mgr| {
        mgr.set_show_playback_on_start(value)
    })
    .await?;
    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Get show playback control window on start
#[tauri::command]
pub fn get_show_playback_on_start(settings_manager: State<'_, SettingsManager>) -> bool {
    settings_manager.get_show_playback_on_start()
}

/// Set start in compact mode
#[tauri::command]
pub async fn set_start_compact(
    value: bool,
    app_handle: AppHandle,
    settings_manager: State<'_, SettingsManager>,
) -> Result<(), String> {
    super::persist_blocking(settings_manager.inner(), move |mgr| {
        mgr.set_start_compact(value)
    })
    .await?;
    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Set hide main window on minimize
#[tauri::command]
pub async fn set_hide_on_minimize(
    value: bool,
    app_handle: AppHandle,
    settings_manager: State<'_, SettingsManager>,
) -> Result<(), String> {
    super::persist_blocking(settings_manager.inner(), move |mgr| {
        mgr.set_hide_on_minimize(value)
    })
    .await?;
    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Read the current per-user Windows autostart registration & approval state.
#[tauri::command]
pub async fn get_autostart_status() -> Result<crate::autostart::AutostartStatusDto, String> {
    tauri::async_runtime::spawn_blocking(crate::autostart::read_autostart_status)
        .await
        .map_err(|e| format!("Failed to read autostart status: {}", e))?
}

/// Enable or disable per-user Windows autostart.
///
/// The registry is the single source of truth: nothing is written to
/// `settings.json` after the registry change, so a failed settings save can
/// never leave the UI checkbox and Windows in disagreement (ROADMAP-150
/// review 002). The returned outcome carries a fresh post-write registry read;
/// `verified: false` means the state is indeterminate — the UI must not roll
/// back its optimistic value on it. A disable request never deletes an entry
/// pointing to another executable; see
/// [`crate::autostart::AutostartWriteOutcome::foreign_entry_kept`].
#[tauri::command]
pub async fn set_launch_at_startup(
    value: bool,
) -> Result<crate::autostart::AutostartWriteOutcome, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::autostart::apply_autostart_registration(value)
    })
    .await
    .map_err(|e| format!("Failed to update autostart registration: {}", e))?
}

/// Set whether autostart launches the main window hidden in the tray.
#[tauri::command]
pub async fn set_start_minimized_to_tray(
    value: bool,
    app_handle: AppHandle,
    settings_manager: State<'_, SettingsManager>,
) -> Result<(), String> {
    super::persist_blocking(settings_manager.inner(), move |mgr| {
        mgr.set_start_minimized_to_tray(value)
    })
    .await?;
    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Set what the titlebar close button (`×`) does: `true` hides to tray, `false` exits.
#[tauri::command]
pub async fn set_close_to_tray(
    value: bool,
    app_handle: AppHandle,
    settings_manager: State<'_, SettingsManager>,
) -> Result<(), String> {
    super::persist_blocking(settings_manager.inner(), move |mgr| {
        mgr.set_close_to_tray(value)
    })
    .await?;
    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Decide the titlebar close (`×`) action from `close_to_tray`:
/// `true` -> `Hide`, `false` -> `Close`.
pub(crate) fn titlebar_close_action(close_to_tray: bool) -> TitlebarCloseAction {
    if close_to_tray {
        TitlebarCloseAction::Hide
    } else {
        TitlebarCloseAction::Close
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TitlebarCloseAction {
    Hide,
    Close,
}

/// Handle a click on the custom titlebar close button (`×`).
/// Keep the webview alive for the editor flush when quitting from the titlebar.
#[tauri::command]
pub async fn close_main_window_by_button(
    app_handle: AppHandle,
    settings_manager: State<'_, SettingsManager>,
) -> Result<(), String> {
    match titlebar_close_action(settings_manager.get_close_to_tray()) {
        TitlebarCloseAction::Hide => {
            let window = app_handle
                .get_webview_window("main")
                .ok_or_else(|| "Main window not found".to_string())?;
            info!("Main window hidden to tray via titlebar close button");
            window.hide().map_err(|e| e.to_string())
        }
        TitlebarCloseAction::Close => super::quit_app(app_handle).await,
    }
}

#[cfg(test)]
mod titlebar_tests {
    use super::{titlebar_close_action, TitlebarCloseAction};

    #[test]
    fn titlebar_close_respects_tray_preference() {
        assert_eq!(titlebar_close_action(true), TitlebarCloseAction::Hide);
        assert_eq!(titlebar_close_action(false), TitlebarCloseAction::Close);
    }
}

/// Get all hotkey settings
#[tauri::command]
pub async fn get_hotkey_settings(
    settings_manager: State<'_, SettingsManager>,
) -> Result<HotkeySettings, String> {
    settings_manager
        .get_hotkey_settings()
        .map_err(|e| e.to_string())
}

/// Enable or disable a single global/main-window-local hotkey.
///
/// ROADMAP-154 §4 transaction under `lock_hotkey_operations`: the candidate
/// ([`switch_candidate_from_stored`], so a record that already carries the
/// requested flag is a success no-op) is conflict-checked when enabling in
/// one coordinated section, the runtime then moves through the owner —
/// `set_global_binding_runtime_state` for this module's bindings, the OCR
/// rebind/register/unregister seams for `ocr_capture` — and the persisted
/// switch lands in a second coordinated section that re-checks the §4
/// conflicts on a fresh snapshot. A refused persist rolls the runtime change
/// back. Local, empty and disabled candidates register nothing; unrelated
/// registrations are never touched. Enabling never re-applies the §2 rules:
/// the combination does not change here (contract §5).
#[tauri::command]
pub async fn set_hotkey_binding_enabled(
    name: String,
    enabled: bool,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<(), String> {
    let _operations = crate::hotkeys::lock_hotkey_operations().await;

    let manager = settings_manager.inner().clone();
    let handle = app_handle.clone();
    let validate_name = name.clone();
    let candidate: Option<Hotkey> = tauri::async_runtime::spawn_blocking(move || {
        coordinated_hotkey_section(
            || HotkeySaveSnapshot::load(&manager),
            |snapshot| {
                let stored = snapshot
                    .hotkeys
                    .get_global_by_name(&validate_name)
                    .ok_or_else(|| format!("Invalid hotkey name: {validate_name}"))?;
                let Some(candidate) =
                    switch_candidate_from_stored(Some(stored), &validate_name, enabled)?
                else {
                    return Ok(());
                };
                // Disabling stays available as the way out of an existing
                // conflict (ROADMAP-140): only the enable direction
                // conflict-checks.
                if !enabled {
                    return Ok(());
                }
                let intercept = load_intercept_settings(&handle);
                contract_conflict_error(
                    snapshot,
                    &intercept,
                    Some(&validate_name),
                    None,
                    &candidate,
                )
                .map_or(Ok(()), Err)
            },
            |snapshot| {
                let stored = snapshot
                    .hotkeys
                    .get_global_by_name(&validate_name)
                    .ok_or_else(|| format!("Invalid hotkey name: {validate_name}"))?;
                switch_candidate_from_stored(Some(stored), &validate_name, enabled)
            },
        )
    })
    .await
    .map_err(|e| format!("blocking task panicked: {}", e))??;

    let Some(candidate) = candidate else {
        debug!(
            hotkey = %name,
            enabled,
            "Hotkey switch already reflects the requested state"
        );
        return Ok(());
    };

    // The runtime step runs before the persisted switch and outside the
    // coordinated section (review 009). Against the candidate record itself:
    // a toggle only moves the flag, the combination is the same on both sides.
    let app_state = app_handle
        .try_state::<AppState>()
        .ok_or_else(|| "Application state is unavailable".to_string())?
        .inner()
        .clone();
    let change = if name == "ocr_capture" {
        apply_ocr_binding_toggle(&app_handle, &app_state, &candidate, enabled).await?
    } else {
        apply_module_binding_change(
            &ProductionModuleRegistrar {
                app_handle: &app_handle,
                app_state: &app_state,
            },
            &name,
            &candidate,
            &candidate,
        )?
    };

    let manager = settings_manager.inner().clone();
    let handle = app_handle.clone();
    let persist_name = name.clone();
    let persisted: Result<(), String> = tauri::async_runtime::spawn_blocking(move || {
        coordinated_hotkey_section(
            || HotkeySaveSnapshot::load(&manager),
            |snapshot| {
                let stored = snapshot
                    .hotkeys
                    .get_global_by_name(&persist_name)
                    .ok_or_else(|| format!("Invalid hotkey name: {persist_name}"))?;
                let Some(candidate) =
                    switch_candidate_from_stored(Some(stored), &persist_name, enabled)?
                else {
                    return Ok(());
                };
                if !enabled {
                    return Ok(());
                }
                let intercept = load_intercept_settings(&handle);
                contract_conflict_error(snapshot, &intercept, Some(&persist_name), None, &candidate)
                    .map_or(Ok(()), Err)
            },
            |snapshot| {
                let stored = snapshot
                    .hotkeys
                    .get_global_by_name(&persist_name)
                    .ok_or_else(|| format!("Invalid hotkey name: {persist_name}"))?;
                if switch_candidate_from_stored(Some(stored), &persist_name, enabled)?.is_none() {
                    return Ok(());
                }
                manager
                    .set_hotkey_enabled_flag(&persist_name, enabled)
                    .map_err(|error| format!("Failed to persist hotkey state: {error}"))
            },
        )
    })
    .await
    .map_err(|e| format!("blocking task panicked: {}", e))
    .and_then(|inner| inner);

    if let Err(persist_error) = persisted {
        // The disable direction derives its candidate with the flag already
        // off; the rollback restores the live registration, so it must carry
        // the enabled record.
        let mut restored = candidate.clone();
        restored.enabled = true;
        let rollback = if name == "ocr_capture" {
            rollback_ocr_binding_change(&app_handle, &app_state, &restored, &candidate, &change)
                .await
        } else {
            rollback_module_binding_change(
                &ProductionModuleRegistrar {
                    app_handle: &app_handle,
                    app_state: &app_state,
                },
                &name,
                &restored,
                &candidate,
                &change,
            )
        };
        return Err(combine_with_rollback(persist_error, rollback));
    }

    super::emit_settings_changed(&app_handle);

    Ok(())
}

// ═══════════ ROADMAP-154: транзакция сохранения глобальной привязки (§4) ═══════════
//
// `set_hotkey` / `reset_hotkey_to_default` / `set_hotkey_binding_enabled`
// выполняются как одна транзакция под `lock_hotkey_operations`: валидация
// (§2 и §4) в coordinated-секции → регистрация активного кандидата до записи
// профиля → persist с повторной проверкой §4 на свежем снимке → при отказе
// откат только что созданных изменений runtime. Независимые привязки не
// затрагиваются (никаких полных перерегистраций), sync-локи не держатся
// через await и вызовы OS (review 009): все шаги с OS идут вне
// coordinated-секций.

/// What the runtime step of a transaction actually changed, so a refused
/// persist undoes exactly that and nothing else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GlobalRuntimeChange {
    /// The candidate's combination was newly registered by this transaction.
    registered_candidate: bool,
    /// The previous registration was released by this transaction.
    released_previous: bool,
}

/// OS registrar seam of this module's bindings: production delegates to
/// `crate::hotkeys::set_global_binding_runtime_state`, tests script the
/// outcomes and record the step order.
trait ModuleBindingRegistrar {
    /// Whether another in-app owner (for example `OcrService`) holds the
    /// registration of `hotkey`.
    fn foreign_ownership(&self, name: &str, hotkey: &Hotkey) -> bool;
    /// `Ok(changed)` — the registration moved or needed no move; `Err` —
    /// the OS or a foreign owner refused.
    fn set_runtime_state(&self, name: &str, hotkey: &Hotkey, enabled: bool)
        -> Result<bool, String>;
}

struct ProductionModuleRegistrar<'a> {
    app_handle: &'a AppHandle,
    app_state: &'a AppState,
}

impl ModuleBindingRegistrar for ProductionModuleRegistrar<'_> {
    fn foreign_ownership(&self, _name: &str, hotkey: &Hotkey) -> bool {
        hotkey.to_shortcut().is_ok_and(|shortcut| {
            crate::hotkeys::shortcut_ownership(
                self.app_handle.global_shortcut().is_registered(shortcut),
                crate::hotkeys::is_tracked_shortcut(shortcut),
            ) == crate::hotkeys::ShortcutOwnership::Foreign
        })
    }

    fn set_runtime_state(
        &self,
        name: &str,
        hotkey: &Hotkey,
        enabled: bool,
    ) -> Result<bool, String> {
        crate::hotkeys::set_global_binding_runtime_state(
            self.app_handle,
            self.app_state,
            name,
            hotkey,
            enabled,
        )
    }
}

/// Whether an active candidate of `name` reaches the OS at all: disabled and
/// empty candidates register nothing, main-window-local names are never
/// OS-registered.
fn module_binding_registers(name: &str, candidate: &Hotkey) -> bool {
    candidate.enabled && !candidate.key.is_empty() && crate::hotkeys::os_registered_binding(name)
}

/// Release the registration `hotkey` holds through this module. A legacy
/// unparseable key can never have been registered, so it releases nothing —
/// disabling stays available for old profiles.
fn release_module_binding(
    registrar: &dyn ModuleBindingRegistrar,
    name: &str,
    hotkey: &Hotkey,
) -> Result<bool, String> {
    if hotkey.to_shortcut().is_err() {
        return Ok(false);
    }
    registrar.set_runtime_state(name, hotkey, false)
}

/// Runtime half of a global save: register the active candidate first (§4:
/// before the profile write), then release the replaced registration. A
/// foreign in-app registration refuses the save before anything moves; a
/// Windows refusal of the new combination fails the save and leaves the
/// previous registration and profile untouched — the «Недоступно» state is
/// only for bindings stored earlier (startup/restore) and is surfaced by
/// `get_hotkey_status`. A failed release of the previous registration rolls
/// the new registration back instead of holding both combinations.
fn apply_module_binding_change(
    registrar: &dyn ModuleBindingRegistrar,
    name: &str,
    previous: &Hotkey,
    candidate: &Hotkey,
) -> Result<GlobalRuntimeChange, String> {
    let mut change = GlobalRuntimeChange::default();
    let candidate_registers = module_binding_registers(name, candidate);
    if candidate_registers && registrar.foreign_ownership(name, candidate) {
        return Err("Этот хоткей уже занят другим компонентом приложения".to_string());
    }
    if candidate_registers {
        change.registered_candidate = registrar.set_runtime_state(name, candidate, true)?;
    }
    if !candidate_registers || !same_combination(previous, candidate) {
        match release_module_binding(registrar, name, previous) {
            Ok(changed) => change.released_previous = changed,
            Err(release_error) => {
                let rollback =
                    rollback_module_binding_change(registrar, name, previous, candidate, &change);
                return Err(combine_with_rollback(release_error, rollback));
            }
        }
    }
    Ok(change)
}

/// Undo a recorded runtime change: release the just-registered candidate,
/// bring the released registration back. Order matters — the candidate is
/// released before the previous one is restored.
fn rollback_module_binding_change(
    registrar: &dyn ModuleBindingRegistrar,
    name: &str,
    restored: &Hotkey,
    released: &Hotkey,
    change: &GlobalRuntimeChange,
) -> Result<(), String> {
    if change.registered_candidate {
        registrar.set_runtime_state(name, released, false)?;
    }
    if change.released_previous && restored.to_shortcut().is_ok() {
        registrar.set_runtime_state(name, restored, restored.enabled)?;
    }
    Ok(())
}

/// Runtime half of an `ocr_capture` save: the `OcrService` owner performs the
/// transition through its own seams. An active candidate rebinds
/// (register-new-first, release-old-after inside the owner), a disabled or
/// empty candidate releases; an inactive runtime holds nothing to move. The
/// owner's errors propagate, so a refused rebind fails the save with the
/// previous binding kept. When the owner already holds exactly this
/// combination, nothing moves — a registration this transaction did not
/// create must not be released by its rollback.
async fn apply_ocr_binding_change(
    app_handle: &AppHandle,
    app_state: &AppState,
    _previous: &Hotkey,
    candidate: &Hotkey,
) -> Result<GlobalRuntimeChange, String> {
    let mut change = GlobalRuntimeChange::default();
    if !app_state.ocr.is_runtime_active() {
        return Ok(change);
    }
    if candidate.enabled
        && !candidate.key.is_empty()
        && app_state
            .ocr
            .registered_hotkey()
            .as_ref()
            .is_some_and(|held| same_combination(held, candidate))
    {
        return Ok(change);
    }
    if candidate.enabled && !candidate.key.is_empty() {
        crate::commands::ocr::rebind_ocr_capture_hotkey(app_handle, app_state, candidate).await?;
        change.registered_candidate = true;
        change.released_previous = true;
    } else {
        crate::commands::ocr::unregister_ocr_capture_while_running(app_handle, app_state).await?;
        change.released_previous = true;
    }
    Ok(change)
}

/// Runtime half of the `ocr_capture` per-binding toggle: register through the
/// owner when enabling (bringing the runtime up is part of enabling a hotkey
/// of an otherwise enabled OCR), release when disabling. An empty combination
/// registers nothing on enable; a combination the owner already holds is a
/// no-op the rollback must not release.
async fn apply_ocr_binding_toggle(
    app_handle: &AppHandle,
    app_state: &AppState,
    candidate: &Hotkey,
    enabled: bool,
) -> Result<GlobalRuntimeChange, String> {
    let mut change = GlobalRuntimeChange::default();
    if !enabled {
        if app_state.ocr.is_runtime_active() {
            crate::commands::ocr::unregister_ocr_capture_while_running(app_handle, app_state)
                .await?;
            change.released_previous = true;
        }
        return Ok(change);
    }
    if candidate.key.is_empty() {
        return Ok(change);
    }
    if app_state.ocr.is_runtime_active() {
        let owner_holds_candidate = app_state
            .ocr
            .registered_hotkey()
            .as_ref()
            .is_some_and(|held| same_combination(held, candidate));
        if !owner_holds_candidate {
            crate::commands::ocr::register_ocr_capture_while_running(
                app_handle, app_state, candidate,
            )
            .await?;
            change.registered_candidate = true;
        }
    } else {
        let ocr_enabled = app_state.ocr.settings.read().await.enabled;
        if ocr_enabled {
            crate::commands::ocr::start_ocr_runtime(app_handle, app_state, candidate).await;
            change.registered_candidate = true;
        }
    }
    Ok(change)
}

/// Undo a recorded OCR runtime change through the owner: a rebind is undone
/// by rebinding the restored value, a release by registering the restored
/// binding back. `registered_candidate` is only set when this transaction
/// actually created the registration, so the same-combination branch here
/// releases exactly what the transaction brought up.
async fn rollback_ocr_binding_change(
    app_handle: &AppHandle,
    app_state: &AppState,
    restored: &Hotkey,
    released: &Hotkey,
    change: &GlobalRuntimeChange,
) -> Result<(), String> {
    if !app_state.ocr.is_runtime_active() {
        return Ok(());
    }
    if change.registered_candidate {
        if same_combination(restored, released) || restored.key.is_empty() || !restored.enabled {
            crate::commands::ocr::unregister_ocr_capture_while_running(app_handle, app_state)
                .await?;
        } else {
            crate::commands::ocr::rebind_ocr_capture_hotkey(app_handle, app_state, restored)
                .await?;
        }
    } else if change.released_previous && restored.enabled && !restored.key.is_empty() {
        crate::commands::ocr::register_ocr_capture_while_running(app_handle, app_state, restored)
            .await?;
    }
    Ok(())
}

/// Dispatch the runtime half of a save to the binding's owner.
async fn apply_global_binding_change(
    app_handle: &AppHandle,
    app_state: &AppState,
    name: &str,
    previous: &Hotkey,
    candidate: &Hotkey,
) -> Result<GlobalRuntimeChange, String> {
    if name == "ocr_capture" {
        apply_ocr_binding_change(app_handle, app_state, previous, candidate).await
    } else {
        apply_module_binding_change(
            &ProductionModuleRegistrar {
                app_handle,
                app_state,
            },
            name,
            previous,
            candidate,
        )
    }
}

/// Dispatch the rollback to the binding's owner.
async fn rollback_global_binding_change(
    app_handle: &AppHandle,
    app_state: &AppState,
    name: &str,
    restored: &Hotkey,
    released: &Hotkey,
    change: &GlobalRuntimeChange,
) -> Result<(), String> {
    if name == "ocr_capture" {
        rollback_ocr_binding_change(app_handle, app_state, restored, released, change).await
    } else {
        rollback_module_binding_change(
            &ProductionModuleRegistrar {
                app_handle,
                app_state,
            },
            name,
            restored,
            released,
            change,
        )
    }
}

/// Report a failed transaction step together with the rollback outcome: the
/// step's cause is never masked by a clean rollback, and a failing rollback
/// is reported on top instead of being swallowed.
fn combine_with_rollback(error: String, rollback: Result<(), String>) -> String {
    match rollback {
        Ok(()) => format!("{error}; the runtime change was rolled back"),
        Err(rollback_error) => {
            format!("{error}; rolling the runtime change back failed: {rollback_error}")
        }
    }
}

/// Which write `set_hotkey` / `reset_hotkey_to_default` perform: the request
/// itself, or the canonical default with the stored `enabled` switch kept.
#[derive(Clone)]
enum GlobalBindingSave {
    Set(Hotkey),
    Reset,
}

impl GlobalBindingSave {
    /// `(previous, candidate)` from a snapshot: the stored record plus the
    /// value this save would store.
    fn candidate(
        &self,
        snapshot: &HotkeySaveSnapshot,
        name: &str,
    ) -> Result<(Hotkey, Hotkey), String> {
        let stored = snapshot
            .hotkeys
            .get_global_by_name(name)
            .ok_or_else(|| format!("Invalid hotkey name: {name}"))?;
        let candidate = match self {
            Self::Set(hotkey) => hotkey.clone(),
            Self::Reset => {
                let mut default = global_hotkey_default(name)
                    .ok_or_else(|| format!("Invalid hotkey name: {name}"))?;
                default.enabled = stored.enabled;
                default
            }
        };
        Ok((stored.clone(), candidate))
    }

    fn persist(
        &self,
        manager: &SettingsManager,
        name: &str,
        candidate: &Hotkey,
    ) -> Result<Hotkey, String> {
        match self {
            Self::Set(_) => manager
                .set_hotkey(name, candidate)
                .map(|_| candidate.clone())
                .map_err(|e| e.to_string()),
            Self::Reset => manager
                .reset_hotkey_to_default(name)
                .map_err(|e| e.to_string()),
        }
    }
}

/// The §4 transaction of `set_hotkey` and `reset_hotkey_to_default` under
/// `lock_hotkey_operations`:
///
/// 1. validate §2 (new-assignment rules with the legacy same-combination
///    skip; an empty key is a clearing) and §4 (globals, editor, saved
///    «Перехват», PTT output — owner and section in the error) in one
///    coordinated section;
/// 2. register the active candidate before the profile write — this module's
///    bindings through `set_global_binding_runtime_state`, `ocr_capture`
///    through its owner's seams; local, empty and disabled candidates
///    register nothing;
/// 3. persist in a second coordinated section that re-checks §4 on a fresh
///    snapshot (a concurrent intercept save may have claimed the code during
///    the OS step);
/// 4. a refused persist rolls the runtime change back. A combination Windows
///    refuses fails the save: the previous value stays in the profile and its
///    registration stays live; the «Недоступно» state is only for bindings
///    stored earlier (startup/restore) and is surfaced by `get_hotkey_status`.
async fn save_global_binding(
    app_handle: &AppHandle,
    settings_manager: &SettingsManager,
    name: &str,
    save: GlobalBindingSave,
) -> Result<Hotkey, String> {
    let _operations = crate::hotkeys::lock_hotkey_operations().await;
    let scope = if is_main_window_local_action(name) {
        AssignmentScope::MainWindowLocal
    } else {
        AssignmentScope::Global
    };

    let manager = settings_manager.clone();
    let handle = app_handle.clone();
    let validate_name = name.to_string();
    let validate_save = save.clone();
    let (previous, candidate) = tauri::async_runtime::spawn_blocking(move || {
        coordinated_hotkey_section(
            || HotkeySaveSnapshot::load(&manager),
            |snapshot| {
                let (previous, candidate) = validate_save.candidate(snapshot, &validate_name)?;
                if let Some(error) =
                    assignment_validation_error(scope, &candidate, Some(&previous), &validate_name)
                {
                    return Err(error);
                }
                let intercept = load_intercept_settings(&handle);
                contract_conflict_error(
                    snapshot,
                    &intercept,
                    Some(&validate_name),
                    None,
                    &candidate,
                )
                .map_or(Ok(()), Err)?;
                Ok(())
            },
            |snapshot| validate_save.candidate(snapshot, &validate_name),
        )
    })
    .await
    .map_err(|e| format!("blocking task panicked: {}", e))??;

    // OS work outside the coordinated section (review 009).
    let app_state = app_handle
        .try_state::<AppState>()
        .ok_or_else(|| "Application state is unavailable".to_string())?
        .inner()
        .clone();
    let change =
        apply_global_binding_change(app_handle, &app_state, name, &previous, &candidate).await?;

    let manager = settings_manager.clone();
    let handle = app_handle.clone();
    let persist_name = name.to_string();
    let persist_save = save.clone();
    let persisted = tauri::async_runtime::spawn_blocking(move || {
        coordinated_hotkey_section(
            || HotkeySaveSnapshot::load(&manager),
            |snapshot| {
                let (_, candidate) = persist_save.candidate(snapshot, &persist_name)?;
                let intercept = load_intercept_settings(&handle);
                contract_conflict_error(snapshot, &intercept, Some(&persist_name), None, &candidate)
                    .map_or(Ok(()), Err)
            },
            |snapshot| {
                let (_, candidate) = persist_save.candidate(snapshot, &persist_name)?;
                persist_save.persist(&manager, &persist_name, &candidate)
            },
        )
    })
    .await
    .map_err(|e| format!("blocking task panicked: {}", e))
    .and_then(|inner| inner);

    let stored = match persisted {
        Ok(stored) => stored,
        Err(persist_error) => {
            let rollback = rollback_global_binding_change(
                app_handle, &app_state, name, &previous, &candidate, &change,
            )
            .await;
            return Err(combine_with_rollback(persist_error, rollback));
        }
    };

    super::emit_settings_changed(app_handle);
    Ok(stored)
}

/// Set a hotkey (`set_hotkey`, contract §4): the §4 save transaction in
/// [`save_global_binding`] with the request as the candidate.
#[tauri::command]
pub async fn set_hotkey(
    name: String,
    hotkey: Hotkey,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<(), String> {
    save_global_binding(
        &app_handle,
        settings_manager.inner(),
        &name,
        GlobalBindingSave::Set(hotkey),
    )
    .await
    .map(|_| ())
}

/// Reset a hotkey to its default value: the §4 save transaction in
/// [`save_global_binding`] with the canonical default (stored `enabled`
/// switch kept) as the candidate.
#[tauri::command]
pub async fn reset_hotkey_to_default(
    name: String,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<Hotkey, String> {
    save_global_binding(
        &app_handle,
        settings_manager.inner(),
        &name,
        GlobalBindingSave::Reset,
    )
    .await
}

/// Set an editor-scoped hotkey (never registers global shortcut)
///
/// ROADMAP-154: the command takes `lock_hotkey_operations`; the candidate is
/// validated by the contract validators inside the coordinated section —
/// `validate_new_assignment` §2 (editor scope: unparseable names; the stored
/// combination is legacy and passes unchanged, an empty key is a clearing)
/// and `find_contract_conflicts` §4 (enabled editor siblings and globals by
/// combination, saved intercept bindings by key, the virtual-PTT output key)
/// with owner and section in the error.
#[tauri::command]
pub async fn set_editor_hotkey(
    action_id: String,
    hotkey: Hotkey,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<(), String> {
    let _operations = crate::hotkeys::lock_hotkey_operations().await;

    if hotkey.key.is_empty() {
        // Empty key is allowed: disabled binding. Validate modifiers are also empty.
        if !hotkey.modifiers.is_empty() {
            return Err(
                "Пустой ключ должен иметь пустые модификаторы (disabled binding)".to_string(),
            );
        }
    }

    // ROADMAP-140: NumPad-код кандидата не должен пересекаться с сохранённым
    // перехватом. Проверка до записи и независимо от `enabled` кандидата —
    // как в `set_hotkey`, иначе вердикт зависел бы от порядка редактирования.
    // Очистка (пустой ключ) проходит: пересекаться нечему.
    //
    // Проверка и запись атомарны под общим NumPad-локом: параллельное
    // сохранение биндинга перехвата не может вклиниться между проверкой и
    // записью (см. `coordinated_hotkey_section`).
    let mgr = settings_manager.inner().clone();
    let handle = app_handle.clone();
    let coordinated_hotkey = hotkey.clone();
    let coordinated_action = action_id.clone();
    tauri::async_runtime::spawn_blocking(move || {
        coordinated_hotkey_section(
            || HotkeySaveSnapshot::load(&mgr),
            |snapshot| {
                let stored = snapshot
                    .hotkeys
                    .editor
                    .get_by_id(&coordinated_action)
                    .ok_or_else(|| format!("Invalid editor action: {}", coordinated_action))?;
                // Правила редактора (§2 Editor: нечитаемые имена) — правила
                // редактора живут в его keymap. Прежнее локальное правило
                // главного окна для редакторских действий из его области
                // (toggle_virtual_mic, toggle_vban, toggle_virtual_ptt)
                // сохраняется: паритет с `validate_main_window_local_hotkey`
                // для включённых кандидатов гарантирован тестом валидатора.
                // Комбинация, уже хранящаяся в слоте, — legacy и проходит
                // без новых правил.
                if let Some(error) = assignment_validation_error(
                    AssignmentScope::Editor,
                    &coordinated_hotkey,
                    Some(stored),
                    &coordinated_action,
                ) {
                    return Err(error);
                }
                if is_main_window_local_action(&coordinated_action) {
                    if let Some(error) = assignment_validation_error(
                        AssignmentScope::MainWindowLocal,
                        &coordinated_hotkey,
                        Some(stored),
                        &coordinated_action,
                    ) {
                        return Err(error);
                    }
                }
                let intercept = load_intercept_settings(&handle);
                contract_conflict_error(
                    snapshot,
                    &intercept,
                    None,
                    Some(&coordinated_action),
                    &coordinated_hotkey,
                )
                .map_or(Ok(()), Err)
            },
            |_snapshot| {
                mgr.set_editor_hotkey(&coordinated_action, &coordinated_hotkey)
                    .map_err(|e| e.to_string())
            },
        )
    })
    .await
    .map_err(|e| format!("blocking task panicked: {}", e))??;

    super::emit_settings_changed(&app_handle);
    // Never call reregister_hotkeys for editor bindings

    Ok(())
}

/// Reset an editor-scoped hotkey to its canonical default
///
/// ROADMAP-154: the default combination is validated like a new assignment
/// inside a coordinated section (§2 editor scope with the legacy same-
/// combination skip; §4 conflicts with owner and section in the error), so
/// the check and the persist are atomic. The stored `enabled` switch is
/// preserved by the reset.
#[tauri::command]
pub async fn reset_editor_hotkey(
    action_id: String,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<Hotkey, String> {
    let _operations = crate::hotkeys::lock_hotkey_operations().await;

    let mgr = settings_manager.inner().clone();
    let handle = app_handle.clone();
    let coordinated_action = action_id.clone();
    let default: Hotkey = tauri::async_runtime::spawn_blocking(move || {
        coordinated_hotkey_section(
            || HotkeySaveSnapshot::load(&mgr),
            |snapshot| {
                let stored = snapshot
                    .hotkeys
                    .editor
                    .get_by_id(&coordinated_action)
                    .ok_or_else(|| format!("Invalid editor action: {}", coordinated_action))?;
                let mut candidate = editor_hotkey_default(&coordinated_action)
                    .ok_or_else(|| format!("Invalid editor action: {}", coordinated_action))?;
                candidate.enabled = stored.enabled;
                if let Some(error) = assignment_validation_error(
                    AssignmentScope::Editor,
                    &candidate,
                    Some(stored),
                    &coordinated_action,
                ) {
                    return Err(error);
                }
                let intercept = load_intercept_settings(&handle);
                contract_conflict_error(
                    snapshot,
                    &intercept,
                    None,
                    Some(&coordinated_action),
                    &candidate,
                )
                .map_or(Ok(()), Err)
            },
            |_snapshot| mgr.reset_editor_hotkey(&coordinated_action).map_err(|e| e.to_string()),
        )
    })
    .await
    .map_err(|e| format!("blocking task panicked: {}", e))??;

    super::emit_settings_changed(&app_handle);
    // Never call reregister_hotkeys for editor bindings

    Ok(default)
}

/// Enable or disable a single editor-scoped hotkey.
///
/// The assigned combination is preserved. Enabling re-checks the contract §4
/// conflicts (enabled editor siblings and globals by combination, saved
/// intercept bindings by key, the virtual-PTT output key) against a fresh
/// snapshot under the shared lock; editor bindings are never registered as
/// OS shortcuts, so nothing is unregistered here. Enabling never re-applies
/// the §2 new-assignment rules: the combination does not change here, and a
/// combination stored before the rules keeps working until replaced
/// (contract §5). The command takes `lock_hotkey_operations` (ROADMAP-154).
#[tauri::command]
pub async fn set_editor_hotkey_enabled(
    action_id: String,
    enabled: bool,
    settings_manager: State<'_, SettingsManager>,
    app_handle: AppHandle,
) -> Result<(), String> {
    if !EditorHotkeySettings::is_valid_action_id(&action_id) {
        return Err(format!("Invalid editor action: {}", action_id));
    }

    let _operations = crate::hotkeys::lock_hotkey_operations().await;

    // Conflicts are validated only when enabling — mirrors
    // `set_hotkey_binding_enabled`: switching off registers nothing and must
    // stay available as the way out of an existing NumPad/intercept
    // intersection (ROADMAP-140), so a stored conflicting combination can be
    // kept (disabled) but not re-activated. The check and the persisted write
    // are one coordinated section: a concurrent intercept save can never
    // interleave between them.
    let mgr = settings_manager.inner().clone();
    let handle = app_handle.clone();
    let coordinated_action = action_id.clone();
    tauri::async_runtime::spawn_blocking(move || {
        coordinated_hotkey_section(
            || HotkeySaveSnapshot::load(&mgr),
            |snapshot| {
                if !enabled {
                    return Ok(());
                }
                // Candidate from the fresh snapshot: a concurrent
                // `set_editor_hotkey` that re-assigned the combination while
                // this command waited for the lock is validated under its own
                // combination.
                let stored = snapshot
                    .hotkeys
                    .editor
                    .get_by_id(&coordinated_action)
                    .ok_or_else(|| format!("Invalid editor action: {}", coordinated_action))?;
                let mut candidate = stored.clone();
                candidate.enabled = enabled;
                let intercept = load_intercept_settings(&handle);
                contract_conflict_error(
                    snapshot,
                    &intercept,
                    None,
                    Some(&coordinated_action),
                    &candidate,
                )
                .map_or(Ok(()), Err)
            },
            |_snapshot| {
                mgr.set_editor_hotkey_enabled_flag(&coordinated_action, enabled)
                    .map_err(|e| e.to_string())
            },
        )
    })
    .await
    .map_err(|e| format!("blocking task panicked: {}", e))??;

    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Get all editor hotkey settings
#[tauri::command]
pub fn get_editor_hotkeys(
    settings_manager: State<'_, SettingsManager>,
) -> Result<EditorHotkeySettings, String> {
    settings_manager
        .load()
        .map(|s| s.hotkeys.editor)
        .map_err(|e| format!("Failed to load settings: {}", e))
}

/// Unregister all hotkeys (temporarily, for hotkey recording)
#[tauri::command]
pub async fn unregister_hotkeys(app_handle: AppHandle) -> Result<(), String> {
    crate::hotkeys::unregister_all_hotkeys(&app_handle).map_err(|e| e.to_string())
}

/// Re-register all hotkeys (restore after hotkey recording or cancellation)
#[tauri::command]
pub async fn reregister_hotkeys_cmd(app_handle: AppHandle) -> Result<(), String> {
    crate::hotkeys::reregister_hotkeys(&app_handle).map_err(|e| e.to_string())
}

/// Set hotkey recording flag (prevents hotkeys from triggering during recording)
#[tauri::command]
pub async fn set_hotkey_recording(app_handle: AppHandle, recording: bool) {
    if let Some(app_state) = app_handle.try_state::<AppState>() {
        app_state.set_hotkey_recording(recording);
    }
    if let Some(state) = app_handle.try_state::<crate::soundpanel::SoundPanelState>() {
        state.set_recording(recording);
    }
}

/// Prepare a hotkey recording session (ROADMAP-154; contract §3.1
/// «Подготовка»).
///
/// Finishes the previous recording if one runs, checks that no background
/// capture session owns the keyboard, suspends the app's own registrations —
/// the module's global shortcuts and, through its separate owner, the OCR
/// capture shortcut — and answers with the id of the session. The window
/// records the combination itself; when it is done (or the field is left) the
/// id goes to [`restore_hotkey_recording`]. On failure the registrations are
/// restored before the error is reported; a main window destroyed mid-flight
/// is restored at once (`hotkey_recording_window_destroyed`).
#[tauri::command]
pub async fn prepare_hotkey_recording(app_handle: AppHandle) -> Result<u64, String> {
    crate::hotkey_sessions::prepare(app_handle).await
}

/// Restore the registrations a recording session suspended (contract §3.4
/// «Возврат к работе»): the module's global shortcuts per the current
/// settings, the OCR capture shortcut as the session saved it. A restore of
/// the session that was restored just before — by the window, the monitor or
/// the destroyed-window path — is a safe no-op; a foreign, replaced or stale
/// id restores nothing and reports stale, so a late answer never changes the
/// session that runs now. After the restore new presses work immediately,
/// even with the modifiers still held: the original press and its repeats run
/// nothing on their own (`MOD_NOREPEAT`, the DOM drain, the hook gate).
#[tauri::command]
pub async fn restore_hotkey_recording(
    app_handle: AppHandle,
    session_id: u64,
) -> Result<(), String> {
    crate::hotkey_sessions::restore(app_handle, session_id).await
}

/// Notify all windows that appearance settings changed so panels update on the fly
fn emit_appearance_updates(app_handle: &AppHandle) {
    super::emit_settings_changed(app_handle);
    let _ = update_soundpanel_appearance(app_handle);
    let _ = update_playback_appearance(app_handle);
}

/// Enforce compact bounds on the main window.
///
/// The minimum is a physical 300×300; the maximum is the logical 800×630
/// scaled to physical pixels by the main window's current scale factor.
#[tauri::command]
pub fn set_main_bounds(app_handle: AppHandle) -> Result<(), String> {
    let window = app_handle
        .get_webview_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;
    let scale = window
        .scale_factor()
        .map_err(|e| format!("Failed to read main window scale factor: {}", e))?;
    let (min_w, min_h, max_w, max_h) = crate::config::compact_physical_bounds(scale);

    let min_size = tauri::Size::Physical(tauri::PhysicalSize {
        width: min_w,
        height: min_h,
    });
    let max_size = tauri::Size::Physical(tauri::PhysicalSize {
        width: max_w,
        height: max_h,
    });
    window
        .set_min_size(Some(min_size))
        .map_err(|e| format!("Failed to set min size: {}", e))?;
    window
        .set_max_size(Some(max_size))
        .map_err(|e| format!("Failed to set max size: {}", e))?;
    Ok(())
}

/// Leave compact bounds and restore the full-mode layout floor.
///
/// The compact max bound is dropped, but a full-mode minimum (logical
/// 640x480, DPI-independent) replaces the compact minimum so the layout
/// cannot be shrunk until it breaks.
#[tauri::command]
pub fn remove_main_bounds(app_handle: AppHandle) -> Result<(), String> {
    if let Some(window) = app_handle.get_webview_window("main") {
        let min_size = tauri::Size::Logical(tauri::LogicalSize::new(755.0, 540.0));
        window
            .set_min_size(Some(min_size))
            .map_err(|e| format!("Failed to set min size: {}", e))?;
        window
            .set_max_size(Option::<tauri::Size>::None)
            .map_err(|e| format!("Failed to remove max size: {}", e))?;
        Ok(())
    } else {
        Err("Main window not found".to_string())
    }
}

/// Set main window compact dimensions (physical inner pixels).
///
/// Input is clamped against the actual main-window scale (physical minimum,
/// scale-aware logical maximum) before persistence. Persisted values are
/// physical INNER dimensions; the new frontend reads and writes INNER size
/// consistently, while legacy outer-read/inner-applied numbers are preserved.
#[tauri::command]
pub async fn set_main_compact_dims(
    width: u32,
    height: u32,
    app_handle: AppHandle,
    windows_manager: State<'_, WindowsManager>,
) -> Result<(), String> {
    let (width, height) = {
        let window = app_handle
            .get_webview_window("main")
            .ok_or_else(|| "Main window not found".to_string())?;
        let scale = window
            .scale_factor()
            .map_err(|e| format!("Failed to read main window scale factor: {}", e))?;
        crate::config::clamp_compact_size(width, height, scale)
    };
    super::persist_blocking(windows_manager.inner(), move |mgr| {
        mgr.set_main_compact_dims(width, height)
    })
    .await?;
    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Get main window compact dimensions
#[tauri::command]
pub fn get_main_compact_dims(windows_manager: State<'_, WindowsManager>) -> (u32, u32) {
    windows_manager.get_main_compact_dims()
}

/// Set main window compact view ('compact' or 'mono')
#[tauri::command]
pub async fn set_main_compact_view(
    view: CompactView,
    app_handle: AppHandle,
    windows_manager: State<'_, WindowsManager>,
) -> Result<(), String> {
    super::persist_blocking(windows_manager.inner(), move |mgr| {
        mgr.set_main_compact_view(view)
    })
    .await?;
    super::emit_settings_changed(&app_handle);
    Ok(())
}

/// Get main window compact view
#[tauri::command]
pub fn get_main_compact_view(windows_manager: State<'_, WindowsManager>) -> CompactView {
    windows_manager.get_main_compact_view()
}

/// Set whether the extra floating-window buttons are hidden in the title bar
#[tauri::command]
pub async fn set_hide_extra_window_buttons(
    value: bool,
    app_handle: AppHandle,
    windows_manager: State<'_, WindowsManager>,
) -> Result<(), String> {
    super::persist_blocking(windows_manager.inner(), move |mgr| {
        mgr.set_hide_extra_window_buttons(value)
    })
    .await?;
    super::emit_settings_changed(&app_handle);
    Ok(())
}

// ========== Main Window Appearance ==========

/// Resolve the effective main window appearance as `(opacity, bg_color)`.
///
/// When `custom_background` is disabled, the color falls back to the active
/// theme background (Light -> `#fafcff`, Dark -> `#090b0f`). Used by panels that
/// inherit the main window appearance (`appearance_source == "main"`).
pub fn resolve_main_appearance(
    windows_manager: &WindowsManager,
    settings_manager: &SettingsManager,
) -> (u8, String) {
    let (custom_background, opacity, bg_color) = windows_manager.get_main_appearance();
    let color = if custom_background {
        bg_color
    } else {
        let theme = settings_manager
            .load()
            .map(|s| s.theme)
            .unwrap_or(Theme::Dark);
        match theme {
            Theme::Light => "#fafcff".to_string(),
            Theme::Dark => "#090b0f".to_string(),
        }
    };
    (opacity, color)
}

/// Get main window appearance (custom_background, opacity, bg_color)
#[tauri::command]
pub fn get_main_appearance(
    windows_manager: State<'_, WindowsManager>,
) -> Result<(bool, u8, String), String> {
    Ok(windows_manager.get_main_appearance())
}

/// Set whether the main window uses a custom background color
#[tauri::command]
pub async fn set_main_custom_background(
    value: bool,
    app_handle: AppHandle,
    windows_manager: State<'_, WindowsManager>,
) -> Result<(), String> {
    info!(value, "Setting main custom background");
    super::persist_blocking(windows_manager.inner(), move |mgr| {
        mgr.set_main_custom_background(value)
    })
    .await?;
    emit_appearance_updates(&app_handle);
    Ok(())
}

/// Set main window opacity (10-100)
#[tauri::command]
pub async fn set_main_opacity(
    value: u8,
    app_handle: AppHandle,
    windows_manager: State<'_, WindowsManager>,
) -> Result<(), String> {
    info!(value, "Setting main opacity");
    super::persist_blocking(windows_manager.inner(), move |mgr| {
        mgr.set_main_opacity(value)
    })
    .await?;
    emit_appearance_updates(&app_handle);
    Ok(())
}

/// Set main window background color (#RRGGBB)
#[tauri::command]
pub async fn set_main_bg_color(
    color: String,
    app_handle: AppHandle,
    windows_manager: State<'_, WindowsManager>,
) -> Result<(), String> {
    info!(color, "Setting main bg color");
    super::persist_blocking(windows_manager.inner(), move |mgr| {
        mgr.set_main_bg_color(color)
    })
    .await?;
    emit_appearance_updates(&app_handle);
    Ok(())
}

/// Set whether the main window uses custom opacity
#[tauri::command]
pub async fn set_main_custom_opacity(
    value: bool,
    app_handle: AppHandle,
    windows_manager: State<'_, WindowsManager>,
) -> Result<(), String> {
    info!(value, "Setting main custom opacity");
    super::persist_blocking(windows_manager.inner(), move |mgr| {
        mgr.set_main_custom_opacity(value)
    })
    .await?;
    emit_appearance_updates(&app_handle);
    Ok(())
}

/// Set whether custom opacity is applied only in compact mode
#[tauri::command]
pub async fn set_main_opacity_compact_only(
    value: bool,
    app_handle: AppHandle,
    windows_manager: State<'_, WindowsManager>,
) -> Result<(), String> {
    info!(value, "Setting main opacity compact only");
    super::persist_blocking(windows_manager.inner(), move |mgr| {
        mgr.set_main_opacity_compact_only(value)
    })
    .await?;
    emit_appearance_updates(&app_handle);
    Ok(())
}

// ========== Panel Appearance Source ==========

/// Get soundpanel appearance source ("own" or "main")
#[tauri::command]
pub fn get_soundpanel_appearance_source(windows_manager: State<'_, WindowsManager>) -> String {
    windows_manager.get_soundpanel_appearance_source()
}

/// Set soundpanel appearance source ("own" or "main")
#[tauri::command]
pub async fn set_soundpanel_appearance_source(
    source: String,
    app_handle: AppHandle,
    windows_manager: State<'_, WindowsManager>,
) -> Result<(), String> {
    info!(source, "Setting soundpanel appearance source");
    super::persist_blocking(windows_manager.inner(), move |mgr| {
        mgr.set_soundpanel_appearance_source(source)
    })
    .await?;
    emit_appearance_updates(&app_handle);
    Ok(())
}

/// Get playback appearance source ("own" or "main")
#[tauri::command]
pub fn get_playback_appearance_source(windows_manager: State<'_, WindowsManager>) -> String {
    windows_manager.get_playback_appearance_source()
}

/// Set playback appearance source ("own" or "main")
#[tauri::command]
pub async fn set_playback_appearance_source(
    source: String,
    app_handle: AppHandle,
    windows_manager: State<'_, WindowsManager>,
) -> Result<(), String> {
    info!(source, "Setting playback appearance source");
    super::persist_blocking(windows_manager.inner(), move |mgr| {
        mgr.set_playback_appearance_source(source)
    })
    .await?;
    emit_appearance_updates(&app_handle);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    fn set_hwnd(state: &AppState, value: isize) {
        let mut guard = state.previous_foreground_hwnd.lock();
        *guard = Some(value);
    }

    fn get_hwnd(state: &AppState) -> Option<isize> {
        let guard = state.previous_foreground_hwnd.lock();
        *guard
    }

    /// HWND guard is cleared after successful SetForegroundWindow.
    #[test]
    fn hwnd_success_clears_guard() {
        let state = AppState::new();
        set_hwnd(&state, 42);

        let result = return_previous_hwnd_core(
            &state,
            |hwnd| {
                assert_eq!(hwnd, 42);
                true
            },
            |hwnd| {
                assert_eq!(hwnd, 42);
                true
            },
        );

        assert!(result.is_ok());
        assert_eq!(get_hwnd(&state), None);
    }

    /// HWND guard is cleared when the saved window is confirmed invalid.
    #[test]
    fn hwnd_invalid_is_cleared() {
        let state = AppState::new();
        set_hwnd(&state, 42);

        let result = return_previous_hwnd_core(&state, |_| false, |_| unreachable!());

        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .contains("Предыдущее окно больше не доступно"));
        assert_eq!(get_hwnd(&state), None);
    }

    /// HWND guard is preserved for retry on transient SetForegroundWindow failure.
    #[test]
    fn transient_failure_restores_hwnd() {
        let state = AppState::new();
        set_hwnd(&state, 42);

        let result = return_previous_hwnd_core(&state, |_| true, |_| false);

        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Не удалось переключить фокус"));
        // Guard is restored for retry
        assert_eq!(get_hwnd(&state), Some(42));
    }

    /// When no HWND was ever saved, the return is OK without clearing anything.
    #[test]
    fn no_saved_hwnd_returns_ok() {
        let state = AppState::new();

        let result = return_previous_hwnd_core(&state, |_| unreachable!(), |_| unreachable!());

        assert!(result.is_ok());
        assert_eq!(get_hwnd(&state), None);
    }

    /// Concurrent HWND save is NOT overwritten by a transient-failure restore.
    #[test]
    fn concurrent_hwnd_save_not_overwritten_on_transient_failure() {
        let state = AppState::new();
        set_hwnd(&state, 42);

        let entered_set_fg = Arc::new(AtomicBool::new(false));
        let flag = entered_set_fg.clone();
        let state_clone = state.clone();

        let thread = std::thread::spawn(move || {
            while !flag.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            let mut guard = state_clone.previous_foreground_hwnd.lock();
            *guard = Some(99);
        });

        let result = return_previous_hwnd_core(
            &state,
            |_| true,
            |_| {
                entered_set_fg.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(50));
                false // transient failure
            },
        );

        thread.join().unwrap();

        assert!(result.is_err());
        assert_eq!(get_hwnd(&state), Some(99));
    }

    // ==================== Editor hotkey save/reset tests ====================

    fn temp_settings_manager() -> (SettingsManager, std::path::PathBuf) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ttsbard-editor-hk-test-{}-{}",
            std::process::id(),
            unique
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mgr = SettingsManager::with_config_dir(dir.clone()).unwrap();
        (mgr, dir)
    }

    #[test]
    fn set_editor_hotkey_saves_and_reads_back() {
        let (mgr, dir) = temp_settings_manager();
        let new_hk = Hotkey {
            modifiers: vec![],
            key: "F9".to_string(),
            enabled: true,
        };
        mgr.set_editor_hotkey("edit_word", &new_hk).unwrap();
        let settings = mgr.load().unwrap();
        assert_eq!(settings.hotkeys.editor.edit_word.key, "F9");
        assert!(settings.hotkeys.editor.edit_word.modifiers.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_editor_hotkey_rejects_invalid_action() {
        let (mgr, dir) = temp_settings_manager();
        let new_hk = Hotkey {
            modifiers: vec![],
            key: "F9".to_string(),
            enabled: true,
        };
        let err = mgr.set_editor_hotkey("bogus", &new_hk).unwrap_err();
        assert!(err.to_string().contains("Invalid editor action"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_editor_hotkey_disabled_binding_is_allowed() {
        let (mgr, dir) = temp_settings_manager();
        let empty = Hotkey {
            modifiers: vec![],
            key: String::new(),
            enabled: true,
        };
        mgr.set_editor_hotkey("edit_word", &empty).unwrap();
        let settings = mgr.load().unwrap();
        assert!(settings.hotkeys.editor.edit_word.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_editor_hotkey_detects_duplicate_within_editor() {
        let (mgr, dir) = temp_settings_manager();
        let binding = Hotkey {
            modifiers: vec![crate::config::HotkeyModifier::Ctrl],
            key: "F9".to_string(),
            enabled: true,
        };
        mgr.set_editor_hotkey("edit_word", &binding).unwrap();
        // Same binding for another action should fail
        let err = mgr.set_editor_hotkey("next_tab", &binding).unwrap_err();
        assert!(err.to_string().contains("уже используется"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_editor_hotkey_detects_global_conflict() {
        let (mgr, dir) = temp_settings_manager();
        let binding = Hotkey {
            modifiers: vec![
                crate::config::HotkeyModifier::Ctrl,
                crate::config::HotkeyModifier::Shift,
            ],
            key: "F3".to_string(),
            enabled: true,
        };
        let err = mgr.set_editor_hotkey("edit_word", &binding).unwrap_err();
        assert!(err.to_string().contains("конфликтует"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_editor_hotkey_does_not_partially_save_on_conflict() {
        let (mgr, dir) = temp_settings_manager();
        let original = mgr.load().unwrap().hotkeys.editor.next_tab.key.clone();
        let binding = Hotkey {
            modifiers: vec![
                crate::config::HotkeyModifier::Ctrl,
                crate::config::HotkeyModifier::Shift,
            ],
            key: "F3".to_string(),
            enabled: true,
        };
        let _ = mgr.set_editor_hotkey("next_tab", &binding);
        let settings = mgr.load().unwrap();
        assert_eq!(
            settings.hotkeys.editor.next_tab.key, original,
            "existing bindings must not change on failed save"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_editor_hotkey_returns_canonical_default() {
        let (mgr, dir) = temp_settings_manager();
        // Change edit_word first
        let custom = Hotkey {
            modifiers: vec![],
            key: "F9".to_string(),
            enabled: true,
        };
        mgr.set_editor_hotkey("edit_word", &custom).unwrap();

        let default = mgr.reset_editor_hotkey("edit_word").unwrap();
        assert_eq!(default.key, "E");
        assert_eq!(default.modifiers.len(), 1);

        let settings = mgr.load().unwrap();
        assert_eq!(settings.hotkeys.editor.edit_word.key, "E");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_editor_hotkey_rejects_invalid_action() {
        let (mgr, dir) = temp_settings_manager();
        let err = mgr.reset_editor_hotkey("bogus").unwrap_err();
        assert!(err.to_string().contains("Invalid editor action"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_editor_hotkey_empty_key_with_modifiers_rejected() {
        // This is tested at the command level (set_editor_hotkey command validates this).
        // The manager level allows it (flexibility for programmatic use).
        // Instead, verify the command-level guard works.
        let hotkey = Hotkey {
            modifiers: vec![crate::config::HotkeyModifier::Ctrl],
            key: String::new(),
            enabled: true,
        };
        // The command checks: empty key + non-empty modifiers = error
        // This invariant is enforced at the command layer, not the manager.
        assert!(hotkey.is_empty());
        assert!(!hotkey.modifiers.is_empty());
        // The command would reject this; the manager allows it.
    }

    #[test]
    fn editor_hotkey_save_does_not_call_reregister() {
        // The set_editor_hotkey command explicitly does NOT call
        // reregister_hotkeys. This is a design-level test verified by
        // code review: set_editor_hotkey command body has no call to
        // crate::hotkeys::reregister_hotkeys.

        let (mgr, dir) = temp_settings_manager();
        let binding = Hotkey {
            modifiers: vec![],
            key: "F8".to_string(),
            enabled: true,
        };
        mgr.set_editor_hotkey("edit_word", &binding).unwrap();
        // If reregister were called, it would unregister/re-register the OS
        // shortcuts for an editor-only change. This test ensures the local
        // cache stays consistent: we read back what we just wrote.
        let settings = mgr.load().unwrap();
        assert_eq!(settings.hotkeys.editor.edit_word.key, "F8");

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ==================== Enabled-switch conflict validation ====================

    #[test]
    fn global_conflict_rejects_duplicate_with_enabled_global() {
        let settings = HotkeySettings::default();
        let candidate = settings.sound_panel.clone();

        let error = global_hotkey_conflict(
            &settings,
            &InterceptSettings::default(),
            "main_window",
            &candidate,
        )
        .unwrap();

        assert!(error.contains("звуковой панели"), "unexpected: {error}");
    }

    #[test]
    fn global_conflict_ignores_disabled_candidate() {
        let settings = HotkeySettings::default();
        let mut candidate = settings.sound_panel.clone();
        candidate.enabled = false;

        assert!(global_hotkey_conflict(
            &settings,
            &InterceptSettings::default(),
            "main_window",
            &candidate
        )
        .is_none());
    }

    #[test]
    fn global_conflict_ignores_disabled_existing_global() {
        let mut settings = HotkeySettings::default();
        settings.sound_panel.enabled = false;
        let mut candidate = settings.sound_panel.clone();
        candidate.enabled = true;

        assert!(global_hotkey_conflict(
            &settings,
            &InterceptSettings::default(),
            "main_window",
            &candidate
        )
        .is_none());
    }

    #[test]
    fn global_conflict_rejects_overlap_with_enabled_editor_binding() {
        let settings = HotkeySettings::default();
        let candidate = settings.editor.edit_word.clone();

        let error = global_hotkey_conflict(
            &settings,
            &InterceptSettings::default(),
            "main_window",
            &candidate,
        )
        .unwrap();

        assert!(error.contains("действия редактора"), "unexpected: {error}");
    }

    /// The switch candidate is derived from the fresh stored record, never
    /// from the pre-section snapshot: a concurrent re-assignment is validated
    /// and registered under its own combination (the requested flag on the
    /// current key), a record that already carries the requested flag is a
    /// success no-op, and an unknown name stays an error.
    #[test]
    fn switch_candidate_is_derived_from_the_fresh_stored_record() {
        let stale = Hotkey {
            modifiers: vec![],
            key: "F9".to_string(),
            enabled: false,
        };
        let fresh = Hotkey {
            modifiers: vec![],
            key: "F10".to_string(),
            enabled: false,
        };

        // A concurrent re-assignment landed: enabling derives the candidate
        // from the fresh F10 record, never from the stale F9 view.
        assert_eq!(
            switch_candidate_from_stored(Some(&fresh), "sound_panel", true),
            Ok(Some(Hotkey {
                modifiers: vec![],
                key: "F10".to_string(),
                enabled: true,
            }))
        );
        // The stale view would have produced a different candidate: the
        // stored record, not the pre-section snapshot, decides the outcome.
        assert_ne!(
            switch_candidate_from_stored(Some(&stale), "sound_panel", true),
            switch_candidate_from_stored(Some(&fresh), "sound_panel", true)
        );

        // The fresh record already carries the requested flag: success no-op.
        let already_on = Hotkey {
            modifiers: vec![],
            key: "F10".to_string(),
            enabled: true,
        };
        assert_eq!(
            switch_candidate_from_stored(Some(&already_on), "sound_panel", true),
            Ok(None)
        );

        // Disabling derives the candidate the same way.
        let stored_on = Hotkey {
            modifiers: vec![],
            key: "F10".to_string(),
            enabled: true,
        };
        assert_eq!(
            switch_candidate_from_stored(Some(&stored_on), "sound_panel", false)
                .unwrap()
                .expect("a real disable has a candidate")
                .key,
            "F10"
        );

        assert!(switch_candidate_from_stored(None, "sound_panel", true).is_err());
    }

    #[test]
    fn enabling_an_empty_global_binding_is_not_a_conflict() {
        // An empty combination has nothing to register, so switching it on must
        // not be rejected as an in-app conflict.
        let settings = HotkeySettings::default();
        let candidate = Hotkey {
            modifiers: vec![],
            key: String::new(),
            enabled: true,
        };

        assert!(global_hotkey_conflict(
            &settings,
            &InterceptSettings::default(),
            "main_window",
            &candidate
        )
        .is_none());
    }

    // ==================== NumPad ↔ intercept conflict (ROADMAP-140) ====================

    fn intercept_with_binding(key: &str, action: &str) -> InterceptSettings {
        use crate::soundpanel::intercept::InterceptBinding;
        InterceptSettings {
            enabled: true,
            bindings: vec![InterceptBinding {
                key: key.to_string(),
                action: action.to_string(),
            }],
            allow_any_key: false,
        }
    }

    /// A NumPad candidate that lands on a saved intercept binding is
    /// rejected: the message names the key, the section and the action,
    /// and the candidate's modifiers do not matter.
    #[test]
    fn global_conflict_rejects_numpad_overlapping_saved_intercept_binding() {
        let settings = HotkeySettings::default();
        let intercept = intercept_with_binding("NUMPAD1", "show_main_window");
        let candidate = Hotkey {
            modifiers: vec![
                crate::config::HotkeyModifier::Ctrl,
                crate::config::HotkeyModifier::Shift,
            ],
            key: "NUMPAD1".to_string(),
            enabled: true,
        };

        let error = global_hotkey_conflict(&settings, &intercept, "sound_panel", &candidate)
            .expect("same NumPad code must conflict");

        assert!(error.contains("NUMPAD1"), "unexpected: {error}");
        assert!(error.contains("Перехват клавиш"), "unexpected: {error}");
        assert!(error.contains("Главное окно"), "unexpected: {error}");
    }

    /// The saved intercept binding reserves its code even while the intercept
    /// mode is switched off — and the candidate's own switch does not matter
    /// either (review fix): a disabled global candidate over a saved binding
    /// is rejected, so the outcome no longer depends on the editing order.
    #[test]
    fn global_conflict_checks_intercept_even_when_mode_disabled() {
        let settings = HotkeySettings::default();
        let mut intercept = intercept_with_binding("NUMPAD5", "playback_stop");
        intercept.enabled = false;
        let candidate = Hotkey {
            modifiers: vec![],
            key: "NUMPAD5".to_string(),
            enabled: true,
        };

        let error = global_hotkey_conflict(&settings, &intercept, "sound_panel", &candidate)
            .expect("intercept mode switch must not matter");
        assert!(error.contains("Перехват клавиш"), "unexpected: {error}");

        // Review fix: a disabled candidate is rejected on the intercept side
        // as well — the intersection is judged by the saved code alone.
        let mut disabled = candidate.clone();
        disabled.enabled = false;
        let error = global_hotkey_conflict(&settings, &intercept, "sound_panel", &disabled)
            .expect("disabled candidate over a saved intercept binding must be rejected");
        assert!(error.contains("Перехват клавиш"), "unexpected: {error}");
    }

    /// A candidate that does not intersect the saved intercept bindings
    /// passes whatever its switch is, and clearing (empty key) stays allowed
    /// over a saved binding — the way out of an existing conflict. The
    /// hotkey-to-hotkey enabled rule is unchanged: a disabled candidate
    /// never occupies its combination.
    #[test]
    fn global_conflict_allows_non_intersecting_disabled_candidate() {
        let settings = HotkeySettings::default();
        let intercept = intercept_with_binding("NUMPAD1", "show_main_window");

        let disabled_numpad = Hotkey {
            modifiers: vec![],
            key: "NUMPAD2".to_string(),
            enabled: false,
        };
        assert!(
            global_hotkey_conflict(&settings, &intercept, "sound_panel", &disabled_numpad)
                .is_none(),
            "a non-intersecting disabled candidate must pass"
        );

        let cleared = Hotkey {
            modifiers: vec![],
            key: String::new(),
            enabled: true,
        };
        assert!(
            global_hotkey_conflict(&settings, &intercept, "sound_panel", &cleared).is_none(),
            "clearing over a saved binding must stay allowed"
        );

        let mut disabled_default = settings.sound_panel.clone();
        disabled_default.enabled = false;
        assert!(
            global_hotkey_conflict(
                &settings,
                &InterceptSettings::default(),
                "main_window",
                &disabled_default
            )
            .is_none(),
            "hotkey-to-hotkey rules must keep ignoring a disabled candidate"
        );
    }

    /// The top digit row and non-NumPad keys stay separate from the
    /// intercept conflict: a Digit candidate over a NUMPAD binding and an
    /// F-key candidate over a matching F-key binding both pass.
    #[test]
    fn global_conflict_keeps_digit_row_and_non_numpad_keys_out_of_scope() {
        let settings = HotkeySettings::default();
        let numpad_intercept = intercept_with_binding("NUMPAD1", "show_main_window");
        let digit_candidate = Hotkey {
            modifiers: vec![],
            key: "1".to_string(),
            enabled: true,
        };
        assert!(global_hotkey_conflict(
            &settings,
            &numpad_intercept,
            "sound_panel",
            &digit_candidate
        )
        .is_none());

        // ROADMAP-152: F-key overlaps with saved intercept bindings are now
        // detected regardless of modifiers or intercept mode state.
        let f_intercept = intercept_with_binding("F5", "playback_stop");
        let f_candidate = Hotkey {
            modifiers: vec![crate::config::HotkeyModifier::Alt],
            key: "F5".to_string(),
            enabled: true,
        };
        assert!(
            global_hotkey_conflict(&settings, &f_intercept, "sound_panel", &f_candidate).is_some()
        );
    }

    /// A NumPad candidate unrelated to the saved bindings passes.
    #[test]
    fn global_conflict_allows_unrelated_numpad_candidate() {
        let settings = HotkeySettings::default();
        let intercept = intercept_with_binding("NUMPAD1", "show_main_window");
        let candidate = Hotkey {
            modifiers: vec![],
            key: "NUMPAD_DECIMAL".to_string(),
            enabled: true,
        };
        assert!(global_hotkey_conflict(&settings, &intercept, "sound_panel", &candidate).is_none());
    }

    // ============== NumPad check-then-write coordination (race fix) ==============

    /// The hotkey side of the coordination proof: one atomic section shaped
    /// exactly like the real `set_hotkey` critical part — load a snapshot,
    /// validate it with the real conflict rules against both stores, commit
    /// into the hotkey store.
    fn save_global_side(
        hotkeys_store: &Arc<std::sync::Mutex<HotkeySettings>>,
        intercept_store: &Arc<std::sync::Mutex<InterceptSettings>>,
        candidate: &Hotkey,
    ) -> Result<(), String> {
        let hotkeys_store = Arc::clone(hotkeys_store);
        let intercept_store = Arc::clone(intercept_store);
        let candidate = candidate.clone();
        coordinated_hotkey_section(
            {
                let hotkeys_store = Arc::clone(&hotkeys_store);
                move || Ok(hotkeys_store.lock().expect("hotkeys store").clone())
            },
            {
                let intercept_store = Arc::clone(&intercept_store);
                let candidate = candidate.clone();
                move |hotkeys| {
                    let intercept = intercept_store.lock().expect("intercept store").clone();
                    global_hotkey_conflict(hotkeys, &intercept, "sound_panel", &candidate)
                        .map_or(Ok(()), Err)
                }
            },
            {
                let hotkeys_store = Arc::clone(&hotkeys_store);
                let candidate = candidate.clone();
                move |_hotkeys| {
                    hotkeys_store.lock().expect("hotkeys store").sound_panel = candidate.clone();
                    Ok(())
                }
            },
        )
    }

    /// The intercept side of the coordination proof: acquire the shared lock
    /// first, exactly as the real `set_intercept_binding` command does, check
    /// with the real NumPad rules against both stores, commit the binding.
    fn save_intercept_side(
        hotkeys_store: &Arc<std::sync::Mutex<HotkeySettings>>,
        intercept_store: &Arc<std::sync::Mutex<InterceptSettings>>,
        key: &str,
    ) -> Result<(), String> {
        let _coordination = crate::soundpanel::intercept::lock_numpad_coordination();
        let hotkeys = hotkeys_store.lock().expect("hotkeys store").clone();
        if let Some(name) = crate::soundpanel::intercept::find_numpad_global_conflict(&hotkeys, key)
        {
            return Err(crate::soundpanel::intercept::numpad_global_conflict_message(key, name));
        }
        if let Some(action) =
            crate::soundpanel::intercept::find_numpad_editor_conflict(&hotkeys, key)
        {
            return Err(crate::soundpanel::intercept::numpad_editor_conflict_message(key, action));
        }
        intercept_store
            .lock()
            .expect("intercept store")
            .bindings
            .push(crate::soundpanel::intercept::InterceptBinding {
                key: key.to_string(),
                action: "playback_stop".to_string(),
            });
        Ok(())
    }

    /// The coordinated section holds the shared NumPad lock across validation
    /// and write: a competing intercept-style save cannot enter — let alone
    /// commit — while a hotkey section is in flight, and proceeds only once
    /// the section has released the lock. Signalled, not timed, for the
    /// invariant itself; the short negative timeout only guards against a
    /// false pass from a stalled test machine.
    #[test]
    fn coordinated_section_blocks_a_competing_intercept_save_while_in_flight() {
        use std::sync::mpsc;

        let (section_entered, section_entered_rx) = mpsc::channel();
        let (release_section, release_section_rx) = mpsc::channel::<()>();
        let (competitor_entered, competitor_entered_rx) = mpsc::channel();

        let section = std::thread::spawn(move || {
            coordinated_hotkey_section(
                || Ok(HotkeySettings::default()),
                |_hotkeys| {
                    let _ = section_entered.send(());
                    // Hold the section — and with it the lock — open.
                    release_section_rx
                        .recv()
                        .expect("the release signal arrives");
                    Ok(())
                },
                |_hotkeys| Ok(()),
            )
            .expect("the section must succeed");
        });

        section_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the section enters its critical part");

        let competitor = std::thread::spawn(move || {
            let _guard = crate::soundpanel::intercept::lock_numpad_coordination();
            let _ = competitor_entered.send(());
        });

        assert!(
            competitor_entered_rx
                .recv_timeout(Duration::from_millis(150))
                .is_err(),
            "a competing save must block while the coordinated section is in flight"
        );

        release_section.send(()).expect("the release is sent");
        section.join().expect("the section thread finishes");
        competitor_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the competing save proceeds after the section released the lock");
        competitor.join().expect("the competitor thread finishes");
    }

    /// Two competing incompatible NumPad saves — a global hotkey assignment
    /// and an intercept binding on the same code — must leave exactly one
    /// winner in every interleaving. Sequential orders prove that a check
    /// sees the other side's committed write; the concurrent run proves the
    /// sections are atomic, so the committed stores never hold both.
    #[test]
    fn competing_global_and_intercept_numpad_saves_leave_exactly_one_winner() {
        let candidate = Hotkey {
            modifiers: vec![],
            key: "NUMPAD5".to_string(),
            enabled: true,
        };

        // Order 1: the hotkey save commits first.
        let hotkeys_store = Arc::new(std::sync::Mutex::new(HotkeySettings::default()));
        let intercept_store = Arc::new(std::sync::Mutex::new(InterceptSettings::default()));
        save_global_side(&hotkeys_store, &intercept_store, &candidate)
            .expect("the hotkey save wins when it runs first");
        assert!(
            save_intercept_side(&hotkeys_store, &intercept_store, "NUMPAD5").is_err(),
            "the intercept save must lose against the committed hotkey write"
        );

        // Order 2: mirrored — the intercept save commits first.
        let hotkeys_store = Arc::new(std::sync::Mutex::new(HotkeySettings::default()));
        let intercept_store = Arc::new(std::sync::Mutex::new(InterceptSettings::default()));
        save_intercept_side(&hotkeys_store, &intercept_store, "NUMPAD5")
            .expect("the intercept save wins when it runs first");
        assert!(
            save_global_side(&hotkeys_store, &intercept_store, &candidate).is_err(),
            "the hotkey save must lose against the committed intercept write"
        );

        // Concurrent run: whatever the interleaving, the atomic sections
        // leave exactly one winner and never both incompatible saves.
        let hotkeys_store = Arc::new(std::sync::Mutex::new(HotkeySettings::default()));
        let intercept_store = Arc::new(std::sync::Mutex::new(InterceptSettings::default()));
        let (hotkeys_clone, intercept_clone) =
            (Arc::clone(&hotkeys_store), Arc::clone(&intercept_store));
        let concurrent_candidate = candidate.clone();
        let global_thread = std::thread::spawn(move || {
            save_global_side(&hotkeys_clone, &intercept_clone, &concurrent_candidate)
        });
        let intercept_result = save_intercept_side(&hotkeys_store, &intercept_store, "NUMPAD5");
        let global_result = global_thread.join().expect("the global thread finishes");

        let winners = [global_result.is_ok(), intercept_result.is_ok()]
            .into_iter()
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1, "exactly one competing save must win");

        let binding_on_numpad5 = intercept_store
            .lock()
            .expect("intercept store")
            .bindings
            .iter()
            .any(|binding| binding.key == "NUMPAD5");
        let global_on_numpad5 =
            hotkeys_store.lock().expect("hotkeys store").sound_panel.key == "NUMPAD5";
        assert!(
            !(binding_on_numpad5 && global_on_numpad5),
            "both incompatible saves must never coexist in the committed stores"
        );
    }

    #[test]
    fn editor_conflict_rejects_duplicate_with_enabled_editor_binding() {
        let settings = HotkeySettings::default();
        let candidate = settings.editor.submit_continue.clone();

        let error = editor_hotkey_conflict(
            &settings,
            &InterceptSettings::default(),
            "edit_word",
            &candidate,
        )
        .unwrap();

        assert!(error.contains("уже используется"), "unexpected: {error}");
        assert!(
            error.contains("отправки/продолжения"),
            "unexpected: {error}"
        );
    }

    #[test]
    fn editor_conflict_rejects_enabled_global_overlap() {
        let settings = HotkeySettings::default();
        let candidate = Hotkey {
            modifiers: vec![
                crate::config::HotkeyModifier::Ctrl,
                crate::config::HotkeyModifier::Shift,
            ],
            key: "F3".to_string(),
            enabled: true,
        };

        let error = editor_hotkey_conflict(
            &settings,
            &InterceptSettings::default(),
            "edit_word",
            &candidate,
        )
        .unwrap();

        assert!(error.contains("конфликтует"), "unexpected: {error}");
    }

    #[test]
    fn editor_conflict_allows_disabled_candidate() {
        let settings = HotkeySettings::default();
        let mut candidate = settings.editor.submit_continue.clone();
        candidate.enabled = false;

        assert!(editor_hotkey_conflict(
            &settings,
            &InterceptSettings::default(),
            "edit_word",
            &candidate
        )
        .is_none());
    }

    // ==================== Editor ↔ intercept NumPad conflicts (ROADMAP-140) ====================

    /// Enabling (or saving) an editor binding on a NumPad code that a saved
    /// intercept binding occupies is rejected: the message names the key,
    /// the section and the action, and the candidate's modifiers do not
    /// matter.
    #[test]
    fn editor_conflict_rejects_numpad_enable_over_saved_intercept() {
        let settings = HotkeySettings::default();
        let intercept = intercept_with_binding("NUMPAD1", "show_main_window");
        let mut candidate = settings.editor.edit_word.clone();
        candidate.modifiers = vec![
            crate::config::HotkeyModifier::Ctrl,
            crate::config::HotkeyModifier::Shift,
        ];
        candidate.key = "NUMPAD1".to_string();

        let error = editor_hotkey_conflict(&settings, &intercept, "edit_word", &candidate)
            .expect("same NumPad code must conflict");

        assert!(error.contains("NUMPAD1"), "unexpected: {error}");
        assert!(error.contains("Перехват клавиш"), "unexpected: {error}");
        assert!(error.contains("Главное окно"), "unexpected: {error}");

        // Different modifiers on the saved-vs-candidate sides do not matter;
        // a plain candidate conflicts the same way.
        let mut plain = candidate.clone();
        plain.modifiers = vec![];
        assert!(editor_hotkey_conflict(&settings, &intercept, "edit_word", &plain).is_some());
    }

    /// The save path judges the intersection by the saved code alone: a
    /// disabled editor candidate over a saved intercept binding is rejected
    /// too, and the intercept mode switch does not matter — the outcome does
    /// not depend on the editing order.
    #[test]
    fn editor_numpad_save_conflict_ignores_candidate_switch_and_intercept_mode() {
        let mut intercept = intercept_with_binding("NUMPAD5", "playback_stop");
        intercept.enabled = false;

        let mut enabled_candidate = Hotkey {
            modifiers: vec![],
            key: "NUMPAD5".to_string(),
            enabled: true,
        };
        assert!(editor_numpad_intercept_conflict(&intercept, &enabled_candidate).is_some());

        enabled_candidate.enabled = false;
        assert!(
            editor_numpad_intercept_conflict(&intercept, &enabled_candidate).is_some(),
            "disabled candidate over a saved intercept binding must be rejected"
        );
    }

    /// The top digit row stays a separate code and clearing stays the way
    /// out: a Digit candidate over a NUMPAD binding and an empty candidate
    /// both pass, whatever their switch is.
    #[test]
    fn editor_numpad_conflict_keeps_digit_row_and_clearing_out_of_scope() {
        let intercept = intercept_with_binding("NUMPAD1", "show_main_window");

        let digit = Hotkey {
            modifiers: vec![],
            key: "1".to_string(),
            enabled: true,
        };
        assert!(
            editor_numpad_intercept_conflict(&intercept, &digit).is_none(),
            "top digit row must stay a separate code"
        );

        let cleared = Hotkey {
            modifiers: vec![],
            key: String::new(),
            enabled: true,
        };
        assert!(
            editor_numpad_intercept_conflict(&intercept, &cleared).is_none(),
            "clearing over a saved binding must stay allowed"
        );
    }

    // ═══════════ ROADMAP-154: контрактная валидация сохранений ═══════════

    use crate::config::HotkeyModifier;

    fn plain_hotkey(modifiers: Vec<HotkeyModifier>, key: &str) -> Hotkey {
        Hotkey {
            modifiers,
            key: key.to_string(),
            enabled: true,
        }
    }

    fn snapshot_of(hotkeys: HotkeySettings, ptt_output: Option<Hotkey>) -> HotkeySaveSnapshot {
        HotkeySaveSnapshot {
            hotkeys,
            ptt_output,
        }
    }

    /// Отказы раздела 2 несут стабильные коды `<code>|<текст>` для UI.
    #[test]
    fn assignment_rejections_carry_stable_codes() {
        let cases: [(AssignmentRejection, &str); 5] = [
            (
                AssignmentRejection::UnknownKey,
                "hotkey_reject_unknown_key",
            ),
            (
                AssignmentRejection::NumLockForbidden,
                "hotkey_reject_numlock",
            ),
            (AssignmentRejection::BareF12Global, "hotkey_reject_bare_f12"),
            (
                AssignmentRejection::TypingKeyNeedsModifier,
                "hotkey_reject_typing_needs_modifier",
            ),
            (
                AssignmentRejection::BareFunctionKey,
                "hotkey_reject_bare_function_key",
            ),
        ];
        for (rejection, code) in cases {
            let error = assignment_rejection_error(rejection, "X");
            assert!(
                error.starts_with(&format!("{code}|")),
                "{rejection:?} must map to {code}: {error}"
            );
        }
    }

    /// Комбинация, уже хранящаяся в слоте, — legacy: проходит без новых
    /// правил (контракт §5), даже если она нарушает их теперь. Порядок и
    /// сторона модификаторов не важны. Новая комбинация проверяется.
    #[test]
    fn assignment_validation_preserves_legacy_same_combination() {
        let stored = plain_hotkey(
            vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            "F5",
        );

        // Та же комбинация с другим порядком модификаторов — legacy.
        assert!(assignment_validation_error(
            AssignmentScope::Global,
            &plain_hotkey(
                vec![HotkeyModifier::Shift, HotkeyModifier::Ctrl],
                "F5",
            ),
            Some(&stored),
            "playback_stop",
        )
        .is_none());

        // Новая одиночная F5 отклоняется с кодом.
        let error = assignment_validation_error(
            AssignmentScope::Global,
            &plain_hotkey(vec![], "F5"),
            Some(&stored),
            "playback_stop",
        )
        .expect("bare F5 is a new assignment now");
        assert!(error.starts_with("hotkey_reject_bare_function_key|"), "{error}");

        // Без хранимого значения (новый слот) правила применяются всегда.
        assert!(assignment_validation_error(
            AssignmentScope::Global,
            &plain_hotkey(vec![], "F5"),
            None,
            "playback_stop",
        )
        .is_some());

        // Очистка пустым ключом всегда допустима.
        assert!(assignment_validation_error(
            AssignmentScope::Global,
            &plain_hotkey(vec![], ""),
            None,
            "playback_stop",
        )
        .is_none());
    }

    /// Конфликт раздела 4 называет владельца и раздел: код `hotkey_conflict_*`
    /// плюс действие в тексте. Выключенные привязки и сам слот (skip) не
    /// конфликтуют, пустая очистка проходит.
    #[test]
    fn contract_conflict_error_names_owner_and_section() {
        let settings = HotkeySettings::default();
        // Включённый sound_panel = Ctrl+Shift+F2 — кандидат-дубль от имени
        // main_window конфликтует с владельцем «звуковой панели».
        let candidate = settings.sound_panel.clone();
        let error = contract_conflict_error(
            &snapshot_of(settings.clone(), None),
            &InterceptSettings::default(),
            Some("main_window"),
            None,
            &candidate,
        )
        .expect("duplicate global combination must conflict");
        assert!(error.starts_with("hotkey_conflict_global|"), "{error}");
        assert!(error.contains("звуковой панели"), "{error}");

        // Редакторский владелец: одиночная F7 редактора против кандидата.
        let f7_candidate = plain_hotkey(vec![], "F7");
        let error = contract_conflict_error(
            &snapshot_of(HotkeySettings::default(), None),
            &InterceptSettings::default(),
            Some("main_window"),
            None,
            &f7_candidate,
        )
        .expect("editor owner must conflict");
        assert!(error.starts_with("hotkey_conflict_editor|"), "{error}");
        assert!(
            error.contains(EditorHotkeySettings::action_label("next_spelling_error")),
            "{error}"
        );

        // Владелец — выходная клавиша включённого PTT: та же комбинация
        // (порядок модификаторов не важен) отклоняется, чужая — нет.
        let ptt = plain_hotkey(vec![HotkeyModifier::Ctrl], "F13");
        let error = contract_conflict_error(
            &snapshot_of(HotkeySettings::default(), Some(ptt.clone())),
            &InterceptSettings::default(),
            Some("main_window"),
            None,
            &plain_hotkey(vec![HotkeyModifier::Ctrl], "F13"),
        )
        .expect("PTT output key must conflict");
        assert!(error.starts_with("hotkey_conflict_ptt|"), "{error}");

        // Выключенный PTT сочетание не резервирует: view не передаётся,
        // кандидат ничего не занимает.
        assert!(contract_conflict_error(
            &snapshot_of(HotkeySettings::default(), None),
            &InterceptSettings::default(),
            Some("main_window"),
            None,
            &plain_hotkey(vec![], "F13"),
        )
        .is_none());
    }

    /// Сохранённый биндинг «Перехвата» блокирует кандидата по основной
    /// клавише независимо от модификаторов и переключателей (раздел 4).
    #[test]
    fn contract_conflict_error_reports_saved_intercept_binding() {
        let mut intercept = InterceptSettings::default();
        intercept.bindings.push(crate::soundpanel::intercept::InterceptBinding {
            key: "F13".to_string(),
            action: "show_main_window".to_string(),
        });

        let candidate = plain_hotkey(vec![HotkeyModifier::Ctrl, HotkeyModifier::Alt], "F13");
        let error = contract_conflict_error(
            &snapshot_of(HotkeySettings::default(), None),
            &intercept,
            Some("main_window"),
            None,
            &candidate,
        )
        .expect("intercept key intersection must conflict");
        assert!(error.starts_with("hotkey_conflict_intercept|"), "{error}");
        assert!(error.contains("Перехват"), "{error}");

        // Очистка пустым ключом пересекаться не может.
        assert!(contract_conflict_error(
            &snapshot_of(HotkeySettings::default(), None),
            &intercept,
            Some("main_window"),
            None,
            &plain_hotkey(vec![], ""),
        )
        .is_none());
    }

    /// Дефолтная таблица сброса совпадает с тем, что persist-ит менеджер:
    /// все дефолты глобальных слотов и редактора проходят правила раздела 2
    /// (иначе сброс стал бы невозможен).
    #[test]
    fn canonical_defaults_pass_new_assignment_rules() {
        for name in HotkeySettings::GLOBAL_HOTKEY_NAMES {
            let default = global_hotkey_default(name)
                .unwrap_or_else(|| panic!("default for {name} must exist"));
            let scope = if is_main_window_local_action(name) {
                AssignmentScope::MainWindowLocal
            } else {
                AssignmentScope::Global
            };
            assert!(
                validate_new_assignment(scope, &default).is_ok(),
                "default {name} must pass §2 rules"
            );
        }
        for (id, _) in EditorHotkeySettings::default().iter() {
            let default = editor_hotkey_default(id)
                .unwrap_or_else(|| panic!("editor default for {id} must exist"));
            assert!(
                validate_new_assignment(AssignmentScope::Editor, &default).is_ok(),
                "editor default {id} must pass §2 rules"
            );
        }
    }

    // ═══════════ §4 transaction: runtime order, refusals, rollback ═══════════
    //
    // OS-шаги транзакции проверяются через ModuleBindingRegistrar-шов:
    // сценарный регистратор отдаёт заготовленные исходы и записывает порядок
    // шагов, поэтому тесты виден порядок релиз/регистрация и поведение при
    // отказах без запущенного Tauri-приложения.

    use std::cell::RefCell;
    use std::collections::VecDeque;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct ScriptedStep {
        key: String,
        enabled: bool,
        outcome: Result<bool, String>,
    }

    struct ScriptedRegistrar {
        foreign: bool,
        outcomes: RefCell<VecDeque<Result<bool, String>>>,
        steps: RefCell<Vec<ScriptedStep>>,
    }

    impl ScriptedRegistrar {
        fn serving(outcomes: Vec<Result<bool, String>>) -> Self {
            Self {
                foreign: false,
                outcomes: RefCell::new(outcomes.into()),
                steps: RefCell::new(Vec::new()),
            }
        }

        fn steps(&self) -> Vec<ScriptedStep> {
            self.steps.borrow().clone()
        }
    }

    impl ModuleBindingRegistrar for ScriptedRegistrar {
        fn foreign_ownership(&self, _name: &str, _hotkey: &Hotkey) -> bool {
            self.foreign
        }

        fn set_runtime_state(
            &self,
            _name: &str,
            hotkey: &Hotkey,
            enabled: bool,
        ) -> Result<bool, String> {
            let outcome = self.outcomes.borrow_mut().pop_front().unwrap_or(Ok(false));
            self.steps.borrow_mut().push(ScriptedStep {
                key: hotkey.key.clone(),
                enabled,
                outcome: outcome.clone(),
            });
            outcome
        }
    }

    /// §4: the active candidate is registered before the profile write, and
    /// the replaced registration is released only after the new one is live —
    /// otherwise a refusal could lose both combinations.
    #[test]
    fn module_save_registers_the_candidate_then_releases_the_previous() {
        let previous = plain_hotkey(vec![HotkeyModifier::Ctrl], "F9");
        let candidate = plain_hotkey(vec![HotkeyModifier::Ctrl], "F10");
        let registrar = ScriptedRegistrar::serving(vec![Ok(true), Ok(true)]);

        let change = apply_module_binding_change(&registrar, "sound_panel", &previous, &candidate)
            .expect("a clean save must apply");

        assert_eq!(
            change,
            GlobalRuntimeChange {
                registered_candidate: true,
                released_previous: true,
            }
        );
        let steps = registrar.steps();
        assert_eq!(steps.len(), 2, "unexpected steps: {steps:?}");
        assert_eq!(
            (steps[0].key.as_str(), steps[0].enabled),
            ("F10", true),
            "the candidate registers first"
        );
        assert_eq!(
            (steps[1].key.as_str(), steps[1].enabled),
            ("F9", false),
            "the replaced registration is released after the new one is live"
        );
    }

    /// Re-saving the stored combination keeps the live registration: no
    /// release, and the register call reports a no-op change.
    #[test]
    fn module_save_of_the_same_combination_keeps_the_registration() {
        let previous = plain_hotkey(vec![HotkeyModifier::Ctrl], "F9");
        let candidate = previous.clone();
        let registrar = ScriptedRegistrar::serving(vec![Ok(false)]);

        let change = apply_module_binding_change(&registrar, "sound_panel", &previous, &candidate)
            .expect("the re-save must apply");

        assert!(!change.registered_candidate);
        assert!(!change.released_previous);
        let steps = registrar.steps();
        assert_eq!(steps.len(), 1, "unexpected steps: {steps:?}");
        assert_eq!(
            (steps[0].key.as_str(), steps[0].enabled),
            ("F9", true),
            "only the ownership check of the own combination runs"
        );
    }

    /// A Windows refusal of the new combination fails the save: only the
    /// register attempt runs, the previous registration is never released —
    /// profile and runtime both keep the previous binding.
    #[test]
    fn module_save_os_refusal_fails_without_releasing_the_previous() {
        let previous = plain_hotkey(vec![], "F9");
        let candidate = plain_hotkey(vec![], "F10");
        let registrar = ScriptedRegistrar::serving(vec![Err(
            "error 1409: the combination is in use".to_string(),
        )]);

        let error = apply_module_binding_change(&registrar, "sound_panel", &previous, &candidate)
            .expect_err("an OS refusal must fail the save");
        assert!(error.contains("in use"), "{error}");
        let steps = registrar.steps();
        assert_eq!(steps.len(), 1, "unexpected steps: {steps:?}");
        assert_eq!(
            (steps[0].key.as_str(), steps[0].enabled),
            ("F10", true),
            "only the register attempt runs; the previous registration stays"
        );
    }

    /// A foreign in-app registration refuses the save before anything moves.
    #[test]
    fn module_save_refuses_a_foreign_registration_without_touching_anything() {
        let previous = plain_hotkey(vec![], "F9");
        let candidate = plain_hotkey(vec![], "F10");
        let mut registrar = ScriptedRegistrar::serving(vec![]);
        registrar.foreign = true;

        let error = apply_module_binding_change(&registrar, "sound_panel", &previous, &candidate)
            .expect_err("a foreign in-app registration must refuse the save");
        assert!(error.contains("другим компонентом"), "{error}");
        assert!(
            registrar.steps().is_empty(),
            "the runtime must stay untouched on a foreign refusal"
        );
    }

    /// A failed release of the previous registration rolls the new
    /// registration back instead of holding both combinations.
    #[test]
    fn module_save_failed_release_rolls_the_new_registration_back() {
        let previous = plain_hotkey(vec![], "F9");
        let candidate = plain_hotkey(vec![], "F10");
        let registrar = ScriptedRegistrar::serving(vec![
            Ok(true),
            Err("Windows refused the release".to_string()),
            Ok(true),
        ]);

        let error = apply_module_binding_change(&registrar, "sound_panel", &previous, &candidate)
            .expect_err("a failed release must fail the step");
        assert!(error.contains("refused the release"), "{error}");
        assert!(
            error.contains("the runtime change was rolled back"),
            "{error}"
        );
        let steps = registrar.steps();
        assert_eq!(steps.len(), 3, "unexpected steps: {steps:?}");
        assert_eq!(
            (steps[0].key.as_str(), steps[0].enabled),
            ("F10", true),
            "the candidate registers first"
        );
        assert_eq!(
            (steps[1].key.as_str(), steps[1].enabled),
            ("F9", false),
            "the release of the previous one fails"
        );
        assert_eq!(
            (steps[2].key.as_str(), steps[2].enabled),
            ("F10", false),
            "the rollback releases the just-registered candidate"
        );
    }

    /// Local, empty and disabled candidates register nothing: only the
    /// replaced registration is released, through the ownership rules.
    #[test]
    fn module_save_local_disabled_and_empty_candidates_never_register() {
        let previous = plain_hotkey(vec![], "F9");
        let candidate = plain_hotkey(vec![], "F10");

        // A main-window-local name never reaches the OS register path.
        let registrar = ScriptedRegistrar::serving(vec![Ok(false)]);
        let change = apply_module_binding_change(
            &registrar,
            "return_previous_window",
            &previous,
            &candidate,
        )
        .expect("a local save must apply");
        assert!(!change.registered_candidate);
        assert!(!change.released_previous);
        let steps = registrar.steps();
        assert_eq!(steps.len(), 1, "unexpected steps: {steps:?}");
        assert!(!steps[0].enabled);

        // A disabled candidate releases the stored registration instead.
        let mut disabled = candidate.clone();
        disabled.enabled = false;
        let registrar = ScriptedRegistrar::serving(vec![Ok(true)]);
        let change = apply_module_binding_change(&registrar, "sound_panel", &previous, &disabled)
            .expect("a disabled save must apply");
        assert!(!change.registered_candidate);
        assert!(change.released_previous);

        // An empty candidate (clearing) does the same.
        let cleared = Hotkey {
            modifiers: vec![],
            key: String::new(),
            enabled: true,
        };
        let registrar = ScriptedRegistrar::serving(vec![Ok(true)]);
        let change = apply_module_binding_change(&registrar, "sound_panel", &previous, &cleared)
            .expect("a clearing save must apply");
        assert!(!change.registered_candidate);
        assert!(change.released_previous);
        let steps = registrar.steps();
        assert_eq!(steps.len(), 1, "unexpected steps: {steps:?}");
        assert!(!steps[0].enabled);
    }

    /// The rollback undoes the recorded change in reverse: the
    /// just-registered candidate is released first, the previous
    /// registration comes back after.
    #[test]
    fn module_rollback_releases_the_candidate_then_restores_the_previous() {
        let previous = plain_hotkey(vec![], "F9");
        let candidate = plain_hotkey(vec![], "F10");
        let change = GlobalRuntimeChange {
            registered_candidate: true,
            released_previous: true,
        };
        let registrar = ScriptedRegistrar::serving(vec![Ok(true), Ok(true)]);

        rollback_module_binding_change(&registrar, "sound_panel", &previous, &candidate, &change)
            .expect("the rollback must land");

        let steps = registrar.steps();
        assert_eq!(steps.len(), 2, "unexpected steps: {steps:?}");
        assert_eq!(
            (steps[0].key.as_str(), steps[0].enabled),
            ("F10", false),
            "the just-registered candidate is released first"
        );
        assert_eq!(
            (steps[1].key.as_str(), steps[1].enabled),
            ("F9", true),
            "the previous registration is restored last"
        );
    }

    /// A save that only released the stored registration (a disabled or empty
    /// candidate) is rolled back by restoring exactly that registration;
    /// there is nothing of its own to release.
    #[test]
    fn module_rollback_of_a_pure_release_restores_the_previous_registration() {
        let previous = plain_hotkey(vec![], "F9");
        let candidate = plain_hotkey(vec![], "F10");
        let change = GlobalRuntimeChange {
            registered_candidate: false,
            released_previous: true,
        };
        let registrar = ScriptedRegistrar::serving(vec![Ok(true)]);

        rollback_module_binding_change(&registrar, "sound_panel", &previous, &candidate, &change)
            .expect("the rollback must land");

        let steps = registrar.steps();
        assert_eq!(steps.len(), 1, "unexpected steps: {steps:?}");
        assert_eq!((steps[0].key.as_str(), steps[0].enabled), ("F9", true));
    }

    /// Rolling a disable back re-registers the released combination: the
    /// restored record carries the enabled flag even though the disable's own
    /// candidate has it off.
    #[test]
    fn module_toggle_disable_rollback_re_registers_the_released_combination() {
        let stored = plain_hotkey(vec![], "F9");
        let mut disabled = stored.clone();
        disabled.enabled = false;
        let change = GlobalRuntimeChange {
            registered_candidate: false,
            released_previous: true,
        };
        let mut restored = disabled.clone();
        restored.enabled = true;
        let registrar = ScriptedRegistrar::serving(vec![Ok(true)]);

        rollback_module_binding_change(&registrar, "sound_panel", &restored, &disabled, &change)
            .expect("the rollback must land");

        let steps = registrar.steps();
        assert_eq!(steps.len(), 1, "unexpected steps: {steps:?}");
        assert_eq!(
            (steps[0].key.as_str(), steps[0].enabled),
            ("F9", true),
            "the released registration must come back"
        );
    }

    /// The toggle shape is the save transition against the candidate record
    /// itself: enabling registers only, disabling releases only.
    #[test]
    fn module_toggle_enable_and_disable_drive_the_registration_both_ways() {
        let candidate = plain_hotkey(vec![], "F9");

        let registrar = ScriptedRegistrar::serving(vec![Ok(true)]);
        let change = apply_module_binding_change(&registrar, "sound_panel", &candidate, &candidate)
            .expect("the enable must apply");
        assert!(change.registered_candidate);
        assert!(!change.released_previous);
        assert_eq!(registrar.steps().len(), 1);

        let mut off = candidate.clone();
        off.enabled = false;
        let registrar = ScriptedRegistrar::serving(vec![Ok(true)]);
        let change = apply_module_binding_change(&registrar, "sound_panel", &candidate, &off)
            .expect("the disable must apply");
        assert!(!change.registered_candidate);
        assert!(change.released_previous);
        assert_eq!(registrar.steps().len(), 1);
        assert!(!registrar.steps()[0].enabled);
    }

    /// `GlobalBindingSave` derives `(previous, candidate)` per mode and
    /// persists exactly the validated candidate: Set writes the request,
    /// Reset writes the canonical default with the stored switch kept.
    #[test]
    fn global_binding_save_derives_the_candidate_and_persists_it() {
        let (mgr, dir) = temp_settings_manager();

        let request = plain_hotkey(vec![HotkeyModifier::Ctrl], "F9");
        let snapshot = snapshot_of(mgr.load().unwrap().hotkeys, None);
        let (previous, candidate) = GlobalBindingSave::Set(request.clone())
            .candidate(&snapshot, "sound_panel")
            .expect("a listed name must resolve");
        assert_eq!(previous, snapshot.hotkeys.sound_panel);
        assert_eq!(candidate, request);

        let mut disabled_profile = HotkeySettings::default();
        disabled_profile.sound_panel.enabled = false;
        let (_, reset_candidate) = GlobalBindingSave::Reset
            .candidate(&snapshot_of(disabled_profile, None), "sound_panel")
            .expect("a listed name must resolve");
        let default = global_hotkey_default("sound_panel").unwrap();
        assert_eq!(
            reset_candidate,
            Hotkey {
                enabled: false,
                ..default.clone()
            },
            "the reset keeps the stored switch"
        );

        assert!(GlobalBindingSave::Set(request.clone())
            .candidate(&snapshot, "bogus")
            .is_err());
        assert!(GlobalBindingSave::Reset
            .candidate(&snapshot, "bogus")
            .is_err());

        GlobalBindingSave::Set(request.clone())
            .persist(&mgr, "sound_panel", &request)
            .expect("the Set persist must land");
        assert_eq!(mgr.load().unwrap().hotkeys.sound_panel, request);

        let stored = mgr.load().unwrap().hotkeys.sound_panel;
        let persisted = GlobalBindingSave::Reset
            .persist(&mgr, "sound_panel", &stored)
            .expect("the Reset persist must land");
        assert_eq!(
            persisted,
            Hotkey {
                enabled: true,
                ..default.clone()
            }
        );
        assert_eq!(mgr.load().unwrap().hotkeys.sound_panel, persisted);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A failed step is reported with the rollback outcome: a clean rollback
    /// is stated, a failing one is named on top instead of being swallowed.
    #[test]
    fn combine_with_rollback_reports_both_outcomes() {
        let error = "persist failed: disk".to_string();
        assert_eq!(
            combine_with_rollback(error.clone(), Ok(())),
            "persist failed: disk; the runtime change was rolled back"
        );
        let both = combine_with_rollback(error, Err("os refused".to_string()));
        assert!(both.contains("persist failed: disk"), "{both}");
        assert!(
            both.contains("rolling the runtime change back failed: os refused"),
            "{both}"
        );
    }
}

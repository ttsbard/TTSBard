use crate::commands::playback::PlaybackState;
use crate::config::{Hotkey, HotkeySettings};
use crate::soundpanel::SoundPanelState;
use crate::state::{ActiveWindow, AppState};
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tracing::{debug, error, info, warn};

/// One-press latch for the turn-taking action (TASK-131, «Занять очередь в
/// разговоре»): одно физическое нажатие даёт один запуск, даже пока клавиша
/// удержана дольше звучания клипа. Два независимых защёлкивания — по одному
/// на каждый путь вызова, потому что события отпускания приходят из разных
/// источников:
/// - глобальное сочетание: плагин `global-shortcut` сообщает `Released`
///   отдельно, поэтому достаточно одного флага;
/// - «Перехват»: низкоуровневый хук видит только raw VK, поэтому защёлкивается
///   конкретная клавиша и снимается по её `WM_KEYUP` — в том числе пока активен
///   захват текста, который глотает клавиатуру.
pub mod turn_taking {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};

    /// Global-shortcut path: armed while the chord is held.
    static PRESSED: AtomicBool = AtomicBool::new(false);

    /// Intercept path: the VKs whose keydown armed the latch and whose keyup
    /// has not been seen yet.
    fn held_keys() -> &'static Mutex<HashSet<u32>> {
        static HELD: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();
        HELD.get_or_init(|| Mutex::new(HashSet::new()))
    }

    /// Acquire on a press event. `true` — первое нажатие (разрешить запуск),
    /// `false` — авто-повтор или удержание (заглушить).
    pub fn acquire_press() -> bool {
        !PRESSED.swap(true, Ordering::SeqCst)
    }

    /// Release of the global chord: следующее нажатие снова сработает.
    pub fn release_press() {
        PRESSED.store(false, Ordering::SeqCst);
    }

    /// Ревью 002: сброс защёлки при (пере)регистрации привязки. Привязка
    /// могла быть снята, пока аккорд был зажат, — плагин тогда не доставит
    /// `Released`, и залипшая защёлка заглушила бы первое нажатие новой
    /// привязки. Свежая регистрация всегда стартует с чистой защёлкой.
    pub fn reset_press() {
        PRESSED.store(false, Ordering::SeqCst);
    }

    /// Acquire one VK on a low-level keydown. `true` — клавиша только что
    /// зажата (разрешить запуск), `false` — повтор `WM_KEYDOWN` удерживаемой
    /// клавиши (заглушить запуск, клавиша всё равно проглатывается).
    pub(crate) fn acquire_key(vk: u32) -> bool {
        held_keys()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(vk)
    }

    /// Release one VK on a low-level keyup.
    pub(crate) fn release_key(vk: u32) {
        held_keys()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&vk);
    }

    /// Ревью 002: очистка набора зажатых VK при инициализации хука.
    /// Предыдущий хук мог быть остановлен, пока клавиша была зажата, — её
    /// `WM_KEYUP` тогда никто не увидел, и набор наследовал залипший VK.
    pub(crate) fn reset_keys() {
        held_keys()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Ревью 002: тесты меняют общие статические защёлки (PRESSED и
        /// набор VK), а Rust гоняет тесты параллельно в одном процессе —
        /// без сериализации они глушат нажатия друг друга. Каждый тест
        /// берёт этот мьютекс на время работы с защёлками.
        fn latch_lock() -> std::sync::MutexGuard<'static, ()> {
            static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
            LOCK.get_or_init(|| Mutex::new(()))
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        #[test]
        fn press_latch_fires_once_per_hold() {
            let _latch = latch_lock();
            release_press();
            assert!(acquire_press(), "the first press must fire");
            assert!(!acquire_press(), "a repeat must be swallowed");
            assert!(!acquire_press(), "a longer hold stays swallowed");
            release_press();
            assert!(acquire_press(), "release must allow the next press");
            release_press();
        }

        /// Сценарий ревью 002: Pressed → привязку сняли до Released → новая
        /// привязка → первое нажатие. Снятая привязка не доставит Released,
        /// поэтому (пере)регистрация сбрасывает защёлку: залипание PRESSED
        /// исключено, дубли первый запуск не создаёт.
        #[test]
        fn re_registration_clears_a_stuck_press_latch() {
            let _latch = latch_lock();
            // Нажатие без отпускания: защёлка «залипла».
            assert!(acquire_press());
            assert!(!acquire_press(), "a held chord must not re-fire");
            // Новая регистрация сбрасывает защёлку…
            reset_press();
            // …и первое нажатие срабатывает ровно один раз.
            assert!(
                acquire_press(),
                "a fresh binding must not inherit a stuck latch"
            );
            assert!(
                !acquire_press(),
                "a duplicate of the same press stays swallowed"
            );
            reset_press();
        }

        #[test]
        fn key_latch_is_per_vk_and_cleared_by_keyup() {
            let _latch = latch_lock();
            release_key(0x61);
            release_key(0x62);
            assert!(acquire_key(0x61), "a fresh key must fire");
            assert!(!acquire_key(0x61), "the same held key must not fire again");
            assert!(
                acquire_key(0x62),
                "another key bound to the same action fires independently"
            );
            release_key(0x61);
            assert!(acquire_key(0x61), "keyup must allow the next press");
            release_key(0x61);
            release_key(0x62);
        }

        /// Хук перезапущен, пока клавиша была зажата: WM_KEYUP не пришёл,
        /// reset_keys очищает залипший VK, первое нажатие срабатывает,
        /// остальные клавиши не затронуты.
        #[test]
        fn key_latch_reset_clears_stuck_vks() {
            let _latch = latch_lock();
            assert!(acquire_key(0x63));
            assert!(
                !acquire_key(0x63),
                "the held key must be latched before reset"
            );
            reset_keys();
            assert!(acquire_key(0x63), "a reset must release the stuck key");
            assert!(
                acquire_key(0x64),
                "a reset must not touch keys held elsewhere"
            );
            release_key(0x63);
            release_key(0x64);
        }

        #[test]
        fn releasing_an_unheld_key_is_a_no_op() {
            let _latch = latch_lock();
            release_key(0x77);
            release_press();
            assert!(acquire_press());
            release_press();
        }
    }
}

/// Shortcuts registered by this module (not by `OcrService`), each entry
/// carrying the name of the binding that owns the registration.
///
/// `tauri-plugin-global-shortcut` keeps a process-wide registry with no
/// enumeration API, so the plugin's best-effort "unregister all" cannot know
/// which combinations this module owns. Tracking them here lets
/// [`unregister_all_hotkeys`] really release them — including disabling an
/// individual hotkey at runtime — without touching the OCR capture shortcut,
/// which is registered and owned separately by [`crate::ocr::OcrService`].
/// The owner name tells duplicate combinations apart: one registration of a
/// combination belongs to exactly one binding, and a sibling command saved
/// with the same combination must not read it as its own (ROADMAP-154).
fn registered_owners() -> &'static Mutex<Vec<(Shortcut, String)>> {
    static REGISTERED: OnceLock<Mutex<Vec<(Shortcut, String)>>> = OnceLock::new();
    REGISTERED.get_or_init(|| Mutex::new(Vec::new()))
}

/// Track `shortcut` as registered for the binding `owner`.
pub(crate) fn track_shortcut_for(shortcut: Shortcut, owner: &str) {
    let mut tracked = registered_owners()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !tracked
        .iter()
        .any(|(held, held_owner)| *held == shortcut && held_owner == owner)
    {
        tracked.push((shortcut, owner.to_string()));
    }
}

/// Drop every tracking entry for `shortcut`.
///
/// One combination is tracked for at most one binding (a duplicate claim is
/// refused, see [`claim_shortcut_for_binding`]), so a confirmed absence or an
/// OS unregistration makes the whole combination forgettable at once.
pub(crate) fn untrack_shortcut(shortcut: Shortcut) {
    registered_owners()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retain(|(held, _)| *held != shortcut);
}

/// The name of the binding whose tracking entry holds `shortcut`.
fn tracked_owner(shortcut: Shortcut) -> Option<String> {
    registered_owners()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .find(|(held, _)| *held == shortcut)
        .map(|(_, owner)| owner.clone())
}

/// Whether `shortcut` is currently tracked as owned by this module, by any of
/// its bindings.
///
/// The plugin registry is process-wide and also contains shortcuts registered by
/// [`crate::ocr::OcrService`], so this tracking list is the only way to tell a
/// module registration from a foreign one. Outside Windows this module registers
/// nothing, so the tracking list stays empty and every shortcut reads as
/// unowned — the honest state for the status command (ROADMAP-154).
pub(crate) fn is_tracked_shortcut(shortcut: Shortcut) -> bool {
    tracked_owner(shortcut).is_some()
}

/// Whether `shortcut` is tracked for this very binding `owner`.
///
/// A sibling command's entry on the same combination does not count: the
/// duplicate claim was refused, so the live registration belongs to the other
/// binding and this one stays `unavailable` (ROADMAP-154, различение
/// владельцев дублей в status/retry/disable).
pub(crate) fn is_tracked_by(shortcut: Shortcut, owner: &str) -> bool {
    tracked_owner(shortcut).as_deref() == Some(owner)
}

/// Whether a stored global hotkey should be registered with the OS.
fn should_register(hotkey: &Hotkey) -> bool {
    hotkey.enabled && !hotkey.key.is_empty()
}

/// The serialization point of the hotkey registration lifecycle (ROADMAP-154).
///
/// `prepare_hotkey_recording` and `restore_hotkey_recording`
/// ([`crate::hotkey_sessions`]) hold this lock across their whole
/// suspend/restore pass, so racing preparations and restores cannot
/// interleave. The save commands take the same lock as they integrate with
/// the lifecycle, which serializes registration, saving and rollback end to
/// end (contract §4).
pub async fn lock_hotkey_operations() -> tokio::sync::MutexGuard<'static, ()> {
    static OPERATIONS: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    OPERATIONS
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

/// Snapshot of the shortcuts currently tracked as owned by this module.
///
/// A prepared recording session keeps it as the list of owners a conflict
/// check compares against while the registrations are suspended
/// (ROADMAP-154, «сохранить владельцев для поиска дублей»).
pub(crate) fn tracked_shortcuts_snapshot() -> Vec<Shortcut> {
    registered_owners()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .map(|(shortcut, _)| *shortcut)
        .collect()
}

/// Global binding names that this module registers with the OS on Windows.
///
/// These are the only bindings [`register_from_settings`] restores, and the only
/// ones a per-binding toggle may register or release. `ocr_capture` is owned by
/// [`crate::ocr::OcrService`], while `return_previous_window` and
/// `toggle_minimal_mode` are main-window-local keymap bindings, so none of them
/// belongs here. Platform-independent data: the status command (ROADMAP-154)
/// classifies every settings name against this list.
const OS_REGISTERED_GLOBAL_NAMES: [&str; 8] = [
    "no_focus_capture",
    "turn_taking",
    "sound_panel",
    "main_window",
    "playback_pause",
    "playback_stop",
    "playback_repeat",
    "playback_control_window",
];

/// Whether this module owns the OS registration for `name`.
pub(crate) fn os_registered_binding(name: &str) -> bool {
    OS_REGISTERED_GLOBAL_NAMES.contains(&name)
}

/// Who owns a shortcut that the plugin reports as registered.
///
/// Platform-independent bookkeeping: on non-Windows builds this module never
/// registers, so the classification never yields [`ShortcutOwnership::Owned`]
/// there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShortcutOwnership {
    /// The plugin confirms the shortcut is not registered at all.
    Absent,
    /// This module registered it.
    Owned,
    /// Another in-process owner (for example `OcrService`) registered it.
    Foreign,
}

/// Classify a shortcut from the plugin registry and this module's tracking.
///
/// A tracking entry without a live registration is stale and resolves to
/// [`ShortcutOwnership::Absent`], so callers clear it instead of acting on it.
pub(crate) fn shortcut_ownership(
    plugin_registered: bool,
    module_tracked: bool,
) -> ShortcutOwnership {
    match (plugin_registered, module_tracked) {
        (false, _) => ShortcutOwnership::Absent,
        (true, true) => ShortcutOwnership::Owned,
        (true, false) => ShortcutOwnership::Foreign,
    }
}

/// Handler for sound panel toggle
pub fn handle_sound_panel(app_state: AppState, app_handle: AppHandle) {
    debug!("Sound panel hotkey triggered");

    // Check if hotkey recording is in progress
    if app_state.is_hotkey_recording() {
        debug!(
            hotkey = "sound_panel",
            status = "recording",
            "Hotkey recording in progress - ignoring"
        );
        return;
    }

    // Проверяем, включены ли хоткеи в настройках
    if !app_state.is_hotkey_enabled() {
        debug!(
            hotkey = "sound_panel",
            status = "disabled",
            "Hotkey is disabled in settings"
        );
        return;
    }

    // Устанавливаем soundpanel как активное окно
    app_state.set_active_window(ActiveWindow::SoundPanel);

    // Показать звуковую панель
    debug!(
        window = "soundpanel",
        action = "showing",
        "Showing soundpanel"
    );

    // Emit event to show soundpanel window
    if let Some(sp_state) = app_handle.try_state::<SoundPanelState>() {
        sp_state.emit_event(crate::events::AppEvent::ShowSoundPanelWindow);
    } else {
        error!(
            window = "soundpanel",
            error = "state_not_found",
            "ERROR: SoundPanel state not found"
        );
    }
}

pub fn handle_playback_pause(app_handle: AppHandle) {
    if let Some(state) = app_handle.try_state::<PlaybackState>() {
        let pb = &state.inner().0;
        let st = pb.get_state();
        match st.status {
            crate::playback::PlaybackStatus::Playing => {
                let _ = pb.pause();
            }
            crate::playback::PlaybackStatus::Paused => {
                let _ = pb.resume();
            }
            _ => {}
        }
    }
}

pub fn handle_playback_stop(app_handle: AppHandle) {
    if let Some(state) = app_handle.try_state::<PlaybackState>() {
        let _ = state.inner().0.stop();
    }
}

pub fn handle_playback_repeat(app_handle: AppHandle) {
    if let Some(state) = app_handle.try_state::<PlaybackState>() {
        let _ = state.inner().0.repeat();
    }
}

pub fn handle_playback_control_window(app_handle: AppHandle) {
    if let Some(sp_state) = app_handle.try_state::<SoundPanelState>() {
        sp_state.emit_event(crate::events::AppEvent::ShowPlaybackControlWindow);
    }
}

/// Handler for main window focus
pub fn handle_main_window(app_handle: AppHandle) {
    debug!("Main window hotkey triggered");

    // Check if hotkey recording is in progress
    if let Some(app_state) = app_handle.try_state::<AppState>() {
        if app_state.is_hotkey_recording() {
            debug!(
                hotkey = "main_window",
                status = "recording",
                "Hotkey recording in progress - ignoring"
            );
            return;
        }
    }

    // Показать главное окно
    info!(
        hotkey = "main_window",
        window = "main",
        action = "showing",
        "Detected - showing main window"
    );

    if let Some(window) = app_handle.get_webview_window("main") {
        // Проверяем, если окно уже в фокусе - игнорируем
        #[cfg(windows)]
        crate::setup::set_startup_cloak(&window, false);
        if window.is_visible().unwrap_or(false) && window.is_focused().unwrap_or(false) {
            debug!(
                window = "main",
                status = "already_focused",
                "Main window already focused - ignoring"
            );
            return;
        }

        // Сохраняем HWND внешнего окна перед активацией
        if let Some(app_state) = app_handle.try_state::<AppState>() {
            let fg = crate::window::get_foreground_hwnd();
            if let Some(hwnd) = fg {
                if !crate::window::is_own_window(hwnd) {
                    *app_state.previous_foreground_hwnd.lock() = Some(hwnd);
                    debug!(
                        hwnd,
                        action = "saved_foreground",
                        "Saved external foreground HWND before activation"
                    );
                }
            }
        }

        // Показать окно если оно скрыто
        let _ = window.show();

        // Развернуть если минимизировано
        let _ = window.unminimize();

        // Установить always-on-top для фокуса
        let _ = window.set_always_on_top(true);

        // Сфокусировать окно
        let _ = window.set_focus();

        info!(
            window = "main",
            status = "shown_and_focused",
            note = "always_on_top_will_be_removed_on_focus_loss",
            "Main window shown and focused"
        );
    }
}

/// Unified action runner for Intercept bindings.
/// Dispatches a string action to the corresponding handler.
pub fn run_action(app_handle: &AppHandle, action: &str) {
    // While a no-focus capture session owns the keyboard, ordinary bound
    // actions must not fire from queued intercept events. Only the capture
    // action itself is allowed to run.
    if crate::capture::is_active() && action != "no_focus_capture" {
        tracing::debug!(action, "Intercept action suppressed during text capture");
        return;
    }

    // ROADMAP-154: while a recording session is prepared none of the app's
    // own commands fire. The dispatcher drains events that were queued before
    // the session started, so the guard lives here as well as in the hook
    // that gates new ones.
    if crate::hotkey_sessions::own_commands_blocked() {
        tracing::debug!(
            action,
            "Intercept action suppressed during hotkey recording"
        );
        return;
    }

    match action {
        "no_focus_capture" => {
            if let Err(error) = crate::capture::arm_from_foreground(
                app_handle,
                crate::capture::CaptureStart::Intercept,
            ) {
                tracing::warn!(error = %error, "No-focus capture action ignored");
            }
        }
        "show_main_window" => {
            handle_main_window(app_handle.clone());
        }
        "show_soundpanel_window" => {
            if let Some(app_state) = app_handle.try_state::<AppState>() {
                let inner = app_state.inner().clone();
                handle_sound_panel(inner, app_handle.clone());
            }
        }
        "show_playback_control_window" => {
            handle_playback_control_window(app_handle.clone());
        }
        "playback_pause" => {
            handle_playback_pause(app_handle.clone());
        }
        "playback_stop" => {
            handle_playback_stop(app_handle.clone());
        }
        "playback_repeat" => {
            handle_playback_repeat(app_handle.clone());
        }
        "ocr_capture" => {
            if let Some(app_state) = app_handle.try_state::<AppState>() {
                crate::commands::ocr::handle_ocr_capture(app_handle, app_state.inner());
            }
        }
        // TASK-131: «Занять очередь в разговоре». Один запуск на нажатие
        // гарантирует защёлкивание в источнике события: перехват защёлкивает
        // VK в hook.rs, глобальное сочетание — в собственном обработчике ниже.
        // Файловых операций здесь нет: fire_turn_taking уводит чтение и
        // декодирование клипа на фоновый поток.
        "turn_taking" => {
            crate::commands::lab::fire_turn_taking(app_handle);
        }
        other => {
            tracing::warn!(action = other, "Unknown intercept action");
        }
    }
}

/// What a registration pass may do with a combination the plugin may already
/// hold (ROADMAP-154: чужие регистрации не снимаются).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegistrationClaim {
    /// The plugin holds no registration of the combination (any tracking
    /// entry is stale): register fresh.
    Fresh,
    /// This very binding owns the live registration: replace its handler.
    ReplaceOwn,
    /// Another in-app owner holds the combination — a sibling command or the
    /// untracked `OcrService`: refuse and keep the registration untouched.
    Foreign,
}

/// The pure decision behind [`claim_shortcut_for_binding`].
///
/// A live registration is taken over only by its own owner; a sibling
/// command's or OCR's registration never becomes a takeover, and without a
/// live registration every tracking entry is stale bookkeeping.
fn registration_claim(
    plugin_registered: bool,
    owner: Option<&str>,
    name: &str,
) -> RegistrationClaim {
    if !plugin_registered {
        return RegistrationClaim::Fresh;
    }
    match owner {
        Some(owner) if owner == name => RegistrationClaim::ReplaceOwn,
        _ => RegistrationClaim::Foreign,
    }
}

/// Reserve `shortcut` for the binding `name` before installing a handler.
///
/// A live registration is released only when this very binding owns it; a
/// foreign in-app owner keeps its registration and the claim fails, so
/// startup and restore continue with the remaining bindings instead of
/// stealing the combination (ROADMAP-154). A confirmed absence clears the
/// stale tracking entries of the combination — otherwise a lost registration
/// would keep reading as someone's `active`.
fn claim_shortcut_for_binding(
    app_handle: &AppHandle,
    name: &str,
    shortcut: Shortcut,
) -> Result<(), Box<dyn std::error::Error>> {
    let owner = tracked_owner(shortcut);
    let global_shortcut = app_handle.global_shortcut();
    match registration_claim(
        global_shortcut.is_registered(shortcut),
        owner.as_deref(),
        name,
    ) {
        RegistrationClaim::Fresh => {
            untrack_shortcut(shortcut);
            Ok(())
        }
        RegistrationClaim::ReplaceOwn => {
            debug!(hotkey = name, shortcut = ?shortcut, action = "unregistering_own", "Shortcut already registered for this binding, unregistering first");
            global_shortcut.unregister(shortcut)?;
            untrack_shortcut(shortcut);
            Ok(())
        }
        RegistrationClaim::Foreign => {
            let holder = owner
                .map(|owner| {
                    format!(
                        "другим компонентом приложения ({})",
                        crate::commands::window::global_hotkey_label(&owner)
                    )
                })
                .unwrap_or_else(|| "другим компонентом приложения".to_string());
            warn!(
                hotkey = name,
                shortcut = ?shortcut,
                "Shortcut is registered by another in-app owner; the claim is refused"
            );
            Err(format!("Сочетание уже занято {holder}").into())
        }
    }
}

/// Register a single hotkey with its handler
fn register_hotkey_internal(
    app_handle: &AppHandle,
    _app_state: &AppState,
    name: &str,
    shortcut: Shortcut,
    handler: impl Fn(AppHandle) + Send + Sync + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    claim_shortcut_for_binding(app_handle, name, shortcut)?;

    // Register the handler
    let global_shortcut = app_handle.global_shortcut();
    let app_handle_clone = app_handle.clone();
    let capture_shortcut = name == "no_focus_capture";
    global_shortcut.on_shortcut(shortcut, move |_app, _shortcut, event| {
        if event.state != ShortcutState::Pressed {
            return;
        }
        if crate::capture::is_active() && !capture_shortcut {
            return;
        }
        // ROADMAP-154: while a recording session is prepared every registered
        // shortcut stays quiet, the capture shortcut included — starting a
        // capture over a recording is rejected at `arm_for_target` anyway, so
        // it stays silent here.
        if crate::hotkey_sessions::own_commands_blocked() {
            return;
        }
        handler(app_handle_clone.clone());
    })?;
    track_shortcut_for(shortcut, name);

    debug!(hotkey = name, shortcut = ?shortcut, "Hotkey registered successfully");
    Ok(())
}

/// Register the turn-taking global binding (TASK-131).
///
/// Unlike every other module binding the handler also receives `Released`:
/// the plugin's release event clears the one-press latch
/// ([`turn_taking::release_press`]), so a chord held longer than the clip
/// sounds it exactly once and the next press after release fires again.
/// While a text-capture session owns the keyboard the press stays suppressed
/// (the same rule as the other actions); the release bookkeeping still runs.
#[cfg(target_os = "windows")]
fn register_turn_taking_binding(
    app_handle: &AppHandle,
    _app_state: &AppState,
    name: &str,
    shortcut: Shortcut,
) -> Result<(), Box<dyn std::error::Error>> {
    claim_shortcut_for_binding(app_handle, name, shortcut)?;

    let global_shortcut = app_handle.global_shortcut();
    let app_handle_clone = app_handle.clone();
    // Ревью 002: предыдущая привязка могла быть снята, пока аккорд был
    // зажат (Pressed без Released) — свежая регистрация не наследует
    // залипшую защёлку, первое нажатие новой привязки срабатывает.
    turn_taking::reset_press();
    global_shortcut.on_shortcut(shortcut, move |_app, _shortcut, event| match event.state {
        ShortcutState::Pressed => {
            if crate::capture::is_active() {
                return;
            }
            // ROADMAP-154: no turn-taking while a recording session is
            // prepared.
            if crate::hotkey_sessions::own_commands_blocked() {
                return;
            }
            if turn_taking::acquire_press() {
                crate::commands::lab::fire_turn_taking(&app_handle_clone);
            }
        }
        ShortcutState::Released => {
            turn_taking::release_press();
        }
    })?;
    track_shortcut_for(shortcut, name);

    debug!(hotkey = name, shortcut = ?shortcut, "Hotkey registered successfully");
    Ok(())
}

/// Register one module-owned global binding with its existing handler.
///
/// This is the single place that maps a binding name to its handler, so startup
/// registration ([`register_from_settings`]) and the per-binding enable command
/// always install the same behavior.
#[cfg(target_os = "windows")]
fn register_binding_by_name(
    app_handle: &AppHandle,
    app_state: &AppState,
    name: &str,
    shortcut: Shortcut,
) -> Result<(), Box<dyn std::error::Error>> {
    match name {
        "sound_panel" => {
            let app_state_sp = app_state.clone();
            register_hotkey_internal(app_handle, app_state, name, shortcut, move |app_handle| {
                handle_sound_panel(app_state_sp.clone(), app_handle);
            })
        }
        "no_focus_capture" => {
            register_hotkey_internal(app_handle, app_state, name, shortcut, |app| {
                // While a session is active, the automatic WM_HOTKEY repeats
                // of a chord the player still holds must neither cancel nor
                // restart it: only a release seen since arming re-arms the
                // cancel gesture (a fresh re-press).
                if crate::capture::is_active() && !crate::capture::hotkey_cancel_allowed() {
                    return;
                }
                if let Err(error) = crate::capture::arm_from_foreground(
                    &app,
                    crate::capture::CaptureStart::GlobalHotkey,
                ) {
                    tracing::warn!(error = %error, "No-focus capture hotkey ignored");
                }
            })
        }
        "main_window" => {
            register_hotkey_internal(app_handle, app_state, name, shortcut, handle_main_window)
        }
        "playback_pause" => {
            register_hotkey_internal(app_handle, app_state, name, shortcut, handle_playback_pause)
        }
        "playback_stop" => {
            register_hotkey_internal(app_handle, app_state, name, shortcut, handle_playback_stop)
        }
        "playback_repeat" => register_hotkey_internal(
            app_handle,
            app_state,
            name,
            shortcut,
            handle_playback_repeat,
        ),
        "playback_control_window" => register_hotkey_internal(
            app_handle,
            app_state,
            name,
            shortcut,
            handle_playback_control_window,
        ),
        "turn_taking" => register_turn_taking_binding(app_handle, app_state, name, shortcut),
        other => Err(format!("Hotkey '{}' is not registered globally", other).into()),
    }
}

/// Register one module-owned global binding from outside this module
/// (ROADMAP-154 `retry_hotkey`).
///
/// The cfg-uniform wrapper over [`register_binding_by_name`]: the caller gets
/// one signature on every platform, and the non-Windows stub reports honestly
/// that there is no registrar behind it instead of pretending success.
#[cfg(target_os = "windows")]
pub(crate) fn register_module_binding(
    app_handle: &AppHandle,
    app_state: &AppState,
    name: &str,
    shortcut: Shortcut,
) -> Result<(), Box<dyn std::error::Error>> {
    register_binding_by_name(app_handle, app_state, name, shortcut)
}

/// Non-Windows counterpart of [`register_module_binding`]: this module never
/// registers OS shortcuts there, so a retry is refused instead of silently
/// doing nothing.
#[cfg(not(target_os = "windows"))]
pub(crate) fn register_module_binding(
    _app_handle: &AppHandle,
    _app_state: &AppState,
    name: &str,
    _shortcut: Shortcut,
) -> Result<(), Box<dyn std::error::Error>> {
    Err(format!(
        "Hotkey '{}' cannot be registered: global shortcuts are only supported on Windows",
        name
    )
    .into())
}

/// Register hotkeys from settings
///
/// One rejected combination must not strand the rest of the module's
/// shortcuts (review 009 fix): `reregister_hotkeys` has already released the
/// whole tracked set by the time this runs, so every remaining valid binding
/// is registered even after an individual failure, and the collected failures
/// are reported as a single error.
#[cfg(target_os = "windows")]
pub fn register_from_settings(
    hotkey_settings: &HotkeySettings,
    app_state: &AppState,
    app_handle: &AppHandle,
) -> Result<(), Box<dyn std::error::Error>> {
    info!("Registering hotkeys from settings");

    let outcome = register_all_listed_bindings(|name| {
        let hotkey = hotkey_settings
            .get_global_by_name(name)
            .expect("listed OS-registered binding must exist");
        if !should_register(hotkey) {
            debug!(
                hotkey = name,
                status = "disabled",
                "Skipping disabled hotkey"
            );
            return Ok(());
        }
        let shortcut = hotkey.to_shortcut()?;
        register_binding_by_name(app_handle, app_state, name, shortcut)
    });

    info!(
        main_window = %hotkey_settings.main_window.format_display(),
        main_window_enabled = hotkey_settings.main_window.enabled,
        sound_panel = %hotkey_settings.sound_panel.format_display(),
        sound_panel_enabled = hotkey_settings.sound_panel.enabled,
        "Hotkey registration pass finished"
    );

    outcome
}

/// Register every listed binding, continuing past individual failures.
///
/// Aborting at the first rejected combination would leave every later binding
/// unregistered after `unregister_all_hotkeys` released the whole tracked set
/// (the review 009 scenario: an early hotkey is refused while a later hotkey
/// would succeed). All names are therefore attempted, failures are logged,
/// and a combined error listing every failure is returned.
#[cfg(target_os = "windows")]
fn register_all_listed_bindings(
    mut register_one: impl FnMut(&str) -> Result<(), Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut failures: Vec<String> = Vec::new();
    for &name in &OS_REGISTERED_GLOBAL_NAMES {
        if let Err(error) = register_one(name) {
            error!(
                hotkey = name,
                error = %error,
                "Failed to register hotkey; continuing with the remaining bindings"
            );
            failures.push(format!("{name}: {error}"));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "registered every binding that could be registered, but {} failed: {}",
            failures.len(),
            failures.join("; ")
        )
        .into())
    }
}

/// Unregister every shortcut tracked as owned by this module.
///
/// Only shortcuts actually registered by [`register_hotkey_internal`] are
/// released: the OCR capture shortcut is owned by `OcrService` and therefore is
/// never in this list, so recording a new global hotkey cannot break OCR.
///
/// ROADMAP-154: the pass is honest about failures. Every remaining shortcut is
/// still released after an individual refusal, each refusal is reported in the
/// combined error, and — crucially — a refused shortcut keeps its tracking
/// entry: Windows still holds the registration, so the owner truth must
/// survive for a later disable, restore or retry to release it again. Before
/// the fix a swallowed error returned success and silently forgot a shortcut
/// the process still owned.
pub fn unregister_all_hotkeys(app_handle: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    info!("Unregistering all hotkeys");

    let global_shortcut = app_handle.global_shortcut();
    let tracked: Vec<(Shortcut, String)> = {
        let mut owners = registered_owners()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        owners.drain(..).collect()
    };

    let mut refused: Vec<(Shortcut, String)> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for (shortcut, owner) in tracked {
        if global_shortcut.is_registered(shortcut) {
            if let Err(error) = global_shortcut.unregister(shortcut) {
                warn!(shortcut = ?shortcut, owner = %owner, error = %error, "Failed to unregister hotkey");
                refused.push((shortcut, owner));
                failures.push(format!("{shortcut:?}: {error}"));
                continue;
            }
        } else {
            debug!(shortcut = ?shortcut, owner = %owner, "Hotkey was already unregistered");
        }
    }

    // A refused release leaves the registration with the OS: restore the
    // tracking entry so the process keeps owning it on paper too.
    for (shortcut, owner) in &refused {
        track_shortcut_for(*shortcut, owner);
    }

    if failures.is_empty() {
        info!("All tracked hotkeys unregistered");
        Ok(())
    } else {
        Err(format!(
            "released every shortcut that could be released, but {} unregister failed: {}",
            failures.len(),
            failures.join("; ")
        )
        .into())
    }
}

/// Apply the OS registration state of one global binding.
///
/// Returns `Ok(true)` when the runtime registration changed and `Ok(false)`
/// when the switch needs no OS work (an empty combination, a main-window-local
/// name, or a non-Windows build, where this module registers nothing).
///
/// Only the requested binding is touched: unrelated registrations, including
/// the OCR-owned capture shortcut, are never released by a single toggle.
/// Ownership is decided by this module's tracking rather than by the plugin's
/// process-wide registry: enabling a combination that another in-app owner
/// already registered is an in-app conflict, and disabling it preserves that
/// foreign registration. Registration and unregistration failures are
/// surfaced to the caller, which is responsible for keeping the persisted
/// switch truthful — the toggle command rolls the switch back on failure
/// ([`crate::commands::window::rollback_hotkey_enabled_switch`]).
#[cfg(target_os = "windows")]
pub fn set_global_binding_runtime_state(
    app_handle: &AppHandle,
    app_state: &AppState,
    name: &str,
    hotkey: &Hotkey,
    enabled: bool,
) -> Result<bool, String> {
    if !os_registered_binding(name) || hotkey.key.is_empty() {
        return Ok(false);
    }

    let shortcut = hotkey.to_shortcut()?;
    let global_shortcut = app_handle.global_shortcut();
    // Owner-aware (ROADMAP-154): только собственная запись трекинга делает
    // регистрацию «своей» — чужая живая регистрация чужой и остаётся.
    let ownership = shortcut_ownership(
        global_shortcut.is_registered(shortcut),
        is_tracked_by(shortcut, name),
    );

    if enabled {
        match ownership {
            ShortcutOwnership::Owned => {
                // Owned and already registered: keep the existing registration
                // (and handler) so re-enabling stays idempotent.
                debug!(hotkey = name, shortcut = ?shortcut, "Hotkey was already registered");
                Ok(false)
            }
            ShortcutOwnership::Foreign => {
                // Another in-process owner holds this combination. Adopting it
                // would later let a disable release a registration this module
                // does not own, so reject the enable and never track it.
                debug!(
                    hotkey = name,
                    shortcut = ?shortcut,
                    "Shortcut is registered by another in-app owner"
                );
                Err("Этот хоткей уже занят другим компонентом приложения".to_string())
            }
            ShortcutOwnership::Absent => {
                // The plugin confirms the shortcut is absent, so any tracking
                // entry is stale and must not survive the fresh registration.
                untrack_shortcut(shortcut);
                register_binding_by_name(app_handle, app_state, name, shortcut)
                    .map_err(|error| format!("Failed to register shortcut: {}", error))?;
                debug!(hotkey = name, shortcut = ?shortcut, "Hotkey enabled and registered");
                Ok(true)
            }
        }
    } else {
        match ownership {
            ShortcutOwnership::Owned => {
                global_shortcut
                    .unregister(shortcut)
                    .map_err(|error| format!("Failed to unregister shortcut: {}", error))?;
                untrack_shortcut(shortcut);
                debug!(hotkey = name, shortcut = ?shortcut, "Hotkey disabled and unregistered");
                Ok(true)
            }
            ShortcutOwnership::Foreign => {
                // Preserve the foreign registration: this module must not
                // release a shortcut it does not own. The caller can still
                // persist the disabled switch for its own binding.
                debug!(
                    hotkey = name,
                    shortcut = ?shortcut,
                    "Shortcut belongs to another in-app owner; preserving it"
                );
                Ok(false)
            }
            ShortcutOwnership::Absent => {
                // Clear stale ownership now that the plugin confirms absence.
                untrack_shortcut(shortcut);
                debug!(hotkey = name, shortcut = ?shortcut, "Hotkey was already unregistered");
                Ok(false)
            }
        }
    }
}

/// Initialize hotkeys from settings
///
/// This function reads hotkey settings from the config and registers them.
pub fn initialize_hotkeys(
    _hwnd: isize,
    app_state: AppState,
    app_handle: AppHandle,
) -> Result<(), Box<dyn std::error::Error>> {
    info!(
        hotkey = "initializing",
        "Initializing global shortcuts from settings"
    );

    // Load hotkey settings from the managed settings manager. Creating a second
    // `SettingsManager` here would give this module its own settings cache, so a
    // later read could disagree with the owner and re-register stale shortcuts.
    let settings = {
        let settings_manager = app_handle.state::<crate::config::SettingsManager>();
        settings_manager
            .load()
            .map_err(|e| format!("Failed to load settings: {}", e))?
    };

    // Unregister any existing hotkeys
    unregister_all_hotkeys(&app_handle)?;

    // Register hotkeys from settings
    register_from_settings(&settings.hotkeys, &app_state, &app_handle)?;

    info!(
        hotkey = "registration_complete",
        "Global shortcuts registered successfully"
    );
    info!(hotkey = %settings.hotkeys.main_window.format_display(), description = "show_main_window_with_always_on_top");
    info!(hotkey = %settings.hotkeys.sound_panel.format_display(), description = "show_soundpanel");

    Ok(())
}

/// Re-register hotkeys with new settings
///
/// This function is called when hotkey settings are changed.
/// It unregisters all hotkeys and re-registers them with the new settings.
/// Even when a combination is rejected by the OS, every other valid binding
/// is still registered ([`register_from_settings`] continues past individual
/// failures) and the collected failures are reported as one error — a
/// rollback caller can rely on the other shortcuts being back either way.
pub fn reregister_hotkeys(app_handle: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    info!("Re-registering hotkeys with new settings");

    // Get app state
    let app_state = app_handle.state::<AppState>();
    let app_state_inner = app_state.inner().clone();

    // Load new hotkey settings from the managed settings manager: a second
    // instance would cache stale settings and defeat the owner's atomic writes.
    let settings = {
        let settings_manager = app_handle.state::<crate::config::SettingsManager>();
        settings_manager
            .load()
            .map_err(|e| format!("Failed to load settings: {}", e))?
    };

    // Unregister all hotkeys
    unregister_all_hotkeys(app_handle)?;

    // Register hotkeys from new settings
    register_from_settings(&settings.hotkeys, &app_state_inner, app_handle)?;

    info!("Hotkeys re-registered successfully");
    Ok(())
}

/// Stubs для не-Windows платформ (плагин работает везде, но для совместимости оставим)
#[cfg(not(target_os = "windows"))]
pub fn initialize_hotkeys(
    _hwnd: isize,
    _app_state: AppState,
    _app_handle: AppHandle,
) -> Result<(), Box<dyn std::error::Error>> {
    info!(
        platform = "non-windows",
        status = "supported",
        "Global shortcuts are supported on all platforms"
    );
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn unregister_all_hotkeys(_app_handle: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn reregister_hotkeys(_app_handle: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn register_from_settings(
    _hotkey_settings: &HotkeySettings,
    _app_state: &AppState,
    _app_handle: &AppHandle,
) -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
}

/// No-op outside Windows, matching the [`register_from_settings`] stub above:
/// this module never registers OS shortcuts there, so a per-binding toggle only
/// persists the stored switch.
#[cfg(not(target_os = "windows"))]
pub fn set_global_binding_runtime_state(
    _app_handle: &AppHandle,
    _app_state: &AppState,
    _name: &str,
    _hotkey: &Hotkey,
    _enabled: bool,
) -> Result<bool, String> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HotkeyModifier;
    #[cfg(target_os = "windows")]
    use std::cell::RefCell;

    fn hotkey(key: &str, enabled: bool) -> Hotkey {
        Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: key.to_string(),
            enabled,
        }
    }

    #[test]
    fn should_register_only_enabled_non_empty_global_bindings() {
        assert!(should_register(&hotkey("F3", true)));
        assert!(!should_register(&hotkey("F3", false)));
        assert!(!should_register(&hotkey("", true)));
        assert!(!should_register(&hotkey("", false)));
    }

    #[test]
    fn tracked_shortcuts_are_removed_on_untrack() {
        let shortcut = Shortcut::new(None, tauri_plugin_global_shortcut::Code::F24);
        track_shortcut_for(shortcut, "sound_panel");
        track_shortcut_for(shortcut, "sound_panel");
        assert_eq!(
            registered_owners()
                .lock()
                .unwrap()
                .iter()
                .filter(|entry| entry.0 == shortcut && entry.1 == "sound_panel")
                .count(),
            1,
            "tracking the same shortcut for the same owner twice must not duplicate it"
        );

        untrack_shortcut(shortcut);
        assert!(!registered_owners()
            .lock()
            .unwrap()
            .iter()
            .any(|entry| entry.0 == shortcut));
    }

    /// Module tracking, not the plugin's process-wide registry, distinguishes
    /// an owned shortcut from one registered by another in-app owner.
    #[test]
    fn shortcut_ownership_distinguishes_owned_from_foreign() {
        assert_eq!(shortcut_ownership(false, false), ShortcutOwnership::Absent);
        assert_eq!(
            shortcut_ownership(false, true),
            ShortcutOwnership::Absent,
            "stale tracking must resolve to absent"
        );
        assert_eq!(shortcut_ownership(true, true), ShortcutOwnership::Owned);
        assert_eq!(
            shortcut_ownership(true, false),
            ShortcutOwnership::Foreign,
            "an untracked registration belongs to another owner"
        );

        let shortcut = Shortcut::new(None, tauri_plugin_global_shortcut::Code::F23);
        assert!(!is_tracked_shortcut(shortcut));
        track_shortcut_for(shortcut, "sound_panel");
        assert!(is_tracked_shortcut(shortcut));
        untrack_shortcut(shortcut);
        assert!(!is_tracked_shortcut(shortcut));
    }

    /// Запись трекинга отвечает своему биндингу, соседней команде с тем же
    /// сочетанием — нет (ROADMAP-154): без этого обе дубль-команды читали бы
    /// одну регистрацию как «Активно».
    #[test]
    fn tracking_tells_sibling_commands_of_a_duplicate_apart() {
        let shortcut = Shortcut::new(None, tauri_plugin_global_shortcut::Code::F22);
        track_shortcut_for(shortcut, "sound_panel");
        assert!(is_tracked_by(shortcut, "sound_panel"));
        assert!(
            !is_tracked_by(shortcut, "main_window"),
            "the sibling command's duplicate must not pass for the owner"
        );
        assert!(is_tracked_shortcut(shortcut));
        assert!(tracked_shortcuts_snapshot().contains(&shortcut));

        untrack_shortcut(shortcut);
        assert!(!is_tracked_by(shortcut, "sound_panel"));
        assert!(!is_tracked_shortcut(shortcut));
        assert!(!tracked_shortcuts_snapshot().contains(&shortcut));
    }

    /// Чужая живая регистрация не отбирается (ROADMAP-154): перевыпустить
    /// обработчик может только сам владелец; соседняя команда и не
    /// отслеженный владелец (OCR) получают отказ, отсутствие регистрации —
    /// свежая попытка.
    #[test]
    fn registration_claim_never_takes_a_foreign_registration() {
        assert_eq!(
            registration_claim(true, Some("sound_panel"), "sound_panel"),
            RegistrationClaim::ReplaceOwn,
            "the owner may replace its own handler"
        );
        assert_eq!(
            registration_claim(true, Some("sound_panel"), "main_window"),
            RegistrationClaim::Foreign,
            "a sibling command's registration must not be taken over"
        );
        assert_eq!(
            registration_claim(true, None, "main_window"),
            RegistrationClaim::Foreign,
            "an untracked live registration (OCR or another in-app owner) is foreign"
        );
        assert_eq!(
            registration_claim(false, Some("sound_panel"), "main_window"),
            RegistrationClaim::Fresh,
            "without a live registration any tracking entry is stale"
        );
        assert_eq!(
            registration_claim(false, None, "main_window"),
            RegistrationClaim::Fresh
        );
    }

    /// A rejected binding must not strand the rest of the set (review 009):
    /// after `unregister_all_hotkeys` released everything, every remaining
    /// listed name is still attempted, and the combined error names the
    /// failure without inventing success for it.
    #[cfg(target_os = "windows")]
    #[test]
    fn registration_continues_past_a_failed_binding_and_reports_all_failures() {
        let attempted = RefCell::new(Vec::new());
        let outcome = register_all_listed_bindings(|name| {
            attempted.borrow_mut().push(name.to_string());
            if name == "sound_panel" {
                Err("Windows rejected the combination".into())
            } else {
                Ok(())
            }
        });

        assert_eq!(
            *attempted.borrow(),
            OS_REGISTERED_GLOBAL_NAMES.to_vec(),
            "a failed early binding must not abort the remaining registrations"
        );
        let error = outcome.unwrap_err().to_string();
        assert!(error.contains("sound_panel"), "unexpected: {error}");
        assert!(
            error.contains("Windows rejected the combination"),
            "unexpected: {error}"
        );

        // The clean pass reports success.
        assert!(register_all_listed_bindings(|_| Ok(())).is_ok());
    }

    /// Only the eight module-owned global shortcuts are registered with the OS;
    /// OCR and the main-window-local bindings must never be released by a
    /// per-binding toggle.
    #[test]
    fn os_registered_binding_covers_only_module_shortcuts() {
        for name in OS_REGISTERED_GLOBAL_NAMES {
            assert!(os_registered_binding(name), "{} must be registered", name);
        }
        assert!(!os_registered_binding("ocr_capture"));
        assert!(!os_registered_binding("return_previous_window"));
        assert!(!os_registered_binding("toggle_minimal_mode"));
        assert!(!os_registered_binding("turn_taking_local"));
        assert!(!os_registered_binding("bogus"));
    }

    /// The lifecycle lock admits holders one at a time: a second holder waits
    /// while the first holds the lock, and is granted it right after the
    /// release (ROADMAP-154).
    #[tokio::test]
    async fn hotkey_operations_lock_serializes_concurrent_holders() {
        let first = lock_hotkey_operations().await;
        let (acquired_tx, mut acquired_rx) = tokio::sync::oneshot::channel();
        let second = tokio::spawn(async move {
            let _guard = lock_hotkey_operations().await;
            acquired_tx
                .send(())
                .expect("the receiver of the lock test is alive");
        });

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut acquired_rx)
                .await
                .is_err(),
            "the second holder must block while the first holds the lock"
        );

        drop(first);
        tokio::time::timeout(std::time::Duration::from_secs(2), acquired_rx)
            .await
            .expect("the lock must be granted after the release")
            .expect("the sender of the lock test is alive");
        second.await.expect("the lock test task joins");
    }
}

//! Honest status of the global hotkey bindings and the retry of an enabled
//! binding (ROADMAP-154; contract §4: «При запуске заново регистрировать
//! включённые команды. Различать состояния „Не назначено“, „Выключено“,
//! „Активно“, „Недоступно“»).
//!
//! [`get_hotkey_status`] reports, for every global/main-window-local name in
//! [`HotkeySettings::GLOBAL_HOTKEY_NAMES`], which of the four contract states
//! the binding is really in. The verdict is grounded in the live OS state, not
//! in the profile alone:
//!
//! * a module binding (the eight [`crate::hotkeys`] names) is `active` only
//!   when the plugin confirms the registration **and** the module's tracking
//!   holds it for this very binding — a registration of a duplicate
//!   combination held by another in-app owner (the OCR capture shortcut or a
//!   sibling command) never masquerades as ours;
//! * the OCR capture binding is `active` only when the OCR owner still holds
//!   exactly this combination and the live registration is **not** module
//!   tracked — the owners of duplicate combinations are told apart the same
//!   way;
//! * `ocr_capture` and `sound_panel` additionally report `disabled` while the
//!   general hotkeys switch is off: these two are the only dispatch handlers
//!   that honor [`AppState::is_hotkey_enabled`], and OCR also does not boot
//!   under it, so an enabled profile record would otherwise promise a key
//!   that cannot fire;
//! * main-window-local bindings never touch the OS, so `unavailable` does not
//!   apply to them.
//!
//! An enabled binding whose registration Windows refused at startup (or lost
//! since) reads `unavailable` — the honest state after boot, with the profile
//! untouched; [`retry_hotkey`] is the way back. The status is read-only: the
//! profile is never reset, cleared or re-persisted by this module.
//!
//! The retry's conflict check is the contract §4 pass
//! ([`HotkeySettings::find_contract_conflicts`]) with the same active view the
//! save path uses: the saved «Перехват» keys and the virtual PTT output key of
//! an enabled Lab section. Conflict messages reuse the save-path conventions
//! (`code|text`, [`crate::commands::window::global_hotkey_label`]) so the UI
//! classifies retry refusals identically.

use std::collections::BTreeMap;

use tauri::{AppHandle, State};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};

use crate::config::{
    ptt_output_conflict_message, same_combination, ConflictOwner, ConflictView,
    EditorHotkeySettings, Hotkey, HotkeySettings, SettingsManager,
};
use crate::hotkeys::ShortcutOwnership;
use crate::soundpanel::intercept::InterceptSettings;
use crate::state::AppState;

/// «Не назначено»: сочетание не сохранено.
pub(crate) const STATUS_UNASSIGNED: &str = "unassigned";
/// «Выключено»: сохранённое сочетание не действует — выключена сама привязка,
/// фича-владелец (OCR) или общий переключатель горячих клавиш.
pub(crate) const STATUS_DISABLED: &str = "disabled";
/// «Активно»: включённая привязка реально зарегистрирована своим владельцем.
pub(crate) const STATUS_ACTIVE: &str = "active";
/// «Недоступно»: включённая привязка без живой регистрации — Windows отказал,
/// сочетание занято другим владельцем приложения или регистрация потеряна.
/// Повторная активация ([`retry_hotkey`]) может вернуть привязку к жизни.
pub(crate) const STATUS_UNAVAILABLE: &str = "unavailable";

/// Which of the three execution areas a global name belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BindingClass {
    /// Registered by this module ([`crate::hotkeys`]).
    Module,
    /// Registered by the OCR owner ([`crate::ocr::OcrService`]).
    Ocr,
    /// Main-window-local keymap binding, never registered with the OS.
    Local,
}

/// Classify a settings name. Unknown names degrade to [`BindingClass::Local`];
/// the commands never pass one — the name list is iterated verbatim and the
/// retry validates it against [`HotkeySettings::GLOBAL_HOTKEY_NAMES`] first.
fn binding_class(name: &str) -> BindingClass {
    if name == "ocr_capture" {
        BindingClass::Ocr
    } else if crate::hotkeys::os_registered_binding(name) {
        BindingClass::Module
    } else {
        BindingClass::Local
    }
}

/// Whether the general hotkeys switch really gates this binding's dispatch.
///
/// Only `handle_sound_panel` ([`crate::hotkeys::handle_sound_panel`]) and
/// `handle_ocr_capture` check [`AppState::is_hotkey_enabled`]; the main
/// window, playback and intercept handlers run regardless, and the main-window
/// local keymap has its own scope. The status follows the actual behavior.
fn general_switch_gates(name: &str) -> bool {
    name == "sound_panel" || name == "ocr_capture"
}

/// Owner-aware [`ShortcutOwnership`] of a binding's combination.
///
/// The live registration counts as ours only when the module's tracking holds
/// it for **this binding** (ROADMAP-154, различение владельцев дублей): a
/// sibling command's entry on the same combination — and the untracked OCR
/// registration — stay foreign, so two enabled duplicates never both read
/// `active` and a retry never passes for a no-op success on someone else's
/// registration.
fn binding_ownership(plugin_registered: bool, name: &str, shortcut: Shortcut) -> ShortcutOwnership {
    crate::hotkeys::shortcut_ownership(
        plugin_registered,
        crate::hotkeys::is_tracked_by(shortcut, name),
    )
}

/// Status of a module-owned global binding.
///
/// `ownership` is `None` when the stored key is not parseable at all (a legacy
/// unknown name): such a binding cannot ever register, which is an
/// `unavailable`, not a lie about being active.
fn module_binding_status(
    binding: &Hotkey,
    honors_general_switch: bool,
    general_enabled: bool,
    ownership: Option<ShortcutOwnership>,
) -> &'static str {
    if binding.key.is_empty() {
        return STATUS_UNASSIGNED;
    }
    if !binding.enabled || (honors_general_switch && !general_enabled) {
        return STATUS_DISABLED;
    }
    match ownership {
        // The plugin holds the registration and this module owns it.
        Some(ShortcutOwnership::Owned) => STATUS_ACTIVE,
        // Not registered at all (Windows refused at startup, released since) or
        // registered by another in-app owner — the combination is not ours to
        // fire. `retry_hotkey` is the honest way back.
        Some(ShortcutOwnership::Foreign) | Some(ShortcutOwnership::Absent) | None => {
            STATUS_UNAVAILABLE
        }
    }
}

/// Status of the OCR capture binding, judged through its owner.
///
/// The owner (`OcrService::registered_hotkey`) is the truth about what OCR
/// holds; a live plugin registration on top of that — that is **not** module
/// tracked, or it would belong to this module — makes the binding active.
fn ocr_binding_status(
    binding: &Hotkey,
    ocr_enabled: bool,
    general_enabled: bool,
    owner_holds_binding: bool,
    owner_registration_is_live: bool,
) -> &'static str {
    if binding.key.is_empty() {
        return STATUS_UNASSIGNED;
    }
    if !binding.enabled {
        return STATUS_DISABLED;
    }
    // The capture shortcut exists only while OCR runs, and OCR does not boot
    // under the general switch; either way the key cannot fire.
    if !ocr_enabled || !general_enabled {
        return STATUS_DISABLED;
    }
    if owner_holds_binding && owner_registration_is_live {
        STATUS_ACTIVE
    } else {
        STATUS_UNAVAILABLE
    }
}

/// Status of a main-window-local binding: no OS registration exists to lose,
/// so `unavailable` does not apply.
fn local_binding_status(binding: &Hotkey) -> &'static str {
    if binding.key.is_empty() {
        STATUS_UNASSIGNED
    } else if !binding.enabled {
        STATUS_DISABLED
    } else {
        STATUS_ACTIVE
    }
}

/// Snapshot every global/main-window-local binding as one of the four contract
/// states (`unassigned` / `disabled` / `active` / `unavailable`), keyed by the
/// settings name.
///
/// The snapshot is taken under the hotkey-operations lock, so registrations,
/// owner truth and settings describe one consistent moment of the lifecycle.
/// During a prepared recording session the snapshot is honest about the
/// suspension: the module and OCR registrations are deliberately released
/// then, and their enabled bindings read `unavailable` until the restore.
#[tauri::command]
pub async fn get_hotkey_status(
    app_handle: AppHandle,
    app_state: State<'_, AppState>,
    settings_manager: State<'_, SettingsManager>,
) -> Result<BTreeMap<String, String>, String> {
    let _operations = crate::hotkeys::lock_hotkey_operations().await;

    let settings = settings_manager
        .load()
        .map_err(|e| format!("Failed to load settings: {e}"))?;
    let state = app_state.inner();
    let global_shortcut = app_handle.global_shortcut();
    let general_enabled = state.is_hotkey_enabled();

    let ocr_held = state.ocr.registered_hotkey();
    let mut statuses = BTreeMap::new();
    for &name in &HotkeySettings::GLOBAL_HOTKEY_NAMES {
        let binding = settings
            .hotkeys
            .get_global_by_name(name)
            .expect("every listed global name resolves to a binding");
        let status = match binding_class(name) {
            BindingClass::Ocr => {
                let owner_holds_binding = ocr_held
                    .as_ref()
                    .is_some_and(|held| same_combination(held, binding));
                // The live registration on this combination belongs to the OCR
                // owner only while this module does not track it — a module
                // registration of a duplicate combination must not pass for
                // OCR's (ROADMAP-154, различение владельцев дублей).
                let owner_registration_is_live = owner_holds_binding
                    && binding.to_shortcut().is_ok_and(|shortcut| {
                        global_shortcut.is_registered(shortcut)
                            && !crate::hotkeys::is_tracked_shortcut(shortcut)
                    });
                ocr_binding_status(
                    binding,
                    settings.ocr.enabled,
                    general_enabled,
                    owner_holds_binding,
                    owner_registration_is_live,
                )
            }
            BindingClass::Module => {
                let ownership = binding.to_shortcut().ok().map(|shortcut| {
                    binding_ownership(global_shortcut.is_registered(shortcut), name, shortcut)
                });
                module_binding_status(
                    binding,
                    general_switch_gates(name),
                    general_enabled,
                    ownership,
                )
            }
            BindingClass::Local => local_binding_status(binding),
        };
        statuses.insert(name.to_string(), status.to_string());
    }
    Ok(statuses)
}

/// Retry the OS activation of one saved **enabled** global binding.
///
/// The profile is never changed: the stored combination is registered again as
/// is, with no writes and no switch flips. The whole pass runs under the
/// hotkey-operations lock; while a hotkey recording is prepared (or the DOM
/// recording flag is up) the retry is refused — the registrations are
/// deliberately suspended then and must not be touched.
///
/// Guards, in order: a known global name; not a main-window-local binding
/// (nothing to register, `unavailable` cannot apply); no recording in
/// progress; the binding is enabled with a combination; the contract §4
/// conflicts are clear ([`HotkeySettings::find_contract_conflicts`] over the
/// saved «Перехват» keys, other enabled global bindings, editor actions and
/// the active virtual PTT output). Then the owner of the binding performs the
/// registration: this module for its eight names, the `OcrService` for
/// `ocr_capture`. A foreign in-app registration of the same combination is
/// never displaced — the retry refuses instead of touching it.
#[tauri::command]
pub async fn retry_hotkey(
    name: String,
    app_handle: AppHandle,
    app_state: State<'_, AppState>,
    settings_manager: State<'_, SettingsManager>,
) -> Result<(), String> {
    if !HotkeySettings::GLOBAL_HOTKEY_NAMES.contains(&name.as_str()) {
        return Err(format!("Неизвестная горячая клавиша: {name}"));
    }
    if binding_class(&name) == BindingClass::Local {
        return Err(format!(
            "«{name}» — локальная команда главного окна: повторная активация регистрации не требуется"
        ));
    }

    let _operations = crate::hotkeys::lock_hotkey_operations().await;

    // Запрет при записи: сессия записи снимает регистрации нарочно, и retry
    // не должен возвращать их под руку у записи. Проверка после захвата
    // замка: prepare держит тот же замок, поэтому под ним сессия уже либо
    // идёт (регистрации сняты), либо ещё не начиналась.
    if app_state.is_hotkey_recording() {
        return Err(
            "Идёт запись горячей клавиши; повторная активация сейчас недоступна".to_string(),
        );
    }

    let settings = settings_manager
        .load()
        .map_err(|e| format!("Failed to load settings: {e}"))?;
    let binding = settings
        .hotkeys
        .get_global_by_name(&name)
        .expect("every listed global name resolves to a binding")
        .clone();

    if let Some(error) = retry_binding_precondition_error(&name, &binding) {
        return Err(error);
    }
    // Активный снимок раздела 4: сохранённый «Перехват» и выходная клавиша
    // виртуального PTT — только когда секция PTT включена и клавиша назначена
    // (выключенный PTT не синтезирует ввод, сочетание не занято и
    // перепроверяется при включении).
    let intercept = crate::commands::window::load_intercept_settings(&app_handle);
    let ptt = &settings.lab.virtual_ptt;
    let ptt_output = (ptt.enabled && !ptt.hotkey.key.is_empty()).then_some(&ptt.hotkey);
    if let Some(message) =
        retry_conflict_message(&settings.hotkeys, &intercept, ptt_output, &name, &binding)
    {
        return Err(message);
    }

    if name == "ocr_capture" {
        retry_ocr_binding(&app_handle, app_state.inner(), &binding).await
    } else {
        retry_module_binding(&app_handle, app_state.inner(), &name, &binding)
    }
}

/// Refusal of a retry by the saved binding itself: only an enabled binding
/// with a combination can be retried (the profile is not changed by a retry).
fn retry_binding_precondition_error(name: &str, binding: &Hotkey) -> Option<String> {
    if binding.key.is_empty() {
        return Some(format!(
            "У «{name}» нет назначенного сочетания — активировать нечего"
        ));
    }
    if !binding.enabled {
        return Some(format!(
            "«{name}» выключен; включите клавишу, чтобы повторно активировать сочетание"
        ));
    }
    None
}

/// Contract §4 conflicts of a retry candidate, as a user-facing message.
///
/// One [`HotkeySettings::find_contract_conflicts`] pass over the active view —
/// saved «Перехват» keys, enabled global bindings, editor actions and the
/// virtual PTT output key — mirroring the save-path validation
/// (`commands::window::contract_conflict_error`, whose snapshot type is
/// private): the intercept side is checked regardless of switches, and the
/// candidate's own slot is skipped, so retrying a binding onto its own stored
/// combination is never a self-conflict. Messages reuse the save-path
/// `code|text` convention with [`crate::commands::window::global_hotkey_label`]
/// and name the action and the section for the editor scope.
fn retry_conflict_message(
    settings: &HotkeySettings,
    intercept: &InterceptSettings,
    ptt_output: Option<&Hotkey>,
    skip_name: &str,
    candidate: &Hotkey,
) -> Option<String> {
    let intercept_keys: Vec<&str> = intercept
        .bindings
        .iter()
        .map(|binding| binding.key.as_str())
        .collect();
    let conflicts = settings.find_contract_conflicts(
        candidate,
        ConflictView {
            skip_global: Some(skip_name),
            skip_editor: None,
            intercept_keys: &intercept_keys,
            ptt_output,
        },
    );
    if let Some(owner) = conflicts.combination {
        return Some(match owner {
            ConflictOwner::Global(name) => format!(
                "hotkey_conflict_global|Этот хоткей уже используется для {}",
                crate::commands::window::global_hotkey_label(name)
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
            ptt_output_conflict_message()
        ));
    }
    None
}

/// Retry the registration of a module-owned binding.
///
/// Ownership decides: an already-registered own binding is a success no-op,
/// a foreign in-app registration is refused untouched, and an absent one is
/// registered through this module's single handler mapping. Windows refusals
/// propagate — no invented success, no profile change.
fn retry_module_binding(
    app_handle: &AppHandle,
    state: &AppState,
    name: &str,
    binding: &Hotkey,
) -> Result<(), String> {
    let shortcut = binding
        .to_shortcut()
        .map_err(|error| format!("Неизвестная клавиша «{}»: {error}", binding.key))?;
    let global_shortcut = app_handle.global_shortcut();
    match binding_ownership(global_shortcut.is_registered(shortcut), name, shortcut) {
        ShortcutOwnership::Owned => {
            tracing::debug!(
                hotkey = name,
                shortcut = ?shortcut,
                "Retry: the binding is already registered; nothing to change"
            );
            Ok(())
        }
        ShortcutOwnership::Foreign => {
            Err("Это сочетание уже занято другим компонентом приложения".to_string())
        }
        ShortcutOwnership::Absent => {
            crate::hotkeys::register_module_binding(app_handle, state, name, shortcut)
                .map_err(|error| format!("Не удалось зарегистрировать сочетание: {error}"))
        }
    }
}

/// Retry the registration of the OCR capture binding through its owner.
///
/// The `OcrService` owner performs the registration and keeps the truth about
/// what it holds, so the retry never races the owner with direct registrar
/// calls. Because the owner's path can legitimately exit as a silent no-op
/// (an inactive runtime, or an owner truth that already matches the binding
/// while Windows lost the registration), the retry verifies the honest
/// post-condition — the owner holds exactly this combination and the live
/// registration is not a module one — and reports a failure instead of
/// pretending success.
async fn retry_ocr_binding(
    app_handle: &AppHandle,
    state: &AppState,
    binding: &Hotkey,
) -> Result<(), String> {
    if !state.ocr.is_runtime_active() {
        return Err("OCR не запущен; клавишу захвата невозможно активировать".to_string());
    }
    crate::commands::ocr::register_ocr_capture_while_running(app_handle, state, binding).await?;

    let shortcut = binding
        .to_shortcut()
        .map_err(|error| format!("Неизвестная клавиша «{}»: {error}", binding.key))?;
    let owner_holds_binding = state
        .ocr
        .registered_hotkey()
        .as_ref()
        .is_some_and(|held| same_combination(held, binding));
    let owner_registration_is_live = owner_holds_binding
        && app_handle.global_shortcut().is_registered(shortcut)
        && !crate::hotkeys::is_tracked_shortcut(shortcut);
    if owner_holds_binding && owner_registration_is_live {
        tracing::debug!(shortcut = ?shortcut, "Retry: the OCR capture binding is registered");
        Ok(())
    } else {
        Err("Не удалось подтвердить регистрацию клавиши OCR".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HotkeyModifier;
    use crate::soundpanel::intercept::{InterceptBinding, InterceptSettings};

    fn binding(modifiers: Vec<HotkeyModifier>, key: &str, enabled: bool) -> Hotkey {
        Hotkey {
            modifiers,
            key: key.to_string(),
            enabled,
        }
    }

    fn ctrl(key: &str, enabled: bool) -> Hotkey {
        binding(vec![HotkeyModifier::Ctrl], key, enabled)
    }

    // ── name classification ──

    /// The twelve settings names partition exactly into module (8), OCR (1)
    /// and local (3); the status command relies on the partition being total.
    #[test]
    fn binding_classes_partition_the_global_names() {
        let mut module = Vec::new();
        let mut ocr = Vec::new();
        let mut local = Vec::new();
        for &name in &HotkeySettings::GLOBAL_HOTKEY_NAMES {
            match binding_class(name) {
                BindingClass::Module => module.push(name),
                BindingClass::Ocr => ocr.push(name),
                BindingClass::Local => local.push(name),
            }
        }
        assert_eq!(module.len(), 8, "module names: {module:?}");
        assert_eq!(ocr, ["ocr_capture"]);
        assert_eq!(
            local,
            [
                "return_previous_window",
                "toggle_minimal_mode",
                "turn_taking_local"
            ]
        );
    }

    // ── module binding status ──

    #[test]
    fn module_status_reports_the_four_contract_states() {
        let enabled = ctrl("F2", true);
        assert_eq!(
            module_binding_status(&enabled, false, true, Some(ShortcutOwnership::Owned)),
            STATUS_ACTIVE
        );
        assert_eq!(
            module_binding_status(&enabled, false, true, Some(ShortcutOwnership::Absent)),
            STATUS_UNAVAILABLE,
            "an enabled binding without a live registration is unavailable"
        );
        assert_eq!(
            module_binding_status(&enabled, false, true, Some(ShortcutOwnership::Foreign)),
            STATUS_UNAVAILABLE,
            "another owner's registration of the combination is not ours"
        );
        assert_eq!(
            module_binding_status(&enabled, false, true, None),
            STATUS_UNAVAILABLE,
            "an unparseable legacy key can never register"
        );
        assert_eq!(
            module_binding_status(
                &ctrl("F2", false),
                false,
                true,
                Some(ShortcutOwnership::Owned)
            ),
            STATUS_DISABLED
        );
        assert_eq!(
            module_binding_status(
                &binding(vec![], "", true),
                false,
                true,
                Some(ShortcutOwnership::Owned)
            ),
            STATUS_UNASSIGNED,
            "an empty combination stays unassigned even with a live registration"
        );
    }

    /// Only sound_panel (and OCR) honor the general hotkeys switch; the other
    /// module handlers run regardless of it, so the switch must not flip
    /// their status.
    #[test]
    fn module_status_honors_the_general_switch_only_where_it_gates() {
        let enabled = ctrl("F2", true);
        assert_eq!(
            module_binding_status(&enabled, true, false, Some(ShortcutOwnership::Owned)),
            STATUS_DISABLED,
            "sound_panel is gated by the general switch"
        );
        assert_eq!(
            module_binding_status(&enabled, true, true, Some(ShortcutOwnership::Owned)),
            STATUS_ACTIVE
        );
        // A playback binding's handler ignores the general switch: registered
        // means active either way.
        assert_eq!(
            module_binding_status(&enabled, false, false, Some(ShortcutOwnership::Owned)),
            STATUS_ACTIVE
        );
    }

    // ── OCR binding status ──

    #[test]
    fn ocr_status_is_active_only_for_the_owner_live_registration() {
        let enabled = ctrl("P", true);
        assert_eq!(
            ocr_binding_status(&enabled, true, true, true, true),
            STATUS_ACTIVE
        );
        assert_eq!(
            ocr_binding_status(&enabled, true, true, true, false),
            STATUS_UNAVAILABLE,
            "the owner holds the binding but the OS registration is gone"
        );
        assert_eq!(
            ocr_binding_status(&enabled, true, true, false, true),
            STATUS_UNAVAILABLE,
            "a live registration without the owner holding it is not OCR's"
        );
        assert_eq!(
            ocr_binding_status(&enabled, true, true, false, false),
            STATUS_UNAVAILABLE
        );
    }

    /// A disabled feature, a disabled binding or the general switch all read
    /// as `disabled` — and never as `unavailable`, because retrying cannot
    /// help until the underlying switch is back on.
    #[test]
    fn ocr_status_reports_disabled_for_every_switch_that_blocks_it() {
        let enabled = ctrl("P", true);
        assert_eq!(
            ocr_binding_status(&enabled, false, true, true, true),
            STATUS_DISABLED,
            "the OCR feature is off"
        );
        assert_eq!(
            ocr_binding_status(&enabled, true, false, true, true),
            STATUS_DISABLED,
            "the general hotkeys switch is off"
        );
        assert_eq!(
            ocr_binding_status(&ctrl("P", false), true, true, false, false),
            STATUS_DISABLED,
            "the binding's own switch is off"
        );
        assert_eq!(
            ocr_binding_status(&binding(vec![], "", true), true, true, false, false),
            STATUS_UNASSIGNED
        );
    }

    // ── local binding status ──

    #[test]
    fn local_status_never_reports_unavailable() {
        assert_eq!(local_binding_status(&ctrl("F", true)), STATUS_ACTIVE);
        assert_eq!(local_binding_status(&ctrl("F", false)), STATUS_DISABLED);
        assert_eq!(
            local_binding_status(&binding(vec![], "", false)),
            STATUS_UNASSIGNED
        );
    }

    // ── retry preconditions ──

    #[test]
    fn retry_precondition_refuses_empty_and_disabled_bindings() {
        assert!(retry_binding_precondition_error("sound_panel", &ctrl("F2", true)).is_none());
        let empty = retry_binding_precondition_error("sound_panel", &binding(vec![], "", true))
            .expect("an empty combination cannot be retried");
        assert!(empty.contains("нет назначенного сочетания"), "{empty}");
        let disabled = retry_binding_precondition_error("sound_panel", &ctrl("F2", false))
            .expect("a disabled binding cannot be retried");
        assert!(disabled.contains("выключен"), "{disabled}");
    }

    // ── retry conflicts ──

    /// Retrying onto the binding's own stored combination is not a
    /// self-conflict; the same combination held by another enabled binding is
    /// named with the save-path owner label and error code.
    #[test]
    fn conflict_core_skips_the_own_slot_and_names_the_owner() {
        let mut settings = HotkeySettings::default();
        *settings.get_global_by_name_mut("sound_panel").unwrap() = ctrl("F2", true);
        let intercept = InterceptSettings::default();

        // Only the own slot holds Ctrl+F2: not a self-conflict.
        let own = retry_conflict_message(
            &settings,
            &intercept,
            None,
            "sound_panel",
            &ctrl("F2", true),
        );
        assert!(own.is_none(), "the own slot must be skipped: {own:?}");

        // A second enabled binding takes the same combination: retrying the
        // other slot names the owner.
        *settings.get_global_by_name_mut("main_window").unwrap() = ctrl("F2", true);
        let other = retry_conflict_message(
            &settings,
            &intercept,
            None,
            "main_window",
            &ctrl("F2", true),
        )
        .expect("another enabled binding with the same combination conflicts");
        assert!(other.starts_with("hotkey_conflict_global|"), "{other}");
        assert!(other.contains("звуковой панели"), "{other}");
    }

    /// A disabled duplicate does not occupy the combination (contract §4:
    /// a disabled binding reserves nothing).
    #[test]
    fn conflict_core_ignores_disabled_duplicates() {
        let mut settings = HotkeySettings::default();
        *settings.get_global_by_name_mut("main_window").unwrap() = ctrl("F2", false);
        assert!(retry_conflict_message(
            &settings,
            &InterceptSettings::default(),
            None,
            "sound_panel",
            &ctrl("F2", true)
        )
        .is_none());
    }

    /// An enabled editor action with the same combination blocks the retry and
    /// names the action and the section (contract §4: «называть действие и
    /// раздел»).
    #[test]
    fn conflict_core_names_the_editor_action_and_section() {
        let settings = HotkeySettings::default(); // edit_word ships as Ctrl+E, enabled
        let message = retry_conflict_message(
            &settings,
            &InterceptSettings::default(),
            None,
            "turn_taking",
            &ctrl("E", true),
        )
        .expect("the editor duplicate must conflict");
        assert!(message.starts_with("hotkey_conflict_editor|"), "{message}");
        assert!(message.contains("действия редактора"), "{message}");
        assert!(
            message.contains(EditorHotkeySettings::action_label("edit_word")),
            "the action must be named: {message}"
        );
    }

    /// A saved «Перехват» binding on the same physical key blocks the retry
    /// regardless of the candidate's modifiers or switches (ROADMAP-140).
    #[test]
    fn conflict_core_blocks_on_the_saved_intercept_key() {
        let intercept = InterceptSettings {
            enabled: true,
            bindings: vec![InterceptBinding {
                key: "NUMPAD1".to_string(),
                action: "play_binding".to_string(),
            }],
            allow_any_key: false,
        };
        // Same key, different modifiers, and even a disabled candidate: the
        // intercept side is checked before the enabled guard.
        let candidate = binding(vec![HotkeyModifier::Ctrl], "NUMPAD1", false);
        let message = retry_conflict_message(
            &HotkeySettings::default(),
            &intercept,
            None,
            "no_focus_capture",
            &candidate,
        )
        .expect("the saved intercept key must conflict");
        assert!(
            message.starts_with("hotkey_conflict_intercept|"),
            "{message}"
        );
        assert!(message.contains("Перехват клавиш"), "{message}");
    }

    /// The virtual PTT output key of an enabled Lab section occupies its
    /// combination against a retry; a disabled section or a different key
    /// does not (the view passes only an *active* PTT output).
    #[test]
    fn conflict_core_blocks_on_the_active_ptt_output_only() {
        let ptt = ctrl("O", true);
        let settings = HotkeySettings::default();
        let intercept = InterceptSettings::default();

        let message = retry_conflict_message(
            &settings,
            &intercept,
            Some(&ptt),
            "turn_taking",
            &ctrl("O", true),
        )
        .expect("the active PTT output key must conflict");
        assert!(message.starts_with("hotkey_conflict_ptt|"), "{message}");
        assert!(message.contains("PTT"), "{message}");
        assert!(message.contains("Lab"), "{message}");

        // The same command without an active PTT output (the section is off
        // or the key unassigned) does not conflict.
        assert!(retry_conflict_message(
            &settings,
            &intercept,
            None,
            "turn_taking",
            &ctrl("O", true)
        )
        .is_none());
        assert!(retry_conflict_message(
            &settings,
            &intercept,
            Some(&ctrl("I", true)),
            "turn_taking",
            &ctrl("O", true)
        )
        .is_none());
    }

    /// The owner-truth match is the contract equality
    /// ([`same_combination`]): the `enabled` flag is ignored, modifier order
    /// and side do not matter, key case is not an identifier.
    #[test]
    fn owner_truth_match_uses_contract_combination_equality() {
        let profile = ctrl("P", true);
        let held_same = ctrl("P", false);
        assert!(
            same_combination(&profile, &held_same),
            "the enabled flag says nothing about the live registration"
        );
        assert!(same_combination(
            &binding(vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift], "P", true),
            &binding(vec![HotkeyModifier::Shift, HotkeyModifier::Ctrl], "P", true),
        ));
        assert!(!same_combination(&ctrl("P", true), &ctrl("O", true)));
        // Key case is not an identifier.
        assert!(same_combination(&ctrl("F2", true), &ctrl("f2", true)));
    }

    /// Обе дубли-команды не читают одну регистрацию как «Активно»
    /// (ROADMAP-154): владелец — та, чья запись трекинга держит сочетание,
    /// сосед видит Foreign («Недоступно», retry отказывает), а потерянная
    /// запись трекинга не оставляет права на чужую живую регистрацию.
    #[test]
    fn duplicate_commands_are_distinguished_by_the_tracked_owner() {
        let shortcut = Shortcut::new(None, tauri_plugin_global_shortcut::Code::F20);
        crate::hotkeys::track_shortcut_for(shortcut, "sound_panel");
        assert_eq!(
            binding_ownership(true, "sound_panel", shortcut),
            ShortcutOwnership::Owned,
            "the tracked owner reads its registration as active"
        );
        assert_eq!(
            binding_ownership(true, "main_window", shortcut),
            ShortcutOwnership::Foreign,
            "the sibling command's duplicate must not read as owned"
        );
        assert_eq!(
            binding_ownership(false, "sound_panel", shortcut),
            ShortcutOwnership::Absent,
            "a stale tracking entry without a live registration is not ownership"
        );

        crate::hotkeys::untrack_shortcut(shortcut);
        assert_eq!(
            binding_ownership(true, "sound_panel", shortcut),
            ShortcutOwnership::Foreign,
            "a lost tracking entry leaves only the plugin's word — not ownership"
        );
    }
}

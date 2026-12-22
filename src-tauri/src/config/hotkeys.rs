//! Customizable hotkey configuration
//!
//! This module defines types for storing and managing customizable hotkeys.

use serde::{Deserialize, Serialize};
use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

/// Hotkey modifier keys
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum HotkeyModifier {
    Ctrl,
    Shift,
    Alt,
    Super, // Win key
}

/// Backward-compatible default for [`Hotkey::enabled`]: old `settings.json`
/// files without the field keep every hotkey active.
fn default_true() -> bool {
    true
}

/// A single hotkey configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Hotkey {
    pub modifiers: Vec<HotkeyModifier>,
    pub key: String,
    /// Per-hotkey switch. `false` keeps the assigned combination stored but
    /// prevents it from being registered or matched.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Editor-scoped hotkeys (never registered as global Windows shortcuts)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct EditorHotkeySettings {
    pub edit_word: Hotkey,
    pub submit_continue: Hotkey,
    pub submit_keep_text: Hotkey,
    pub submit_keep_focus: Hotkey,
    pub next_spelling_error: Hotkey,
    pub previous_spelling_error: Hotkey,
    pub next_tab: Hotkey,
    pub previous_tab: Hotkey,
    pub cycle_route: Hotkey,
    pub toggle_typing: Hotkey,
    pub cycle_quick_mode: Hotkey,
    pub toggle_history: Hotkey,
    pub accent_homographs: Hotkey,
    pub approve_next_incoming: Hotkey,
    pub edit_next_incoming: Hotkey,
    pub toggle_virtual_mic: Hotkey,
    pub toggle_vban: Hotkey,
    pub toggle_virtual_ptt: Hotkey,
}

impl Default for EditorHotkeySettings {
    fn default() -> Self {
        Self {
            edit_word: Hotkey::default_edit_word(),
            submit_continue: Hotkey::default_submit_continue(),
            submit_keep_text: Hotkey::default_submit_keep_text(),
            submit_keep_focus: Hotkey::default_submit_keep_focus(),
            next_spelling_error: Hotkey::default_next_spelling_error(),
            previous_spelling_error: Hotkey::default_previous_spelling_error(),
            next_tab: Hotkey::default_next_tab(),
            previous_tab: Hotkey::default_previous_tab(),
            cycle_route: Hotkey::default_cycle_route(),
            toggle_typing: Hotkey::default_toggle_typing(),
            cycle_quick_mode: Hotkey::default_cycle_quick_mode(),
            toggle_history: Hotkey::default_toggle_history(),
            accent_homographs: Hotkey::default_accent_homographs(),
            approve_next_incoming: Hotkey::default_approve_next_incoming(),
            edit_next_incoming: Hotkey::default_edit_next_incoming(),
            toggle_virtual_mic: Hotkey::default_toggle_virtual_mic(),
            toggle_vban: Hotkey::default_toggle_vban(),
            toggle_virtual_ptt: Hotkey::default_toggle_virtual_ptt(),
        }
    }
}

/// Closed list of valid editor action IDs
pub const EDITOR_ACTION_IDS: &[&str] = &[
    "edit_word",
    "submit_continue",
    "submit_keep_text",
    "submit_keep_focus",
    "next_spelling_error",
    "previous_spelling_error",
    "next_tab",
    "previous_tab",
    "cycle_route",
    "toggle_typing",
    "cycle_quick_mode",
    "toggle_history",
    "accent_homographs",
    "approve_next_incoming",
    "edit_next_incoming",
    "toggle_virtual_mic",
    "toggle_vban",
    "toggle_virtual_ptt",
];

impl EditorHotkeySettings {
    pub fn is_valid_action_id(id: &str) -> bool {
        EDITOR_ACTION_IDS.contains(&id)
    }

    /// Human-readable Russian action label used in conflict messages.
    pub fn action_label(action_id: &str) -> &'static str {
        match action_id {
            "edit_word" => "редактирования слова",
            "submit_continue" => "отправки/продолжения",
            "submit_keep_text" => "отправки с сохранением текста",
            "submit_keep_focus" => "отправки с сохранением текста и без смены фокуса",
            "next_spelling_error" => "следующей ошибки",
            "previous_spelling_error" => "предыдущей ошибки",
            "next_tab" => "следующей вкладки",
            "previous_tab" => "предыдущей вкладки",
            "cycle_route" => "переключения маршрута отправки",
            "toggle_typing" => "переключения передачи состояния набора",
            "cycle_quick_mode" => "переключения режима быстрого редактора",
            "toggle_history" => "показа/скрытия истории",
            "accent_homographs" => "расстановки ударений",
            "approve_next_incoming" => "подтверждения отправки входящего",
            "edit_next_incoming" => "редактирования входящего",
            "toggle_virtual_mic" => "переключения виртуального микрофона",
            "toggle_vban" => "переключения VBAN-выхода",
            "toggle_virtual_ptt" => "переключения виртуального PTT",
            _ => "действия редактора",
        }
    }

    pub fn get_by_id(&self, id: &str) -> Option<&Hotkey> {
        match id {
            "edit_word" => Some(&self.edit_word),
            "submit_continue" => Some(&self.submit_continue),
            "submit_keep_text" => Some(&self.submit_keep_text),
            "submit_keep_focus" => Some(&self.submit_keep_focus),
            "next_spelling_error" => Some(&self.next_spelling_error),
            "previous_spelling_error" => Some(&self.previous_spelling_error),
            "next_tab" => Some(&self.next_tab),
            "previous_tab" => Some(&self.previous_tab),
            "cycle_route" => Some(&self.cycle_route),
            "toggle_typing" => Some(&self.toggle_typing),
            "cycle_quick_mode" => Some(&self.cycle_quick_mode),
            "toggle_history" => Some(&self.toggle_history),
            "accent_homographs" => Some(&self.accent_homographs),
            "approve_next_incoming" => Some(&self.approve_next_incoming),
            "edit_next_incoming" => Some(&self.edit_next_incoming),
            "toggle_virtual_mic" => Some(&self.toggle_virtual_mic),
            "toggle_vban" => Some(&self.toggle_vban),
            "toggle_virtual_ptt" => Some(&self.toggle_virtual_ptt),
            _ => None,
        }
    }

    pub fn get_mut_by_id(&mut self, id: &str) -> Option<&mut Hotkey> {
        match id {
            "edit_word" => Some(&mut self.edit_word),
            "submit_continue" => Some(&mut self.submit_continue),
            "submit_keep_text" => Some(&mut self.submit_keep_text),
            "submit_keep_focus" => Some(&mut self.submit_keep_focus),
            "next_spelling_error" => Some(&mut self.next_spelling_error),
            "previous_spelling_error" => Some(&mut self.previous_spelling_error),
            "next_tab" => Some(&mut self.next_tab),
            "previous_tab" => Some(&mut self.previous_tab),
            "cycle_route" => Some(&mut self.cycle_route),
            "toggle_typing" => Some(&mut self.toggle_typing),
            "cycle_quick_mode" => Some(&mut self.cycle_quick_mode),
            "toggle_history" => Some(&mut self.toggle_history),
            "accent_homographs" => Some(&mut self.accent_homographs),
            "approve_next_incoming" => Some(&mut self.approve_next_incoming),
            "edit_next_incoming" => Some(&mut self.edit_next_incoming),
            "toggle_virtual_mic" => Some(&mut self.toggle_virtual_mic),
            "toggle_vban" => Some(&mut self.toggle_vban),
            "toggle_virtual_ptt" => Some(&mut self.toggle_virtual_ptt),
            _ => None,
        }
    }

    /// Iterate over every editor action with its closed-list id.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &Hotkey)> {
        EDITOR_ACTION_IDS
            .iter()
            .filter_map(|&id| self.get_by_id(id).map(|binding| (id, binding)))
    }

    /// Find a duplicate binding among **enabled** editor actions, returning the
    /// conflicting action name.
    ///
    /// A disabled candidate never conflicts, and a disabled existing binding is
    /// not considered occupied: its combination is kept only for the moment the
    /// user turns it back on, when the enable transition re-checks conflicts.
    pub fn find_duplicate(&self, skip_id: &str, binding: &Hotkey) -> Option<&'static str> {
        if !binding.enabled || binding.key.is_empty() {
            return None;
        }
        for &action_id in EDITOR_ACTION_IDS {
            if action_id == skip_id {
                continue;
            }
            if let Some(existing) = self.get_by_id(action_id) {
                if existing.enabled && existing == binding {
                    return Some(action_id);
                }
            }
        }
        None
    }
}

/// All configurable hotkeys
///
/// `#[serde(default)]` на каждом поле позволяет читать старые `settings.json`,
/// в которых отсутствуют новые playback-поля: недостающие поля заполняются
/// из `Default`. Без этого добавление нового поля ломает загрузку на старых
/// конфигах (strict serde падает с "missing field").
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HotkeySettings {
    pub main_window: Hotkey,
    pub sound_panel: Hotkey,
    pub playback_pause: Hotkey,
    pub playback_stop: Hotkey,
    pub playback_repeat: Hotkey,
    pub playback_control_window: Hotkey,
    pub return_previous_window: Hotkey,
    pub toggle_minimal_mode: Hotkey,
    pub ocr_capture: Hotkey,
    pub no_focus_capture: Hotkey,
    pub turn_taking: Hotkey,
    pub turn_taking_local: Hotkey,
    #[serde(default)]
    pub editor: EditorHotkeySettings,
}

impl Default for HotkeySettings {
    fn default() -> Self {
        Self {
            main_window: Hotkey::default_main_window(),
            sound_panel: Hotkey::default_sound_panel(),
            playback_pause: Hotkey::default_playback_pause(),
            playback_stop: Hotkey::default_playback_stop(),
            playback_repeat: Hotkey::default_playback_repeat(),
            playback_control_window: Hotkey::default_playback_control_window(),
            return_previous_window: Hotkey::default_return_previous_window(),
            toggle_minimal_mode: Hotkey::default_toggle_minimal_mode(),
            ocr_capture: Hotkey::default_ocr_capture(),
            no_focus_capture: Hotkey::default_no_focus_capture(),
            turn_taking: Hotkey::default_turn_taking(),
            turn_taking_local: Hotkey::default_turn_taking_local(),
            editor: EditorHotkeySettings::default(),
        }
    }
}

impl HotkeySettings {
    /// Names accepted by `set_hotkey` / `reset_hotkey_to_default` and by the
    /// per-hotkey enable command.
    pub const GLOBAL_HOTKEY_NAMES: [&'static str; 12] = [
        "main_window",
        "sound_panel",
        "playback_pause",
        "playback_stop",
        "playback_repeat",
        "playback_control_window",
        "return_previous_window",
        "toggle_minimal_mode",
        "ocr_capture",
        "no_focus_capture",
        "turn_taking",
        "turn_taking_local",
    ];

    /// Resolve a global/main-window-local hotkey by its settings name.
    pub fn get_global_by_name(&self, name: &str) -> Option<&Hotkey> {
        match name {
            "main_window" => Some(&self.main_window),
            "sound_panel" => Some(&self.sound_panel),
            "playback_pause" => Some(&self.playback_pause),
            "playback_stop" => Some(&self.playback_stop),
            "playback_repeat" => Some(&self.playback_repeat),
            "playback_control_window" => Some(&self.playback_control_window),
            "return_previous_window" => Some(&self.return_previous_window),
            "toggle_minimal_mode" => Some(&self.toggle_minimal_mode),
            "ocr_capture" => Some(&self.ocr_capture),
            "no_focus_capture" => Some(&self.no_focus_capture),
            "turn_taking" => Some(&self.turn_taking),
            "turn_taking_local" => Some(&self.turn_taking_local),
            _ => None,
        }
    }

    /// Mutable counterpart of [`Self::get_global_by_name`].
    pub fn get_global_by_name_mut(&mut self, name: &str) -> Option<&mut Hotkey> {
        match name {
            "main_window" => Some(&mut self.main_window),
            "sound_panel" => Some(&mut self.sound_panel),
            "playback_pause" => Some(&mut self.playback_pause),
            "playback_stop" => Some(&mut self.playback_stop),
            "playback_repeat" => Some(&mut self.playback_repeat),
            "playback_control_window" => Some(&mut self.playback_control_window),
            "return_previous_window" => Some(&mut self.return_previous_window),
            "toggle_minimal_mode" => Some(&mut self.toggle_minimal_mode),
            "ocr_capture" => Some(&mut self.ocr_capture),
            "no_focus_capture" => Some(&mut self.no_focus_capture),
            "turn_taking" => Some(&mut self.turn_taking),
            "turn_taking_local" => Some(&mut self.turn_taking_local),
            _ => None,
        }
    }

    /// Find another **enabled** global/main-window-local hotkey that already
    /// uses `candidate`'s combination.
    ///
    /// Disabled hotkeys are skipped on both sides: a disabled candidate is not
    /// occupied and a disabled stored binding is not occupied either.
    pub fn find_global_conflict(
        &self,
        skip_name: &str,
        candidate: &Hotkey,
    ) -> Option<&'static str> {
        if !candidate.enabled || candidate.key.is_empty() {
            return None;
        }
        for &name in &Self::GLOBAL_HOTKEY_NAMES {
            if name == skip_name {
                continue;
            }
            if let Some(binding) = self.get_global_by_name(name) {
                if binding.enabled && binding == candidate {
                    return Some(name);
                }
            }
        }
        None
    }

    /// First enabled editor action that already uses `candidate`'s combination.
    pub fn find_editor_conflict(&self, candidate: &Hotkey) -> Option<&'static str> {
        if !candidate.enabled || candidate.key.is_empty() {
            return None;
        }
        self.editor
            .iter()
            .find(|(_, binding)| binding.enabled && *binding == candidate)
            .map(|(id, _)| id)
    }
}

impl Hotkey {
    /// Create a hotkey with Ctrl+Shift+F3 (main window default)
    pub fn default_main_window() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F3".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+Shift+F2 (sound panel default)
    pub fn default_sound_panel() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F2".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+Shift+F4 (playback pause/resume default)
    pub fn default_playback_pause() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F4".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+Shift+F5 (playback stop default)
    pub fn default_playback_stop() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F5".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+Shift+F6 (playback repeat default)
    pub fn default_playback_repeat() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F6".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+F (return to previous window default)
    pub fn default_return_previous_window() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "F".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+Shift+F7 (playback control window default)
    pub fn default_playback_control_window() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F7".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+M (minimal/normal mode toggle default)
    pub fn default_toggle_minimal_mode() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "M".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+Shift+P (one-shot screen OCR capture default)
    pub fn default_ocr_capture() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "P".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+Shift+F8 (no-focus editor capture default)
    pub fn default_no_focus_capture() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F8".to_string(),
            enabled: true,
        }
    }

    /// Create the unassigned turn-taking binding (TASK-131).
    ///
    /// Ships without a combination and switched off: the Lab experiment is
    /// disabled until the user picks a clip and assigns keys deliberately.
    pub fn default_turn_taking() -> Self {
        Self {
            modifiers: Vec::new(),
            key: String::new(),
            enabled: false,
        }
    }

    /// Create the unassigned main-window-local turn-taking binding (ROADMAP-149, stage 2).
    pub fn default_turn_taking_local() -> Self {
        Self {
            modifiers: Vec::new(),
            key: String::new(),
            enabled: false,
        }
    }

    /// Create a hotkey with Ctrl+E (edit word default)
    pub fn default_edit_word() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "E".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+Enter (submit/continue default)
    pub fn default_submit_continue() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "Enter".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Alt+Enter (submit and keep text default)
    pub fn default_submit_keep_text() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Alt],
            key: "Enter".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+Alt+Enter (submit, keep text and focus default)
    pub fn default_submit_keep_focus() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Alt],
            key: "Enter".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with F7 (next spelling error default)
    pub fn default_next_spelling_error() -> Self {
        Self {
            modifiers: vec![],
            key: "F7".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Shift+F7 (previous spelling error default)
    pub fn default_previous_spelling_error() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Shift],
            key: "F7".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+Tab (next tab default)
    pub fn default_next_tab() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "Tab".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+Shift+Tab (previous tab default)
    pub fn default_previous_tab() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "Tab".to_string(),
            enabled: true,
        }
    }

    /// Create the default Ctrl+R route-cycle binding.
    ///
    /// The combination stays assigned for discovery and reset, but the action
    /// ships switched off: changing the send route is easy to trigger by
    /// accident, so it must be enabled deliberately.
    pub fn default_cycle_route() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "R".to_string(),
            enabled: false,
        }
    }

    /// Create the default Ctrl+T typing-status binding.
    ///
    /// The combination stays assigned for discovery and reset, but the action
    /// ships switched off: sharing typing state is opt-in.
    pub fn default_toggle_typing() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "T".to_string(),
            enabled: false,
        }
    }

    /// Create the default Ctrl+W quick-editor-mode binding.
    ///
    /// The combination stays assigned for discovery and reset, but the action
    /// ships switched off: changing the window/focus behaviour is opt-in.
    pub fn default_cycle_quick_mode() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "W".to_string(),
            enabled: false,
        }
    }

    /// Create a hotkey with Ctrl+H (toggle history default)
    pub fn default_toggle_history() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "H".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+U (accent homographs default)
    pub fn default_accent_homographs() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "U".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+K (approve next incoming default)
    pub fn default_approve_next_incoming() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "K".to_string(),
            enabled: true,
        }
    }

    /// Create a hotkey with Ctrl+I (edit next incoming default)
    pub fn default_edit_next_incoming() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "I".to_string(),
            enabled: true,
        }
    }

    /// Create the unassigned virtual-mic output toggle (ROADMAP-142).
    ///
    /// Ships without a combination and switched off: the toggles live in the
    /// editor action bar, a shortcut is opt-in.
    pub fn default_toggle_virtual_mic() -> Self {
        Self {
            modifiers: Vec::new(),
            key: String::new(),
            enabled: false,
        }
    }

    /// Create the unassigned VBAN output toggle (ROADMAP-142).
    pub fn default_toggle_vban() -> Self {
        Self {
            modifiers: Vec::new(),
            key: String::new(),
            enabled: false,
        }
    }

    /// Create the unassigned virtual-PTT toggle (ROADMAP-153).
    ///
    /// Ships without a combination and switched off: the PTT feature itself
    /// lives in `lab.virtual_ptt` and is off by default, so the shortcut is a
    /// deliberate opt-in on both levels.
    pub fn default_toggle_virtual_ptt() -> Self {
        Self {
            modifiers: Vec::new(),
            key: String::new(),
            enabled: false,
        }
    }

    /// Returns true if the key is empty (disabled binding)
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.key.is_empty()
    }

    /// Check if this enabled binding conflicts with any enabled global hotkey.
    ///
    /// Disabled bindings on either side are ignored: their stored combination
    /// is not reserved while the switch is off.
    pub fn conflicts_with_global(&self, global: &HotkeySettings) -> bool {
        if !self.enabled || self.key.is_empty() {
            return false;
        }
        global.find_global_conflict("", self).is_some()
    }

    /// Convert to tauri_plugin_global_shortcut::Shortcut
    pub fn to_shortcut(&self) -> Result<Shortcut, String> {
        let mut modifiers = Modifiers::empty();
        for m in &self.modifiers {
            modifiers |= match m {
                HotkeyModifier::Ctrl => Modifiers::CONTROL,
                HotkeyModifier::Shift => Modifiers::SHIFT,
                HotkeyModifier::Alt => Modifiers::ALT,
                HotkeyModifier::Super => Modifiers::SUPER,
            };
        }
        let code = parse_key_code(&self.key)?;
        Ok(Shortcut::new(
            if modifiers.is_empty() {
                None
            } else {
                Some(modifiers)
            },
            code,
        ))
    }

    /// Format hotkey for display (e.g., "Ctrl+Shift+F3")
    pub fn format_display(&self) -> String {
        let mods: Vec<&str> = self
            .modifiers
            .iter()
            .map(|m| match m {
                HotkeyModifier::Ctrl => "Ctrl",
                HotkeyModifier::Shift => "Shift",
                HotkeyModifier::Alt => "Alt",
                HotkeyModifier::Super => "Win",
            })
            .collect();
        if mods.is_empty() {
            self.key.clone()
        } else {
            format!("{}+{}", mods.join("+"), self.key)
        }
    }
}

/// Parse a key string into a tauri_plugin_global_shortcut::Code
fn parse_key_code(key: &str) -> Result<Code, String> {
    match key.to_uppercase().as_str() {
        // F1-F12
        "F1" => Ok(Code::F1),
        "F2" => Ok(Code::F2),
        "F3" => Ok(Code::F3),
        "F4" => Ok(Code::F4),
        "F5" => Ok(Code::F5),
        "F6" => Ok(Code::F6),
        "F7" => Ok(Code::F7),
        "F8" => Ok(Code::F8),
        "F9" => Ok(Code::F9),
        "F10" => Ok(Code::F10),
        "F11" => Ok(Code::F11),
        "F12" => Ok(Code::F12),
        // A-Z
        "A" => Ok(Code::KeyA),
        "B" => Ok(Code::KeyB),
        "C" => Ok(Code::KeyC),
        "D" => Ok(Code::KeyD),
        "E" => Ok(Code::KeyE),
        "F" => Ok(Code::KeyF),
        "G" => Ok(Code::KeyG),
        "H" => Ok(Code::KeyH),
        "I" => Ok(Code::KeyI),
        "J" => Ok(Code::KeyJ),
        "K" => Ok(Code::KeyK),
        "L" => Ok(Code::KeyL),
        "M" => Ok(Code::KeyM),
        "N" => Ok(Code::KeyN),
        "O" => Ok(Code::KeyO),
        "P" => Ok(Code::KeyP),
        "Q" => Ok(Code::KeyQ),
        "R" => Ok(Code::KeyR),
        "S" => Ok(Code::KeyS),
        "T" => Ok(Code::KeyT),
        "U" => Ok(Code::KeyU),
        "V" => Ok(Code::KeyV),
        "W" => Ok(Code::KeyW),
        "X" => Ok(Code::KeyX),
        "Y" => Ok(Code::KeyY),
        "Z" => Ok(Code::KeyZ),
        // 0-9
        "0" => Ok(Code::Digit0),
        "1" => Ok(Code::Digit1),
        "2" => Ok(Code::Digit2),
        "3" => Ok(Code::Digit3),
        "4" => Ok(Code::Digit4),
        "5" => Ok(Code::Digit5),
        "6" => Ok(Code::Digit6),
        "7" => Ok(Code::Digit7),
        "8" => Ok(Code::Digit8),
        "9" => Ok(Code::Digit9),
        // Windows NumPad, canonical names shared with the intercept bindings
        // (see `soundpanel::intercept` and `interceptKeys.ts`). Distinct from
        // the top digit row above: `NUMPAD1` and `1` map to different physical
        // keys (`Code::Numpad1` vs `Code::Digit1`). NumPad Enter is
        // intentionally absent — ROADMAP-140 leaves it out of scope.
        "NUMPAD0" => Ok(Code::Numpad0),
        "NUMPAD1" => Ok(Code::Numpad1),
        "NUMPAD2" => Ok(Code::Numpad2),
        "NUMPAD3" => Ok(Code::Numpad3),
        "NUMPAD4" => Ok(Code::Numpad4),
        "NUMPAD5" => Ok(Code::Numpad5),
        "NUMPAD6" => Ok(Code::Numpad6),
        "NUMPAD7" => Ok(Code::Numpad7),
        "NUMPAD8" => Ok(Code::Numpad8),
        "NUMPAD9" => Ok(Code::Numpad9),
        "NUMPAD_ADD" => Ok(Code::NumpadAdd),
        "NUMPAD_SUBTRACT" => Ok(Code::NumpadSubtract),
        "NUMPAD_MULTIPLY" => Ok(Code::NumpadMultiply),
        "NUMPAD_DIVIDE" => Ok(Code::NumpadDivide),
        "NUMPAD_DECIMAL" => Ok(Code::NumpadDecimal),
        // Space
        "SPACE" => Ok(Code::Space),
        // Enter / Tab
        "ENTER" => Ok(Code::Enter),
        "TAB" => Ok(Code::Tab),
        _ => Err(format!("Invalid key: {}", key)),
    }
}

/// Whether `key` is empty or resolves to a supported hotkey code.
/// Unknown legacy keys stay preserved on disk and in the UI, but remain inactive.
#[cfg(test)]
pub fn is_known_key_name(key: &str) -> bool {
    key.is_empty() || parse_key_code(key).is_ok()
}

/// Whether an action id belongs to the main-window-local hotkey scope
/// (ROADMAP-152: printable keys, Space, Tab, and Enter require Ctrl/Alt/Win).
pub fn is_main_window_local_action(name: &str) -> bool {
    matches!(
        name,
        "toggle_minimal_mode"
            | "return_previous_window"
            | "turn_taking_local"
            | "toggle_virtual_mic"
            | "toggle_vban"
            | "toggle_virtual_ptt"
    )
}

/// Legacy main-window-local validator (ROADMAP-152), kept as a test oracle.
///
/// Production save/enable paths validate through `validate_new_assignment` /
/// `find_contract_conflicts` (ROADMAP-154), so this copy is compiled only for
/// tests: the parity checks below use it as the legacy oracle that the
/// contract verdicts must agree with. The single documented divergence
/// (disabled candidates) is pinned by
/// `legacy_oracle_skips_disabled_but_contract_does_not`.
///
/// Rules for enabled candidates: F1–F12 and NumPad keys are allowed without
/// modifiers; printable keys, Space, Tab, and Enter require at least Ctrl,
/// Alt, or Win (Shift alone is not enough so text typing in the editor is
/// never broken).
#[cfg(test)]
pub fn validate_main_window_local_hotkey(hotkey: &Hotkey) -> Result<(), String> {
    if !hotkey.enabled || hotkey.key.is_empty() {
        return Ok(());
    }
    let code = parse_key_code(&hotkey.key)?;
    let bare_allowed = matches!(
        code,
        Code::F1
            | Code::F2
            | Code::F3
            | Code::F4
            | Code::F5
            | Code::F6
            | Code::F7
            | Code::F8
            | Code::F9
            | Code::F10
            | Code::F11
            | Code::F12
            | Code::Numpad0
            | Code::Numpad1
            | Code::Numpad2
            | Code::Numpad3
            | Code::Numpad4
            | Code::Numpad5
            | Code::Numpad6
            | Code::Numpad7
            | Code::Numpad8
            | Code::Numpad9
            | Code::NumpadAdd
            | Code::NumpadSubtract
            | Code::NumpadMultiply
            | Code::NumpadDivide
            | Code::NumpadDecimal
    );
    if bare_allowed {
        return Ok(());
    }
    let has_non_shift_modifier = hotkey.modifiers.iter().any(|m| {
        matches!(
            m,
            HotkeyModifier::Ctrl | HotkeyModifier::Alt | HotkeyModifier::Super
        )
    });
    if !has_non_shift_modifier {
        return Err(
            "Локальная команда главного окна с печатной клавишей, Space, Tab или Enter требует Ctrl, Alt или Win"
                .to_string(),
        );
    }
    Ok(())
}

// ═══════════════ ROADMAP-154: контрактные проверки новых назначений ═══════════════
//
// Чистые проверки контракта (docs/development/hotkeys-contract.md): таблица
// раздела 2 для новых назначений и конфликты раздела 4. Чтение старых
// профилей (serde-дефолты выше) эти функции не вызывает. Прежние
// `find_global_conflict` / `find_duplicate` / `conflicts_with_global`
// оставлены без изменений для нынешних вызывающих; контрактные проверки
// подключены в `commands::window`, `commands::ocr` и `commands::hotkey_status`.

/// Область нового назначения (разделы 1–2 контракта).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignmentScope {
    /// Глобальная команда с регистрацией в Windows (`RegisterHotKey`),
    /// включая отдельно управляемый `ocr_capture`.
    Global,
    /// Локальная команда главного окна: активное главное окно, без
    /// регистрации в OS. Ограничение F1–F12 на неё не переносится.
    MainWindowLocal,
    /// Команда редактора: собственные правила, одиночная F7 остаётся валидной.
    Editor,
}

/// Неблокирующее предупреждение для допустимого нового назначения (раздел 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignmentWarning {
    /// F12 зарезервирована Windows для отладки: доступность сочетания
    /// может зависеть от конфигурации системы.
    F12Reserved,
    /// Одиночная глобальная клавиша: её обычное действие в других программах
    /// может стать недоступным.
    BareGlobalKey,
}

impl AssignmentWarning {
    /// Готовый русский текст предупреждения — дословно из контракта.
    pub fn message(self) -> &'static str {
        match self {
            AssignmentWarning::F12Reserved => {
                "F12 зарезервирована Windows для отладки. Доступность сочетания может зависеть от конфигурации системы"
            }
            AssignmentWarning::BareGlobalKey => {
                "Одиночная глобальная клавиша: её обычное действие в других программах может стать недоступным"
            }
        }
    }
}

/// Блокирующий отказ нового назначения (таблица раздела 2 контракта).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignmentRejection {
    /// Имя клавиши вне поддерживаемого набора `parse_key_code` (включая
    /// NumPad Enter и Num Lock вне глобальной области) — регистрация невозможна.
    UnknownKey,
    /// Num Lock запрещена для новых глобальных назначений — с любыми
    /// модификаторами и без них.
    NumLockForbidden,
    /// Новая одиночная глобальная F12 отклоняется до вызова Windows.
    BareF12Global,
    /// Буквы, верхние цифры, Space, Tab и Enter требуют Ctrl, Alt или Win —
    /// одного Shift, как и пустого набора, недостаточно.
    TypingKeyNeedsModifier,
    /// Новая одиночная глобальная F1–F11 требует хотя бы один из
    /// Ctrl, Alt, Shift, Win.
    BareFunctionKey,
}

impl AssignmentRejection {
    /// Готовый русский текст отказа; `key` — исходное имя клавиши кандидата.
    pub fn message(self, key: &str) -> String {
        match self {
            AssignmentRejection::UnknownKey => format!("Invalid key: {}", key),
            AssignmentRejection::NumLockForbidden => {
                "Num Lock запрещена для новых глобальных назначений — выберите другую клавишу"
                    .to_string()
            }
            AssignmentRejection::BareF12Global => {
                "Для F12 добавьте модификатор или выберите другую клавишу".to_string()
            }
            AssignmentRejection::TypingKeyNeedsModifier => {
                "Для печатной клавиши, Space, Tab и Enter нужен Ctrl, Alt или Win (одного Shift недостаточно)"
                    .to_string()
            }
            AssignmentRejection::BareFunctionKey => {
                "Для новой глобальной F-клавиши нужен хотя бы один модификатор: Ctrl, Alt, Shift или Win"
                    .to_string()
            }
        }
    }
}

/// «Наборные» клавиши контракта: буквы, верхние цифры, Space, Tab, Enter.
fn is_typing_code(code: Code) -> bool {
    matches!(
        code,
        Code::KeyA
            | Code::KeyB
            | Code::KeyC
            | Code::KeyD
            | Code::KeyE
            | Code::KeyF
            | Code::KeyG
            | Code::KeyH
            | Code::KeyI
            | Code::KeyJ
            | Code::KeyK
            | Code::KeyL
            | Code::KeyM
            | Code::KeyN
            | Code::KeyO
            | Code::KeyP
            | Code::KeyQ
            | Code::KeyR
            | Code::KeyS
            | Code::KeyT
            | Code::KeyU
            | Code::KeyV
            | Code::KeyW
            | Code::KeyX
            | Code::KeyY
            | Code::KeyZ
            | Code::Digit0
            | Code::Digit1
            | Code::Digit2
            | Code::Digit3
            | Code::Digit4
            | Code::Digit5
            | Code::Digit6
            | Code::Digit7
            | Code::Digit8
            | Code::Digit9
            | Code::Space
            | Code::Tab
            | Code::Enter
    )
}

/// F1–F12.
fn is_function_code(code: Code) -> bool {
    matches!(
        code,
        Code::F1
            | Code::F2
            | Code::F3
            | Code::F4
            | Code::F5
            | Code::F6
            | Code::F7
            | Code::F8
            | Code::F9
            | Code::F10
            | Code::F11
            | Code::F12
    )
}

/// Цифры, десятичная клавиша и арифметика NumPad — единственная группа,
/// допустимая в глобальной области без модификаторов (проверяется тестом
/// на полноту классификации).
#[cfg(test)]
fn is_numpad_code(code: Code) -> bool {
    matches!(
        code,
        Code::Numpad0
            | Code::Numpad1
            | Code::Numpad2
            | Code::Numpad3
            | Code::Numpad4
            | Code::Numpad5
            | Code::Numpad6
            | Code::Numpad7
            | Code::Numpad8
            | Code::Numpad9
            | Code::NumpadAdd
            | Code::NumpadSubtract
            | Code::NumpadMultiply
            | Code::NumpadDivide
            | Code::NumpadDecimal
    )
}

/// Проверить НОВОЕ назначение по таблице раздела 2 контракта (чистая функция).
///
/// Правила применяются независимо от `enabled` («проверять до регистрации,
/// в том числе при записи выключенной команды»); прежние сохранённые значения
/// этот путь не проходят. Очистка (пустой ключ) всегда допустима. Цифровой
/// режим Num Lock — правило записи, на валидность пары не влияет.
pub fn validate_new_assignment(
    scope: AssignmentScope,
    hotkey: &Hotkey,
) -> Result<Vec<AssignmentWarning>, AssignmentRejection> {
    if hotkey.key.is_empty() {
        return Ok(Vec::new());
    }
    if scope == AssignmentScope::Global && hotkey.key.to_uppercase() == "NUMLOCK" {
        return Err(AssignmentRejection::NumLockForbidden);
    }
    let code = parse_key_code(&hotkey.key).map_err(|_| AssignmentRejection::UnknownKey)?;
    if scope == AssignmentScope::Editor {
        // Правила редактора живут в его keymap; здесь — только нечитаемые имена.
        return Ok(Vec::new());
    }
    let has_ctrl_alt_win = hotkey.modifiers.iter().any(|m| {
        matches!(
            m,
            HotkeyModifier::Ctrl | HotkeyModifier::Alt | HotkeyModifier::Super
        )
    });
    if scope == AssignmentScope::Global {
        if is_function_code(code) {
            if hotkey.modifiers.is_empty() {
                if code == Code::F12 {
                    return Err(AssignmentRejection::BareF12Global);
                }
                return Err(AssignmentRejection::BareFunctionKey);
            }
            if code == Code::F12 {
                return Ok(vec![AssignmentWarning::F12Reserved]);
            }
            return Ok(Vec::new());
        }
        if is_typing_code(code) && !has_ctrl_alt_win {
            return Err(AssignmentRejection::TypingKeyNeedsModifier);
        }
    } else if is_typing_code(code) && !has_ctrl_alt_win {
        // Локальное правило главного окна совпадает с глобальным ограничением
        // для наборных клавиш; F1–F12 и NumPad без модификаторов разрешены.
        return Err(AssignmentRejection::TypingKeyNeedsModifier);
    }
    // Допустимо; единственная группа без модификаторов в Global — NumPad,
    // для неё контракт требует предупреждение об одиночной глобальной клавише.
    if scope == AssignmentScope::Global && hotkey.modifiers.is_empty() {
        return Ok(vec![AssignmentWarning::BareGlobalKey]);
    }
    Ok(Vec::new())
}

/// Порядко- и сторононезависимая маска модификаторов (раздел 2: «порядок
/// и сторона модификаторов значения не имеют»).
fn modifier_mask(modifiers: &[HotkeyModifier]) -> u8 {
    let mut mask = 0u8;
    for m in modifiers {
        mask |= match m {
            HotkeyModifier::Ctrl => 0b0001,
            HotkeyModifier::Shift => 0b0010,
            HotkeyModifier::Alt => 0b0100,
            HotkeyModifier::Super => 0b1000,
        };
    }
    mask
}

/// Физическая идентичность имени клавиши: разобранный код поддерживаемого
/// имени либо имя в верхнем регистре (неизвестные и старые ключи). Разбор
/// взаимно однозначен, поэтому равенство кодов равно равенству итоговых VK.
#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyIdentity {
    Code(Code),
    Legacy(String),
}

fn key_identity(key: &str) -> KeyIdentity {
    match parse_key_code(key) {
        Ok(code) => KeyIdentity::Code(code),
        Err(_) => KeyIdentity::Legacy(key.to_uppercase()),
    }
}

/// Равны ли два сочетания по контракту: та же основная клавиша (регистр
/// не важен) и тот же набор модификаторов (порядок и сторона не важны).
/// Разбор взаимно однозначен, так что это и равенство системной пары
/// VK+модификаторы; NumPad Enter в наборе отсутствует.
pub fn same_combination(a: &Hotkey, b: &Hotkey) -> bool {
    key_identity(&a.key) == key_identity(&b.key)
        && modifier_mask(&a.modifiers) == modifier_mask(&b.modifiers)
}

/// Кем занято сочетание (раздел 4) — раздел и идентификатор для сообщения
/// «назвать действие и раздел».
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictOwner {
    /// Глобальная или локальная команда: имя в `settings.json`.
    Global(&'static str),
    /// Действие редактора: идентификатор из `EDITOR_ACTION_IDS`.
    Editor(&'static str),
}

/// Нарушения раздела 4 контракта для кандидата.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateConflicts {
    /// Включённая обычная привязка (глобальная/локальная/редакторская) с тем
    /// же нормализованным сочетанием. Выключенные привязки не резервируют —
    /// при включении проверять заново тем же вызовом.
    pub combination: Option<ConflictOwner>,
    /// Сохранённая привязка «Перехвата» на той же основной клавише —
    /// независимо от модификаторов, переключателей кандидата и режима;
    /// хранится исходное имя ключа из intercept.json.
    pub intercept_key: Option<String>,
    /// Совпадение с выходной клавишей виртуального PTT: отправленный ввод
    /// нельзя безопасно отличить от пользовательского.
    pub ptt_output: bool,
}

impl CandidateConflicts {
    /// Ни одного нарушения раздела 4. Используется только тестами.
    #[cfg(test)]
    pub fn is_clear(&self) -> bool {
        self.combination.is_none() && self.intercept_key.is_none() && !self.ptt_output
    }
}

/// Снимок остальных областей для проверки кандидата (разделы 1 и 4).
#[derive(Debug, Clone, Copy)]
pub struct ConflictView<'a> {
    /// Глобальный слот, который редактирует кандидат: сам себе не конфликт,
    /// повторное назначение той же клавиши тому же действию допустимо.
    pub skip_global: Option<&'a str>,
    /// Редакторский слот, который редактирует кандидат.
    pub skip_editor: Option<&'a str>,
    /// Имена клавиш сохранённых привязок «Перехвата» (канонические и `VK_XX`).
    pub intercept_keys: &'a [&'a str],
    /// Выходная клавиша виртуального PTT; передаётся только когда секция PTT
    /// включена и клавиша назначена — выключенный PTT не синтезирует ввод,
    /// сочетание не занято и перепроверяется при включении.
    pub ptt_output: Option<&'a Hotkey>,
}

/// Готовое сообщение о совпадении с выходной клавишей PTT (раздел 4:
/// «Выход PTT и собственный вход»).
pub fn ptt_output_conflict_message() -> String {
    "Это сочетание уже занято выходной клавишей виртуального PTT (раздел «Lab»)".to_string()
}

impl HotkeySettings {
    /// Чистая проверка конфликтов кандидата по разделу 4 контракта.
    ///
    /// «Перехват» проверяется до guard'а `enabled` и для выключенного
    /// кандидата — вердикт не зависит от порядка редактирования. Выключенный
    /// кандидат сочетание не резервирует (сохранить можно, при включении
    /// перепроверить тем же вызовом). Пустой ключ ни с чем не пересекается.
    pub fn find_contract_conflicts(
        &self,
        candidate: &Hotkey,
        view: ConflictView<'_>,
    ) -> CandidateConflicts {
        let mut result = CandidateConflicts {
            combination: None,
            intercept_key: None,
            ptt_output: false,
        };
        // «Перехват» — по основной клавише, независимо от модификаторов,
        // состояния режима и переключателей обеих сторон (ROADMAP-140/152).
        {
            use crate::soundpanel::intercept::key_vk_code;
            if let Some(vk) = key_vk_code(&candidate.key) {
                result.intercept_key = view
                    .intercept_keys
                    .iter()
                    .find(|key| key_vk_code(key) == Some(vk))
                    .map(|key| (*key).to_string());
            }
        }
        if candidate.key.is_empty() {
            return result;
        }
        if candidate.enabled {
            for &name in &Self::GLOBAL_HOTKEY_NAMES {
                if Some(name) == view.skip_global {
                    continue;
                }
                if let Some(binding) = self.get_global_by_name(name) {
                    if binding.enabled && same_combination(binding, candidate) {
                        result.combination = Some(ConflictOwner::Global(name));
                        break;
                    }
                }
            }
            if result.combination.is_none() {
                for &id in EDITOR_ACTION_IDS {
                    if Some(id) == view.skip_editor {
                        continue;
                    }
                    if let Some(binding) = self.editor.get_by_id(id) {
                        if binding.enabled && same_combination(binding, candidate) {
                            result.combination = Some(ConflictOwner::Editor(id));
                            break;
                        }
                    }
                }
            }
            if let Some(ptt) = view.ptt_output {
                if same_combination(ptt, candidate) {
                    result.ptt_output = true;
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hotkey_to_shortcut() {
        let hotkey = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F3".to_string(),
            enabled: true,
        };
        let shortcut = hotkey.to_shortcut().unwrap();
        assert!(shortcut.to_string().contains("F3"));
    }

    #[test]
    fn test_parse_key_code() {
        assert!(matches!(parse_key_code("F2"), Ok(Code::F2)));
        assert!(matches!(parse_key_code("A"), Ok(Code::KeyA)));
        assert!(matches!(parse_key_code("0"), Ok(Code::Digit0)));
        assert!(matches!(parse_key_code("Space"), Ok(Code::Space)));
        assert!(matches!(parse_key_code("Enter"), Ok(Code::Enter)));
        assert!(matches!(parse_key_code("Tab"), Ok(Code::Tab)));
        assert!(parse_key_code("INVALID").is_err());
    }

    /// Shared parity fixture for the supported NumPad keys
    /// (scripts/contract-fixtures/numpad/numpad-keys.json): the same table
    /// the frontend (`interceptKeys.test.ts`) and the
    /// `soundpanel::intercept` mapping assert on.
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct NumpadFixtureRow {
        dom_code: String,
        canonical_name: String,
        #[allow(dead_code)]
        windows_vk: u32,
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct NumpadFixture {
        keys: Vec<NumpadFixtureRow>,
        excluded: Vec<NumpadFixtureRow>,
        digit_row: NumpadFixtureRow,
    }

    fn numpad_fixture() -> NumpadFixture {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scripts/contract-fixtures/numpad/numpad-keys.json"
        );
        let raw = std::fs::read_to_string(path)
            .expect("numpad parity fixture must exist next to the crate");
        serde_json::from_str(&raw).expect("numpad parity fixture must parse")
    }

    /// NumPad names parse to the dedicated `Code::Numpad*` variants, driven
    /// by the shared parity fixture: every row's canonical name parses to the
    /// code whose Debug name is exactly the row's DOM code — the physical
    /// mapping aligned with the `global-hotkey` dependency and the intercept
    /// hook. Excluded rows (NumPad Enter) stay unparseable, key names stay
    /// case-insensitive, and the digit row keeps its own `Code::Digit*`
    /// code.
    #[test]
    fn parse_key_code_accepts_numpad_names() {
        let fixture = numpad_fixture();
        for row in &fixture.keys {
            let parsed = parse_key_code(&row.canonical_name)
                .unwrap_or_else(|error| panic!("{} must parse: {error}", row.canonical_name));
            assert_eq!(
                format!("{parsed:?}"),
                row.dom_code,
                "{} must map to the fixture's physical code",
                row.canonical_name
            );
            // Key names are matched case-insensitively like every other key.
            let lowered = row.canonical_name.to_lowercase();
            assert_eq!(
                format!("{:?}", parse_key_code(&lowered).unwrap()),
                row.dom_code,
                "{} must parse case-insensitively",
                row.canonical_name
            );
        }
        for row in &fixture.excluded {
            assert!(
                parse_key_code(&row.canonical_name).is_err(),
                "{} stays outside the shortcut set",
                row.canonical_name
            );
        }
        assert_eq!(
            format!(
                "{:?}",
                parse_key_code(&fixture.digit_row.canonical_name).unwrap()
            ),
            fixture.digit_row.dom_code,
            "the digit row parses to its own Digit* code"
        );
    }

    /// The top digit row and the NumPad digits must stay separate bindings:
    /// same stored digit, different physical codes, never equal — so an
    /// existing Digit assignment can neither clash with nor be silently
    /// migrated to a NumPad one.
    #[test]
    fn numpad_names_stay_distinct_from_digit_row() {
        assert!(matches!(parse_key_code("1"), Ok(Code::Digit1)));
        assert!(matches!(parse_key_code("NUMPAD1"), Ok(Code::Numpad1)));

        let digit = Hotkey {
            modifiers: vec![],
            key: "1".to_string(),
            enabled: true,
        };
        let numpad = Hotkey {
            modifiers: vec![],
            key: "NUMPAD1".to_string(),
            enabled: true,
        };
        assert_ne!(digit, numpad);
    }

    /// NumPad hotkeys convert to OS shortcuts with and without modifiers: an
    /// empty modifier list registers the bare key (`None`), a non-empty list
    /// folds into a single modifier mask.
    #[test]
    fn numpad_hotkey_to_shortcut_with_and_without_modifiers() {
        let bare = Hotkey {
            modifiers: vec![],
            key: "NUMPAD1".to_string(),
            enabled: true,
        };
        assert_eq!(
            bare.to_shortcut().unwrap(),
            Shortcut::new(None, Code::Numpad1)
        );

        let modified = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "NUMPAD_ADD".to_string(),
            enabled: true,
        };
        assert_eq!(
            modified.to_shortcut().unwrap(),
            Shortcut::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::NumpadAdd,),
        );
    }

    #[test]
    fn test_format_display() {
        let hotkey = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F3".to_string(),
            enabled: true,
        };
        assert_eq!(hotkey.format_display(), "Ctrl+Shift+F3");

        let hotkey_no_mods = Hotkey {
            modifiers: vec![],
            key: "A".to_string(),
            enabled: true,
        };
        assert_eq!(hotkey_no_mods.format_display(), "A");
    }

    #[test]
    fn test_default_hotkeys() {
        let main = Hotkey::default_main_window();
        assert_eq!(main.key, "F3");
        assert_eq!(main.modifiers.len(), 2);

        let sound = Hotkey::default_sound_panel();
        assert_eq!(sound.key, "F2");
        assert_eq!(sound.modifiers.len(), 2);
    }

    // ==================== Editor hotkey default tests ====================

    #[test]
    fn test_default_edit_word() {
        let hk = Hotkey::default_edit_word();
        assert_eq!(hk.key, "E");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hk.format_display(), "Ctrl+E");
    }

    #[test]
    fn test_default_submit_continue() {
        let hk = Hotkey::default_submit_continue();
        assert_eq!(hk.key, "Enter");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
    }

    #[test]
    fn test_default_submit_keep_text() {
        let hk = Hotkey::default_submit_keep_text();
        assert_eq!(hk.key, "Enter");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Alt);
        assert_eq!(hk.format_display(), "Alt+Enter");
    }

    #[test]
    fn test_default_submit_keep_focus() {
        let hk = Hotkey::default_submit_keep_focus();
        assert_eq!(hk.key, "Enter");
        assert_eq!(hk.modifiers.len(), 2);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hk.modifiers[1], HotkeyModifier::Alt);
        assert_eq!(hk.format_display(), "Ctrl+Alt+Enter");
    }

    #[test]
    fn test_default_next_spelling_error() {
        let hk = Hotkey::default_next_spelling_error();
        assert_eq!(hk.key, "F7");
        assert!(hk.modifiers.is_empty());
    }

    #[test]
    fn test_default_previous_spelling_error() {
        let hk = Hotkey::default_previous_spelling_error();
        assert_eq!(hk.key, "F7");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Shift);
    }

    #[test]
    fn test_default_next_tab() {
        let hk = Hotkey::default_next_tab();
        assert_eq!(hk.key, "Tab");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
    }

    #[test]
    fn test_default_previous_tab() {
        let hk = Hotkey::default_previous_tab();
        assert_eq!(hk.key, "Tab");
        assert_eq!(hk.modifiers.len(), 2);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hk.modifiers[1], HotkeyModifier::Shift);
    }

    #[test]
    fn test_default_cycle_route() {
        let hk = Hotkey::default_cycle_route();
        assert_eq!(hk.key, "R");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hk.format_display(), "Ctrl+R");
        assert!(!hk.enabled, "Ctrl+R must ship switched off");
    }

    #[test]
    fn test_default_toggle_typing() {
        let hk = Hotkey::default_toggle_typing();
        assert_eq!(hk.key, "T");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hk.format_display(), "Ctrl+T");
        assert!(!hk.enabled, "Ctrl+T must ship switched off");
    }

    #[test]
    fn test_default_cycle_quick_mode() {
        let hk = Hotkey::default_cycle_quick_mode();
        assert_eq!(hk.key, "W");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hk.format_display(), "Ctrl+W");
        assert!(!hk.enabled, "Ctrl+W must ship switched off");
    }

    /// ROADMAP-142: переключатели выходов поставляются без занятого сочетания
    /// и выключенными; оба действия валидны для сохранения и сброса.
    #[test]
    fn test_default_output_toggles_ship_unassigned_and_disabled() {
        for hk in [
            Hotkey::default_toggle_virtual_mic(),
            Hotkey::default_toggle_vban(),
        ] {
            assert!(
                hk.is_empty(),
                "output toggle must ship without a combination"
            );
            assert!(!hk.enabled, "output toggle must ship switched off");
        }

        assert!(EditorHotkeySettings::is_valid_action_id(
            "toggle_virtual_mic"
        ));
        assert!(EditorHotkeySettings::is_valid_action_id("toggle_vban"));
        let settings = EditorHotkeySettings::default();
        assert_eq!(
            settings.get_by_id("toggle_virtual_mic").unwrap(),
            &Hotkey::default_toggle_virtual_mic()
        );
        assert_eq!(
            settings.get_by_id("toggle_vban").unwrap(),
            &Hotkey::default_toggle_vban()
        );
        // Legacy config without the new fields: #[serde(default)] fills them
        // with the same unassigned defaults.
        let legacy = r#"{"edit_word": {"modifiers": ["ctrl"], "key": "W"}}"#;
        let parsed: EditorHotkeySettings = serde_json::from_str(legacy).unwrap();
        assert!(parsed.toggle_virtual_mic.is_empty());
        assert!(!parsed.toggle_virtual_mic.enabled);
        assert!(parsed.toggle_vban.is_empty());
    }

    /// ROADMAP-153: локальный тоггл PTT поставляется без сочетания и
    /// выключенным, участвует в конфликтах и валидируется как локальное
    /// действие главного окна; старый профиль без поля загружается дефолтом.
    #[test]
    fn test_default_toggle_virtual_ptt_ships_unassigned_and_disabled() {
        let hk = Hotkey::default_toggle_virtual_ptt();
        assert!(
            hk.is_empty(),
            "the PTT toggle must ship without a combination"
        );
        assert!(!hk.enabled, "the PTT toggle must ship switched off");

        assert!(EditorHotkeySettings::is_valid_action_id(
            "toggle_virtual_ptt"
        ));
        let settings = EditorHotkeySettings::default();
        assert_eq!(
            settings.get_by_id("toggle_virtual_ptt").unwrap(),
            &Hotkey::default_toggle_virtual_ptt()
        );
        assert!(crate::config::is_main_window_local_action(
            "toggle_virtual_ptt"
        ));
        // Legacy config without the field: #[serde(default)] fills the same
        // unassigned default, so nothing fires on old profiles.
        let legacy = r#"{"edit_word": {"modifiers": ["ctrl"], "key": "W"}}"#;
        let parsed: EditorHotkeySettings = serde_json::from_str(legacy).unwrap();
        assert!(parsed.toggle_virtual_ptt.is_empty());
        assert!(!parsed.toggle_virtual_ptt.enabled);
    }

    #[test]
    fn test_default_toggle_history() {
        let hk = Hotkey::default_toggle_history();
        assert_eq!(hk.key, "H");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hk.format_display(), "Ctrl+H");
    }

    /// TASK-131: команда «Занять очередь в разговоре» поставляется без
    /// сочетания и выключенной — старый профиль не получает ни самопроизвольного
    /// звука, ни занятых по умолчанию клавиш.
    #[test]
    fn test_default_turn_taking_ships_unassigned_and_disabled() {
        let hk = Hotkey::default_turn_taking();
        assert!(hk.is_empty(), "turn_taking must ship without a combination");
        assert!(!hk.enabled, "turn_taking must ship switched off");
        assert!(
            HotkeySettings::GLOBAL_HOTKEY_NAMES.contains(&"turn_taking"),
            "the binding participates in global conflict checks"
        );
        let settings = HotkeySettings::default();
        assert_eq!(settings.get_global_by_name("turn_taking"), Some(&hk));
        // Legacy profile without the field keeps every other binding intact.
        let legacy: HotkeySettings = serde_json::from_str(
            r#"{"main_window": { "modifiers": ["ctrl", "shift"], "key": "F3" }}"#,
        )
        .unwrap();
        assert_eq!(legacy.turn_taking, hk);
        assert!(legacy.turn_taking.is_empty());
        assert!(!legacy.turn_taking.enabled);
    }

    #[test]
    fn test_default_accent_homographs() {
        let hk = Hotkey::default_accent_homographs();
        assert_eq!(hk.key, "U");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hk.format_display(), "Ctrl+U");
    }

    #[test]
    fn test_default_approve_next_incoming() {
        let hk = Hotkey::default_approve_next_incoming();
        assert_eq!(hk.key, "K");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hk.format_display(), "Ctrl+K");
    }

    #[test]
    fn test_default_edit_next_incoming() {
        let hk = Hotkey::default_edit_next_incoming();
        assert_eq!(hk.key, "I");
        assert_eq!(hk.modifiers.len(), 1);
        assert_eq!(hk.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hk.format_display(), "Ctrl+I");
    }

    #[test]
    fn test_hotkey_is_empty() {
        let empty = Hotkey {
            modifiers: vec![],
            key: String::new(),
            enabled: true,
        };
        assert!(empty.is_empty());
        let not_empty = Hotkey {
            modifiers: vec![],
            key: "F7".to_string(),
            enabled: true,
        };
        assert!(!not_empty.is_empty());
    }

    // ==================== EditorHotkeySettings tests ====================

    #[test]
    fn editor_hotkey_defaults_are_set() {
        let s = EditorHotkeySettings::default();
        assert_eq!(s.edit_word.key, "E");
        assert_eq!(s.submit_continue.key, "Enter");
        assert_eq!(s.submit_keep_text.key, "Enter");
        assert_eq!(s.submit_keep_focus.key, "Enter");
        assert_eq!(s.next_spelling_error.key, "F7");
        assert_eq!(s.previous_spelling_error.key, "F7");
        assert_eq!(s.next_tab.key, "Tab");
        assert_eq!(s.previous_tab.key, "Tab");
        assert_eq!(s.cycle_route.key, "R");
        assert_eq!(s.toggle_typing.key, "T");
        assert_eq!(s.cycle_quick_mode.key, "W");
        assert_eq!(s.toggle_history.key, "H");
        assert_eq!(s.accent_homographs.key, "U");
        assert_eq!(s.approve_next_incoming.key, "K");
        assert_eq!(s.edit_next_incoming.key, "I");
        // These three defaults keep their combination but ship switched off.
        assert!(!s.cycle_route.enabled);
        assert!(!s.toggle_typing.enabled);
        assert!(!s.cycle_quick_mode.enabled);
        assert!(s.toggle_history.enabled);
        assert!(s.accent_homographs.enabled);
    }

    #[test]
    fn is_valid_action_id_accepts_all_editor_ids() {
        for &id in EDITOR_ACTION_IDS {
            assert!(
                EditorHotkeySettings::is_valid_action_id(id),
                "{} should be valid",
                id
            );
        }
        assert!(!EditorHotkeySettings::is_valid_action_id("bogus"));
        assert!(!EditorHotkeySettings::is_valid_action_id("main_window"));
    }

    #[test]
    fn get_by_id_returns_correct_field() {
        let s = EditorHotkeySettings::default();
        assert_eq!(s.get_by_id("edit_word").unwrap().key, "E");
        assert_eq!(s.get_by_id("submit_continue").unwrap().key, "Enter");
        assert_eq!(s.get_by_id("submit_keep_text").unwrap().key, "Enter");
        assert_eq!(s.get_by_id("submit_keep_focus").unwrap().key, "Enter");
        assert_eq!(s.get_by_id("cycle_route").unwrap().key, "R");
        assert_eq!(s.get_by_id("toggle_typing").unwrap().key, "T");
        assert_eq!(s.get_by_id("cycle_quick_mode").unwrap().key, "W");
        assert_eq!(s.get_by_id("toggle_history").unwrap().key, "H");
        assert_eq!(s.get_by_id("accent_homographs").unwrap().key, "U");
        assert!(s.get_by_id("bogus").is_none());
    }

    #[test]
    fn get_mut_by_id_modifies_field() {
        let mut s = EditorHotkeySettings::default();
        {
            let field = s.get_mut_by_id("edit_word").unwrap();
            field.key = "F9".to_string();
        }
        assert_eq!(s.edit_word.key, "F9");

        {
            let field = s.get_mut_by_id("accent_homographs").unwrap();
            field.key = "F10".to_string();
        }
        assert_eq!(s.accent_homographs.key, "F10");
    }

    #[test]
    fn find_duplicate_detects_same_binding() {
        // Make next_tab identical to edit_word
        let s = EditorHotkeySettings {
            edit_word: Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "E".to_string(),
                enabled: true,
            },
            next_tab: Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "E".to_string(),
                enabled: true,
            },
            ..Default::default()
        };
        let conflict = s.find_duplicate("edit_word", &s.edit_word.clone());
        assert!(conflict.is_some());
    }

    #[test]
    fn find_duplicate_skips_self() {
        let s = EditorHotkeySettings::default();
        let binding = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "E".to_string(),
            enabled: true,
        };
        let conflict = s.find_duplicate("edit_word", &binding);
        assert!(conflict.is_none());
    }

    #[test]
    fn find_duplicate_detects_new_action_bindings() {
        let s = EditorHotkeySettings {
            cycle_route: Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "R".to_string(),
                enabled: true,
            },
            toggle_typing: Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "R".to_string(),
                enabled: true,
            },
            ..Default::default()
        };
        let conflict = s.find_duplicate("cycle_route", &s.cycle_route.clone());
        assert_eq!(conflict, Some("toggle_typing"));
    }

    #[test]
    fn find_duplicate_empty_binding_is_ignored() {
        let s = EditorHotkeySettings::default();
        let empty = Hotkey {
            modifiers: vec![],
            key: String::new(),
            enabled: true,
        };
        assert!(s.find_duplicate("edit_word", &empty).is_none());
    }

    #[test]
    fn find_duplicate_detects_accent_homographs_conflict() {
        let s = EditorHotkeySettings {
            accent_homographs: Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "U".to_string(),
                enabled: true,
            },
            toggle_history: Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "U".to_string(),
                enabled: true,
            },
            ..Default::default()
        };
        let conflict = s.find_duplicate("accent_homographs", &s.accent_homographs.clone());
        assert_eq!(conflict, Some("toggle_history"));
    }

    #[test]
    fn conflicts_with_global_detects_overlap() {
        let editor_binding = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F3".to_string(),
            enabled: true,
        };
        let global = HotkeySettings::default();
        assert!(editor_binding.conflicts_with_global(&global));
    }

    #[test]
    fn conflicts_with_global_empty_binding_is_ok() {
        let empty = Hotkey {
            modifiers: vec![],
            key: String::new(),
            enabled: true,
        };
        let global = HotkeySettings::default();
        assert!(!empty.conflicts_with_global(&global));
    }

    #[test]
    fn conflicts_with_global_unique_binding_is_ok() {
        let unique = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "F12".to_string(),
            enabled: true,
        };
        let global = HotkeySettings::default();
        assert!(!unique.conflicts_with_global(&global));
    }

    /// Регрессия на "Failed to parse settings: missing field `playback_pause`":
    /// старый settings.json (до plan 74) содержит только main_window и sound_panel.
    /// Десериализация должна проходить, а недостающие playback-поля — заполняться
    /// дефолтом (F4/F5/F6), не ломая загрузку приложения.
    #[test]
    fn test_hotkey_settings_backwards_compatible_without_playback_fields() {
        let old_json = r#"{
            "main_window": { "modifiers": ["ctrl", "shift"], "key": "F3" },
            "sound_panel": { "modifiers": ["ctrl", "alt"], "key": "P" }
        }"#;
        let settings: HotkeySettings = serde_json::from_str(old_json).unwrap();
        assert_eq!(settings.main_window.key, "F3");
        assert_eq!(settings.sound_panel.key, "P");
        assert_eq!(settings.playback_pause.key, "F4");
        assert_eq!(settings.playback_stop.key, "F5");
        assert_eq!(settings.playback_repeat.key, "F6");
        assert_eq!(settings.return_previous_window.key, "F");
        assert_eq!(settings.return_previous_window.modifiers.len(), 1);
        assert_eq!(
            settings.return_previous_window.modifiers[0],
            HotkeyModifier::Ctrl
        );
    }

    /// Старый settings.json без "editor" группы: editor поля должны заполняться defaults.
    #[test]
    fn test_hotkey_settings_backwards_compatible_without_editor_field() {
        let old_json = r#"{
            "main_window": { "modifiers": ["ctrl", "shift"], "key": "F3" },
            "sound_panel": { "modifiers": ["ctrl", "alt"], "key": "P" }
        }"#;
        let settings: HotkeySettings = serde_json::from_str(old_json).unwrap();
        assert_eq!(settings.editor.edit_word.key, "E");
        assert_eq!(settings.editor.submit_continue.key, "Enter");
        assert_eq!(settings.editor.submit_keep_text.key, "Enter");
        assert_eq!(settings.editor.submit_keep_focus.key, "Enter");
        assert_eq!(settings.editor.next_spelling_error.key, "F7");
        assert_eq!(settings.editor.previous_spelling_error.key, "F7");
        assert_eq!(settings.editor.next_tab.key, "Tab");
        assert_eq!(settings.editor.previous_tab.key, "Tab");
        assert_eq!(settings.editor.cycle_route.key, "R");
        assert_eq!(settings.editor.toggle_typing.key, "T");
        assert_eq!(settings.editor.cycle_quick_mode.key, "W");
        assert_eq!(settings.editor.toggle_history.key, "H");
        assert_eq!(settings.editor.accent_homographs.key, "U");
    }

    #[test]
    fn test_default_return_previous_window() {
        let hotkey = Hotkey::default_return_previous_window();
        assert_eq!(hotkey.key, "F");
        assert_eq!(hotkey.modifiers.len(), 1);
        assert_eq!(hotkey.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hotkey.format_display(), "Ctrl+F");
    }

    /// Round-trip: HotkeySettings with editor group must serialize + deserialize.
    #[test]
    fn hotkey_settings_with_editor_round_trip() {
        let original = HotkeySettings {
            editor: EditorHotkeySettings {
                edit_word: Hotkey {
                    modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Alt],
                    key: "W".to_string(),
                    enabled: true,
                },
                ..EditorHotkeySettings::default()
            },
            ..HotkeySettings::default()
        };
        let json = serde_json::to_string(&original).unwrap();
        let back: HotkeySettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.editor.edit_word.key, "W");
        assert_eq!(back.editor.edit_word.modifiers.len(), 2);
        assert_eq!(back.editor.submit_continue.key, "Enter");
    }

    #[test]
    fn legacy_profile_can_toggle_background_input_without_changing_main_binding() {
        let mut settings: HotkeySettings =
            serde_json::from_str(r#"{"main_window":{"modifiers":["ctrl"],"key":"F9"}}"#).unwrap();
        let binding = Hotkey::default_no_focus_capture();
        assert_eq!(
            settings.get_global_by_name("no_focus_capture"),
            Some(&binding)
        );
        assert_eq!(
            settings.find_global_conflict("", &binding),
            Some("no_focus_capture")
        );
        settings
            .get_global_by_name_mut("no_focus_capture")
            .unwrap()
            .enabled = false;
        assert_eq!(settings.find_global_conflict("", &binding), None);
        assert_eq!(settings.main_window.key, "F9");
    }

    #[test]
    fn turn_taking_local_defaults_empty_and_checks_conflicts() {
        let legacy: HotkeySettings = serde_json::from_str("{}").unwrap();
        assert!(!legacy.turn_taking_local.enabled);
        assert!(legacy.turn_taking_local.key.is_empty());
        assert!(legacy.turn_taking_local.modifiers.is_empty());
        assert_eq!(
            legacy.get_global_by_name("turn_taking_local"),
            Some(&Hotkey::default_turn_taking_local())
        );

        let mut settings = HotkeySettings::default();
        let combo = Hotkey {
            modifiers: vec![HotkeyModifier::Alt],
            key: "T".to_string(),
            enabled: true,
        };
        settings.turn_taking_local = combo.clone();
        assert_eq!(
            settings.find_global_conflict("turn_taking", &combo),
            Some("turn_taking_local")
        );
        assert_eq!(
            settings.find_global_conflict("turn_taking_local", &combo),
            None
        );
        assert!(combo.conflicts_with_global(&settings));
    }

    #[test]
    fn test_default_ocr_capture() {
        let hotkey = Hotkey::default_ocr_capture();
        assert_eq!(hotkey.key, "P");
        assert_eq!(hotkey.modifiers.len(), 2);
        assert_eq!(hotkey.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(hotkey.modifiers[1], HotkeyModifier::Shift);
        assert_eq!(hotkey.format_display(), "Ctrl+Shift+P");
    }

    /// Backward-compat: an old settings.json without `ocr_capture` must
    /// deserialize with the Ctrl+Shift+P default.
    #[test]
    fn test_hotkey_settings_backwards_compatible_without_ocr_capture_field() {
        let old_json = r#"{
            "main_window": { "modifiers": ["ctrl", "shift"], "key": "F3" },
            "sound_panel": { "modifiers": ["ctrl", "alt"], "key": "P" }
        }"#;
        let settings: HotkeySettings = serde_json::from_str(old_json).unwrap();
        assert_eq!(settings.ocr_capture.key, "P");
        assert_eq!(settings.ocr_capture.modifiers.len(), 2);
        assert_eq!(settings.ocr_capture.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(settings.ocr_capture.modifiers[1], HotkeyModifier::Shift);
    }

    /// An editor hotkey equal to the new Ctrl+Shift+P default must conflict.
    #[test]
    fn conflicts_with_global_detects_ocr_capture_overlap() {
        let editor_binding = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "P".to_string(),
            enabled: true,
        };
        let global = HotkeySettings::default();
        assert!(editor_binding.conflicts_with_global(&global));
    }

    /// Round-trip: a custom ocr_capture binding survives serialization.
    #[test]
    fn hotkey_settings_ocr_capture_round_trip() {
        let original = HotkeySettings {
            ocr_capture: Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Alt],
                key: "O".to_string(),
                enabled: true,
            },
            ..HotkeySettings::default()
        };
        let json = serde_json::to_string(&original).unwrap();
        let back: HotkeySettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ocr_capture.key, "O");
        assert_eq!(back.ocr_capture.modifiers.len(), 2);
        assert_eq!(back.ocr_capture.modifiers[0], HotkeyModifier::Ctrl);
        assert_eq!(back.ocr_capture.modifiers[1], HotkeyModifier::Alt);
    }

    // ==================== Per-hotkey enabled switch ====================

    /// Old settings.json without `enabled` must load every present hotkey
    /// object as enabled, including editor bindings that now ship disabled by
    /// default. Missing editor fields still follow the new product defaults.
    #[test]
    fn legacy_hotkeys_without_enabled_default_to_true() {
        let old_json = r#"{
            "main_window": { "modifiers": ["ctrl", "shift"], "key": "F3" },
            "sound_panel": { "modifiers": ["ctrl", "alt"], "key": "P" },
            "editor": {
                "edit_word": { "modifiers": ["ctrl"], "key": "E" }
            }
        }"#;
        let settings: HotkeySettings = serde_json::from_str(old_json).unwrap();
        assert!(settings.main_window.enabled);
        assert!(settings.sound_panel.enabled);
        assert!(settings.editor.edit_word.enabled);
        // Fields absent from the old editor object use the current defaults,
        // three of which are assigned but switched off.
        assert!(!settings.editor.cycle_route.enabled);
        assert!(!settings.editor.toggle_typing.enabled);
        assert!(!settings.editor.cycle_quick_mode.enabled);
        assert!(settings.ocr_capture.enabled);
    }

    /// A pre-`enabled` settings.json that already stores the Ctrl+R, Ctrl+T or
    /// Ctrl+W binding objects must keep them active **at this serde layer**: a
    /// missing flag deserializes to `true` (`default_true`), so the raw bindings
    /// are preserved verbatim. The settings load path then applies the legacy
    /// editor hotkey migration, which writes the explicit `false` for exactly
    /// these three actions (see `settings.rs`); explicit flags, keys and
    /// modifiers are never touched by either step.
    #[test]
    fn legacy_editor_hotkeys_without_enabled_keep_serde_default_true() {
        let old_json = r#"{
            "editor": {
                "cycle_route": { "modifiers": ["ctrl"], "key": "R" },
                "toggle_typing": { "modifiers": ["ctrl"], "key": "T" },
                "cycle_quick_mode": { "modifiers": ["ctrl"], "key": "W" }
            }
        }"#;
        let settings: HotkeySettings = serde_json::from_str(old_json).unwrap();
        assert!(settings.editor.cycle_route.enabled);
        assert!(settings.editor.toggle_typing.enabled);
        assert!(settings.editor.cycle_quick_mode.enabled);
        assert_eq!(settings.editor.cycle_route.format_display(), "Ctrl+R");
        assert_eq!(settings.editor.toggle_typing.format_display(), "Ctrl+T");
        assert_eq!(settings.editor.cycle_quick_mode.format_display(), "Ctrl+W");
    }

    /// The fresh defaults keep the combinations assigned while switched off.
    #[test]
    fn editor_hotkey_defaults_keep_combinations_but_ship_switched_off() {
        let settings = EditorHotkeySettings::default();
        for id in ["cycle_route", "toggle_typing", "cycle_quick_mode"] {
            let binding = settings.get_by_id(id).expect("default binding");
            assert!(!binding.key.is_empty(), "{id} must keep its combination");
            assert!(!binding.enabled, "{id} must ship switched off");
        }
    }

    #[test]
    fn disabled_hotkey_round_trips_and_is_not_equal_to_enabled_one() {
        let disabled = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "E".to_string(),
            enabled: false,
        };
        let json = serde_json::to_string(&disabled).unwrap();
        assert!(json.contains("\"enabled\":false"));
        let back: Hotkey = serde_json::from_str(&json).unwrap();
        assert_eq!(back, disabled);

        let mut enabled = disabled.clone();
        enabled.enabled = true;
        assert_ne!(back, enabled);
    }

    #[test]
    fn find_duplicate_ignores_disabled_existing_binding() {
        let s = EditorHotkeySettings {
            edit_word: Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: "E".to_string(),
                enabled: false,
            },
            ..Default::default()
        };
        let candidate = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "E".to_string(),
            enabled: true,
        };
        assert!(s.find_duplicate("next_tab", &candidate).is_none());
    }

    #[test]
    fn find_duplicate_ignores_disabled_candidate() {
        let s = EditorHotkeySettings::default();
        let candidate = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl],
            key: "Enter".to_string(),
            enabled: false,
        };
        // submit_continue already uses Ctrl+Enter, but a disabled candidate is
        // allowed to keep the same combination while switched off.
        assert!(s.find_duplicate("edit_word", &candidate).is_none());
    }

    #[test]
    fn conflicts_with_global_ignores_disabled_global() {
        let mut global = HotkeySettings::default();
        global.main_window.enabled = false;
        let candidate = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F3".to_string(),
            enabled: true,
        };
        assert!(!candidate.conflicts_with_global(&global));
        assert_eq!(global.find_global_conflict("", &candidate), None);
    }

    #[test]
    fn conflicts_with_global_ignores_disabled_candidate() {
        let global = HotkeySettings::default();
        let mut candidate = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F3".to_string(),
            enabled: false,
        };
        assert!(!candidate.conflicts_with_global(&global));
        candidate.enabled = true;
        assert!(candidate.conflicts_with_global(&global));
    }

    #[test]
    fn find_global_conflict_reports_other_enabled_name() {
        let global = HotkeySettings::default();
        let candidate = Hotkey {
            modifiers: vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            key: "F2".to_string(),
            enabled: true,
        };
        assert_eq!(
            global.find_global_conflict("main_window", &candidate),
            Some("sound_panel")
        );
        assert_eq!(global.find_global_conflict("sound_panel", &candidate), None);
    }

    #[test]
    fn find_editor_conflict_ignores_disabled_editor_binding() {
        let mut settings = HotkeySettings::default();
        settings.editor.edit_word.enabled = false;
        let candidate = settings.editor.edit_word.clone();
        let mut enabled_candidate = candidate.clone();
        enabled_candidate.enabled = true;
        assert_eq!(settings.find_editor_conflict(&candidate), None);
        // With the stored editor binding disabled, the same combination is free.
        assert_eq!(settings.find_editor_conflict(&enabled_candidate), None);
    }

    #[test]
    fn known_key_name_distinguishes_supported_from_legacy_unknown_keys() {
        assert!(is_known_key_name(""));
        assert!(is_known_key_name("F5"));
        assert!(is_known_key_name("NUMPAD5"));
        assert!(is_known_key_name("Space"));
        assert!(!is_known_key_name("F15"));
        assert!(!is_known_key_name("UNKNOWN_LEGACY_KEY"));
    }

    #[test]
    fn legacy_profile_with_unknown_key_deserializes_without_loss() {
        let json = r#"{
            "main_window": { "modifiers": ["ctrl"], "key": "F15", "enabled": true }
        }"#;
        let parsed: HotkeySettings = serde_json::from_str(json).expect("legacy profile loads");
        assert_eq!(parsed.main_window.key, "F15");
        assert_eq!(parsed.main_window.modifiers, vec![HotkeyModifier::Ctrl]);
        assert!(parsed.main_window.enabled);
        assert!(parsed.main_window.to_shortcut().is_err());
    }

    #[test]
    fn main_window_local_hotkey_rules_enforce_non_shift_modifier_for_typing_keys() {
        let bare_f5 = Hotkey {
            modifiers: vec![],
            key: "F5".to_string(),
            enabled: true,
        };
        assert!(validate_main_window_local_hotkey(&bare_f5).is_ok());

        let bare_numpad = Hotkey {
            modifiers: vec![],
            key: "NUMPAD1".to_string(),
            enabled: true,
        };
        assert!(validate_main_window_local_hotkey(&bare_numpad).is_ok());

        for key in ["A", "1", "SPACE", "TAB", "ENTER"] {
            let bare = Hotkey {
                modifiers: vec![],
                key: key.to_string(),
                enabled: true,
            };
            assert!(
                validate_main_window_local_hotkey(&bare).is_err(),
                "{key} without modifiers must be rejected"
            );

            let shift_only = Hotkey {
                modifiers: vec![HotkeyModifier::Shift],
                key: key.to_string(),
                enabled: true,
            };
            assert!(
                validate_main_window_local_hotkey(&shift_only).is_err(),
                "Shift+{key} must be rejected"
            );

            let with_ctrl = Hotkey {
                modifiers: vec![HotkeyModifier::Ctrl],
                key: key.to_string(),
                enabled: true,
            };
            assert!(
                validate_main_window_local_hotkey(&with_ctrl).is_ok(),
                "Ctrl+{key} must be accepted"
            );
        }

        let disabled_bare_a = Hotkey {
            modifiers: vec![],
            key: "A".to_string(),
            enabled: false,
        };
        assert!(validate_main_window_local_hotkey(&disabled_bare_a).is_ok());
    }

    // ═══════════ ROADMAP-154: контрактные проверки новых назначений ═══════════

    /// Полный набор имён, принимаемых `parse_key_code`, — основа теста
    /// полноты классификации.
    const KNOWN_KEY_NAMES: &[&str] = &[
        "F1",
        "F2",
        "F3",
        "F4",
        "F5",
        "F6",
        "F7",
        "F8",
        "F9",
        "F10",
        "F11",
        "F12",
        "A",
        "B",
        "C",
        "D",
        "E",
        "F",
        "G",
        "H",
        "I",
        "J",
        "K",
        "L",
        "M",
        "N",
        "O",
        "P",
        "Q",
        "R",
        "S",
        "T",
        "U",
        "V",
        "W",
        "X",
        "Y",
        "Z",
        "0",
        "1",
        "2",
        "3",
        "4",
        "5",
        "6",
        "7",
        "8",
        "9",
        "NUMPAD0",
        "NUMPAD1",
        "NUMPAD2",
        "NUMPAD3",
        "NUMPAD4",
        "NUMPAD5",
        "NUMPAD6",
        "NUMPAD7",
        "NUMPAD8",
        "NUMPAD9",
        "NUMPAD_ADD",
        "NUMPAD_SUBTRACT",
        "NUMPAD_MULTIPLY",
        "NUMPAD_DIVIDE",
        "NUMPAD_DECIMAL",
        "SPACE",
        "ENTER",
        "TAB",
    ];

    fn hotkey(modifiers: Vec<HotkeyModifier>, key: &str) -> Hotkey {
        Hotkey {
            modifiers,
            key: key.to_string(),
            enabled: true,
        }
    }

    /// Каждое поддерживаемое имя разбирается и попадает ровно в одну из трёх
    /// групп контракта: наборные (26 букв + 10 верхних цифр + Space/Tab/Enter),
    /// F1–F12 и NumPad (цифры + арифметика + decimal). Тем самым в
    /// `validate_new_assignment` не остаётся нерассмотренной группы клавиш.
    #[test]
    fn every_known_key_is_classified_exactly_once() {
        let mut typing = 0;
        let mut functions = 0;
        let mut numpad = 0;
        for name in KNOWN_KEY_NAMES {
            let code = parse_key_code(name).unwrap_or_else(|e| panic!("{name} must parse: {e}"));
            let groups = [
                is_typing_code(code),
                is_function_code(code),
                is_numpad_code(code),
            ];
            assert_eq!(
                groups.iter().filter(|g| **g).count(),
                1,
                "{name} must belong to exactly one contract group"
            );
            if is_typing_code(code) {
                typing += 1;
            } else if is_function_code(code) {
                functions += 1;
            } else {
                numpad += 1;
            }
        }
        assert_eq!(KNOWN_KEY_NAMES.len(), 66);
        assert_eq!(typing, 39, "26 letters + 10 digits + Space/Tab/Enter");
        assert_eq!(functions, 12);
        assert_eq!(numpad, 15, "10 digits + 4 arithmetic + decimal");
    }

    /// Новое глобальное назначение наборных клавиш: без модификаторов и с
    /// одним Shift отклоняется, Ctrl/Alt/Win проходит.
    #[test]
    fn new_global_assignment_rejects_bare_and_shift_only_typing_keys() {
        for key in ["A", "1", "SPACE", "TAB", "ENTER"] {
            for modifiers in [vec![], vec![HotkeyModifier::Shift]] {
                assert_eq!(
                    validate_new_assignment(AssignmentScope::Global, &hotkey(modifiers, key)),
                    Err(AssignmentRejection::TypingKeyNeedsModifier),
                    "global {key} without Ctrl/Alt/Win must be rejected"
                );
            }
            for modifiers in [
                vec![HotkeyModifier::Ctrl],
                vec![HotkeyModifier::Alt],
                vec![HotkeyModifier::Super],
                vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
            ] {
                assert_eq!(
                    validate_new_assignment(AssignmentScope::Global, &hotkey(modifiers, key)),
                    Ok(Vec::new()),
                    "global {key} with Ctrl/Alt/Win must pass"
                );
            }
        }
    }

    /// Новые глобальные F-клавиши: одиночные отклоняются, с любым модификатором
    /// проходят; одиночная F12 — с точной подсказкой контракта, с модификатором
    /// — с предупреждением.
    #[test]
    fn new_global_assignment_function_key_rules() {
        for key in ["F1", "F5", "F11"] {
            assert_eq!(
                validate_new_assignment(AssignmentScope::Global, &hotkey(vec![], key)),
                Err(AssignmentRejection::BareFunctionKey)
            );
        }
        for modifiers in [
            vec![HotkeyModifier::Shift],
            vec![HotkeyModifier::Ctrl],
            vec![HotkeyModifier::Super],
        ] {
            assert_eq!(
                validate_new_assignment(AssignmentScope::Global, &hotkey(modifiers, "F5")),
                Ok(Vec::new()),
                "modified F5 must pass"
            );
        }

        assert_eq!(
            validate_new_assignment(AssignmentScope::Global, &hotkey(vec![], "F12")),
            Err(AssignmentRejection::BareF12Global)
        );
        for modifiers in [
            vec![HotkeyModifier::Ctrl],
            vec![HotkeyModifier::Alt],
            vec![HotkeyModifier::Super],
            vec![HotkeyModifier::Shift],
        ] {
            assert_eq!(
                validate_new_assignment(AssignmentScope::Global, &hotkey(modifiers, "F12")),
                Ok(vec![AssignmentWarning::F12Reserved]),
                "modified F12 must carry the reserved warning"
            );
        }
    }

    /// Новые глобальные NumPad-клавиши: допустимы с модификаторами и без,
    /// одиночные — с предупреждением о занятии клавиши в других программах.
    #[test]
    fn new_global_assignment_numpad_rules() {
        for key in ["NUMPAD1", "NUMPAD_ADD", "NUMPAD_DECIMAL"] {
            assert_eq!(
                validate_new_assignment(AssignmentScope::Global, &hotkey(vec![], key)),
                Ok(vec![AssignmentWarning::BareGlobalKey]),
                "bare global {key} must warn about hijacking the key"
            );
        }
        assert_eq!(
            validate_new_assignment(
                AssignmentScope::Global,
                &hotkey(vec![HotkeyModifier::Ctrl], "NUMPAD9")
            ),
            Ok(Vec::new())
        );
    }

    /// Num Lock запрещена для новых глобальных назначений с модификаторами
    /// и без; нечитаемые имена (включая NumPad Enter) отклоняются; очистка
    /// пустым ключом допустима во всех областях.
    #[test]
    fn new_global_assignment_rejects_num_lock_and_unknown_keys() {
        for modifiers in [vec![], vec![HotkeyModifier::Ctrl]] {
            assert_eq!(
                validate_new_assignment(AssignmentScope::Global, &hotkey(modifiers, "NUMLOCK")),
                Err(AssignmentRejection::NumLockForbidden)
            );
        }
        // Вне глобальной области Num Lock не входит в набор имён разбора.
        assert_eq!(
            validate_new_assignment(AssignmentScope::MainWindowLocal, &hotkey(vec![], "NUMLOCK")),
            Err(AssignmentRejection::UnknownKey)
        );
        for key in ["F15", "NUMPAD_ENTER", "END"] {
            assert_eq!(
                validate_new_assignment(AssignmentScope::Global, &hotkey(vec![], key)),
                Err(AssignmentRejection::UnknownKey),
                "{key} is outside the shortcut set"
            );
        }
        for scope in [
            AssignmentScope::Global,
            AssignmentScope::MainWindowLocal,
            AssignmentScope::Editor,
        ] {
            assert_eq!(
                validate_new_assignment(scope, &hotkey(vec![], "")),
                Ok(Vec::new()),
                "clearing must always pass"
            );
        }
    }

    /// Правила применяются и при выключенном переключателе команды.
    #[test]
    fn new_global_assignment_checks_disabled_candidate_too() {
        let mut disabled = hotkey(vec![], "A");
        disabled.enabled = false;
        assert_eq!(
            validate_new_assignment(AssignmentScope::Global, &disabled),
            Err(AssignmentRejection::TypingKeyNeedsModifier)
        );
        disabled = hotkey(vec![HotkeyModifier::Ctrl], "A");
        disabled.enabled = false;
        assert_eq!(
            validate_new_assignment(AssignmentScope::Global, &disabled),
            Ok(Vec::new())
        );
    }

    /// Тексты предупреждений и отказов F12 дословно из контракта.
    #[test]
    fn f12_messages_match_contract_wording() {
        assert_eq!(
            AssignmentWarning::F12Reserved.message(),
            "F12 зарезервирована Windows для отладки. Доступность сочетания может зависеть от конфигурации системы"
        );
        assert_eq!(
            AssignmentRejection::BareF12Global.message("F12"),
            "Для F12 добавьте модификатор или выберите другую клавишу"
        );
    }

    /// Локальная область: ограничение F1–F12 не переносится и предупреждений
    /// нет (наборное правило локальных закрепляет паритет-тест ниже вместе
    /// с прежним `validate_main_window_local_hotkey`).
    #[test]
    fn main_window_local_scope_allows_bare_f_keys_and_numpad() {
        for key in ["F5", "F12", "NUMPAD1", "NUMPAD_DECIMAL"] {
            assert_eq!(
                validate_new_assignment(AssignmentScope::MainWindowLocal, &hotkey(vec![], key)),
                Ok(Vec::new()),
                "bare local {key} must pass without warnings"
            );
        }
    }

    /// Паритет с legacy-оракулом `validate_main_window_local_hotkey` для
    /// включённых кандидатов по всем известным и нечитаемым именам и типовым
    /// наборам модификаторов: контрактный валидатор отклоняет ровно те же
    /// назначения.
    #[test]
    fn main_window_local_validator_agrees_with_legacy_oracle() {
        let modifier_sets: [Vec<HotkeyModifier>; 6] = [
            vec![],
            vec![HotkeyModifier::Shift],
            vec![HotkeyModifier::Ctrl],
            vec![HotkeyModifier::Alt],
            vec![HotkeyModifier::Super],
            vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
        ];
        for name in KNOWN_KEY_NAMES.iter().copied().chain(["F15", "NUMLOCK"]) {
            for modifiers in &modifier_sets {
                let candidate = hotkey(modifiers.clone(), name);
                let legacy = validate_main_window_local_hotkey(&candidate).is_ok();
                let contract =
                    validate_new_assignment(AssignmentScope::MainWindowLocal, &candidate).is_ok();
                assert_eq!(
                    legacy,
                    contract,
                    "disagreement for {} ({} mods)",
                    name,
                    modifiers.len()
                );
            }
        }
    }

    /// Единственное задокументированное расхождение оракула с контрактом:
    /// выключенный кандидат оракул пропускает (ранний Ok при `!enabled`),
    /// контрактный путь проверяет имя и набор независимо от переключателя
    /// («проверять до регистрации, в том числе при записи выключенной
    /// команды»). Нечитаемые имена включённых кандидатов оба пути отклоняют
    /// одинаково.
    #[test]
    fn legacy_oracle_skips_disabled_but_contract_does_not() {
        let mut disabled_typing = hotkey(vec![], "A");
        disabled_typing.enabled = false;
        assert!(validate_main_window_local_hotkey(&disabled_typing).is_ok());
        assert_eq!(
            validate_new_assignment(AssignmentScope::MainWindowLocal, &disabled_typing),
            Err(AssignmentRejection::TypingKeyNeedsModifier)
        );

        let mut disabled_unknown = hotkey(vec![], "F15");
        disabled_unknown.enabled = false;
        assert!(validate_main_window_local_hotkey(&disabled_unknown).is_ok());
        assert_eq!(
            validate_new_assignment(AssignmentScope::MainWindowLocal, &disabled_unknown),
            Err(AssignmentRejection::UnknownKey)
        );

        for name in ["F15", "NUMLOCK", "numlock"] {
            let enabled = hotkey(vec![], name);
            assert!(
                validate_main_window_local_hotkey(&enabled).is_err(),
                "legacy oracle must reject {name}"
            );
            assert_eq!(
                validate_new_assignment(AssignmentScope::MainWindowLocal, &enabled),
                Err(AssignmentRejection::UnknownKey),
                "contract path must reject {name}"
            );
        }
    }

    /// Редакторская область: одиночная F7 сохраняется, правила у редактора
    /// свои, нечитаемые имена отклоняются.
    #[test]
    fn editor_scope_keeps_single_f7_and_rejects_unknown_keys() {
        assert_eq!(
            validate_new_assignment(AssignmentScope::Editor, &hotkey(vec![], "F7")),
            Ok(Vec::new()),
            "editor F7 must stay valid"
        );
        assert_eq!(
            validate_new_assignment(AssignmentScope::Editor, &hotkey(vec![], "A")),
            Ok(Vec::new()),
            "bare keys are not rejected here"
        );
        assert_eq!(
            validate_new_assignment(AssignmentScope::Editor, &hotkey(vec![], "F15")),
            Err(AssignmentRejection::UnknownKey)
        );
    }

    /// Равенство сочетаний не зависит от порядка и стороны модификаторов и
    /// регистра имени; разные физические клавиши и наборы модификаторов не равны.
    #[test]
    fn same_combination_ignores_order_case_and_storage_form() {
        assert!(same_combination(
            &hotkey(vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift], "P"),
            &hotkey(vec![HotkeyModifier::Shift, HotkeyModifier::Ctrl], "p")
        ));
        // Нечитаемые имена старого профиля сравниваются по верхнему регистру.
        assert!(same_combination(
            &hotkey(vec![], "F15"),
            &hotkey(vec![], "f15")
        ));
        assert!(!same_combination(
            &hotkey(vec![], "F15"),
            &hotkey(vec![], "F16")
        ));
        // Верхний ряд и NumPad — разные VK; лишний модификатор меняет сочетание.
        assert!(!same_combination(
            &hotkey(vec![], "1"),
            &hotkey(vec![], "NUMPAD1")
        ));
        assert!(!same_combination(
            &hotkey(vec![], "A"),
            &hotkey(vec![HotkeyModifier::Ctrl], "A")
        ));
    }

    /// Две активные глобальные команды: одинаковая пара (в любом порядке
    /// модификаторов) отклоняется, разные наборы модификаторов и skip своего
    /// слота чисты, выключенная привязка не резервирует. Нечитаемое имя
    /// старого профиля сравнивается по нормализованному имени.
    #[test]
    fn contract_conflicts_between_two_active_globals() {
        let settings = HotkeySettings::default();
        // Ctrl+Shift+F3 в другом порядке модификаторов — та же пара.
        assert_eq!(
            settings
                .find_contract_conflicts(
                    &hotkey(vec![HotkeyModifier::Shift, HotkeyModifier::Ctrl], "F3"),
                    ConflictView {
                        skip_global: None,
                        skip_editor: None,
                        intercept_keys: &[],
                        ptt_output: None,
                    }
                )
                .combination,
            Some(ConflictOwner::Global("main_window"))
        );
        // Кандидат Ctrl+Shift+F2 (чужой слот): конфликт со sound_panel,
        // при skip — чисто; иные модификаторы на той же клавише допустимы.
        let candidate = hotkey(vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift], "F2");
        let view = |skip_global: Option<&'static str>| ConflictView {
            skip_global,
            skip_editor: None,
            intercept_keys: &[],
            ptt_output: None,
        };
        assert_eq!(
            settings
                .find_contract_conflicts(&candidate, view(Some("main_window")))
                .combination,
            Some(ConflictOwner::Global("sound_panel"))
        );
        assert_eq!(
            settings
                .find_contract_conflicts(&candidate, view(Some("sound_panel")))
                .combination,
            None,
            "re-assigning the same combination to its own slot is allowed"
        );
        assert_eq!(
            settings
                .find_contract_conflicts(
                    &hotkey(vec![HotkeyModifier::Ctrl], "F2"),
                    view(Some("main_window"))
                )
                .combination,
            None,
            "a different modifier set on the same key is allowed"
        );

        // Выключенная привязка не резервирует сочетание.
        let mut disabled = HotkeySettings::default();
        disabled.main_window.enabled = false;
        assert_eq!(
            disabled
                .find_contract_conflicts(&candidate, view(Some("sound_panel")))
                .combination,
            None
        );

        // Старый профиль с нечитаемым именем: нормализованное сравнение имён.
        let legacy = HotkeySettings {
            main_window: hotkey(vec![HotkeyModifier::Ctrl], "F15"),
            ..HotkeySettings::default()
        };
        assert_eq!(
            legacy
                .find_contract_conflicts(
                    &hotkey(vec![HotkeyModifier::Ctrl], "f15"),
                    view(Some("sound_panel"))
                )
                .combination,
            Some(ConflictOwner::Global("main_window"))
        );
    }

    /// Глобальная команда против редактора и обратно: одинаковое активное
    /// сочетание отклоняется в обе стороны; свой слот (skip) чист.
    #[test]
    fn contract_conflicts_between_global_and_editor_both_ways() {
        let settings = HotkeySettings::default(); // edit_word = Ctrl+E, main_window = Ctrl+Shift+F3

        let global_candidate = hotkey(vec![HotkeyModifier::Ctrl], "E");
        assert_eq!(
            settings
                .find_contract_conflicts(
                    &global_candidate,
                    ConflictView {
                        skip_global: Some("main_window"),
                        skip_editor: None,
                        intercept_keys: &[],
                        ptt_output: None,
                    }
                )
                .combination,
            Some(ConflictOwner::Editor("edit_word"))
        );

        let editor_candidate = hotkey(vec![HotkeyModifier::Shift, HotkeyModifier::Ctrl], "F3");
        assert_eq!(
            settings
                .find_contract_conflicts(
                    &editor_candidate,
                    ConflictView {
                        skip_global: None,
                        skip_editor: Some("edit_word"),
                        intercept_keys: &[],
                        ptt_output: None,
                    }
                )
                .combination,
            Some(ConflictOwner::Global("main_window"))
        );

        // Редактор сам себе не конфликт при skip_editor, конфликтует без него.
        let own = hotkey(vec![HotkeyModifier::Ctrl], "E");
        let view = |skip_editor: Option<&'static str>| ConflictView {
            skip_global: None,
            skip_editor,
            intercept_keys: &[],
            ptt_output: None,
        };
        assert_eq!(
            settings
                .find_contract_conflicts(&own, view(Some("edit_word")))
                .combination,
            None
        );
        assert_eq!(
            settings
                .find_contract_conflicts(&own, view(Some("accent_homographs")))
                .combination,
            Some(ConflictOwner::Editor("edit_word"))
        );
    }

    /// OCR участвует как обычная глобальная привязка; локальные действия
    /// главного окна и редактора сталкиваются в обе стороны с именем
    /// владельца из другого раздела.
    #[test]
    fn contract_conflicts_cover_ocr_and_cross_scope_locals() {
        let settings = HotkeySettings::default(); // ocr_capture = Ctrl+Shift+P
        assert_eq!(
            settings
                .find_contract_conflicts(
                    &hotkey(vec![HotkeyModifier::Shift, HotkeyModifier::Ctrl], "P"),
                    ConflictView {
                        skip_global: Some("main_window"),
                        skip_editor: None,
                        intercept_keys: &[],
                        ptt_output: None,
                    }
                )
                .combination,
            Some(ConflictOwner::Global("ocr_capture"))
        );

        let mut locals = HotkeySettings::default();
        locals.editor.toggle_virtual_ptt = hotkey(vec![HotkeyModifier::Ctrl], "M");
        assert_eq!(
            locals
                .find_contract_conflicts(
                    &hotkey(vec![HotkeyModifier::Ctrl], "M"),
                    ConflictView {
                        skip_global: None,
                        skip_editor: Some("toggle_virtual_ptt"),
                        intercept_keys: &[],
                        ptt_output: None,
                    }
                )
                .combination,
            Some(ConflictOwner::Global("toggle_minimal_mode"))
        );
        // В обратную сторону: кандидат в слот toggle_minimal_mode видит
        // занятую редакторскую локальную команду.
        assert_eq!(
            locals
                .find_contract_conflicts(
                    &hotkey(vec![HotkeyModifier::Ctrl], "M"),
                    ConflictView {
                        skip_global: Some("toggle_minimal_mode"),
                        skip_editor: None,
                        intercept_keys: &[],
                        ptt_output: None,
                    }
                )
                .combination,
            Some(ConflictOwner::Editor("toggle_virtual_ptt"))
        );
    }

    /// «Перехват»: пересечение основной клавиши — независимо от модификаторов,
    /// переключателя кандидата и формы имени (`VK_61` = NumPad 1); пустой
    /// кандидат и чужие клавиши чисты.
    #[test]
    fn contract_conflicts_intercept_key_regardless_of_modifiers_and_switch() {
        let settings = HotkeySettings::default();
        let intercept_keys = ["NUMPAD1", "VK_61"];

        let view = ConflictView {
            skip_global: Some("main_window"),
            skip_editor: None,
            intercept_keys: &intercept_keys,
            ptt_output: None,
        };

        let mut disabled = hotkey(vec![HotkeyModifier::Ctrl], "NUMPAD1");
        disabled.enabled = false;
        let conflicts = settings.find_contract_conflicts(&disabled, view);
        assert_eq!(
            conflicts.intercept_key,
            Some("NUMPAD1".to_string()),
            "the intercept intersection blocks even a disabled candidate"
        );
        assert_eq!(conflicts.combination, None);

        // Форма имени не важна: VK_61 занимает тот же код NumPad 1.
        let alias_view = ConflictView {
            skip_global: Some("main_window"),
            skip_editor: None,
            intercept_keys: &["VK_61"],
            ptt_output: None,
        };
        assert_eq!(
            settings
                .find_contract_conflicts(&hotkey(vec![], "NUMPAD1"), alias_view)
                .intercept_key,
            Some("VK_61".to_string())
        );

        // Чужая клавиша и пустой кандидат чисты.
        assert!(settings
            .find_contract_conflicts(&hotkey(vec![HotkeyModifier::Ctrl], "NUMPAD2"), view)
            .is_clear());
        assert!(settings
            .find_contract_conflicts(
                &hotkey(vec![], ""),
                ConflictView {
                    skip_global: None,
                    skip_editor: None,
                    intercept_keys: &["NUMPAD1"],
                    ptt_output: None,
                }
            )
            .is_clear());
    }

    /// Выход PTT и собственный вход: совпадение сочетания отклоняется,
    /// пока PTT включён; выключенный кандидат чист; «Перехват» и PTT
    /// видны в одном результате.
    #[test]
    fn contract_conflicts_ptt_output_key() {
        let settings = HotkeySettings::default(); // approve_next_incoming = Ctrl+K
        let ptt = hotkey(vec![HotkeyModifier::Ctrl], "k");

        let view = ConflictView {
            skip_global: None,
            skip_editor: None,
            intercept_keys: &["F5"],
            ptt_output: Some(&ptt),
        };

        // Ctrl+K совпадает с выходом PTT и активным редакторским биндингом.
        let conflicts =
            settings.find_contract_conflicts(&hotkey(vec![HotkeyModifier::Ctrl], "K"), view);
        assert!(conflicts.ptt_output);
        assert!(!conflicts.is_clear());

        // Выключенный кандидат сочетание не резервирует.
        let mut disabled = hotkey(vec![HotkeyModifier::Ctrl], "K");
        disabled.enabled = false;
        let conflicts = settings.find_contract_conflicts(&disabled, view);
        assert!(!conflicts.ptt_output);
        assert_eq!(conflicts.combination, None);

        // Иное сочетание: нарушен только «Перехват».
        let conflicts = settings.find_contract_conflicts(&hotkey(vec![], "F5"), view);
        assert!(!conflicts.ptt_output);
        assert_eq!(conflicts.combination, None);
        assert_eq!(conflicts.intercept_key, Some("F5".to_string()));

        // Чистый кандидат (F11 не занята ни одной включённой привязкой).
        assert!(settings
            .find_contract_conflicts(&hotkey(vec![], "F11"), view)
            .is_clear());
    }
}

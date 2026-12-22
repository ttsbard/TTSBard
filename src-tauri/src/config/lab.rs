//! Settings of the Lab panel (TASK-130).
//!
//! The Lab hosts independent experimental features. Each future experiment
//! appends its own subsection here without touching the others; the first
//! one is the background-input sound cues. Every field carries a serde
//! default so profiles saved before the section existed load cleanly with
//! disabled cues.
//!
//! A cue's `path` may hold either a managed copy (a relative path inside the
//! data root, ROADMAP-148) or a legacy absolute path from before the managed
//! storage existed; both keep playing. `display_name` keeps the original file
//! name of a managed pick for the interface.

use serde::{Deserialize, Serialize};

use crate::config::Hotkey;

/// Managed copies of Lab sound files live under this directory relative to
/// the effective data root (`storage.data_dir` or the default root).
pub const MANAGED_SOUNDS_DIR: &str = "sounds/background-input";

/// One configurable sound cue: an independent enable switch plus a sound
/// selection. Without a path the enabled cue plays the built-in sound
/// (ROADMAP-148); with a path it plays the managed copy or the legacy file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LabSoundCue {
    #[serde(default)]
    pub enabled: bool,
    /// Absolute legacy path or a relative managed copy inside the data root.
    /// `None` / empty means the built-in sound.
    #[serde(default)]
    pub path: Option<String>,
    /// Original file name of a managed pick, shown in the interface. `None`
    /// for the built-in sound and for legacy selections.
    #[serde(default)]
    pub display_name: Option<String>,
}

impl LabSoundCue {
    /// A configured cue: enabled and pointing at a non-empty path.
    pub fn is_configured(&self) -> bool {
        self.enabled && self.path.as_deref().is_some_and(|p| !p.trim().is_empty())
    }
}

/// True when `path` addresses a managed copy: relative, inside
/// [`MANAGED_SOUNDS_DIR`], without parent traversal and with a file name.
/// Anything else (absolute legacy paths, other relatives) is not deletable
/// storage of the app.
pub fn is_managed_sound_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let candidate = std::path::Path::new(trimmed);
    if candidate.is_absolute() || candidate.file_name().is_none() {
        return false;
    }
    if candidate.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir | std::path::Component::RootDir
        )
    }) {
        return false;
    }
    let mut components = candidate.components();
    for expected in MANAGED_SOUNDS_DIR.split('/') {
        match components.next() {
            Some(c)
                if c.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(expected) => {}
            _ => return false,
        }
    }
    components.next().is_some()
}

/// Managed file name for a copied cue sound: the cue prefix, a content hash
/// and the original extension keep repeated picks of the same file stable and
/// different files apart. `hash` is an opaque lowercase hex string produced
/// by the caller.
pub fn managed_sound_file_name(cue: &str, extension: &str, hash: &str) -> String {
    let extension = extension.trim().trim_start_matches('.');
    if extension.is_empty() {
        format!("{cue}-{hash}")
    } else {
        format!("{cue}-{hash}.{extension}")
    }
}

/// Sound cues of the background-input experiment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundInputSoundSettings {
    /// «Можно печатать» — one cue after the accepted ACK and the start of
    /// key interception.
    #[serde(default)]
    pub ready: LabSoundCue,
    /// «Захват завершён» — one cue after the keyboard was released back to
    /// the game.
    #[serde(default)]
    pub done: LabSoundCue,
    /// Common volume of both session cues and the panel preview, in percent,
    /// independent of the speech volume and its switch.
    #[serde(default = "default_volume_percent")]
    pub volume_percent: u8,
}

fn default_volume_percent() -> u8 {
    100
}

impl Default for BackgroundInputSoundSettings {
    fn default() -> Self {
        Self {
            ready: LabSoundCue::default(),
            done: LabSoundCue::default(),
            volume_percent: default_volume_percent(),
        }
    }
}

impl BackgroundInputSoundSettings {
    /// Defensive volume clamp for persisted values: a hand-edited profile
    /// must not turn the lab volume into a meaningless multiplier.
    pub fn sanitized(mut self) -> Self {
        self.volume_percent = self.volume_percent.min(100);
        self
    }
}

/// «Занять очередь в разговоре» (TASK-131 / ROADMAP-149): один локальный
/// аудиоклип на профиль, который по требованию уходит в штатный тракт речи.
/// По умолчанию функция выключена и файла нет; встроенного звука нет —
/// клип всегда выбирает пользователь. Предпрослушивание идёт только в
/// локальные динамики, боевой вызов — через `PlaybackManager`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TurnTakingSettings {
    #[serde(default)]
    pub enabled: bool,
    /// Absolute legacy path or a relative managed copy inside the data root.
    /// `None` / empty means the command has no clip and stays silent.
    #[serde(default)]
    pub path: Option<String>,
    /// Original file name of a managed pick, shown in the interface. `None`
    /// for legacy selections.
    #[serde(default)]
    pub display_name: Option<String>,
}

impl TurnTakingSettings {
    /// The command can fire: enabled and pointing at a non-empty path.
    pub fn is_configured(&self) -> bool {
        self.enabled && self.path.as_deref().is_some_and(|p| !p.trim().is_empty())
    }
}

/// Experimental Push-to-Talk emulation (ROADMAP-153): hold a user-assigned
/// key or combination while combat audio plays. Off by default with no key
/// assigned, so profiles saved before the section existed load cleanly and
/// nothing is ever synthesized until the user opts in.
///
/// The combination is stored as the regular [`Hotkey`]; unlike global
/// shortcuts it is never registered with the OS — it is only synthesized via
/// `SendInput`, so the nested `enabled` flag plays no role here and the
/// section switch plus a non-empty key decide whether PTT holds.
/// `Eq` недоступен: поле `hotkey` — [`Hotkey`], который не реализует `Eq`
/// (файл `config/hotkeys.rs` вне зоны задачи), поэтому секция сравнивается
/// через `PartialEq` вместе со всем `LabSettings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VirtualPttSettings {
    #[serde(default)]
    pub enabled: bool,
    /// The PTT key or combination. Single keys (including `F13`–`F24`,
    /// `CAPSLOCK`, `RALT`, NumPad) are allowed without modifiers.
    #[serde(default = "default_virtual_ptt_hotkey")]
    pub hotkey: Hotkey,
    /// Release delay after the last combat source ends, in milliseconds,
    /// sanitized to `0..=2000`.
    #[serde(default = "default_virtual_ptt_release_delay_ms")]
    pub release_delay_ms: u32,
}

/// Unassigned PTT combination: empty, no modifiers.
fn default_virtual_ptt_hotkey() -> Hotkey {
    Hotkey {
        modifiers: Vec::new(),
        key: String::new(),
        enabled: false,
    }
}

fn default_virtual_ptt_release_delay_ms() -> u32 {
    200
}

impl Default for VirtualPttSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            hotkey: default_virtual_ptt_hotkey(),
            release_delay_ms: default_virtual_ptt_release_delay_ms(),
        }
    }
}

impl VirtualPttSettings {
    /// Defensive clamp for persisted values: a hand-edited profile must not
    /// produce a meaningless release delay.
    pub fn sanitized(mut self) -> Self {
        self.release_delay_ms = self.release_delay_ms.min(crate::virtual_ptt::RELEASE_DELAY_MS_MAX);
        self
    }

    /// A non-empty key is assigned (the combination may still be unknown to
    /// the key table — the controller then simply never presses).
    pub fn is_key_assigned(&self) -> bool {
        !self.hotkey.key.trim().is_empty()
    }
}

/// Root of the Lab panel settings. Future experiments add their own field
/// next to `background_input`, never inside it. `Eq` недоступен из-за
/// [`VirtualPttSettings`] (см. комментарий там).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LabSettings {
    #[serde(default)]
    pub background_input: BackgroundInputSoundSettings,
    #[serde(default)]
    pub turn_taking: TurnTakingSettings,
    #[serde(default)]
    pub virtual_ptt: VirtualPttSettings,
}

impl LabSettings {
    pub fn sanitized(mut self) -> Self {
        self.background_input = self.background_input.sanitized();
        self.virtual_ptt = self.virtual_ptt.sanitized();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_deserialize_defaults_both_cues_to_disabled() {
        let empty: LabSettings = serde_json::from_str("{}").unwrap();
        assert!(!empty.background_input.ready.enabled);
        assert_eq!(empty.background_input.ready.path, None);
        assert_eq!(empty.background_input.ready.display_name, None);
        assert!(!empty.background_input.done.enabled);
        // Profiles saved before the volume existed get the full default.
        assert_eq!(empty.background_input.volume_percent, 100);

        // A profile with the section but without the nested cue fields.
        let partial: LabSettings =
            serde_json::from_str(r#"{"background_input":{"ready":{"enabled":true}}}"#).unwrap();
        assert!(partial.background_input.ready.enabled);
        assert_eq!(partial.background_input.ready.path, None);
        assert!(!partial.background_input.done.enabled);
    }

    /// TASK-131: профиль без секции turn_taking (и без полей внутри неё)
    /// загружается выключенной командой без файла — никакого самопроизвольного
    /// звука и никаких занятых клавиш.
    #[test]
    fn legacy_deserialize_defaults_turn_taking_to_disabled_unassigned() {
        let empty: LabSettings = serde_json::from_str("{}").unwrap();
        assert!(!empty.turn_taking.enabled);
        assert_eq!(empty.turn_taking.path, None);
        assert_eq!(empty.turn_taking.display_name, None);
        assert!(!empty.turn_taking.is_configured());

        let partial: LabSettings =
            serde_json::from_str(r#"{"turn_taking":{"enabled":true}}"#).unwrap();
        assert!(partial.turn_taking.enabled);
        assert_eq!(partial.turn_taking.path, None);
        assert!(!partial.turn_taking.is_configured());
    }

    #[test]
    fn settings_roundtrip_preserves_both_cues() {
        let settings = LabSettings {
            background_input: BackgroundInputSoundSettings {
                ready: LabSoundCue {
                    enabled: true,
                    path: Some(r"C:\Sounds\ready.wav".to_string()),
                    display_name: None,
                },
                done: LabSoundCue {
                    enabled: false,
                    path: Some("sounds/background-input/done-1a2b3c4d5e6f7a8b.mp3".to_string()),
                    display_name: Some("done.mp3".to_string()),
                },
                volume_percent: 60,
            },
            turn_taking: TurnTakingSettings {
                enabled: true,
                path: Some("sounds/background-input/turn-taking-1a2b3c4d5e6f7a8b.wav".to_string()),
                display_name: Some("one-sec.mp3".to_string()),
            },
            virtual_ptt: VirtualPttSettings {
                enabled: true,
                hotkey: Hotkey {
                    modifiers: vec![crate::config::HotkeyModifier::Ctrl],
                    key: "F13".to_string(),
                    enabled: true,
                },
                release_delay_ms: 350,
            },
        };
        let json = serde_json::to_string(&settings).unwrap();
        let back: LabSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, settings);
    }

    /// ROADMAP-153: профиль без секции `virtual_ptt` (и без полей внутри неё)
    /// загружается выключенной функцией без назначенной клавиши и со
    /// стандартной задержкой отпускания — ничего не синтезируется.
    #[test]
    fn legacy_deserialize_defaults_virtual_ptt_to_disabled_unassigned() {
        let empty: LabSettings = serde_json::from_str("{}").unwrap();
        assert!(!empty.virtual_ptt.enabled);
        assert!(empty.virtual_ptt.hotkey.key.is_empty());
        assert!(empty.virtual_ptt.hotkey.modifiers.is_empty());
        assert!(!empty.virtual_ptt.is_key_assigned());
        assert_eq!(empty.virtual_ptt.release_delay_ms, 200);

        // Секция есть, поля частично: недостающее поле задержки — дефолт.
        let partial: LabSettings =
            serde_json::from_str(r#"{"virtual_ptt":{"enabled":true}}"#).unwrap();
        assert!(partial.virtual_ptt.enabled);
        assert!(!partial.virtual_ptt.is_key_assigned());
        assert_eq!(partial.virtual_ptt.release_delay_ms, 200);
    }

    /// Задержка отпускания при загрузке зажимается в допустимый диапазон.
    #[test]
    fn virtual_ptt_sanitizes_release_delay() {
        let mut settings = LabSettings::default();
        settings.virtual_ptt.release_delay_ms = 9999;
        assert_eq!(
            settings.clone().sanitized().virtual_ptt.release_delay_ms,
            2000
        );
        settings.virtual_ptt.release_delay_ms = 0;
        assert_eq!(
            settings.clone().sanitized().virtual_ptt.release_delay_ms,
            0
        );
        settings.virtual_ptt.release_delay_ms = 123;
        assert_eq!(settings.sanitized().virtual_ptt.release_delay_ms, 123);
    }

    #[test]
    fn configured_requires_enabled_and_non_empty_path() {
        let disabled = LabSoundCue::default();
        assert!(!disabled.is_configured());
        assert!(!LabSoundCue {
            enabled: true,
            path: None,
            display_name: None,
        }
        .is_configured());
        assert!(!LabSoundCue {
            enabled: true,
            path: Some("   ".to_string()),
            display_name: None,
        }
        .is_configured());
        assert!(LabSoundCue {
            enabled: true,
            path: Some("C:\\Sounds\\ready.wav".to_string()),
            display_name: None,
        }
        .is_configured());
    }

    #[test]
    fn managed_path_recognition_rejects_traversal_and_outside_names() {
        assert!(is_managed_sound_path(
            "sounds/background-input/ready-1a2b3c4d5e6f7a8b.wav"
        ));
        assert!(is_managed_sound_path(
            "sounds\\background-input\\done-1a2b.mp3"
        ));
        assert!(is_managed_sound_path(
            "SOUNDS/BACKGROUND-INPUT/ready-1a2b3c4d5e6f7a8b.wav"
        ));
        // Legacy absolute selections keep their old meaning.
        assert!(!is_managed_sound_path(r"C:\Sounds\ready.wav"));
        assert!(!is_managed_sound_path(""));
        assert!(!is_managed_sound_path("   "));
        assert!(!is_managed_sound_path("sounds/other/ready.wav"));
        assert!(!is_managed_sound_path("sounds/background-input"));
        assert!(!is_managed_sound_path("../sounds/background-input/x.wav"));
        assert!(!is_managed_sound_path("sounds/background-input/../x.wav"));
        assert!(!is_managed_sound_path(r"\sounds\background-input\x.wav"));
    }

    #[test]
    fn managed_file_name_keeps_extension_and_cue_prefix() {
        assert_eq!(
            managed_sound_file_name("ready", "wav", "1a2b3c4d5e6f7a8b"),
            "ready-1a2b3c4d5e6f7a8b.wav"
        );
        assert_eq!(
            managed_sound_file_name("done", ".mp3", "1a2b"),
            "done-1a2b.mp3"
        );
        assert_eq!(managed_sound_file_name("done", "  ", "1a2b"), "done-1a2b");
    }

    #[test]
    fn volume_sanitizes_out_of_range_values() {
        let mut settings = LabSettings::default();
        settings.background_input.volume_percent = 255;
        assert_eq!(
            settings.clone().sanitized().background_input.volume_percent,
            100
        );
        settings.background_input.volume_percent = 37;
        assert_eq!(settings.sanitized().background_input.volume_percent, 37);
    }
}

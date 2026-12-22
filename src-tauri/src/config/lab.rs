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

/// Root of the Lab panel settings. Future experiments add their own field
/// next to `background_input`, never inside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LabSettings {
    #[serde(default)]
    pub background_input: BackgroundInputSoundSettings,
    #[serde(default)]
    pub turn_taking: TurnTakingSettings,
}

impl LabSettings {
    pub fn sanitized(mut self) -> Self {
        self.background_input = self.background_input.sanitized();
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
        };
        let json = serde_json::to_string(&settings).unwrap();
        let back: LabSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, settings);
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

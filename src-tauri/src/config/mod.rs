//! Configuration module
//!
//! Manages all application configuration stored in %APPDATA%\ttsbard\

mod constants;
pub mod dto;
mod hotkeys;
mod lab;
mod persistence;
mod recovery;
mod settings;
mod validation;
mod windows;

pub use constants::*;
pub use dto::VbanSettingsDto;
pub use dto::{
    AllSourcesParams, AppSettingsDto, TtsProviderInfoDto, VTubeStudioSettingsDto,
    VrchatSettingsDto, VtsHotkeyInfoDto,
};
pub use hotkeys::{
    is_main_window_local_action, ptt_output_conflict_message, same_combination,
    validate_new_assignment, AssignmentRejection, AssignmentScope, ConflictOwner, ConflictView,
    EditorHotkeySettings, Hotkey, HotkeyModifier, HotkeySettings,
};
#[cfg(test)]
pub use lab::LabSoundCue;
pub use lab::{
    is_managed_sound_path, managed_sound_file_name, LabSettings, TurnTakingSettings,
    VirtualPttSettings, MANAGED_SOUNDS_DIR,
};
pub use persistence::{backup_json_copy, config_write_lock, replace_file_atomically};
pub use recovery::{
    normalize_detected_locale, normalize_detected_theme, BackupOutcome, SettingsFailureStage,
    SettingsLoadFailure,
};
pub(crate) use settings::write_default_settings;
pub use settings::{
    normalize_typing_idle_timeout_ms, validate_vrchat_host, validate_vtube_host, AiCustomSettings,
    AiDeepSeekSettings, AiOpenAiSettings, AiProviderType, AiSettings, AiZAiSettings, AppSettings,
    AudioEffectsSettings, AudioOutputFormat, AudioSettings, DspCompressorSettings,
    DspEqBandSettings, DspEqSettings, DspLimiterSettings, DspSettings, EditorRoute,
    HomographAccentorSettings, LoggingSettings, MtProxySettings, NetworkSettings,
    PiperModelSettings, ProxyMode, ProxyType, QuickEditorMode, SettingsManager, SpellSource,
    TelegramTtsSettings, Theme, TtsFallbackSettings, TwitchMode, TwitchSettings, UpdateRelease,
    VTubeStudioSettings, VTubeStudioTypingAction, VTubeStudioTypingMode, VbanSettings,
    VrchatSettings, DEFAULT_PIPER_PAUSE_MS, DEFAULT_PIPER_SENTENCE_SPLIT, PIPER_PAUSE_MS_MAX,
    PIPER_PAUSE_MS_MIN,
};
pub use validation::{is_valid_hex_color, validate_port};
pub use windows::{
    clamp_compact_size, compact_physical_bounds, CompactView, WindowsManager, WindowsSettings,
};

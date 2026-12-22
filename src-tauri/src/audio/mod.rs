//! Audio Module
//!
//! Модуль для управления аудио выводом с поддержкой двух устройств:
//! - Динамик (speaker) для обычного воспроизведения
//! - Виртуальный микрофон (virtual mic) для трансляции в другие приложения

pub mod boundary;
mod device;
pub mod dsp;
pub mod effects;
mod player;
pub mod vban;

#[cfg(test)]
pub(crate) use player::idle_cue_test_sink;
pub(crate) use player::{
    effective_output_format, init_output_settings, open_output_sink, output_format_pending,
    play_pcm_in_sink,
};

pub use boundary::{crossfade, process_boundaries, BoundaryConfig};
pub use device::{get_output_devices, get_virtual_mic_devices, OutputDeviceInfo};
pub use dsp::{process_dsp, CompressorConfig, DspConfig, EqBand, EqConfig, LimiterConfig};
pub use effects::{apply_effects, decode_audio, AudioEffects, AudioPcm};
pub use player::{
    is_obvious_virtual_output_name, open_cue_sink, open_sink_on_device, open_sink_on_device_pcm,
    play_cue_source_in_sink, play_prepared_cue_source, prepare_embedded_cue_source,
    prepare_local_cue_source, resolve_output_device, AudioPlayer, LocalCueError, OutputConfig,
    OutputDeviceStream, PreparedCueSource,
};
pub use vban::{VbanOutput, VbanPlayback, VbanPlaybackStatus, VbanSource, VbanTarget};

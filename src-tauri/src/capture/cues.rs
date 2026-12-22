//! Sound cues of background-input sessions (TASK-130).
//!
//! Both cues share one event source — the session lifecycle in
//! [`super`] — and every fire carries the session id. The decision is made
//! under the session lock at the exact lifecycle point, so a session plays
//! each cue at most once and late events of older sessions cannot trigger
//! playback.
//!
//! Every lifecycle transition invalidates the previous cue request through a
//! monotonically growing generation plus a per-request stop flag — including
//! transitions that produce no sound (a cancelled session with the other cue
//! disabled). Playback stages re-check the stop flag before opening the
//! device and right before the first audible sample, so a slow open can
//! never start sound for a cancelled request, and failures are published
//! only while the request is still current.
//!
//! Playback itself always runs on a detached thread: neither the keyboard
//! hook nor the `inner`/`transition` locks wait for audio. Errors surface as
//! a `lab-sound-cue-failed` event (shown in the Lab panel) and never break
//! the capture session. The output is resolved and validated before any
//! file or device work: the configured speaker device (or the system
//! default) — refused when it matches the virtual microphone or is an
//! obvious virtual device. Never VBAN.

use cpal::traits::DeviceTrait;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter, Manager};
use tracing::{debug, warn};

use super::{AbortReason, Phase};
use crate::audio::LocalCueError;

/// Emitted when a configured session cue could not play. `code` is a stable
/// category the frontend maps to a localized phrase.
pub const LAB_CUE_FAILED_EVENT: &str = "lab-sound-cue-failed";

/// Which cue a session lifecycle point should produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionCue {
    None,
    Ready,
    Done,
}

impl SessionCue {
    /// The ready cue sounds exactly once per session — on the accepted ACK
    /// (`Armed` → `Swallowing`). Everything before it (repeat ACK, stale
    /// session) stays silent.
    pub(crate) fn for_ack(phase_before: Phase) -> Self {
        if phase_before == Phase::Armed {
            Self::Ready
        } else {
            Self::None
        }
    }

    /// The done cue sounds only after the session had been activated (the
    /// ACK was accepted and keys were swallowed); the hook no longer owns
    /// the keyboard once the session is removed. Pre-ACK aborts (cancel,
    /// `AckTimeout`, `EditorNotReady`, `DispatcherFailed`) and app shutdown
    /// stay silent.
    pub(crate) fn for_finish(phase: Phase, reason: AbortReason) -> Self {
        let activated = matches!(phase, Phase::Swallowing | Phase::Draining);
        if activated && reason != AbortReason::Shutdown {
            Self::Done
        } else {
            Self::None
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LabCueFailurePayload {
    pub session_id: u64,
    /// `ready` or `done`.
    pub cue: &'static str,
    /// `file_unreadable`, `decode_failed`, `device_unavailable` or
    /// `virtual_mic_conflict`.
    pub code: &'static str,
}

/// Built-in cue sounds (ROADMAP-148): compiled into the binary, so an enabled
/// cue without a file selection plays immediately regardless of the working
/// directory.
const EMBEDDED_READY_WAV: &[u8] = include_bytes!("../../../sounds/lab/ready.wav");
const EMBEDDED_DONE_WAV: &[u8] = include_bytes!("../../../sounds/lab/done.wav");

/// Where one cue's sound comes from. A managed relative path resolves against
/// the effective data root; an absolute path is a legacy selection kept as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CueSoundSource {
    Embedded(&'static [u8]),
    File(String),
}

/// Validated local output for Lab sounds (session cues and the panel
/// preview).
pub struct ResolvedCueOutput {
    pub device: cpal::Device,
    pub volume: f32,
}

/// Everything a playback thread needs for one cue. The device is resolved
/// separately so the output is validated before any file work.
#[derive(Debug, Clone)]
pub struct CuePlayback {
    pub cue: &'static str,
    pub source: CueSoundSource,
}

/// Resolve a cue's sound source from the settings snapshot (pure; shared by
/// the session cues and the panel preview). A managed relative path is
/// resolved against `data_root`; missing data root keeps the relative path
/// unresolved (it will fail as unreadable rather than silently changing
/// meaning).
pub fn resolve_cue_sound_source(cue: &str, path: Option<&str>) -> CueSoundSource {
    let Some(path) = path.map(str::trim).filter(|p| !p.is_empty()) else {
        return match cue {
            "ready" => CueSoundSource::Embedded(EMBEDDED_READY_WAV),
            _ => CueSoundSource::Embedded(EMBEDDED_DONE_WAV),
        };
    };
    if crate::config::is_managed_sound_path(path) {
        if let Ok(root) = crate::paths::data_root() {
            return CueSoundSource::File(root.join(path).to_string_lossy().into_owned());
        }
    }
    CueSoundSource::File(path.to_string())
}

/// Read the desired cue settings under one short read lock of the settings
/// cache. Returns `None` only when the cue is disabled or the experiment
/// settings are missing: an enabled cue without a file selection plays the
/// built-in sound.
fn cue_settings(app: &AppHandle, cue: SessionCue) -> Option<CuePlayback> {
    let configured_cue = match cue {
        SessionCue::None => return None,
        SessionCue::Ready => "ready",
        SessionCue::Done => "done",
    };
    let state = app.try_state::<crate::state::AppState>()?;
    let cache = state.settings_cache.read();
    let sound = match cue {
        SessionCue::Ready => &cache.lab.background_input.ready,
        SessionCue::Done => &cache.lab.background_input.done,
        SessionCue::None => unreachable!("handled above"),
    };
    if !sound.enabled {
        return None;
    }
    Some(CuePlayback {
        cue: configured_cue,
        source: resolve_cue_sound_source(configured_cue, sound.path.as_deref()),
    })
}

/// Generation of the most recent cue request. A newer transition — with or
/// without sound — invalidates every older request.
static CUE_GENERATION: AtomicU64 = AtomicU64::new(0);

fn cue_stop_slot() -> &'static Mutex<Option<Arc<AtomicBool>>> {
    static SLOT: OnceLock<Mutex<Option<Arc<AtomicBool>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Begin a new cue request: the previous playback is cancelled and its
/// generation is invalidated. Called on every lifecycle transition — even
/// when this transition plays nothing (the next cue is disabled), so a long
/// ready cue cannot keep sounding after the session already ended.
fn begin_cue_request() -> (u64, Arc<AtomicBool>) {
    let generation = CUE_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let mut slot = cue_stop_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(previous) = slot.take() {
        previous.store(true, Ordering::SeqCst);
    }
    let stop = Arc::new(AtomicBool::new(false));
    *slot = Some(Arc::clone(&stop));
    (generation, stop)
}

/// Whether this generation is still the most recent cue request.
fn cue_is_current(generation: u64) -> bool {
    CUE_GENERATION.load(Ordering::SeqCst) == generation
}

/// Case-insensitive (Unicode), whitespace-tolerant comparison of resolved
/// output device names.
fn cue_output_conflicts(local_name: &str, virtual_name: &str) -> bool {
    let normalize = |name: &str| {
        name.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let local = normalize(local_name);
    let virtual_name = normalize(virtual_name);
    !local.is_empty() && local == virtual_name
}

#[derive(Clone, Copy)]
pub enum LocalSignal {
    BackgroundInput,
    TurnTakingPreview,
}

impl LocalSignal {
    fn volume(self, enabled: bool, speaker: u8, cue: u8) -> Result<f32, LocalCueError> {
        if !enabled {
            return Err(LocalCueError::SpeakerDisabled);
        }
        let gain = f32::from(speaker.min(100)) / 100.0;
        Ok(match self {
            Self::BackgroundInput => gain * (f32::from(cue.min(100)) / 100.0),
            Self::TurnTakingPreview => gain,
        })
    }
}

/// Resolve and validate the local output for Lab sounds before any playback
/// or preview (TASK-130 review): the configured speaker device (or the
/// system default) is refused when it matches the configured
/// `virtual_mic_device` or, for the system default, is an obvious virtual
/// device. A removed device or unavailable state means no sound and a
/// `device_unavailable` error — the capture itself is unaffected.
pub fn resolve_cue_output(
    app: &AppHandle,
    signal: LocalSignal,
) -> Result<ResolvedCueOutput, LocalCueError> {
    let Some(state) = app.try_state::<crate::state::AppState>() else {
        return Err(LocalCueError::DeviceUnavailable);
    };
    let (speaker_device, virtual_mic_device, volume) = {
        let cache = state.settings_cache.read();
        (
            cache.audio.speaker_device.clone(),
            cache.audio.virtual_mic_device.clone(),
            signal.volume(
                cache.audio.speaker_enabled,
                cache.audio.speaker_volume,
                cache.lab.background_input.volume_percent,
            )?,
        )
    };
    let device = crate::audio::resolve_output_device(&speaker_device, &None).map_err(|_| {
        warn!("Lab cue output device unavailable");
        LocalCueError::DeviceUnavailable
    })?;
    let device_name = device.name().unwrap_or_default();

    // The explicit configured virtual microphone: compare resolved device
    // names, so a device reorder cannot redirect the cue into the broadcast.
    if let Some(virtual_id) = virtual_mic_device
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        if let Ok(virtual_device) =
            crate::audio::resolve_output_device(&Some(virtual_id.to_string()), &None)
        {
            let virtual_name = virtual_device.name().unwrap_or_default();
            if cue_output_conflicts(&device_name, &virtual_name) {
                warn!(device_name = %device_name, "Lab cue output matches the virtual microphone; refusing to play");
                return Err(LocalCueError::VirtualMicConflict);
            }
        }
    }

    // Without an explicit local output the system default may have become an
    // obvious virtual device (device reorder): ambiguity means no sound.
    let explicit = speaker_device
        .as_deref()
        .map(str::trim)
        .is_some_and(|id| !id.is_empty());
    if !explicit && crate::audio::is_obvious_virtual_output_name(&device_name) {
        warn!(device_name = %device_name, "System default output looks virtual; refusing to play Lab cue");
        return Err(LocalCueError::VirtualMicConflict);
    }

    Ok(ResolvedCueOutput { device, volume })
}

/// Fire a session cue: resolve the configured sound, then play it on a
/// detached thread. Called only after the `inner`/`transition` locks are
/// released, so spawning never delays the ACK, the keyboard release, the
/// ended event or text submission.
pub(crate) fn fire_session_cue(app: &AppHandle, session_id: u64, cue: SessionCue) {
    let playback = cue_settings(app, cue);
    // Invalidation happens on every transition — before the configured-cue
    // check — so a silent transition still stops a still-playing cue.
    let (generation, stop) = begin_cue_request();
    let Some(playback) = playback else {
        return;
    };
    let cue_name = playback.cue;
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("lab-cue-{session_id}"))
        .spawn(move || {
            // Актуальность до запуска: переход мог произойти, пока поток ещё
            // не начал работу (задержка планирования).
            if !cue_is_current(generation) || stop.load(Ordering::SeqCst) {
                debug!(
                    session_id,
                    cue = playback.cue,
                    "Lab sound cue superseded before start"
                );
                return;
            }
            debug!(
                session_id,
                cue = playback.cue,
                "Lab sound cue playback started"
            );
            // Конечный выход проверяется до чтения файла и открытия
            // устройства: конфликт с виртуальным микрофоном или
            // недоступность не должны доходить до звука.
            let output = match resolve_cue_output(&app, LocalSignal::BackgroundInput) {
                Ok(output) => output,
                Err(LocalCueError::SpeakerDisabled) => return,
                Err(failure) => {
                    publish_cue_failure(&app, session_id, &playback, failure, generation, &stop);
                    return;
                }
            };
            let source = match &playback.source {
                CueSoundSource::File(path) => crate::audio::prepare_local_cue_source(&stop, path),
                CueSoundSource::Embedded(bytes) => {
                    crate::audio::prepare_embedded_cue_source(&stop, bytes)
                }
            };
            let source = match source {
                Ok(source) => source,
                Err(failure) => {
                    publish_cue_failure(&app, session_id, &playback, failure, generation, &stop);
                    return;
                }
            };
            match crate::audio::play_prepared_cue_source(
                &stop,
                source,
                &output.device,
                output.volume,
            ) {
                Ok(()) => debug!(session_id, cue = playback.cue, "Lab sound cue finished"),
                // Отмена/смена поколения — не ошибка: сигнал просто не звучит.
                Err(LocalCueError::Cancelled) => {
                    debug!(
                        session_id,
                        cue = playback.cue,
                        "Lab sound cue cancelled or superseded"
                    )
                }
                Err(failure) => {
                    publish_cue_failure(&app, session_id, &playback, failure, generation, &stop);
                }
            }
        });
    if let Err(error) = spawned {
        warn!(session_id, cue = cue_name, %error, "Lab cue thread unavailable");
    }
}

/// Publish a cue failure only while the request is still current: a stale or
/// cancelled request stays silent (no error into the Lab).
fn publish_cue_failure(
    app: &AppHandle,
    session_id: u64,
    playback: &CuePlayback,
    failure: LocalCueError,
    generation: u64,
    stop: &AtomicBool,
) {
    if !cue_is_current(generation) || stop.load(Ordering::SeqCst) {
        debug!(
            session_id,
            cue = playback.cue,
            code = failure.as_str(),
            "Lab sound cue failure suppressed: request superseded"
        );
        return;
    }
    warn!(
        session_id,
        cue = playback.cue,
        code = failure.as_str(),
        "Lab sound cue playback failed; capture is unaffected"
    );
    let _ = app.emit(
        LAB_CUE_FAILED_EVENT,
        LabCueFailurePayload {
            session_id,
            cue: playback.cue,
            code: failure.as_str(),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_signals_follow_speakers_and_only_background_uses_cue_gain() {
        use LocalSignal::*;
        for signal in [BackgroundInput, TurnTakingPreview] {
            assert!(matches!(
                signal.volume(false, 80, 50),
                Err(LocalCueError::SpeakerDisabled)
            ));
            assert_eq!(signal.volume(true, 0, 100).unwrap(), 0.0);
        }
        assert_eq!(BackgroundInput.volume(true, 60, 50).unwrap(), 0.3);
        assert_eq!(TurnTakingPreview.volume(true, 60, 0).unwrap(), 0.6);
    }

    use std::path::PathBuf;

    #[test]
    fn ready_cue_sounds_only_on_accepted_ack() {
        assert_eq!(SessionCue::for_ack(Phase::Armed), SessionCue::Ready);
        // A repeated ACK or a stale request can only arrive once the session
        // left the Armed phase: no second signal.
        assert_eq!(SessionCue::for_ack(Phase::Swallowing), SessionCue::None);
        assert_eq!(SessionCue::for_ack(Phase::Draining), SessionCue::None);
    }

    #[test]
    fn finish_is_silent_before_the_ack() {
        for reason in [
            AbortReason::Cancelled,
            AbortReason::AckTimeout,
            AbortReason::EditorNotReady,
            AbortReason::DispatcherFailed,
            AbortReason::QueueOverflow,
            AbortReason::Shutdown,
        ] {
            assert_eq!(
                SessionCue::for_finish(Phase::Armed, reason),
                SessionCue::None,
                "pre-ACK abort with {reason:?} must stay silent"
            );
        }
    }

    #[test]
    fn finish_sounds_once_after_activation() {
        for phase in [Phase::Swallowing, Phase::Draining] {
            for reason in [
                AbortReason::Submitted,
                AbortReason::Cancelled,
                AbortReason::ForegroundLost,
                AbortReason::TargetClosed,
                AbortReason::HeartbeatExpired,
                AbortReason::QueueOverflow,
                AbortReason::EditorNotReady,
                AbortReason::AckTimeout,
                AbortReason::DispatcherFailed,
            ] {
                assert_eq!(
                    SessionCue::for_finish(phase, reason),
                    SessionCue::Done,
                    "activated session must sound the done cue for {reason:?}"
                );
            }
        }
    }

    #[test]
    fn app_shutdown_stays_silent_even_when_activated() {
        assert_eq!(
            SessionCue::for_finish(Phase::Swallowing, AbortReason::Shutdown),
            SessionCue::None
        );
    }

    #[test]
    fn every_transition_invalidates_the_previous_request_even_a_silent_one() {
        let (gen1, stop1) = begin_cue_request();
        assert!(cue_is_current(gen1));
        assert!(!stop1.load(Ordering::SeqCst));
        // Отмена сеанса при выключенном втором сигнале — беззвучный переход,
        // но предыдущий запрос всё равно отменяется.
        let (gen2, stop2) = begin_cue_request();
        assert!(!cue_is_current(gen1), "older generation must be stale");
        assert!(cue_is_current(gen2));
        assert!(
            stop1.load(Ordering::SeqCst),
            "previous playback must be stopped"
        );
        assert!(!stop2.load(Ordering::SeqCst));
    }

    #[test]
    fn delayed_player_is_cancelled_by_a_new_session_with_disabled_next_cue() {
        let wav = write_tiny_wav_file();
        let wav = wav.to_str().expect("utf8 temp path").to_string();
        // Сеанс 1: готовность начала «задержанное» воспроизведение —
        // источник уже подготовлен, звук вот-вот пойдёт.
        let (gen1, stop1) = begin_cue_request();
        let prepared =
            crate::audio::prepare_local_cue_source(&stop1, &wav).expect("prepare ready source");
        // Сеанс завершается (Esc): второй сигнал выключен, переход
        // беззвучный, но запрос готовности инвалидируется.
        let (_gen2, stop2) = begin_cue_request();
        assert!(!cue_is_current(gen1));
        assert!(stop1.load(Ordering::SeqCst));
        // Медленное открытие устройства не может начать звучать после
        // отмены: проверка актуальности стоит перед первым слышимым сэмплом
        // (idle-sink не требует аудиоустройства).
        let sink = crate::audio::idle_cue_test_sink();
        assert_eq!(
            crate::audio::play_cue_source_in_sink(&stop1, &sink, prepared, 1.0),
            Err(LocalCueError::Cancelled)
        );
        // Новое поколение не должно быть отменено собственным запросом.
        assert!(!cue_is_current(gen1));
        assert!(!stop2.load(Ordering::SeqCst));
        let _ = std::fs::remove_file(wav);
    }

    #[test]
    fn cue_output_conflicts_by_name_ignores_case_and_padding() {
        assert!(cue_output_conflicts(
            "CABLE Input (VB-Audio Virtual Cable)",
            "cable input  (vb-audio virtual cable)"
        ));
        assert!(cue_output_conflicts(
            "  Динамики (Realtek) ",
            "динамики (realtek)"
        ));
        assert!(!cue_output_conflicts("Динамики (Realtek)", "CABLE Input"));
        assert!(!cue_output_conflicts("", ""));
    }

    #[test]
    fn enabled_cue_without_file_resolves_the_builtin_sound() {
        for (cue, source) in [
            ("ready", resolve_cue_sound_source("ready", None)),
            ("done", resolve_cue_sound_source("done", Some("   "))),
        ] {
            assert!(
                matches!(source, CueSoundSource::Embedded(_)),
                "{cue} without a path must resolve to the built-in sound"
            );
        }
    }

    #[test]
    fn legacy_absolute_paths_resolve_as_files_and_managed_paths_join_the_data_root() {
        assert_eq!(
            resolve_cue_sound_source("ready", Some(r"C:\Sounds\ready.wav")),
            CueSoundSource::File(r"C:\Sounds\ready.wav".to_string()),
            "a legacy absolute selection keeps its old meaning"
        );
        let managed = resolve_cue_sound_source(
            "done",
            Some("sounds/background-input/done-1a2b3c4d5e6f7a8b.mp3"),
        );
        match managed {
            CueSoundSource::File(path) => {
                assert!(
                    path.contains("background-input"),
                    "managed copy must resolve under the data root: {path}"
                );
            }
            other => panic!("managed path must resolve to a file, got {other:?}"),
        }
    }

    #[test]
    fn builtin_cue_sounds_decode_with_the_shared_prepare_path() {
        let stop = std::sync::atomic::AtomicBool::new(false);
        for bytes in [EMBEDDED_READY_WAV, EMBEDDED_DONE_WAV] {
            assert!(
                crate::audio::prepare_embedded_cue_source(&stop, bytes).is_ok(),
                "the compiled-in cue sound must decode"
            );
        }
    }

    #[test]
    fn every_enabled_cue_state_resolves_a_playback_source() {
        // Enabled без пути теперь звучит (встроенный звук), поэтому гейт
        // воспроизведения — только enabled. Проверяем чистое разрешение
        // источника для всех комбинаций пути.
        assert!(matches!(
            resolve_cue_sound_source("ready", Some("sounds/background-input/x.wav")),
            CueSoundSource::File(_)
        ));
    }

    #[test]
    fn unresolvable_output_device_is_refused_before_playback() {
        // Идентификатор, который не резолвится в устройство (устройство
        // отключено, ID неверен): воспроизведение не начинается, вызывающий
        // код превращает любой отказ в понятную категорию device_unavailable.
        let resolved =
            crate::audio::resolve_output_device(&Some("not-a-device-id".to_string()), &None);
        assert!(resolved.is_err(), "an unresolvable id must not resolve");
    }

    /// Минимальный валидный WAV (PCM16, моно 8 кГц, 16 сэмплов).
    fn write_tiny_wav_file() -> PathBuf {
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
        let path = std::env::temp_dir().join(format!(
            "ttsbard-lab-cue-capt-{}-{}.wav",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, &bytes).expect("write tiny wav");
        path
    }
}

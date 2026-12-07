//! IPC commands of the universal TTS fallback mode (ROADMAP-147).
//!
//! Contract: `get_tts_fallback_state`, `set_tts_fallback_settings` and
//! `request_tts_fallback_probe` all return the same [`TtsFallbackStateDto`]
//! and the `tts-fallback-changed` event carries it too (see
//! `src/ipc/ttsFallback.ts`). The form's voice check is intentionally NOT a
//! synthesis command: cloud/Telegram providers would receive the test text,
//! so voice checks stay on the existing local preview paths, outside the
//! queue.

use crate::config::{SettingsManager, TtsFallbackSettings};
use crate::ipc::{self, CommandError};
use crate::state::AppState;
use crate::tts_fallback::{FallbackCoordinator, TtsFallbackSettingsDto, TtsFallbackStateDto};
use parking_lot::Mutex;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::tts::registry::TtsProviderRegistry;

/// Managed binding of the fallback coordinator to the live settings cache and
/// provider registry. One instance serves the commands, the speech worker and
/// the event loop, so every consumer shares one countdown.
pub struct TtsFallbackServiceState(pub Arc<FallbackCoordinator>);

impl TtsFallbackServiceState {
    pub fn new(
        settings_cache: Arc<parking_lot::RwLock<crate::config::AppSettings>>,
        registry: Arc<Mutex<TtsProviderRegistry>>,
    ) -> Self {
        Self(Arc::new(FallbackCoordinator::new(settings_cache, registry)))
    }

    pub fn coordinator(&self) -> Arc<FallbackCoordinator> {
        self.0.clone()
    }
}

fn emit_state_changed(app_handle: &AppHandle, dto: &TtsFallbackStateDto) {
    let _ = app_handle.emit(ipc::tts_fallback::STATE_CHANGED_EVENT, dto);
}

fn state_error(code: &'static str, message: String) -> CommandError {
    CommandError::new(code, message, false)
}

fn build_dto(fallback: &TtsFallbackServiceState) -> TtsFallbackStateDto {
    fallback.0.build_state_dto()
}

#[tauri::command]
pub fn get_tts_fallback_state(fallback: State<'_, TtsFallbackServiceState>) -> TtsFallbackStateDto {
    build_dto(&fallback)
}

/// Persist the fallback settings, sync the runtime state and prewarm a local
/// fallback model. The countdown is reset when the mode is disabled or the
/// selected provider changes; timeout/phrase-count edits keep a running
/// countdown (only the next engagement uses the new phrase count).
#[tauri::command]
pub async fn set_tts_fallback_settings(
    app_handle: AppHandle,
    state: State<'_, AppState>,
    settings_manager: State<'_, SettingsManager>,
    fallback: State<'_, TtsFallbackServiceState>,
    settings: TtsFallbackSettingsDto,
) -> Result<TtsFallbackStateDto, CommandError> {
    let requested: TtsFallbackSettings = settings.into();
    requested
        .is_valid()
        .map_err(|e| state_error(ipc::tts_fallback::error_code::INVALID_SETTINGS, e))?;

    let previous = fallback.0.settings();

    super::persist_blocking(settings_manager.inner(), move |mgr| {
        mgr.set_tts_fallback_settings(requested)
    })
    .await
    .map_err(|e| state_error(ipc::tts_fallback::error_code::PERSISTENCE_FAILED, e))?;

    // Re-read what actually persisted (clamped canonical form) and publish it
    // to the live cache used by snapshot building.
    let persisted = settings_manager
        .load()
        .map_err(|e| {
            state_error(
                ipc::tts_fallback::error_code::PERSISTENCE_FAILED,
                format!("Failed to load settings: {e}"),
            )
        })?
        .tts
        .fallback;
    state.settings_cache.write().tts.fallback = persisted.clone();

    // Recompute the configuration fingerprint first: any change to the armed
    // pair (or enabled flag) bumps the generation, invalidating snapshot
    // plans built before the change.
    fallback.0.refresh_configuration();

    // Reset the runtime state when the mode is switched off or the fallback
    // provider changes; a pure timeout/phrase-count edit keeps the countdown.
    if (!persisted.enabled || previous.provider_id != persisted.provider_id)
        && fallback.0.service.reset_bypass()
    {
        info!("TTS fallback countdown reset by settings change");
    }

    // Prewarm a local fallback model (Piper/Pocket) so the first bypass does
    // not pay the ONNX load. Network providers prepare trivially (Ok).
    prewarm_fallback_provider_coordinator(&fallback.0, &persisted);

    let dto = build_dto(&fallback);
    emit_state_changed(&app_handle, &dto);
    Ok(dto)
}

/// «Попробовать основной следующей фразой»: the next synthesis-needing
/// phrase of the live pair attempts the primary even while the countdown is
/// running. Pure runtime flag — never persists, never sends any text.
#[tauri::command]
pub async fn request_tts_fallback_probe(
    app_handle: AppHandle,
    fallback: State<'_, TtsFallbackServiceState>,
) -> Result<TtsFallbackStateDto, CommandError> {
    fallback.0.service.request_probe();
    info!("TTS fallback probe requested");
    let dto = build_dto(&fallback);
    emit_state_changed(&app_handle, &dto);
    Ok(dto)
}

/// ROADMAP-147 review: republish the fallback DTO when the configuration
/// fingerprint changed (primary switch, catalog/readiness change, fallback
/// selection). Never holds the settings/registry locks across the emit.
pub(crate) fn notify_fallback_configuration(app_handle: &AppHandle) {
    if let Some(fallback) = app_handle.try_state::<TtsFallbackServiceState>() {
        if fallback.0.refresh_configuration() {
            let dto = fallback.0.build_state_dto();
            let _ = app_handle.emit(ipc::tts_fallback::STATE_CHANGED_EVENT, dto);
        }
    }
}

/// A confirmed manual primary switch: refresh the configuration generation,
/// reset the countdown (roadmap rule) and ALWAYS republish the DTO so a
/// ready→same_kind transition or a vanished model is visible immediately —
/// even when no bypass was running. Covers both `select_tts_provider_by_id`
/// and the legacy `set_tts_provider` (which delegates to it).
pub(crate) fn notify_primary_switch(app_handle: &AppHandle) {
    if let Some(fallback) = app_handle.try_state::<TtsFallbackServiceState>() {
        fallback.0.refresh_configuration();
        if fallback.0.service.reset_bypass() {
            info!("TTS fallback countdown reset by manual primary switch");
        }
        let dto = fallback.0.build_state_dto();
        let _ = app_handle.emit(ipc::tts_fallback::STATE_CHANGED_EVENT, dto);
    }
}

/// Prewarm the selected fallback provider off the async context (ROADMAP-147
/// prewarm seam). Local models pay their ONNX load here; other providers
/// return Ok immediately. Used by the settings command and the startup path.
pub(crate) fn prewarm_fallback_provider_coordinator(
    fallback: &FallbackCoordinator,
    settings: &TtsFallbackSettings,
) {
    if !settings.enabled {
        return;
    }
    let Some(provider_id) = settings
        .provider_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return;
    };
    let provider = {
        let registry = fallback.registry();
        let Some(entry) = registry.get(provider_id.as_str()) else {
            return;
        };
        entry.provider.clone()
    };
    // The cancellation token is never fired: prewarm lives until done, and a
    // shutdown drops the task together with the runtime.
    let cancel = CancellationToken::new();
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            let _ = cancel;
            provider.prepare()
        })
        .await;
        match result {
            Ok(Ok(())) => info!(provider_id, "TTS fallback provider prewarmed"),
            Ok(Err(e)) => warn!(provider_id, error = %e, "TTS fallback provider prewarm failed"),
            Err(e) => warn!(provider_id, error = %e, "TTS fallback prewarm task failed"),
        }
    });
}

// Helper shim removed: persistence returns through `settings_manager.load()`.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_names_match_registered_contract() {
        assert_eq!(
            ipc::tts_fallback::GET_STATE_COMMAND,
            "get_tts_fallback_state"
        );
        assert_eq!(
            ipc::tts_fallback::SET_SETTINGS_COMMAND,
            "set_tts_fallback_settings"
        );
        assert_eq!(
            ipc::tts_fallback::REQUEST_PROBE_COMMAND,
            "request_tts_fallback_probe"
        );
        assert_eq!(
            ipc::tts_fallback::STATE_CHANGED_EVENT,
            "tts-fallback-changed"
        );
        assert_eq!(
            ipc::tts_fallback::TRANSITION_EVENT,
            "tts-fallback-transition"
        );
    }
}

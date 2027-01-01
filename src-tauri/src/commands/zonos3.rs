//! IPC commands of the native ZONOS3 provider (ROADMAP-155, task 016).
//!
//! Contract surface: `zonos3_status` plus the voice store and model lifecycle
//! commands of §4, and the events of §5.2 (`zonos3-models-changed`,
//! `zonos3-runtime-changed`, `zonos3-voices-changed`). The frontend receives
//! only DTOs and stable error codes — never filesystem paths (the preview
//! reads the stored sample by `voice_id` on the backend).
//!
//! Until task 006 connects the native adapter, the model lifecycle commands
//! fail with `zonos3.native_unavailable` while the status/voice commands
//! already work: installation state, the voice store and the selection do
//! not need the engine.

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};
use tracing::{debug, info, warn};

use crate::config::SettingsManager;
use crate::ipc::CommandError;
use crate::state::AppState;
use crate::tts::registry::TtsProviderEntry;
use crate::tts::zonos3::models;
use crate::tts::zonos3::provider::{self, NATIVE_ADAPTER_AVAILABLE};
use crate::tts::zonos3::types::{LoadState, Zonos3RuntimeDto, Zonos3StatusDto, Zonos3VoiceDto};
use crate::tts::zonos3::{voices, Zonos3Error, Zonos3ErrorCode};
use crate::tts::TtsProvider;

/// §5.2: the client re-reads `zonos3_status` after this event.
pub const MODELS_CHANGED_EVENT: &str = "zonos3-models-changed";
/// §5.2: runtime load-state transitions.
pub const RUNTIME_CHANGED_EVENT: &str = "zonos3-runtime-changed";
/// §5.2: voice import/rename/delete and selection changes.
pub const VOICES_CHANGED_EVENT: &str = "zonos3-voices-changed";

/// `model-downloads.json` (the constant is private to `model_downloads.rs`;
/// the delete path only removes one record and keeps every other field
/// byte-compatible). A dedicated `model_downloads::remove_installed_record`
/// would be the cleaner API — listed for the integration owner.
const MODEL_DOWNLOADS_METADATA_FILE: &str = "model-downloads.json";

/// §5.2 runtime payload: the provider id plus the flattened runtime DTO.
#[derive(Debug, Clone, Serialize)]
struct Zonos3RuntimeChangedPayload {
    provider_id: String,
    #[serde(flatten)]
    runtime: Zonos3RuntimeDto,
}

/// §5.2 voices payload.
#[derive(Debug, Clone, Serialize)]
struct Zonos3VoicesChangedPayload {
    voices: Vec<Zonos3VoiceDto>,
    selected_voice_id: Option<String>,
}

// ── Shared helpers ──

fn zonos3_error(error: Zonos3Error) -> CommandError {
    CommandError::new(error.code().as_str(), error.message(), false)
}

fn unknown_package(package_id: &str) -> CommandError {
    CommandError::new(
        Zonos3ErrorCode::ModelNotInstalled.as_str(),
        format!("Unknown ZONOS3 package ID: {package_id}"),
        false,
    )
}

fn native_unavailable_error() -> CommandError {
    CommandError::new(
        Zonos3ErrorCode::NativeUnavailable.as_str(),
        Zonos3Error::from(Zonos3ErrorCode::NativeUnavailable).message(),
        false,
    )
}

/// Status snapshot (contract §6): cheap disk checks for the kit, the live
/// runtime slot, the voice store, the persisted selection and the main-model
/// (backbone) choices. A voice selection is reported only while its record
/// still exists in the store.
pub(crate) fn status_snapshot(state: &AppState) -> Zonos3StatusDto {
    let model = provider::model_status();
    let runtime = state.zonos3_runtime.snapshot();
    let store_root = voices::default_store_root();
    let voices_list: Vec<Zonos3VoiceDto> = store_root
        .map(|root| {
            voices::list(&root)
                .iter()
                .map(|record| voices::dto(record, &root))
                .collect()
        })
        .unwrap_or_default();
    let settings = state.settings_cache.read();
    let persisted_voice = settings.tts.zonos3.selected_voice_id.clone();
    let persisted_backbone = settings.tts.zonos3.selected_backbone.clone();
    drop(settings);
    let selected_voice_id = persisted_voice
        .filter(|voice_id| voices_list.iter().any(|voice| voice.voice_id == *voice_id));
    let backbone = provider::backbone_options_in_roots(
        &crate::paths::model_search_roots(),
        persisted_backbone.as_deref(),
    );
    Zonos3StatusDto {
        model,
        runtime,
        voices: voices_list,
        selected_voice_id,
        backbone,
    }
}

fn has_registered_provider(state: &AppState) -> bool {
    let registry = state.tts_registry.lock();
    registry
        .get(&models::provider_id())
        .is_some_and(|entry| matches!(entry.provider, TtsProvider::Zonos3(_)))
}

/// Replace the voice of the registered provider instance after a selection
/// change. No-op while the provider is not registered (working builds before
/// 006): the selection still persists in the settings.
pub(crate) fn update_registry_voice(state: &AppState) {
    let selected_voice = state
        .settings_cache
        .read()
        .tts
        .zonos3
        .selected_voice_id
        .clone();
    let provider_id = models::provider_id();
    let store_root = voices::default_store_root();
    let mut registry = state.tts_registry.lock();
    let Some(entry) = registry.get(&provider_id) else {
        return;
    };
    let TtsProvider::Zonos3(tts) = &entry.provider else {
        return;
    };
    let voice = selected_voice.filter(|voice_id| {
        voices::is_valid_voice_id(voice_id)
            && store_root
                .as_deref()
                .map(|root| voices::wav_path(root, voice_id).is_file())
                .unwrap_or(false)
    });
    let updated = tts.with_voice(voice);
    registry.add_or_replace(TtsProviderEntry {
        id: provider_id,
        display_name: models::DISPLAY_NAME.to_string(),
        provider: TtsProvider::Zonos3(Arc::new(updated)),
    });
}

fn emit_models_changed(app_handle: &AppHandle) {
    let _ = app_handle.emit(MODELS_CHANGED_EVENT, ());
}

fn emit_runtime_changed(app_handle: &AppHandle, state: &AppState) {
    let payload = Zonos3RuntimeChangedPayload {
        provider_id: models::provider_id(),
        runtime: state.zonos3_runtime.snapshot(),
    };
    let _ = app_handle.emit(RUNTIME_CHANGED_EVENT, payload);
}

fn emit_voices_changed(app_handle: &AppHandle, state: &AppState) {
    let snapshot = status_snapshot(state);
    let payload = Zonos3VoicesChangedPayload {
        voices: snapshot.voices,
        selected_voice_id: snapshot.selected_voice_id,
    };
    let _ = app_handle.emit(VOICES_CHANGED_EVENT, payload);
}

/// Persist the selection, refresh the registry instance and republish the
/// voices stream. Shared by select/delete so both keep settings, registry and
/// UI in one order.
fn persist_voice_selection(
    app_handle: &AppHandle,
    state: &AppState,
    settings_manager: &SettingsManager,
    voice_id: Option<String>,
) -> Result<(), CommandError> {
    settings_manager
        .set_zonos3_selected_voice(voice_id)
        .map_err(|error| {
            CommandError::new(
                Zonos3ErrorCode::VoicePersistenceFailed.as_str(),
                format!("Failed to persist the ZONOS3 voice selection: {error}"),
                false,
            )
        })?;
    update_registry_voice(state);
    emit_voices_changed(app_handle, state);
    // The voice identity feeds the fallback plan voice (ROADMAP-147).
    crate::commands::tts_fallback::notify_fallback_configuration(app_handle);
    Ok(())
}

// ── Status ──

/// Full status snapshot for the synthesis card and the models settings
/// section (contract §6). Also reconciles the registry registration, so a
/// kit installed between startup and now appears without a dedicated
/// refresh call (the registration itself is a cheap no-op until 006).
/// Catalog consumers are notified only when the registration actually
/// changed the provider set.
#[tauri::command]
pub async fn zonos3_status(
    app_handle: AppHandle,
    state: State<'_, AppState>,
) -> Result<Zonos3StatusDto, String> {
    let had_provider = has_registered_provider(state.inner());
    state.register_zonos3_providers();
    if had_provider != has_registered_provider(state.inner()) {
        crate::commands::emit_settings_changed(&app_handle);
        crate::commands::tts_fallback::notify_fallback_configuration(&app_handle);
        emit_models_changed(&app_handle);
    }
    Ok(status_snapshot(state.inner()))
}

// ── Voice store (§2.4, §4) ──

fn store_root_or_error() -> Result<PathBuf, CommandError> {
    voices::default_store_root().ok_or_else(|| {
        CommandError::new(
            Zonos3ErrorCode::VoicePersistenceFailed.as_str(),
            Zonos3Error::from(Zonos3ErrorCode::VoicePersistenceFailed).message(),
            false,
        )
    })
}

/// Import a WAV file as a new ZONOS3 voice. The source is only read; the
/// store keeps a validated copy under a stable `zv_` id. Never requires the
/// model (contract §4).
#[tauri::command]
pub async fn import_zonos3_voice(
    source_path: String,
    app_handle: AppHandle,
    state: State<'_, AppState>,
) -> Result<Zonos3StatusDto, CommandError> {
    let store_root = store_root_or_error()?;
    let source = PathBuf::from(&source_path);
    let record = tokio::task::spawn_blocking(move || voices::import_wav(&store_root, &source))
        .await
        .map_err(|error| {
            CommandError::new(
                Zonos3ErrorCode::VoicePersistenceFailed.as_str(),
                format!("The voice import task failed: {error}"),
                false,
            )
        })?
        .map_err(zonos3_error)?;
    info!(
        voice_id = %record.voice_id,
        "ZONOS3 voice imported"
    );
    emit_voices_changed(&app_handle, state.inner());
    Ok(status_snapshot(state.inner()))
}

/// Rename a voice (only `display_name` changes; the `voice_id` is forever).
#[tauri::command]
pub async fn rename_zonos3_voice(
    voice_id: String,
    display_name: String,
    app_handle: AppHandle,
    state: State<'_, AppState>,
) -> Result<Zonos3StatusDto, CommandError> {
    let trimmed = display_name.trim().to_string();
    if trimmed.is_empty() {
        return Err(CommandError::new(
            Zonos3ErrorCode::RuntimeFailed.as_str(),
            "The voice name must not be empty",
            false,
        ));
    }
    let store_root = store_root_or_error()?;
    let record =
        tokio::task::spawn_blocking(move || voices::rename(&store_root, &voice_id, &trimmed))
            .await
            .map_err(|error| {
                CommandError::new(
                    Zonos3ErrorCode::VoicePersistenceFailed.as_str(),
                    format!("The voice rename task failed: {error}"),
                    false,
                )
            })?
            .map_err(zonos3_error)?;
    debug!(voice_id = %record.voice_id, "ZONOS3 voice renamed");
    emit_voices_changed(&app_handle, state.inner());
    Ok(status_snapshot(state.inner()))
}

/// Delete a voice. The user's original WAV is never touched (the store keeps
/// a copy). Deleting the selected voice clears the selection (contract §7.2).
#[tauri::command]
pub async fn delete_zonos3_voice(
    voice_id: String,
    app_handle: AppHandle,
    state: State<'_, AppState>,
    settings_manager: State<'_, SettingsManager>,
) -> Result<Zonos3StatusDto, CommandError> {
    let store_root = store_root_or_error()?;
    let target_voice_id = voice_id.clone();
    tokio::task::spawn_blocking(move || voices::delete(&store_root, &target_voice_id))
        .await
        .map_err(|error| {
            CommandError::new(
                Zonos3ErrorCode::VoicePersistenceFailed.as_str(),
                format!("The voice delete task failed: {error}"),
                false,
            )
        })?
        .map_err(zonos3_error)?;

    // §7.2: a deleted selection resets so the UI asks for a new voice.
    let was_selected = state
        .settings_cache
        .read()
        .tts
        .zonos3
        .selected_voice_id
        .as_deref()
        == Some(voice_id.as_str());
    if was_selected {
        persist_voice_selection(&app_handle, state.inner(), settings_manager.inner(), None)?;
    } else {
        emit_voices_changed(&app_handle, state.inner());
    }
    info!(voice_id = %voice_id, "ZONOS3 voice deleted");
    Ok(status_snapshot(state.inner()))
}

/// Select the synthesis voice. The choice persists in the settings and is
/// applied to the registered provider instance (contract §4 `select_voice`).
#[tauri::command]
pub async fn select_zonos3_voice(
    voice_id: String,
    app_handle: AppHandle,
    state: State<'_, AppState>,
    settings_manager: State<'_, SettingsManager>,
) -> Result<Zonos3StatusDto, CommandError> {
    let store_root = store_root_or_error()?;
    let probe_voice_id = voice_id.clone();
    let exists = tokio::task::spawn_blocking(move || {
        voices::list(&store_root)
            .iter()
            .any(|record| record.voice_id == probe_voice_id)
    })
    .await
    .map_err(|error| {
        CommandError::new(
            Zonos3ErrorCode::RuntimeFailed.as_str(),
            format!("The voice list task failed: {error}"),
            false,
        )
    })?;
    if !exists {
        return Err(zonos3_error(Zonos3Error::new(
            Zonos3ErrorCode::VoiceNotFound,
            format!("select: unknown voice id {voice_id}"),
        )));
    }

    persist_voice_selection(
        &app_handle,
        state.inner(),
        settings_manager.inner(),
        Some(voice_id.clone()),
    )?;
    info!(voice_id = %voice_id, "ZONOS3 voice selected");
    Ok(status_snapshot(state.inner()))
}

/// Select the main model (backbone GGUF) of the kit (contract §4 selection
/// over a shared component). The empty value restores the stock backbone; a
/// bare file name addresses a `.gguf` in the kit's `backbone/` folder; an
/// absolute path uses an external file in place (no copy). The choice
/// persists and the engine swaps right away — unload, then a factory
/// replacement — so the next synthesis loads the chosen model without an app
/// restart. The selection persists even while the native adapter is absent
/// (like a voice selection); the swap itself only happens with the adapter.
#[tauri::command]
pub async fn select_zonos3_backbone(
    value: String,
    app_handle: AppHandle,
    state: State<'_, AppState>,
    settings_manager: State<'_, SettingsManager>,
) -> Result<Zonos3StatusDto, CommandError> {
    let trimmed = value.trim().to_string();
    let descriptor = provider::scan_kits().into_iter().next();
    let normalized = match descriptor.as_ref() {
        Some(descriptor) => provider::validate_backbone_selection(&trimmed, &descriptor.root)
            .map_err(zonos3_error)?,
        // Without a kit only "back to stock" is meaningful: an alternative
        // main model needs the kit folder to resolve.
        None if trimmed.is_empty() => None,
        None => {
            return Err(zonos3_error(Zonos3Error::from(
                Zonos3ErrorCode::ModelNotInstalled,
            )));
        }
    };

    settings_manager
        .set_zonos3_selected_backbone(normalized.clone())
        .map_err(|error| {
            CommandError::new(
                Zonos3ErrorCode::VoicePersistenceFailed.as_str(),
                format!("Failed to persist the ZONOS3 main-model selection: {error}"),
                false,
            )
        })?;

    if NATIVE_ADAPTER_AVAILABLE {
        if let Some(descriptor) = descriptor.as_ref() {
            // Unload (waits for an active synthesis) + factory replace; the
            // next synthesis lazily loads the chosen backbone.
            state
                .attach_zonos3_factory_async(descriptor)
                .await
                .map_err(zonos3_error)?;
        }
        emit_runtime_changed(&app_handle, state.inner());
    }
    info!(
        value = %trimmed,
        stock = normalized.is_none(),
        "ZONOS3 main model selected"
    );
    Ok(status_snapshot(state.inner()))
}

/// Prelisten a stored voice through the speaker. The bytes are read by
/// `voice_id` on the backend — the frontend never sees a path (012
/// requirement).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn preview_zonos3_voice(
    voice_id: String,
    speaker_device: Option<String>,
    speaker_volume: u8,
    voice_transform_enabled: bool,
    pitch: i16,
    speed: i16,
    volume: i16,
    enhance_enabled: bool,
    enhance_atten_db: f32,
    dsp_settings: Option<crate::config::DspSettings>,
) -> Result<(), CommandError> {
    let store_root = store_root_or_error()?;
    let bytes = tokio::task::spawn_blocking(move || voices::read_wav_bytes(&store_root, &voice_id))
        .await
        .map_err(|error| {
            CommandError::new(
                Zonos3ErrorCode::RuntimeFailed.as_str(),
                format!("The voice read task failed: {error}"),
                false,
            )
        })?
        .map_err(zonos3_error)?;

    super::playback::preview_bytes_with_effects(
        bytes,
        speaker_device,
        speaker_volume,
        voice_transform_enabled,
        pitch,
        speed,
        volume,
        enhance_enabled,
        enhance_atten_db,
        dsp_settings,
    )
    .await
    .map_err(|error| CommandError::new(Zonos3ErrorCode::RuntimeFailed.as_str(), error, false))
}

// ── Model lifecycle (§2.1, §2.2, §7.1) ──

/// Find the kit across the shared roots with the managed root preferred, and
/// verify it fully (existence + size + SHA-256 — the §3 pre-load check).
fn discover_verified_kit() -> Result<models::ModelDescriptor, CommandError> {
    let roots = crate::paths::model_search_roots();
    let mut best: Option<models::ModelDescriptor> = None;
    for root in &roots {
        let Some(descriptor) = models::discover_model(&root.path) else {
            continue;
        };
        let replace = match &best {
            None => true,
            Some(current) => {
                let current_managed = roots
                    .iter()
                    .find(|candidate| current.root.starts_with(&candidate.path))
                    .map(|candidate| candidate.managed)
                    .unwrap_or(false);
                !current_managed && root.managed
            }
        };
        if replace {
            best = Some(descriptor);
        }
    }
    let descriptor = best.ok_or_else(|| {
        CommandError::new(
            Zonos3ErrorCode::ModelNotInstalled.as_str(),
            Zonos3Error::from(Zonos3ErrorCode::ModelNotInstalled).message(),
            false,
        )
    })?;
    if !descriptor.assets_present() {
        return Err(CommandError::new(
            Zonos3ErrorCode::ModelIncomplete.as_str(),
            Zonos3Error::from(Zonos3ErrorCode::ModelIncomplete).message(),
            false,
        ));
    }
    Ok(descriptor)
}

/// Explicitly attach the kit to the engine slot: verify the package fully,
/// swap the factory and — when a voice is selected — run one short warm-up
/// request so the weights are resident (the PCM is discarded, nothing is
/// played). Requires the native adapter: `zonos3.native_unavailable` until
/// task 006 connects it.
#[tauri::command]
pub async fn zonos3_load_model(
    package_id: String,
    app_handle: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), CommandError> {
    if package_id != models::PACKAGE_ID {
        return Err(unknown_package(&package_id));
    }
    if !NATIVE_ADAPTER_AVAILABLE {
        return Err(native_unavailable_error());
    }
    let descriptor = discover_verified_kit()?;
    state
        .attach_zonos3_factory_async(&descriptor)
        .await
        .map_err(zonos3_error)?;

    // Warm-up: one real synthesis so the lazy load (and the engine-side
    // warmup) happen now instead of at the first spoken phrase. The result
    // PCM is dropped here — this is engine work, not speech output.
    let store_root = voices::default_store_root();
    let selected = state
        .settings_cache
        .read()
        .tts
        .zonos3
        .selected_voice_id
        .clone();
    if let (Some(store_root), Some(voice_id)) = (store_root, selected) {
        if voices::wav_path(&store_root, &voice_id).is_file() {
            let samples = tokio::task::spawn_blocking(move || {
                provider::decode_voice_samples(Some(&store_root), &voice_id)
            })
            .await
            .map_err(|error| {
                CommandError::new(
                    Zonos3ErrorCode::RuntimeFailed.as_str(),
                    format!("The warm-up task failed: {error}"),
                    false,
                )
            })?
            .map_err(zonos3_error)?;
            let job = crate::tts::zonos3::runtime::SynthesisJob {
                text: "Проверка.".to_string(),
                language: crate::tts::zonos3::text::LANGUAGE.to_string(),
                voice: samples,
                seed: None,
            };
            let result = state.zonos3_runtime.synthesize(job).await;
            debug!(
                request_id = result.request_id,
                state = ?result.state,
                "ZONOS3 warm-up request finished"
            );
        }
    }
    emit_runtime_changed(&app_handle, state.inner());
    Ok(())
}

/// Release the engine (§2.2 unload): waits for an active call, drops the
/// engine on the blocking pool and reports only after the release.
#[tauri::command]
pub async fn zonos3_unload_model(
    package_id: String,
    app_handle: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), CommandError> {
    if package_id != models::PACKAGE_ID {
        return Err(unknown_package(&package_id));
    }
    state.zonos3_runtime.unload().await.map_err(zonos3_error)?;
    info!("ZONOS3 engine unloaded by request");
    emit_runtime_changed(&app_handle, state.inner());
    Ok(())
}

/// Remove the installed kit (§7.1): a running install is cancelled first, a
/// loaded engine is unloaded (Windows keeps the gguf files mapped while the
/// engine lives), then the metadata record is cleared and the kit directory
/// removed — metadata first, so a failed file deletion leaves a `broken`
/// directory that discovery never reports as ready.
#[tauri::command]
pub async fn zonos3_delete_model(
    package_id: String,
    app_handle: AppHandle,
    state: State<'_, AppState>,
    downloads: State<'_, crate::model_downloads::ModelDownloadsState>,
) -> Result<(), CommandError> {
    if package_id != models::PACKAGE_ID {
        return Err(unknown_package(&package_id));
    }

    // §7.1: refuse while the engine is loading or generating — the files are
    // in use and the load cannot be aborted (no ABI cancel).
    let load_state = state.zonos3_runtime.load_state();
    if matches!(load_state, LoadState::Loading | LoadState::Busy) {
        return Err(CommandError::new(
            Zonos3ErrorCode::Busy.as_str(),
            Zonos3Error::from(Zonos3ErrorCode::Busy).message(),
            false,
        ));
    }

    // `delete` during an install is `cancel_install` + cleanup (§7.1).
    crate::model_downloads::model_downloads_cancel(downloads, package_id.clone()).map_err(
        |error| {
            CommandError::new(
                Zonos3ErrorCode::DownloadFailed.as_str(),
                format!("Failed to cancel the running install: {error}"),
                false,
            )
        },
    )?;

    // Release the engine before touching the files.
    state.zonos3_runtime.unload().await.map_err(zonos3_error)?;

    // Metadata record first (§7.1 order), then the files.
    remove_installed_record(&package_id).map_err(|error| {
        CommandError::new(
            Zonos3ErrorCode::VoicePersistenceFailed.as_str(),
            format!("Failed to update the model metadata: {error}"),
            false,
        )
    })?;
    // Only the managed data root is touched: the cwd root is the user's
    // working directory and is never deleted from. A data-root failure leaves
    // the kit `broken` (the record is already gone), like a failed file
    // deletion below.
    if let Ok(models_root) = crate::paths::data_root().map(|root| root.join("models")) {
        let kit_root = models::package_root(&models_root);
        match std::fs::remove_dir_all(&kit_root) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                // The record is already gone: discovery now reports the
                // leftover directory as `broken` (contract §7.1 — safe).
                warn!(
                    path = %crate::secret_log::safe_path_for_log(&kit_root),
                    error = %error,
                    "Failed to remove the ZONOS3 kit directory"
                );
            }
        }
    }

    // Registry and factory follow the kit.
    let provider_id = models::provider_id();
    {
        let mut registry = state.tts_registry.lock();
        registry.remove(&provider_id);
    }
    state.detach_zonos3_factory();

    info!(package_id = %package_id, "ZONOS3 kit deleted");
    emit_models_changed(&app_handle);
    emit_runtime_changed(&app_handle, state.inner());
    crate::commands::emit_settings_changed(&app_handle);
    crate::commands::tts_fallback::notify_fallback_configuration(&app_handle);
    Ok(())
}

/// Remove one package record from `model-downloads.json`, preserving every
/// other field byte-compatibly (the downloader owns the schema; this edits
/// only the `installed` array).
fn remove_installed_record(package_id: &str) -> Result<(), String> {
    let config_root =
        crate::paths::config_root().map_err(|error| format!("config root unavailable: {error}"))?;
    remove_installed_record_at(&config_root.join(MODEL_DOWNLOADS_METADATA_FILE), package_id)
}

/// Pure core of [`remove_installed_record`] over an explicit metadata path.
fn remove_installed_record_at(path: &std::path::Path, package_id: &str) -> Result<(), String> {
    let Ok(content) = std::fs::read_to_string(path) else {
        // No metadata: nothing to remove (manual kit or fresh install).
        return Ok(());
    };
    let mut value: serde_json::Value = serde_json::from_str(&content)
        .map_err(|error| format!("model metadata is malformed: {error}"))?;
    let Some(installed) = value.get_mut("installed").and_then(|v| v.as_array_mut()) else {
        return Ok(());
    };
    let before = installed.len();
    installed.retain(|record| record.get("id").and_then(|id| id.as_str()) != Some(package_id));
    if installed.len() == before {
        return Ok(());
    }
    let serialized = serde_json::to_vec_pretty(&value)
        .map_err(|error| format!("failed to serialize model metadata: {error}"))?;
    crate::config::replace_file_atomically(path, &serialized)
        .map_err(|error| format!("failed to write model metadata: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_record_removal_is_targeted_and_byte_safe() {
        let dir = crate::stress::packs::test_util::unique_test_root("zonos3-metadata");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(MODEL_DOWNLOADS_METADATA_FILE);
        let original = r#"{
  "schema_version": 1,
  "catalog_source_url": "https://example.invalid/catalog.json",
  "installed": [
    {"id": "zonos3-mini", "version": "r1", "installed_at": "2026-12-31T00:00:00Z"},
    {"id": "pocket-ru", "version": "r2", "installed_at": "2026-12-30T00:00:00Z"}
  ]
}"#;
        std::fs::write(&path, original).unwrap();

        remove_installed_record_at(&path, "zonos3-mini").unwrap();

        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let ids: Vec<&str> = after["installed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|record| record["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["pocket-ru"], "only the target record is removed");
        assert_eq!(after["schema_version"], 1);
        assert_eq!(
            after["catalog_source_url"], "https://example.invalid/catalog.json",
            "unknown/private metadata fields survive untouched"
        );

        // Removing an unknown package changes nothing and still succeeds.
        let before = std::fs::read_to_string(&path).unwrap();
        remove_installed_record_at(&path, "zonos3-mini-r64").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        // Missing metadata file is not an error (manual kit, fresh install).
        let empty = dir.join("absent.json");
        remove_installed_record_at(&empty, "zonos3-mini").unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_changed_payload_matches_the_contract_shape() {
        let payload = Zonos3RuntimeChangedPayload {
            provider_id: models::provider_id(),
            runtime: Zonos3RuntimeDto {
                load_state: LoadState::Busy,
                active_request_id: Some(17),
                error_code: None,
            },
        };
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["provider_id"], models::provider_id());
        assert_eq!(value["load_state"], "busy");
        assert_eq!(value["active_request_id"], 17);
        assert_eq!(value["error_code"], serde_json::Value::Null);
    }

    #[test]
    fn voices_changed_payload_matches_the_contract_shape() {
        let payload = Zonos3VoicesChangedPayload {
            voices: vec![Zonos3VoiceDto {
                voice_id: "zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ".to_string(),
                display_name: "Голос".to_string(),
                duration_seconds: 1.0,
                available: true,
            }],
            selected_voice_id: None,
        };
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["selected_voice_id"], serde_json::Value::Null);
        assert_eq!(
            value["voices"][0]["voice_id"],
            "zv_7ZZZZZZZZZZZZZZZZZZZZZZZZZ"
        );
        assert_eq!(value["voices"][0]["available"], true);
    }
}

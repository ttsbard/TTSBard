import { invoke } from '@tauri-apps/api/core'
import { normalizeCommandError } from './commandError'
import type { Zonos3StatusDto, Zonos3VoiceDto } from './zonos3Types'

/**
 * IPC client of the native ZONOS3 provider (ROADMAP-155, task 016).
 *
 * Command and event names mirror `src-tauri/src/commands/zonos3.rs`; payload
 * shapes are the contract DTOs from `./zonos3Types` (task 011). Pure
 * constants plus thin wrappers only — UI decisions stay in the card/composable
 * layer (task 015).
 */

export const ZONOS3_STATUS_COMMAND = 'zonos3_status'
export const ZONOS3_LOAD_MODEL_COMMAND = 'zonos3_load_model'
export const ZONOS3_UNLOAD_MODEL_COMMAND = 'zonos3_unload_model'
export const ZONOS3_DELETE_MODEL_COMMAND = 'zonos3_delete_model'
export const IMPORT_ZONOS3_VOICE_COMMAND = 'import_zonos3_voice'
export const RENAME_ZONOS3_VOICE_COMMAND = 'rename_zonos3_voice'
export const DELETE_ZONOS3_VOICE_COMMAND = 'delete_zonos3_voice'
export const SELECT_ZONOS3_VOICE_COMMAND = 'select_zonos3_voice'
export const SELECT_ZONOS3_BACKBONE_COMMAND = 'select_zonos3_backbone'
export const PREVIEW_ZONOS3_VOICE_COMMAND = 'preview_zonos3_voice'

export const ZONOS3_MODELS_CHANGED_EVENT = 'zonos3-models-changed'
export const ZONOS3_RUNTIME_CHANGED_EVENT = 'zonos3-runtime-changed'
export const ZONOS3_VOICES_CHANGED_EVENT = 'zonos3-voices-changed'

/** Model lifecycle arguments (`zonos3_*_model` commands). */
export interface Zonos3ModelCommandArgs {
  packageId: string
}

export async function getZonos3Status(): Promise<Zonos3StatusDto> {
  try {
    return await invoke<Zonos3StatusDto>(ZONOS3_STATUS_COMMAND)
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

export async function loadZonos3Model(packageId: string): Promise<void> {
  try {
    await invoke<void>(ZONOS3_LOAD_MODEL_COMMAND, { packageId })
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

export async function unloadZonos3Model(packageId: string): Promise<void> {
  try {
    await invoke<void>(ZONOS3_UNLOAD_MODEL_COMMAND, { packageId })
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

export async function deleteZonos3Model(packageId: string): Promise<void> {
  try {
    await invoke<void>(ZONOS3_DELETE_MODEL_COMMAND, { packageId })
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

/**
 * Import a WAV file as a new voice. The path only crosses the boundary
 * once, at import; every later operation addresses the created record by
 * its stable `voice_id`.
 */
export async function importZonos3Voice(sourcePath: string): Promise<Zonos3StatusDto> {
  try {
    return await invoke<Zonos3StatusDto>(IMPORT_ZONOS3_VOICE_COMMAND, { sourcePath })
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

export async function renameZonos3Voice(
  voiceId: string,
  displayName: string
): Promise<Zonos3StatusDto> {
  try {
    return await invoke<Zonos3StatusDto>(RENAME_ZONOS3_VOICE_COMMAND, { voiceId, displayName })
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

export async function deleteZonos3Voice(voiceId: string): Promise<Zonos3StatusDto> {
  try {
    return await invoke<Zonos3StatusDto>(DELETE_ZONOS3_VOICE_COMMAND, { voiceId })
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

export async function selectZonos3Voice(voiceId: string): Promise<Zonos3StatusDto> {
  try {
    return await invoke<Zonos3StatusDto>(SELECT_ZONOS3_VOICE_COMMAND, { voiceId })
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

/**
 * Select the main model (backbone GGUF): the empty string restores the stock
 * backbone, a bare file name addresses a kit `backbone/` `.gguf`, an absolute
 * path uses an external file in place (no copy). The engine swaps without an
 * app restart; the next synthesis loads the chosen model.
 */
export async function selectZonos3Backbone(value: string): Promise<Zonos3StatusDto> {
  try {
    return await invoke<Zonos3StatusDto>(SELECT_ZONOS3_BACKBONE_COMMAND, { value })
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

/** Prelisten playback options, mirroring `preview_audio_file`. */
export interface Zonos3VoicePreviewOptions {
  speakerDevice?: string | null
  speakerVolume: number
  voiceTransformEnabled?: boolean
  pitch?: number
  speed?: number
  volume?: number
  enhanceEnabled?: boolean
  enhanceAttenDb?: number
  dspSettings?: unknown
}

export async function previewZonos3Voice(
  voiceId: string,
  options: Zonos3VoicePreviewOptions
): Promise<void> {
  try {
    await invoke<void>(PREVIEW_ZONOS3_VOICE_COMMAND, { voiceId, ...options })
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

/** Extract the selected voice record from a status snapshot (or null). */
export function zonos3VoiceById(
  status: Zonos3StatusDto,
  voiceId: string | null
): Zonos3VoiceDto | null {
  if (!voiceId) return null
  return status.voices.find((voice) => voice.voice_id === voiceId) ?? null
}

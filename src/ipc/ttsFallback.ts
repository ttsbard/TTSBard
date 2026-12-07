import { invoke } from '@tauri-apps/api/core'
import { normalizeCommandError } from './commandError'

/**
 * ROADMAP-147 stage 3 IPC contract (agreed with the stage 2 backend task).
 * All nested DTO fields are snake_case as returned by the backend commands.
 */

export const GET_TTS_FALLBACK_STATE_COMMAND = 'get_tts_fallback_state'
export const SET_TTS_FALLBACK_SETTINGS_COMMAND = 'set_tts_fallback_settings'
export const REQUEST_TTS_FALLBACK_PROBE_COMMAND = 'request_tts_fallback_probe'
export const TTS_FALLBACK_CHANGED_EVENT = 'tts-fallback-changed'
/**
 * Semantic transition stream for the global notifications (ROADMAP-147
 * follow-up): fired only on the first engagement of a bypass and on a
 * probe-confirmed recovery. The ordinary `tts-fallback-changed` snapshot
 * stream keeps its own contract and never carries these semantics.
 */
export const TTS_FALLBACK_TRANSITION_EVENT = 'tts-fallback-transition'

export type TtsFallbackPhase =
  | 'disabled'
  | 'unconfigured'
  | 'unavailable'
  | 'same_kind'
  | 'ready'
  | 'fallback'
  | 'probing'

export interface TtsFallbackSettingsDto {
  enabled: boolean
  provider_id: string | null
  timeout_secs: number
  phrase_count: number
}

export interface TtsFallbackCandidateDto {
  id: string
  kind: string
  label: string
  voice: string
}

export interface TtsFallbackStateDto {
  settings: TtsFallbackSettingsDto
  primary_id: string | null
  candidates: TtsFallbackCandidateDto[]
  phase: TtsFallbackPhase
  remaining: number
  reason: string | null
  /** The concrete provider actually serving synthesis; set only during fallback playback. */
  active_provider_id: string | null
}

const FALLBACK_PHASES: ReadonlySet<string> = new Set<TtsFallbackPhase>([
  'disabled',
  'unconfigured',
  'unavailable',
  'same_kind',
  'ready',
  'fallback',
  'probing',
])

function isTtsFallbackSettingsDto(value: unknown): value is TtsFallbackSettingsDto {
  if (!value || typeof value !== 'object') return false
  const s = value as Record<string, unknown>
  return (
    typeof s.enabled === 'boolean' &&
    (s.provider_id === null || typeof s.provider_id === 'string') &&
    typeof s.timeout_secs === 'number' &&
    Number.isFinite(s.timeout_secs) &&
    s.timeout_secs > 0 &&
    typeof s.phrase_count === 'number' &&
    Number.isFinite(s.phrase_count) &&
    s.phrase_count > 0
  )
}

function isTtsFallbackCandidateDto(value: unknown): value is TtsFallbackCandidateDto {
  if (!value || typeof value !== 'object') return false
  const c = value as Record<string, unknown>
  return (
    typeof c.id === 'string' &&
    typeof c.kind === 'string' &&
    typeof c.label === 'string' &&
    typeof c.voice === 'string'
  )
}

export function isTtsFallbackStateDto(payload: unknown): payload is TtsFallbackStateDto {
  if (!payload || typeof payload !== 'object') return false
  const p = payload as Record<string, unknown>
  if (!isTtsFallbackSettingsDto(p.settings)) return false
  if (p.primary_id !== null && typeof p.primary_id !== 'string') return false
  if (!Array.isArray(p.candidates) || !p.candidates.every(isTtsFallbackCandidateDto)) return false
  if (typeof p.phase !== 'string' || !FALLBACK_PHASES.has(p.phase)) return false
  if (typeof p.remaining !== 'number' || !Number.isInteger(p.remaining) || p.remaining < 0) {
    return false
  }
  if (p.reason !== null && typeof p.reason !== 'string') return false
  return p.active_provider_id === null || typeof p.active_provider_id === 'string'
}

export type TtsFallbackTransitionKind = 'engaged' | 'recovered'

export interface TtsFallbackTransitionDto {
  /** Which way the synthesis flow moved. */
  kind: TtsFallbackTransitionKind
  /** Friendly label of the affected provider, when resolvable; the texts stay understandable without it. */
  provider_label: string | null
}

const TRANSITION_KINDS: ReadonlySet<string> = new Set<TtsFallbackTransitionKind>([
  'engaged',
  'recovered',
])

/**
 * Strict payload validation for the transition stream. Only a well-formed
 * payload with a known kind is accepted; malformed/unknown payloads return
 * `null` and are ignored so they can never produce a toast.
 */
export function isTtsFallbackTransitionDto(payload: unknown): payload is TtsFallbackTransitionDto {
  if (!payload || typeof payload !== 'object') return false
  const p = payload as Record<string, unknown>
  if (typeof p.kind !== 'string' || !TRANSITION_KINDS.has(p.kind)) return false
  return p.provider_label === null || typeof p.provider_label === 'string'
}

export async function getTtsFallbackState(): Promise<TtsFallbackStateDto> {
  try {
    return await invoke<TtsFallbackStateDto>(GET_TTS_FALLBACK_STATE_COMMAND)
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

export async function setTtsFallbackSettings(settings: TtsFallbackSettingsDto): Promise<TtsFallbackStateDto> {
  try {
    return await invoke<TtsFallbackStateDto>(SET_TTS_FALLBACK_SETTINGS_COMMAND, { settings })
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

export async function requestTtsFallbackProbe(): Promise<TtsFallbackStateDto> {
  try {
    return await invoke<TtsFallbackStateDto>(REQUEST_TTS_FALLBACK_PROBE_COMMAND)
  } catch (error) {
    throw normalizeCommandError(error)
  }
}

/**
 * Types and pure helpers for the native ZONOS3 card (ROADMAP-155, task 011).
 *
 * Mirrors the backend DTO contract from `src-tauri/src/tts/zonos3/types.rs`
 * (`Zonos3StatusDto`, `Zonos3RequestResultDto`) and the error codes of
 * `src-tauri/src/tts/zonos3/mod.rs`. Pure decision logic only — no Vue, IPC
 * or DOM — so it can be unit-tested. Fields are neither added nor renamed
 * without a contract change; an unknown request `state` must be treated as a
 * contract error (`tts.zonos3.status.unknown`).
 */

export type Zonos3InstallState =
  | 'missing'
  | 'installing'
  | 'installed'
  | 'installed_outdated'
  | 'broken'

export type Zonos3LoadState =
  | 'unloaded'
  | 'loading'
  | 'loaded'
  | 'busy'
  | 'unloading'
  | 'load_failed'

export type Zonos3RequestState = 'completed' | 'cancelled' | 'failed' | 'stale'

export interface Zonos3ComponentDto {
  group: string
  version: string
  present: boolean
}

export interface Zonos3ModelDto {
  package_id: string
  /** Registry ID (`local-zonos3:<package_id>`). */
  provider_id: string
  display_name: string
  language: string
  install_state: Zonos3InstallState
  outdated: boolean
  components: Zonos3ComponentDto[]
  disk_bytes: number
  error_code: string | null
}

export interface Zonos3RuntimeDto {
  load_state: Zonos3LoadState
  active_request_id: number | null
  error_code: string | null
}

export interface Zonos3VoiceDto {
  voice_id: string
  display_name: string
  duration_seconds: number
  available: boolean
}

/**
 * One selectable main-model option: the stock backbone or an alternative
 * `.gguf` (kit `backbone/` folder or an external file used in place).
 */
export interface Zonos3BackboneOptionDto {
  /**
   * Stable value sent back to `select_zonos3_backbone`: empty for the stock
   * backbone, a bare file name for a kit `.gguf`, an absolute path for an
   * external file.
   */
  value: string
  /** File stem shown in the select. */
  display_name: string
  /** `true` for the kit's stock backbone (the empty `value` option). */
  stock: boolean
  size_bytes: number
}

/** Main-model (backbone) section of the status snapshot. */
export interface Zonos3BackboneDto {
  options: Zonos3BackboneOptionDto[]
  /** Persisted selection (`null` = stock backbone). */
  selected_value: string | null
  /** `false` when the persisted selection is set but its file disappeared. */
  available: boolean
}

export interface Zonos3StatusDto {
  model: Zonos3ModelDto
  runtime: Zonos3RuntimeDto
  voices: Zonos3VoiceDto[]
  selected_voice_id: string | null
  backbone: Zonos3BackboneDto
}

export interface Zonos3RequestResultDto {
  request_id: number
  state: Zonos3RequestState
  voice_id: string
  /** Audio fields exist only in the `completed` payload (contract §6). */
  sample_rate?: number | null
  channels?: number | null
  duration_seconds?: number | null
  /** Actual seed of a terminal run; null when generation was not reached. */
  seed: number | null
  /** Set for every state except `completed`. */
  error_code: string | null
}

export type Zonos3VoiceInput =
  | { kind: 'import'; source_path: string }
  | { kind: 'voice'; voice_id: string }

/** Contract §5.1 codes, in table order; mirrored by `Zonos3ErrorCode`. */
export const ZONOS3_ERROR_CODES = [
  'zonos3.model_not_installed',
  'zonos3.model_incomplete',
  'zonos3.load_failed',
  'zonos3.native_unavailable',
  'zonos3.download_failed',
  'zonos3.hash_mismatch',
  'zonos3.disk_full',
  'zonos3.cancelled',
  'zonos3.voice_missing',
  'zonos3.voice_invalid_wav',
  'zonos3.voice_not_found',
  'zonos3.voice_persistence_failed',
  'zonos3.generation_failed',
  'zonos3.runtime_failed',
  'zonos3.text_invalid',
  'zonos3.busy',
  'zonos3.stale_request',
  'zonos3.unsupported',
] as const

export type Zonos3ErrorCode = (typeof ZONOS3_ERROR_CODES)[number]

export function isKnownZonos3ErrorCode(code: string): code is Zonos3ErrorCode {
  return (ZONOS3_ERROR_CODES as readonly string[]).includes(code)
}

const REQUEST_STATE_VALUES: readonly string[] = ['completed', 'cancelled', 'failed', 'stale']

export function isKnownZonos3RequestState(state: string): state is Zonos3RequestState {
  return REQUEST_STATE_VALUES.includes(state)
}

/** Translation key for the install state label in the model list. */
export function zonos3InstallStatusLabelKey(state: Zonos3InstallState): string {
  switch (state) {
    case 'missing':
      return 'tts.zonos3.install.missing'
    case 'installing':
      return 'tts.zonos3.install.installing'
    case 'installed':
      return 'tts.zonos3.install.installed'
    case 'installed_outdated':
      return 'tts.zonos3.install.installed_outdated'
    case 'broken':
      return 'tts.zonos3.install.broken'
    default:
      return 'tts.zonos3.install.unknown'
  }
}

/** Translation key for the in-memory engine load state label. */
export function zonos3LoadStatusLabelKey(state: Zonos3LoadState): string {
  switch (state) {
    case 'unloaded':
      return 'tts.zonos3.load.unloaded'
    case 'loading':
      return 'tts.zonos3.load.loading'
    case 'loaded':
      return 'tts.zonos3.load.loaded'
    case 'busy':
      return 'tts.zonos3.load.busy'
    case 'unloading':
      return 'tts.zonos3.load.unloading'
    case 'load_failed':
      return 'tts.zonos3.load.load_failed'
    default:
      return 'tts.zonos3.load.unknown'
  }
}

/**
 * Translation key for a terminal request state. The default branch encodes
 * the §6 rule: an unknown `state` is a contract error, not a silent label.
 */
export function zonos3RequestStateLabelKey(state: Zonos3RequestState): string {
  switch (state) {
    case 'completed':
      return 'tts.zonos3.request.completed'
    case 'cancelled':
      return 'tts.zonos3.request.cancelled'
    case 'failed':
      return 'tts.zonos3.request.failed'
    case 'stale':
      return 'tts.zonos3.request.stale'
    default:
      return 'tts.zonos3.status.unknown'
  }
}

export type Zonos3StatusKind = 'ready' | 'warning' | 'error'

/** Visual tone of the install state label. */
export function zonos3InstallStatusKind(state: Zonos3InstallState): Zonos3StatusKind {
  if (state === 'installed') return 'ready'
  if (state === 'installing' || state === 'installed_outdated') return 'warning'
  return 'error'
}

/** Selected voice record, or null when the id is unset or unknown. */
export function zonos3SelectedVoice(status: Zonos3StatusDto): Zonos3VoiceDto | null {
  if (!status.selected_voice_id) return null
  return status.voices.find((voice) => voice.voice_id === status.selected_voice_id) ?? null
}

/**
 * The backbone option matching the persisted selection, or `null` when the
 * stock model is selected (`selected_value` null/empty) or the selection has
 * no option (its file disappeared; `available` is false then).
 */
export function zonos3SelectedBackboneOption(status: Zonos3StatusDto): Zonos3BackboneOptionDto | null {
  const value = status.backbone.selected_value
  if (!value) return null
  return status.backbone.options.find((option) => option.value === value) ?? null
}

/**
 * True when the card may offer synthesis: the package is intact
 * (`installed`) and a known, available voice is selected. Runtime loading is
 * not part of the gate — the engine loads lazily on the first request — and
 * provider activation lives outside this snapshot.
 */
export function zonos3CanSynthesize(status: Zonos3StatusDto): boolean {
  const voice = zonos3SelectedVoice(status)
  return status.model.install_state === 'installed' && !!voice && voice.available
}

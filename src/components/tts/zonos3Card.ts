/**
 * Pure decision logic for the ZONOS3 synthesis card (ROADMAP-155, task 008).
 *
 * Works on the DTO contract from `src/ipc/zonos3Types.ts` (task 011). No Vue,
 * IPC or DOM here so it can be unit-tested. Event payloads arrive from the
 * backend untyped, so every merge goes through a structural guard: an
 * out-of-contract payload is ignored, never merged half-validated. Unknown
 * enum strings stay unknown labels (`tts.zonos3.*.unknown`), mirroring the
 * contract rule that an unknown request `state` is a contract error.
 */

import type {
  Zonos3BackboneDto,
  Zonos3BackboneOptionDto,
  Zonos3InstallState,
  Zonos3LoadState,
  Zonos3StatusDto,
  Zonos3VoiceDto,
} from '../../ipc/zonos3Types'

/** Visual tone shared with the local model status classes. */
export type Zonos3CardStatusKind = 'loading' | 'ready' | 'warning' | 'error'

/** True when the provider can be activated: the kit is on disk and discoverable. */
export function zonos3ProviderActivatable(state: Zonos3InstallState): boolean {
  return state === 'installed' || state === 'installed_outdated'
}

/**
 * Tone of the in-memory engine state line. `unloaded` is the normal idle
 * state, so it stays a calm secondary label rather than a warning.
 */
export function zonos3LoadStatusKind(state: Zonos3LoadState): Zonos3CardStatusKind {
  switch (state) {
    case 'loaded':
    case 'busy':
      return 'ready'
    case 'load_failed':
      return 'error'
    default:
      return 'loading'
  }
}

const LOAD_STATE_VALUES: readonly string[] = [
  'unloaded',
  'loading',
  'loaded',
  'busy',
  'unloading',
  'load_failed',
]

function isKnownZonos3LoadState(state: string): state is Zonos3LoadState {
  return LOAD_STATE_VALUES.includes(state)
}

/** Short language badge for the model row (`ru` → `RU`). */
export function zonos3LanguageBadge(language: string): { code: string; labelKey: string | null; raw: string } {
  const raw = (language ?? '').trim()
  const normalized = raw.toLowerCase()
  if (normalized === 'ru' || normalized.startsWith('ru-') || normalized === 'rus') {
    return { code: 'RU', labelKey: 'tts.zonos3.language.ru', raw }
  }
  return { code: raw ? raw.toUpperCase().slice(0, 8) : '—', labelKey: null, raw }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function asString(value: unknown): string | null {
  return typeof value === 'string' ? value : null
}

function asFiniteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

/**
 * Optional (nullable) fields must be a string when present; `undefined` is
 * tolerated because payloads may omit them. Any other type is out of
 * contract and rejects the whole payload instead of silently coalescing.
 */
function isOptionalString(value: unknown): boolean {
  return value === undefined || value === null || typeof value === 'string'
}

function isOptionalFiniteNumber(value: unknown): boolean {
  return value === undefined || value === null
    || (typeof value === 'number' && Number.isFinite(value))
}

function convertVoice(raw: unknown): Zonos3VoiceDto | null {
  if (!isRecord(raw)) return null
  const voiceId = asString(raw.voice_id)
  const displayName = asString(raw.display_name)
  const duration = asFiniteNumber(raw.duration_seconds)
  if (voiceId === null || displayName === null || duration === null) return null
  return {
    voice_id: voiceId,
    display_name: displayName,
    duration_seconds: duration,
    available: raw.available === true,
  }
}

function convertVoices(raw: unknown): Zonos3VoiceDto[] | null {
  if (!Array.isArray(raw)) return null
  const voices: Zonos3VoiceDto[] = []
  for (const entry of raw) {
    const voice = convertVoice(entry)
    if (voice === null) return null
    voices.push(voice)
  }
  return voices
}

function convertBackboneOption(raw: unknown): Zonos3BackboneOptionDto | null {
  if (!isRecord(raw)) return null
  const value = asString(raw.value)
  const displayName = asString(raw.display_name)
  const sizeBytes = asFiniteNumber(raw.size_bytes)
  if (value === null || displayName === null || sizeBytes === null) return null
  return {
    value,
    display_name: displayName,
    stock: raw.stock === true,
    size_bytes: sizeBytes,
  }
}

/**
 * Structural guard for the backbone section. `undefined` is tolerated (an
 * older backend without the section — the card falls back to an empty one);
 * a present but malformed section rejects the whole payload.
 */
function convertBackbone(raw: unknown): Zonos3BackboneDto | null {
  if (raw === undefined) {
    return { options: [], selected_value: null, available: true }
  }
  if (!isRecord(raw)) return null
  const optionsRaw = raw.options
  if (!Array.isArray(optionsRaw)) return null
  const options: Zonos3BackboneOptionDto[] = []
  for (const entry of optionsRaw) {
    const option = convertBackboneOption(entry)
    if (option === null) return null
    options.push(option)
  }
  if (!isOptionalString(raw.selected_value) || raw.available === undefined) return null
  return {
    options,
    selected_value: asString(raw.selected_value),
    available: raw.available === true,
  }
}

/**
 * Structural guard for the `zonos3_status` payload. Returns null when the
 * snapshot does not match the contract shape; the card then shows the refresh
 * error instead of rendering a half-valid state. Enum strings are not
 * narrowed: unknown values must reach the `unknown` label helpers.
 */
export function convertZonos3Status(raw: unknown): Zonos3StatusDto | null {
  if (!isRecord(raw)) return null
  const model = raw.model
  const runtime = raw.runtime
  if (!isRecord(model) || !isRecord(runtime)) return null

  const packageId = asString(model.package_id)
  const providerId = asString(model.provider_id)
  const displayName = asString(model.display_name)
  const language = asString(model.language)
  const installState = asString(model.install_state)
  const diskBytes = asFiniteNumber(model.disk_bytes)
  if (
    packageId === null
    || providerId === null
    || displayName === null
    || language === null
    || installState === null
    || diskBytes === null
  ) {
    return null
  }

  const componentsRaw = model.components
  if (!Array.isArray(componentsRaw)) return null
  const components = []
  for (const entry of componentsRaw) {
    if (!isRecord(entry)) return null
    const group = asString(entry.group)
    const version = asString(entry.version)
    if (group === null || version === null) return null
    components.push({ group, version, present: entry.present === true })
  }

  const loadState = asString(runtime.load_state)
  if (loadState === null) return null
  const voices = convertVoices(raw.voices)
  if (voices === null) return null
  const backbone = convertBackbone(raw.backbone)
  if (backbone === null) return null
  if (
    !isOptionalString(raw.selected_voice_id)
    || !isOptionalString(model.error_code)
    || !isOptionalString(runtime.error_code)
    || !isOptionalFiniteNumber(runtime.active_request_id)
  ) {
    return null
  }
  const selectedVoiceId = asString(raw.selected_voice_id)

  return {
    model: {
      package_id: packageId,
      provider_id: providerId,
      display_name: displayName,
      language,
      install_state: installState as Zonos3InstallState,
      outdated: model.outdated === true,
      components,
      disk_bytes: diskBytes,
      error_code: asString(model.error_code),
    },
    runtime: {
      load_state: loadState as Zonos3LoadState,
      active_request_id: asFiniteNumber(runtime.active_request_id),
      error_code: asString(runtime.error_code),
    },
    voices,
    selected_voice_id: selectedVoiceId,
    backbone,
  }
}

export interface Zonos3VoicesChangedPayload {
  voices: Zonos3VoiceDto[]
  selectedVoiceId: string | null
}

/** Guard for the `zonos3-voices-changed` payload ({ voices, selected_voice_id }). */
export function convertZonos3VoicesChanged(raw: unknown): Zonos3VoicesChangedPayload | null {
  if (!isRecord(raw)) return null
  if (!isOptionalString(raw.selected_voice_id)) return null
  const voices = convertVoices(raw.voices)
  if (voices === null) return null
  return { voices, selectedVoiceId: asString(raw.selected_voice_id) }
}

export interface Zonos3RuntimeChangedPayload {
  providerId: string
  loadState: Zonos3LoadState
  activeRequestId: number | null
  errorCode: string | null
}

/**
 * Guard for the `zonos3-runtime-changed` payload. An unknown `load_state` is
 * out of contract, so the event is dropped instead of guessed.
 */
export function convertZonos3RuntimeChanged(raw: unknown): Zonos3RuntimeChangedPayload | null {
  if (!isRecord(raw)) return null
  if (!isOptionalString(raw.error_code) || !isOptionalFiniteNumber(raw.active_request_id)) return null
  const providerId = asString(raw.provider_id)
  const loadState = asString(raw.load_state)
  if (providerId === null || loadState === null || !isKnownZonos3LoadState(loadState)) return null
  return {
    providerId,
    loadState,
    activeRequestId: asFiniteNumber(raw.active_request_id),
    errorCode: asString(raw.error_code),
  }
}

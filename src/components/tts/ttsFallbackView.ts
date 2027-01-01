import { t } from '../../i18n'
import type { TtsFallbackCandidateDto, TtsFallbackStateDto } from '../../ipc/ttsFallback'
import { BUILTIN_PROVIDER_ID_BY_TYPE } from '../ttsProviderVisibility'

/** Card in TtsPanel that a concrete fallback provider ID belongs to. */
export type TtsFallbackCardId =
  | 'silero'
  | 'openai'
  | 'fish'
  | 'elevenlabs'
  | 'local'
  | 'pocket'
  | 'piper'
  | 'zonos3'

const CARD_ID_BY_BUILTIN_PROVIDER: Record<string, TtsFallbackCardId> = {
  [BUILTIN_PROVIDER_ID_BY_TYPE.silero]: 'silero',
  [BUILTIN_PROVIDER_ID_BY_TYPE.openai]: 'openai',
  [BUILTIN_PROVIDER_ID_BY_TYPE.fish]: 'fish',
  [BUILTIN_PROVIDER_ID_BY_TYPE.elevenlabs]: 'elevenlabs',
  [BUILTIN_PROVIDER_ID_BY_TYPE.local]: 'local',
}

/**
 * Map a concrete provider ID (the active fallback) to its TtsPanel card.
 * Piper models share the `local-piper:` prefix, Pocket models the
 * `local-pocket:` prefix and Zonos3 kits the `local-zonos3:` prefix; unknown
 * IDs resolve through the candidate kind.
 */
export function fallbackCardIdForProvider(
  providerId: string,
  candidates: ReadonlyArray<{ id: string; kind: string }>,
): TtsFallbackCardId | null {
  const builtin = CARD_ID_BY_BUILTIN_PROVIDER[providerId]
  if (builtin) return builtin
  if (providerId.startsWith('local-pocket:')) return 'pocket'
  if (providerId.startsWith('local-piper:')) return 'piper'
  if (providerId.startsWith('local-zonos3:')) return 'zonos3'
  const kind = candidates.find(candidate => candidate.id === providerId)?.kind ?? ''
  if (kind.includes('pocket')) return 'pocket'
  if (kind.includes('piper')) return 'piper'
  return null
}

/**
 * Provider kind of the panel's current primary. The state DTO excludes the
 * primary from `candidates`, so the panel derives the kind from its own
 * active-provider view (the same registry IDs the backend uses).
 */
const KIND_BY_BUILTIN_PROVIDER: Record<string, string> = {
  [BUILTIN_PROVIDER_ID_BY_TYPE.silero]: 'silero',
  [BUILTIN_PROVIDER_ID_BY_TYPE.openai]: 'openai',
  [BUILTIN_PROVIDER_ID_BY_TYPE.fish]: 'fish',
  [BUILTIN_PROVIDER_ID_BY_TYPE.elevenlabs]: 'elevenlabs',
  [BUILTIN_PROVIDER_ID_BY_TYPE.local]: 'local',
}

export function primaryKindForProviderId(providerId: string | null | undefined): string | null {
  if (!providerId) return null
  const builtin = KIND_BY_BUILTIN_PROVIDER[providerId]
  if (builtin) return builtin
  if (providerId.startsWith('local-piper:')) return 'piper'
  if (providerId.startsWith('local-pocket:')) return 'pocket'
  if (providerId.startsWith('local-zonos3:')) return 'zonos3'
  return null
}

/**
 * The voice part of an option label. The backend reuses registry IDs as the
 * voice identity for Piper and prefixes Pocket voices with the model ID;
 * such redundant values are not shown to the user.
 */
export function candidateDisplayVoice(candidate: TtsFallbackCandidateDto): string {
  if (!candidate.voice) return ''
  if (candidate.voice === candidate.id) return ''
  if (candidate.voice.startsWith(`${candidate.id}:`)) {
    return candidate.voice.slice(candidate.id.length + 1)
  }
  return candidate.voice
}

/**
 * Engine title prefixed to concrete Piper and Pocket model labels
 * (ROADMAP-147 stage 4), e.g. «Piper — ru_RU-leonid-medium». Kind matching
 * mirrors `fallbackCardIdForProvider`. Zonos3 kits stay unprefixed: the kit
 * display name («ZONOS3-Mini») is already engine-specific.
 */
export function candidateEngineLabel(candidate: TtsFallbackCandidateDto): string | null {
  if (candidate.kind.includes('piper')) return t('tts.piper.title')
  if (candidate.kind.includes('pocket')) return t('tts.pocket.title')
  return null
}

/** Full display label of a candidate: engine, model name, then the voice. */
export function candidateDisplayLabel(candidate: TtsFallbackCandidateDto): string {
  const engine = candidateEngineLabel(candidate)
  const voice = candidateDisplayVoice(candidate)
  const base = voice ? `${candidate.label} — ${voice}` : candidate.label
  return engine ? `${engine} — ${base}` : base
}

export interface TtsFallbackSelectOption {
  /** Stable value of the `<option>`; missing choices keep the saved ID. */
  id: string
  /** Full display label, including the voice when present. */
  label: string
  /** Same kind as the primary provider: the mode suspends on this choice. */
  sameKind: boolean
  /** Saved choice that disappeared from the catalog; kept visible. */
  missing: boolean
}

/**
 * Primary descriptors the backend adds to the state payload (`primary_kind`,
 * `primary_label`, `primary_voice`) beyond the typed surface; the primary is
 * excluded from `candidates`, so the saved-choice option needs them when the
 * saved fallback equals the current primary.
 */
type StateWithPrimary = TtsFallbackStateDto & {
  primary_kind?: string | null
  primary_label?: string | null
  primary_voice?: string | null
}

/**
 * Display label of a primary descriptor, mirroring `candidateDisplayLabel`:
 * engine prefix for Piper/Pocket kinds, voice appended when displayable.
 */
function primaryDisplayLabel(state: StateWithPrimary): string | null {
  if (!state.primary_label) return null
  const engine =
    state.primary_kind?.includes('piper')
      ? t('tts.piper.title')
      : state.primary_kind?.includes('pocket')
        ? t('tts.pocket.title')
        : null
  const voice =
    state.primary_voice && state.primary_voice !== state.primary_id ? state.primary_voice : ''
  const base = voice ? `${state.primary_label} — ${voice}` : state.primary_label
  return engine ? `${engine} — ${base}` : base
}

/**
 * Options for the fallback provider select. The list contains every candidate
 * reported by the backend (the primary itself is excluded there), including
 * providers hidden in the panel via `⋯`. Candidates matching the primary kind
 * are marked so the user can see why picking them pauses the mode. A saved
 * choice that is missing from the catalog stays visible as missing — except
 * when it is the current primary itself: the backend excludes it from
 * candidates by design and reports `same_kind`, so its option is rendered
 * from the primary descriptors with the same-kind mark instead of the
 * raw-ID «unavailable» placeholder.
 */
export function fallbackSelectOptions(
  state: TtsFallbackStateDto,
  primaryKind: string | null,
): TtsFallbackSelectOption[] {
  const options: TtsFallbackSelectOption[] = state.candidates.map(candidate => ({
    id: candidate.id,
    label: candidateDisplayLabel(candidate),
    sameKind: primaryKind !== null && candidate.kind === primaryKind,
    missing: false,
  }))

  const savedId = state.settings.provider_id
  if (savedId && !options.some(option => option.id === savedId)) {
    const isPrimary = savedId === state.primary_id
    options.push({
      id: savedId,
      label: (isPrimary && primaryDisplayLabel(state)) || savedId,
      sameKind: isPrimary,
      missing: !isPrimary,
    })
  }

  return options
}

/** The option currently matching the saved fallback choice, if any. */
export function selectedFallbackOption(
  state: TtsFallbackStateDto,
  primaryKind: string | null,
): TtsFallbackSelectOption | null {
  const savedId = state.settings.provider_id
  if (!savedId) return null
  return fallbackSelectOptions(state, primaryKind).find(option => option.id === savedId) ?? null
}

/**
 * Machine-readable switch reason from the backend, mapped to a localized
 * string. Unknown keys are surfaced verbatim rather than dropped.
 */
const REASON_MESSAGE_KEYS: Record<string, string> = {
  primary_timeout: 'tts.fallback.reason.primary_timeout',
  primary_failed: 'tts.fallback.reason.primary_failed',
  text_error: 'tts.fallback.reason.text_error',
}

export function fallbackReasonText(reason: string | null): string | null {
  if (!reason) return null
  const key = REASON_MESSAGE_KEYS[reason]
  return key ? t(key) : reason
}

/** Phases in which the enabled reserve is valid: armed, serving, or probing. */
const RESERVE_VALID_PHASES: ReadonlySet<string> = new Set(['ready', 'fallback', 'probing'])

/**
 * The enabled reserve has a usable provider: its card carries the calm
 * reserve mark and stays visible even when hidden via the `⋯` menu.
 */
export function hasValidEnabledReserve(phase: string | null | undefined): boolean {
  return phase != null && RESERVE_VALID_PHASES.has(phase)
}

/**
 * A single text-specific bypass (backend reason `text_error`): the countdown
 * was not engaged, so the UI shows the reason without a remaining counter.
 */
export function isTextErrorFallback(
  state: Pick<TtsFallbackStateDto, 'phase' | 'reason'>,
): boolean {
  return state.phase === 'fallback' && state.reason === 'text_error'
}

/**
 * The early probe is offered only while countdown phrases remain before the
 * automatic probe; at zero the UI names the upcoming check instead, and a
 * text-error bypass has no countdown to spend.
 */
export function showsFallbackProbe(
  state: Pick<TtsFallbackStateDto, 'phase' | 'reason' | 'remaining'>,
): boolean {
  return state.phase === 'fallback' && state.reason !== 'text_error' && state.remaining > 0
}

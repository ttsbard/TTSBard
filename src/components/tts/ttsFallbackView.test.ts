import { describe, expect, it } from 'vitest'
import {
  candidateDisplayLabel,
  candidateDisplayVoice,
  fallbackCardIdForProvider,
  fallbackReasonText,
  fallbackSelectOptions,
  hasValidEnabledReserve,
  isTextErrorFallback,
  primaryKindForProviderId,
  selectedFallbackOption,
  showsFallbackProbe,
} from './ttsFallbackView'
import { fallbackStateFixture } from '../../test-utils/ttsFallback'

describe('fallbackCardIdForProvider', () => {
  const candidates = [
    { id: 'silero', kind: 'silero' },
    { id: 'local-pocket:shtorm', kind: 'pocket' },
    { id: 'local-piper:amy', kind: 'piper' },
  ]

  it('maps builtin provider IDs to their cards', () => {
    expect(fallbackCardIdForProvider('silero', candidates)).toBe('silero')
    expect(fallbackCardIdForProvider('openai', candidates)).toBe('openai')
    expect(fallbackCardIdForProvider('fish', candidates)).toBe('fish')
    expect(fallbackCardIdForProvider('elevenlabs', candidates)).toBe('elevenlabs')
    expect(fallbackCardIdForProvider('local-http', candidates)).toBe('local')
  })

  it('maps concrete local provider IDs by prefix', () => {
    expect(fallbackCardIdForProvider('local-pocket:shtorm', candidates)).toBe('pocket')
    expect(fallbackCardIdForProvider('local-piper:amy', candidates)).toBe('piper')
    expect(fallbackCardIdForProvider('local-zonos3:zonos3-mini', candidates)).toBe('zonos3')
  })

  it('falls back to the candidate kind for IDs without a known prefix', () => {
    expect(fallbackCardIdForProvider('pocket-extra-model', [
      { id: 'pocket-extra-model', kind: 'pocket-tts-onnx' },
    ])).toBe('pocket')
    expect(fallbackCardIdForProvider('piper-extra-model', [
      { id: 'piper-extra-model', kind: 'piper' },
    ])).toBe('piper')
  })

  it('returns null for unknown IDs without a candidate', () => {
    expect(fallbackCardIdForProvider('nope', candidates)).toBeNull()
  })
})

describe('primaryKindForProviderId', () => {
  it('maps builtin registry IDs to backend kind strings', () => {
    expect(primaryKindForProviderId('silero')).toBe('silero')
    expect(primaryKindForProviderId('openai')).toBe('openai')
    expect(primaryKindForProviderId('fish')).toBe('fish')
    expect(primaryKindForProviderId('elevenlabs')).toBe('elevenlabs')
    expect(primaryKindForProviderId('local-http')).toBe('local')
  })

  it('maps local concrete providers by prefix', () => {
    expect(primaryKindForProviderId('local-piper:amy')).toBe('piper')
    expect(primaryKindForProviderId('local-pocket:shtorm')).toBe('pocket')
    expect(primaryKindForProviderId('local-zonos3:zonos3-mini')).toBe('zonos3')
    expect(primaryKindForProviderId(null)).toBeNull()
  })
})

describe('candidateDisplayVoice', () => {
  it('keeps a real voice name', () => {
    expect(candidateDisplayVoice({ id: 'openai', kind: 'openai', label: 'OpenAI TTS', voice: 'alloy' })).toBe('alloy')
  })

  it('drops registry IDs and strips the Pocket model prefix', () => {
    expect(candidateDisplayVoice({ id: 'local-piper:amy', kind: 'piper', label: 'Amy', voice: 'local-piper:amy' })).toBe('')
    expect(candidateDisplayVoice({ id: 'local-pocket:shtorm', kind: 'pocket', label: 'Shtorm', voice: 'local-pocket:shtorm:Shtorm' })).toBe('Shtorm')
  })
})

describe('candidateDisplayLabel', () => {
  it('appends the voice only when displayable', () => {
    expect(candidateDisplayLabel({ id: 'openai', kind: 'openai', label: 'OpenAI TTS', voice: 'alloy' })).toBe('OpenAI TTS — alloy')
  })

  it('prefixes the engine name for Piper and Pocket TTS models (stage 4)', () => {
    expect(candidateDisplayLabel({ id: 'local-piper:amy', kind: 'piper', label: 'Amy', voice: 'local-piper:amy' })).toBe('Piper — Amy')
    expect(candidateDisplayLabel({ id: 'local-pocket:shtorm', kind: 'pocket', label: 'Shtorm', voice: 'Shtorm' })).toBe('Pocket TTS — Shtorm — Shtorm')
    expect(candidateDisplayLabel({ id: 'x', kind: 'pocket-tts-onnx', label: 'Extra', voice: '' })).toBe('Pocket TTS — Extra')
  })

  it('keeps the zonos3 kit label unprefixed: the kit name is engine-specific', () => {
    expect(candidateDisplayLabel({ id: 'local-zonos3:zonos3-mini', kind: 'zonos3', label: 'ZONOS3-Mini', voice: 'zv_01' })).toBe('ZONOS3-Mini — zv_01')
  })
})

describe('fallbackSelectOptions', () => {
  it('marks same-kind candidates via the primary kind and keeps the saved choice visible', () => {
    const state = fallbackStateFixture({
      primary_id: 'silero',
      candidates: [
        { id: 'openai', kind: 'silero', label: 'OpenAI', voice: 'alloy' },
        { id: 'local-pocket:shtorm', kind: 'pocket', label: 'Shtorm', voice: 'Shtorm' },
      ],
      settings: {
        enabled: true,
        // A same-kind saved choice must stay visible while the mode is paused.
        provider_id: 'openai',
        timeout_secs: 20,
        phrase_count: 3,
      },
      phase: 'same_kind',
    })

    const options = fallbackSelectOptions(state, 'silero')
    expect(options.map(option => option.id)).toEqual(['openai', 'local-pocket:shtorm'])
    expect(options.find(option => option.id === 'openai')?.sameKind).toBe(true)
    expect(options.find(option => option.id === 'local-pocket:shtorm')?.sameKind).toBe(false)
    expect(selectedFallbackOption(state, 'silero')?.id).toBe('openai')
  })

  it('marks nothing without a primary kind', () => {
    const options = fallbackSelectOptions(fallbackStateFixture(), null)
    expect(options.every(option => !option.sameKind)).toBe(true)
  })

  it('synthesizes a missing option for a saved choice that left the catalog', () => {
    const state = fallbackStateFixture({
      settings: {
        enabled: true,
        provider_id: 'gone-provider',
        timeout_secs: 20,
        phrase_count: 3,
      },
      phase: 'unavailable',
    })
    const options = fallbackSelectOptions(state, 'silero')
    const missing = options.find(option => option.id === 'gone-provider')
    expect(missing?.missing).toBe(true)
    expect(selectedFallbackOption(state, 'silero')?.id).toBe('gone-provider')
  })

  it('renders a saved choice equal to the primary from its descriptors, not as missing', () => {
    const state = fallbackStateFixture({
      primary_id: 'local-piper:ru_RU-leonid-medium',
      candidates: [
        { id: 'openai', kind: 'openai', label: 'OpenAI TTS', voice: 'alloy' },
      ],
      settings: {
        enabled: true,
        provider_id: 'local-piper:ru_RU-leonid-medium',
        timeout_secs: 20,
        phrase_count: 3,
      },
      phase: 'same_kind',
    })
    // The backend reports the primary beyond `candidates` (stage 4 DTO).
    const extended = state as typeof state & {
      primary_kind: string | null
      primary_label: string | null
      primary_voice: string | null
    }
    extended.primary_kind = 'piper'
    extended.primary_label = 'ru_RU-leonid-medium'
    extended.primary_voice = 'medium'

    const options = fallbackSelectOptions(state, 'piper')
    const saved = options.find(option => option.id === 'local-piper:ru_RU-leonid-medium')
    expect(saved?.label).toBe('Piper — ru_RU-leonid-medium — medium')
    expect(saved?.sameKind).toBe(true)
    expect(saved?.missing).toBe(false)
    // Other missing choices keep the raw-ID «unavailable» rendering.
    const gone = fallbackSelectOptions(
      fallbackStateFixture({
        settings: {
          enabled: true,
          provider_id: 'gone-provider',
          timeout_secs: 20,
          phrase_count: 3,
        },
      }),
      'silero',
    ).find(option => option.id === 'gone-provider')
    expect(gone?.missing).toBe(true)
    expect(gone?.sameKind).toBe(false)
  })

  it('includes the engine label and display voice in the option label', () => {
    const options = fallbackSelectOptions(fallbackStateFixture(), 'silero')
    expect(options.find(option => option.id === 'local-pocket:shtorm')?.label).toBe('Pocket TTS — Shtorm RU v2 Fast — Shtorm')
    expect(options.find(option => option.id === 'openai')?.label).toBe('OpenAI TTS — alloy')
  })
})

describe('fallbackReasonText', () => {
  it('maps known machine keys to localized text', () => {
    expect(fallbackReasonText('primary_timeout')).toBe('The primary attempt ran out of wait time.')
    expect(fallbackReasonText('primary_failed')).toBe('The primary attempt failed.')
    expect(fallbackReasonText('text_error')).toContain('rejected this text')
  })

  it('surfaces unknown keys verbatim and clears on null', () => {
    expect(fallbackReasonText('future_reason')).toBe('future_reason')
    expect(fallbackReasonText(null)).toBeNull()
  })
})

describe('stage 4 compact-row predicates', () => {
  it('treats ready, fallback and probing as a valid enabled reserve', () => {
    expect(hasValidEnabledReserve('ready')).toBe(true)
    expect(hasValidEnabledReserve('fallback')).toBe(true)
    expect(hasValidEnabledReserve('probing')).toBe(true)
    for (const phase of ['disabled', 'unconfigured', 'unavailable', 'same_kind', null, undefined]) {
      expect(hasValidEnabledReserve(phase), String(phase)).toBe(false)
    }
  })

  it('detects the single text-error bypass by the backend machine reason', () => {
    expect(isTextErrorFallback({ phase: 'fallback', reason: 'text_error' })).toBe(true)
    expect(isTextErrorFallback({ phase: 'fallback', reason: 'primary_timeout' })).toBe(false)
    expect(isTextErrorFallback({ phase: 'probing', reason: 'text_error' })).toBe(false)
  })

  it('offers the early probe only while countdown phrases remain (no text-error bypass)', () => {
    expect(showsFallbackProbe({ phase: 'fallback', reason: 'primary_timeout', remaining: 2 })).toBe(true)
    expect(showsFallbackProbe({ phase: 'fallback', reason: 'primary_timeout', remaining: 0 })).toBe(false)
    expect(showsFallbackProbe({ phase: 'fallback', reason: 'text_error', remaining: 3 })).toBe(false)
    expect(showsFallbackProbe({ phase: 'probing', reason: null, remaining: 3 })).toBe(false)
    expect(showsFallbackProbe({ phase: 'ready', reason: null, remaining: 3 })).toBe(false)
  })
})

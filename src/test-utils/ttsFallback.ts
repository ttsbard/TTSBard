import type { TtsFallbackStateDto } from '../ipc/ttsFallback'

/**
 * A valid stage 2 state DTO for ROADMAP-147 UI tests, matching the backend
 * semantics: candidates exclude the primary, and Piper/Pocket voice
 * identities reuse registry IDs (see candidateDisplayVoice).
 */
export function fallbackStateFixture(overrides: Partial<TtsFallbackStateDto> = {}): TtsFallbackStateDto {
  return {
    settings: { enabled: true, provider_id: 'local-pocket:shtorm', timeout_secs: 20, phrase_count: 3 },
    primary_id: 'silero',
    candidates: [
      { id: 'openai', kind: 'openai', label: 'OpenAI TTS', voice: 'alloy' },
      { id: 'local-pocket:shtorm', kind: 'pocket', label: 'Shtorm RU v2 Fast', voice: 'local-pocket:shtorm:Shtorm' },
    ],
    phase: 'ready',
    remaining: 0,
    reason: null,
    active_provider_id: null,
    ...overrides,
  }
}

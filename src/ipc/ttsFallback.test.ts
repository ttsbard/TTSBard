import { describe, expect, it } from 'vitest'
import {
  GET_TTS_FALLBACK_STATE_COMMAND,
  REQUEST_TTS_FALLBACK_PROBE_COMMAND,
  SET_TTS_FALLBACK_SETTINGS_COMMAND,
  TTS_FALLBACK_CHANGED_EVENT,
  TTS_FALLBACK_TRANSITION_EVENT,
  isTtsFallbackStateDto,
  isTtsFallbackTransitionDto,
  type TtsFallbackStateDto,
} from './ttsFallback'
import { fallbackStateFixture } from '../test-utils/ttsFallback'

describe('tts fallback IPC contract', () => {
  it('uses the agreed command and event names', () => {
    expect(GET_TTS_FALLBACK_STATE_COMMAND).toBe('get_tts_fallback_state')
    expect(SET_TTS_FALLBACK_SETTINGS_COMMAND).toBe('set_tts_fallback_settings')
    expect(REQUEST_TTS_FALLBACK_PROBE_COMMAND).toBe('request_tts_fallback_probe')
    expect(TTS_FALLBACK_CHANGED_EVENT).toBe('tts-fallback-changed')
    expect(TTS_FALLBACK_TRANSITION_EVENT).toBe('tts-fallback-transition')
  })

  it('accepts a valid transition payload with both kinds and both label shapes', () => {
    expect(isTtsFallbackTransitionDto({ kind: 'engaged', provider_label: 'Piper' })).toBe(true)
    expect(isTtsFallbackTransitionDto({ kind: 'recovered', provider_label: null })).toBe(true)
  })

  it('rejects malformed transition payloads', () => {
    expect(isTtsFallbackTransitionDto(null)).toBe(false)
    expect(isTtsFallbackTransitionDto('engaged')).toBe(false)
    expect(isTtsFallbackTransitionDto(42)).toBe(false)
    expect(isTtsFallbackTransitionDto({})).toBe(false)
    expect(isTtsFallbackTransitionDto({ kind: 'engaged' })).toBe(false)
    expect(isTtsFallbackTransitionDto({ kind: 'flying', provider_label: 'Piper' })).toBe(false)
    expect(isTtsFallbackTransitionDto({ kind: 42, provider_label: 'Piper' })).toBe(false)
    expect(isTtsFallbackTransitionDto({ kind: 'recovered', provider_label: 7 })).toBe(false)
  })

  it('accepts a valid state DTO', () => {
    expect(isTtsFallbackStateDto(fallbackStateFixture())).toBe(true)
  })

  it('accepts null optional references and every phase', () => {
    for (const phase of ['disabled', 'unconfigured', 'unavailable', 'same_kind', 'ready', 'fallback', 'probing']) {
      const state = fallbackStateFixture({
        phase: phase as TtsFallbackStateDto['phase'],
        primary_id: null,
        settings: {
          enabled: false,
          provider_id: null,
          timeout_secs: 20,
          phrase_count: 3,
        },
        reason: null,
        active_provider_id: null,
      })
      expect(isTtsFallbackStateDto(state), phase).toBe(true)
    }
  })

  it('rejects malformed payloads', () => {
    expect(isTtsFallbackStateDto(null)).toBe(false)
    expect(isTtsFallbackStateDto('state')).toBe(false)
    expect(isTtsFallbackStateDto(fallbackStateFixture({ phase: 'unknown' as never }))).toBe(false)
    expect(isTtsFallbackStateDto(fallbackStateFixture({ remaining: -1 }))).toBe(false)
    expect(isTtsFallbackStateDto(fallbackStateFixture({ remaining: 1.5 }))).toBe(false)
    expect(isTtsFallbackStateDto(fallbackStateFixture({ reason: 5 as never }))).toBe(false)
    expect(isTtsFallbackStateDto(fallbackStateFixture({ primary_id: 3 as never }))).toBe(false)
    expect(isTtsFallbackStateDto(fallbackStateFixture({ candidates: [{ id: 1, kind: '', label: '', voice: '' }] } as never))).toBe(false)
    expect(isTtsFallbackStateDto(fallbackStateFixture({ settings: { enabled: 'yes' } as never }))).toBe(false)
    expect(
      isTtsFallbackStateDto(
        fallbackStateFixture({ settings: { enabled: true, provider_id: null, timeout_secs: 0, phrase_count: 3 } }),
      ),
    ).toBe(false)
  })
})

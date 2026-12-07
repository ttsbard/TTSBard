import { describe, expect, it } from 'vitest'
import {
  isFallbackUsedRow,
  isPlaybackActivityDto,
  isSpeechQueueStateDto,
  type ActivityRow,
  type JobDto,
} from '../../src-playback/speechQueue'

function jobFixture(overrides: Partial<JobDto> = {}): JobDto {
  return {
    job_id: 'job-1',
    original_text: 'Привет',
    spoken_text: null,
    status: 'playing',
    error: null,
    attempt: 1,
    created_at_ms: 1_700_000_000_000,
    last_activity_at_ms: 1_700_000_000_500,
    source: 'editor',
    ...overrides,
  }
}

describe('speech queue job fallback fields (ROADMAP-147)', () => {
  it('accepts jobs without the optional fallback fields', () => {
    expect(isSpeechQueueStateDto({ jobs: [jobFixture()] })).toBe(true)
  })

  it('accepts nullable actual_provider_id and fallback_used', () => {
    const job = jobFixture({ actual_provider_id: null, fallback_used: null })
    expect(isSpeechQueueStateDto({ jobs: [job] })).toBe(true)
  })

  it('accepts a job served through the fallback', () => {
    const job = jobFixture({ actual_provider_id: 'local-pocket:shtorm', fallback_used: true })
    expect(isSpeechQueueStateDto({ jobs: [job] })).toBe(true)
  })

  it('rejects wrong field types', () => {
    expect(isSpeechQueueStateDto({ jobs: [jobFixture({ actual_provider_id: 5 as never })] })).toBe(false)
    expect(isSpeechQueueStateDto({ jobs: [jobFixture({ fallback_used: 'yes' as never })] })).toBe(false)
  })

  it('isFallbackUsedRow is true only for an explicit true', () => {
    const row = (overrides: Partial<ActivityRow>) => ({
      id: 'row-1',
      job_id: 'job-1',
      original_text: 'Привет',
      spoken_text: null,
      status: 'playing',
      error: null,
      attempt: 1,
      created_at_ms: 1,
      last_activity_at_ms: 2,
      is_current: true,
      can_replay: false,
      ...overrides,
    }) as ActivityRow

    expect(isFallbackUsedRow(row({ fallback_used: true }))).toBe(true)
    expect(isFallbackUsedRow(row({ fallback_used: false }))).toBe(false)
    expect(isFallbackUsedRow(row({ fallback_used: null }))).toBe(false)
    expect(isFallbackUsedRow(row({}))).toBe(false)
  })

  it('activity rows tolerate the optional field', () => {
    const row = {
      id: 'row-1',
      job_id: 'job-1',
      original_text: 'Привет',
      spoken_text: null,
      status: 'completed',
      error: null,
      attempt: 1,
      created_at_ms: 1,
      last_activity_at_ms: 2,
      is_current: false,
      can_replay: true,
      fallback_used: true,
    }
    expect(isPlaybackActivityDto({ rows: [row] })).toBe(true)
    expect(isPlaybackActivityDto({ rows: [{ ...row, fallback_used: 'bad' }] })).toBe(false)
  })
})

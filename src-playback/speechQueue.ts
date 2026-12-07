import { t } from '../src/i18n'

export type JobStatus =
  | 'queued'
  | 'generating'
  | 'ready'
  | 'playing'
  | 'completed'
  | 'failed'
  | 'cancelled'

export type SubmissionSource = 'editor' | 'server' | 'ocr'

export interface JobDto {
  job_id: string
  original_text: string
  spoken_text: string | null
  status: JobStatus
  error: string | null
  attempt: number
  created_at_ms: number
  last_activity_at_ms: number
  source: SubmissionSource
  /** ROADMAP-147: provider that actually served the attempt (absent/null when the primary did). */
  actual_provider_id?: string | null
  /** ROADMAP-147: playback of this job started through the fallback provider. */
  fallback_used?: boolean | null
}

export interface SpeechQueueStateDto {
  jobs: JobDto[]
}

export type PlaybackStatus = 'Idle' | 'Playing' | 'Paused' | 'Stopped'

export function statusLabel(status: JobStatus): string {
  return t(`playback.status.${status}`)
}

export function effectiveStatus(
  jobStatus: JobStatus,
  playbackStatus: PlaybackStatus,
): string {
  if (jobStatus === 'playing' && playbackStatus === 'Paused') {
    return t('playback.status.paused')
  }
  return statusLabel(jobStatus)
}

const VALID_STATUSES: ReadonlySet<string> = new Set([
  'queued',
  'generating',
  'ready',
  'playing',
  'completed',
  'failed',
  'cancelled',
])

const VALID_SOURCES: ReadonlySet<string> = new Set(['editor', 'server', 'ocr'])

function isJobStatus(s: unknown): s is JobStatus {
  return typeof s === 'string' && VALID_STATUSES.has(s)
}

function isSubmissionSource(s: unknown): s is SubmissionSource {
  return typeof s === 'string' && VALID_SOURCES.has(s)
}

function isOptionalString(value: unknown): boolean {
  return value === undefined || value === null || typeof value === 'string'
}

function isOptionalBoolean(value: unknown): boolean {
  return value === undefined || value === null || typeof value === 'boolean'
}

function isJobDto(job: unknown): job is JobDto {
  if (!job || typeof job !== 'object') return false
  const j = job as Record<string, unknown>
  return (
    typeof j.job_id === 'string' &&
    typeof j.original_text === 'string' &&
    (j.spoken_text === null || typeof j.spoken_text === 'string') &&
    isJobStatus(j.status) &&
    (j.error === null || typeof j.error === 'string') &&
    typeof j.attempt === 'number' &&
    Number.isInteger(j.attempt) &&
    j.attempt >= 1 &&
    typeof j.created_at_ms === 'number' &&
    Number.isFinite(j.created_at_ms) &&
    typeof j.last_activity_at_ms === 'number' &&
    Number.isFinite(j.last_activity_at_ms) &&
    isSubmissionSource(j.source) &&
    isOptionalString(j.actual_provider_id) &&
    isOptionalBoolean(j.fallback_used)
  )
}

export function isSpeechQueueStateDto(
  payload: unknown,
): payload is SpeechQueueStateDto {
  if (!payload || typeof payload !== 'object') return false
  const p = payload as Record<string, unknown>
  if (!Array.isArray(p.jobs)) return false
  return p.jobs.every(isJobDto)
}

export interface JobActions {
  canRetry: boolean
  canSkip: boolean
  canCancel: boolean
  canRestore: boolean
}

export function jobActions(job: JobDto): JobActions {
  return {
    canRetry: job.status === 'failed',
    canSkip: job.status === 'failed',
    canCancel: job.status === 'queued' || job.status === 'ready' || job.status === 'generating',
    canRestore: job.status === 'cancelled' && job.error === null,
  }
}

export function isRetryAllowed(job: JobDto): boolean {
  return job.status === 'failed'
}

export function isSkipAllowed(job: JobDto): boolean {
  return job.status === 'failed'
}

export function isCancelAllowed(job: JobDto): boolean {
  return job.status === 'queued' || job.status === 'ready' || job.status === 'generating'
}

export function isRestoreAllowed(job: JobDto): boolean {
  return job.status === 'cancelled' && job.error === null
}

// ── Unified activity list ──

export type ActivityStatus =
  | 'queued'
  | 'generating'
  | 'ready'
  | 'playing'
  | 'paused'
  | 'stopped'
  | 'completed'
  | 'replay_queued'
  | 'failed'
  | 'cancelled'
  | 'idle'

export interface ActivityRow {
  id: string
  job_id: string | null
  original_text: string
  spoken_text: string | null
  status: ActivityStatus
  error: string | null
  attempt: number
  created_at_ms: number
  last_activity_at_ms: number
  is_current: boolean
  can_replay: boolean
  /** ROADMAP-147: playback started through the fallback provider. */
  fallback_used?: boolean | null
}

export interface PlaybackActivityDto {
  rows: ActivityRow[]
}

const VALID_ACTIVITY_STATUSES: ReadonlySet<string> = new Set([
  'queued',
  'generating',
  'ready',
  'playing',
  'paused',
  'stopped',
  'completed',
  'replay_queued',
  'failed',
  'cancelled',
  'idle',
])

function isActivityStatus(s: unknown): s is ActivityStatus {
  return typeof s === 'string' && VALID_ACTIVITY_STATUSES.has(s)
}

function isActivityRow(row: unknown): row is ActivityRow {
  if (!row || typeof row !== 'object') return false
  const r = row as Record<string, unknown>
  return (
    typeof r.id === 'string' &&
    (r.job_id === null || typeof r.job_id === 'string') &&
    typeof r.original_text === 'string' &&
    (r.spoken_text === null || typeof r.spoken_text === 'string') &&
    isActivityStatus(r.status) &&
    (r.error === null || typeof r.error === 'string') &&
    typeof r.attempt === 'number' &&
    Number.isInteger(r.attempt) &&
    r.attempt >= 1 &&
    typeof r.created_at_ms === 'number' &&
    Number.isFinite(r.created_at_ms) &&
    typeof r.last_activity_at_ms === 'number' &&
    Number.isFinite(r.last_activity_at_ms) &&
    typeof r.is_current === 'boolean' &&
    typeof r.can_replay === 'boolean' &&
    isOptionalBoolean(r.fallback_used)
  )
}

/** True when the row's playback is known to have started through the fallback. */
export function isFallbackUsedRow(
  row: Pick<ActivityRow, 'fallback_used'>,
): boolean {
  return row.fallback_used === true
}

export function isPlaybackActivityDto(
  payload: unknown,
): payload is PlaybackActivityDto {
  if (!payload || typeof payload !== 'object') return false
  const p = payload as Record<string, unknown>
  if (!Array.isArray(p.rows)) return false
  return p.rows.every(isActivityRow)
}

export interface ActivityActions {
  canPause: boolean
  canResume: boolean
  canStop: boolean
  canRestart: boolean
  canReplay: boolean
  canRetry: boolean
  canSkip: boolean
  canCancel: boolean
  canRestore: boolean
}

export function activityActions(row: ActivityRow): ActivityActions {
  switch (row.status) {
    case 'playing':
      return {
        canPause: true,
        canResume: false,
        canStop: true,
        canRestart: true,
        canReplay: false,
        canRetry: false,
        canSkip: false,
        canCancel: false,
        canRestore: false,
      }
    case 'paused':
      return {
        canPause: false,
        canResume: true,
        canStop: true,
        canRestart: true,
        canReplay: false,
        canRetry: false,
        canSkip: false,
        canCancel: false,
        canRestore: false,
      }
    case 'stopped':
      return {
        canPause: false,
        canResume: false,
        canStop: false,
        canRestart: false,
        canReplay: row.can_replay,
        canRetry: false,
        canSkip: false,
        canCancel: false,
        canRestore: false,
      }
    case 'completed':
      return {
        canPause: false,
        canResume: false,
        canStop: false,
        canRestart: false,
        canReplay: row.can_replay,
        canRetry: false,
        canSkip: false,
        canCancel: false,
        canRestore: false,
      }
    case 'replay_queued':
      return {
        canPause: false,
        canResume: false,
        canStop: false,
        canRestart: false,
        canReplay: false,
        canRetry: false,
        canSkip: false,
        canCancel: true,
        canRestore: false,
      }
    case 'failed':
      return {
        canPause: false,
        canResume: false,
        canStop: false,
        canRestart: false,
        canReplay: false,
        canRetry: true,
        canSkip: true,
        canCancel: false,
        canRestore: false,
      }
    case 'queued':
      return {
        canPause: false,
        canResume: false,
        canStop: false,
        canRestart: false,
        canReplay: false,
        canRetry: false,
        canSkip: false,
        canCancel: true,
        canRestore: false,
      }
    case 'generating':
      return {
        canPause: false,
        canResume: false,
        canStop: false,
        canRestart: false,
        canReplay: false,
        canRetry: false,
        canSkip: false,
        canCancel: true,
        canRestore: false,
      }
    case 'cancelled':
      return {
        canPause: false,
        canResume: false,
        canStop: false,
        canRestart: false,
        canReplay: false,
        canRetry: false,
        canSkip: false,
        canCancel: false,
        canRestore: row.error === null,
      }
    case 'ready':
      return {
        canPause: false,
        canResume: false,
        canStop: false,
        canRestart: false,
        canReplay: false,
        canRetry: false,
        canSkip: false,
        canCancel: true,
        canRestore: false,
      }
    default:
      return {
        canPause: false,
        canResume: false,
        canStop: false,
        canRestart: false,
        canReplay: false,
        canRetry: false,
        canSkip: false,
        canCancel: false,
        canRestore: false,
      }
  }
}

export function activityStatusLabel(status: ActivityStatus): string {
  return t(`playback.status.${status}`)
}

export function jsonEquals(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b)
}

export function mergeWithStaleProtection(
  _existing: ActivityRow[],
  incoming: ActivityRow[],
): ActivityRow[] {
  const byId = new Map<string, ActivityRow>()
  for (const row of incoming) {
    byId.set(row.id, row)
  }
  return [...byId.values()].sort(
    (a, b) =>
      b.last_activity_at_ms - a.last_activity_at_ms ||
      a.id.localeCompare(b.id),
  )
}

import { isSpeechQueueStateDto, type JobDto } from '../../src-playback/speechQueue'
import { t } from '../i18n'

/**
 * Fixed locale text for the global toast of a terminally failed speech job.
 * The provider-specific `job.error` keeps living in the queue DTO and the
 * diagnostic log; the global notification stays short and localized instead
 * of surfacing raw provider text from any provider.
 */
export const SPEECH_QUEUE_FAILURE_MESSAGE_KEY = 'errors.speech.speak_failed'

export interface SpeechQueueFailureNotification {
  job_id: string
  attempt: number
  error: string
  message: string
}

export type SpeechQueueFailureKey = string

export interface SpeechQueueFailureDiff {
  notifications: SpeechQueueFailureNotification[]
  currentKeys: ReadonlySet<SpeechQueueFailureKey>
}

function buildFailureKey(job: Pick<JobDto, 'job_id' | 'attempt' | 'error'>): SpeechQueueFailureKey {
  return JSON.stringify([job.job_id, job.attempt, job.error])
}

/**
 * Pure diff of a `speech-queue-changed` payload against the previously seen
 * failure keys. Returns only newly failed jobs with a non-empty error.
 *
 * The toast text is the fixed localized phrase, never the raw job error: a
 * successful fallback attempt after a primary failure never puts the job into
 * the failed state on the backend, so no extra toast is produced for it, and
 * deduplication is keyed by `(job_id, attempt, error)`.
 *
 * On a malformed payload no notifications are produced and the previous
 * deduplication state is preserved unchanged.
 */
export function collectSpeechQueueFailures(
  payload: unknown,
  previousKeys: ReadonlySet<SpeechQueueFailureKey>,
): SpeechQueueFailureDiff {
  if (!isSpeechQueueStateDto(payload)) {
    return { notifications: [], currentKeys: previousKeys }
  }

  const currentKeys = new Set<SpeechQueueFailureKey>()
  const notifications: SpeechQueueFailureNotification[] = []

  for (const job of payload.jobs) {
    if (job.status !== 'failed' || !job.error) continue
    const key = buildFailureKey(job)
    currentKeys.add(key)
    if (!previousKeys.has(key)) {
      notifications.push({
        job_id: job.job_id,
        attempt: job.attempt,
        error: job.error,
        message: t(SPEECH_QUEUE_FAILURE_MESSAGE_KEY),
      })
    }
  }

  return { notifications, currentKeys }
}

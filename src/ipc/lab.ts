/**
 * Контракт панели Lab (TASK-130): сохранение настроек и звуковые сигналы
 * фонового ввода.
 *
 * Оба сигнала сеанса и предпрослушивание идут только на локальный выход
 * (устройство динамиков или системный вывод по умолчанию). Виртуальный
 * микрофон, VBAN, очередь речи и история сознательно не участвуют. Ошибки
 * воспроизведения приходят стабильными кодами: произвольный backend-текст
 * пользователю не показывается.
 */

export const SAVE_LAB_SETTINGS_COMMAND = 'save_lab_settings'
export const LAB_PREVIEW_SOUND_COMMAND = 'lab_preview_sound'
export const LAB_STOP_PREVIEW_COMMAND = 'lab_stop_preview'
/** Управляемое хранение звуков (ROADMAP-148): выбор и сброс на встроенный. */
export const LAB_PICK_SOUND_COMMAND = 'lab_pick_sound'
export const LAB_RESET_SOUND_COMMAND = 'lab_reset_sound'

/** «Занять очередь в разговоре» (TASK-131): выбор, сброс, прослушивание и локальный вызов клипа. */
export const LAB_TURN_TAKING_PICK_SOUND_COMMAND = 'lab_turn_taking_pick_sound'
export const LAB_TURN_TAKING_RESET_SOUND_COMMAND = 'lab_turn_taking_reset_sound'
export const LAB_TURN_TAKING_PREVIEW_SOUND_COMMAND = 'lab_turn_taking_preview_sound'
export const LAB_TURN_TAKING_TRIGGER_LOCAL_COMMAND = 'lab_turn_taking_trigger_local'

/** Идентификатор команды turn-taking в списке действий «Перехвата». */
export const TURN_TAKING_ACTION_ID = 'turn_taking'

/**
 * Узкое переключение виртуального PTT (ревью-110 №1): локальный хоткей
 * главного окна меняет только `lab.virtual_ptt.enabled` — полный payload
 * Lab с устаревшим снимком не пересылается и не может откатить параллельные
 * сохранения громкости и выделений звуков.
 */
export const SET_LAB_VIRTUAL_PTT_ENABLED_COMMAND = 'set_lab_virtual_ptt_enabled'

/** Backend → frontend: настроенный сигнал сеанса не смог проиграть. */
export const LAB_SOUND_FAILED_EVENT = 'lab-sound-cue-failed'

/** Идентификаторы двух сигналов фонового ввода. */
export type LabCueKind = 'ready' | 'done'

export const LAB_CUE_KINDS: readonly LabCueKind[] = ['ready', 'done']

export function isLabCueKind(value: unknown): value is LabCueKind {
  return value === 'ready' || value === 'done'
}

/** Категории отказа воспроизведения (зеркало `LocalCueError` backend'а). */
export type LabSoundFailureCode =
  | 'file_unreadable'
  | 'decode_failed'
  | 'device_unavailable'
  | 'virtual_mic_conflict'

const FAILURE_CODES: readonly LabSoundFailureCode[] = [
  'file_unreadable',
  'decode_failed',
  'device_unavailable',
  'virtual_mic_conflict',
]

export function isLabSoundFailureCode(value: unknown): value is LabSoundFailureCode {
  return FAILURE_CODES.includes(value as LabSoundFailureCode)
}

/** Payload события `lab-sound-cue-failed` (зеркало `LabCueFailurePayload`). */
export interface LabSoundCueFailure {
  sessionId: number
  cue: LabCueKind
  code: LabSoundFailureCode
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null
}

/**
 * Строгий конвертер payload'а отказа сигнала. Некорректные и незнакомые
 * payload'ы дают `null`: событие просто игнорируется, никакого
 * backend-текста в UI не попадает.
 */
export function convertLabSoundCueFailure(raw: unknown): LabSoundCueFailure | null {
  if (!isRecord(raw)) return null
  const sessionId = raw.session_id
  const cue = raw.cue
  const code = raw.code
  if (typeof sessionId !== 'number' || !Number.isFinite(sessionId)) return null
  if (!isLabCueKind(cue)) return null
  if (!isLabSoundFailureCode(code)) return null
  return { sessionId, cue, code }
}

/** Ключи локали для кода отказа; неизвестный код получает общий ключ. */
export const LAB_FAILURE_LOCALE_KEYS: Record<LabSoundFailureCode, string> = {
  file_unreadable: 'lab.error.file_unreadable',
  decode_failed: 'lab.error.decode_failed',
  device_unavailable: 'lab.error.device_unavailable',
  virtual_mic_conflict: 'lab.error.virtual_mic_conflict',
}

export const LAB_FAILURE_UNKNOWN_KEY = 'lab.error.generic'

/** Коды отказа, специфичные для команды turn-taking (зеркало backend'а). */
export type TurnTakingFailureCode = 'no_clip'

const TURN_TAKING_FAILURE_KEYS: Record<TurnTakingFailureCode, string> = {
  no_clip: 'lab.turn_taking.error.no_clip',
}

/**
 * Ключ локали для строки ошибки команды предпрослушивания: она несёт код
 * вида `lab_sound_<category>` (общие категории локального звука) либо
 * `turn_taking_<category>` (специфика turn-taking). Незнакомые и пустые
 * строки получают общий ключ — raw-текст не показывается.
 */
export function labPreviewErrorKey(error: unknown): string {
  const message = typeof error === 'string'
    ? error
    : error instanceof Error
      ? error.message
      : ''
  if (message === 'lab_sound_speaker_disabled') return 'lab.error.speaker_disabled'
  const turnTakingMatch = /^turn_taking_([a-z_]+)/.exec(message)
  if (turnTakingMatch) {
    const code = turnTakingMatch[1] as TurnTakingFailureCode
    return TURN_TAKING_FAILURE_KEYS[code] ?? LAB_FAILURE_UNKNOWN_KEY
  }
  const match = /^lab_sound_([a-z_]+)/.exec(message)
  if (!match) return LAB_FAILURE_UNKNOWN_KEY
  return isLabSoundFailureCode(match[1])
    ? LAB_FAILURE_LOCALE_KEYS[match[1]]
    : LAB_FAILURE_UNKNOWN_KEY
}

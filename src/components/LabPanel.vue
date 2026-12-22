<script lang="ts">
/**
 * Wire contracts of the virtual-PTT section (ROADMAP-153). Declared here so
 * the panel keeps the whole task-scoped diff: the shared `src/ipc/lab.ts`
 * stays untouched. The command/event names mirror `src-tauri` (`commands/lab.rs`,
 * `virtual_ptt.rs`) and are covered by `npm run check:ipc`.
 */
export const LAB_SET_VIRTUAL_PTT_HOLD_COMMAND = 'lab_set_virtual_ptt_hold'
export const LAB_GET_VIRTUAL_PTT_STATE_COMMAND = 'lab_get_virtual_ptt_state'
export const VIRTUAL_PTT_STATE_EVENT = 'virtual-ptt://state'
</script>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { open } from '@tauri-apps/plugin-dialog'
import { createAsyncCleanupScope } from '../utils/asyncCleanup'
import { normalizeCommandError } from '../ipc/commandError'
import {
  LAB_CUE_KINDS,
  LAB_FAILURE_LOCALE_KEYS,
  LAB_PICK_SOUND_COMMAND,
  LAB_PREVIEW_SOUND_COMMAND,
  LAB_RESET_SOUND_COMMAND,
  LAB_SOUND_FAILED_EVENT,
  LAB_STOP_PREVIEW_COMMAND,
  LAB_TURN_TAKING_PICK_SOUND_COMMAND,
  LAB_TURN_TAKING_PREVIEW_SOUND_COMMAND,
  LAB_TURN_TAKING_RESET_SOUND_COMMAND,
  SAVE_LAB_SETTINGS_COMMAND,
  convertLabSoundCueFailure,
  labPreviewErrorKey,
  type LabCueKind,
} from '../ipc/lab'
import type {
  HotkeyDto,
  LabSettingsDto,
  LabSoundCueDto,
  LabTurnTakingSettingsDto,
  VirtualPttSettingsDto,
  VirtualPttStateDto,
} from '../types/settings'
import { useAppSettings } from '../composables/useAppSettings'
import {
  createNativeRecorderController,
  modifierSetToArray,
} from '../composables/useNativeHotkeyRecorder'
import {
  isMainWindowOutputControlsRecording,
  setMainWindowOutputControlsRecording,
} from '../composables/useMainWindowOutputControls'
import { formatInterceptKey, formatNumpadKeyLabel, numpadKeyNameFromCode } from '../utils/interceptKeys'
import { t } from '../i18n'
import { debugError } from '../utils/debug'
import { FlaskConical, FolderOpen, Hand, Keyboard, Play, RotateCcw, Square } from 'lucide-vue-next'

/**
 * Панель Lab (TASK-130): самостоятельная секция на каждую экспериментальную
 * функцию. Компактный раздел «Фоновый ввод» (ROADMAP-148): под заголовком —
 * одна фраза и фактические назначения запуска (глобальное сочетание и клавиши
 * перехвата), ниже — два независимых сигнала «Начало ввода» и «Завершение
 * ввода» в двух колонках со встроенным звуком по умолчанию, общей громкостью
 * и одним подписом маршрута. Редактирование назначений остаётся в исходных
 * панелях «Горячие клавиши» и «Перехват клавиш».
 *
 * Раздел «Занять очередь в разговоре» (TASK-131): один локальный клип на
 * профиль, локальное предпрослушивание, сброс и фактические назначения
 * запуска; маршрут боевого вызова перечисляет включённые аудиовыходы речи
 * из общих настроек звука и предупреждает, если включены только динамики.
 * Предпрослушивание клипа идёт только в локальные динамики и делит слот
 * остановки с предпрослушиванием сигналов.
 *
 * Раздел «Push-to-Talk (PTT)» (ROADMAP-153): переключатель удержания клавиши
 * во время боевого воспроизведения, выбор клавиши/комбинации через
 * `hotkey_recorder` (тот же контракт записи, что в «Горячих клавишах» и
 * «Перехвате», без ограничений по клавишам), задержка отпускания и ручной
 * тоггл «Зажать PTT» для проверки в целевом приложении. Живое состояние
 * контроллера приходит событием `virtual-ptt://state`; ошибка `SendInput`
 * (например UIPI против окна с повышенными правами) видна в разделе, пока
 * следующее успешное нажатие её не очистит. Локальная команда главного окна
 * `toggle_virtual_ptt` редактируется в «Горячих клавишах» и показана здесь
 * как справочное назначение.
 *
 * Правки сохраняются поверх локального подтверждённого состояния
 * (`committed`) через сериализованную очередь. `confirmed` хранит последнее
 * известное backend'у состояние: успешное сохранение его обновляет, отказ
 * откатывает `committed` к нему, поэтому ошибка сохранения возвращает
 * последнюю подтверждённую настройку. Выбор и сброс файла идут в той же
 * очереди и сразу после успеха команды переносят фактический результат
 * backend'а в `committed`/`confirmed` — без ожидания `settings-changed`,
 * поэтому следующее сохранение громкости или переключателя не отправляет
 * устаревший путь уже удалённой копии. Громкость правится локально на
 * `input` (черновик обновляет и ползунок, и процент без IPC и без
 * отключения ползунка) и уходит в сохранение на `change`; ошибка сохранения
 * откатывает и черновик. Ошибки сигналов сеанса привязаны к сигналу и
 * убираются успешной правкой или успешным (непрерванным) прослушиванием
 * этого сигнала; остановка проигрывания проверкой не считается.
 * Предпрослушивание останавливается при уходе из Lab, сбросе и смене файла.
 */

const props = withDefaults(defineProps<{ active?: boolean }>(), { active: true })

const { settings } = useAppSettings()

function cloneLab(lab: LabSettingsDto): LabSettingsDto {
  return JSON.parse(JSON.stringify(lab)) as LabSettingsDto
}

/** Локальное состояние секции Lab, ещё не обязательно подтверждённое backend'ом. */
const committed = ref<LabSettingsDto | null>(null)
/** Последнее известное backend'у состояние: источник отката при ошибке сохранения. */
const confirmed = ref<LabSettingsDto | null>(null)
let saveChain: Promise<void> = Promise.resolve()
const pendingSaves = ref(0)
const saving = computed(() => pendingSaves.value > 0)

// Свежий снимок принимается только когда очередь сохранений пуста: снимок,
// запрошенный до сохранения, не должен откатывать ещё не отправленные правки,
// а доставленный после успешного сохранения — подтверждённый результат.
watch(
  () => settings.value?.lab,
  (lab) => {
    if (pendingSaves.value > 0) return
    const snapshot = lab ? cloneLab(lab) : null
    committed.value = snapshot
    confirmed.value = snapshot ? cloneLab(snapshot) : null
  },
  { immediate: true },
)

// Секции Lab: каждая экспериментальная функция independent. Раздел выводится
// только когда у него есть настройки; следующая функция добавляется рядом.
const sections = computed(() => [
  {
    id: 'background-input',
    visible: lab.value !== null,
  },
  {
    id: 'turn-taking',
    visible: lab.value !== null,
  },
  {
    id: 'virtual-ptt',
    visible: lab.value !== null,
  },
])

const lab = computed<LabSettingsDto | null>(() => committed.value)

function cueOf(kind: LabCueKind): LabSoundCueDto {
  const background = lab.value?.background_input
  if (!background) return { enabled: false, path: null, display_name: null }
  return kind === 'ready' ? background.ready : background.done
}

// --- назначения запуска ------------------------------------------------------

interface InterceptBindingDto {
  key: string
  action: string
}

interface InterceptSettingsDto {
  enabled: boolean
  allow_any_key: boolean
  bindings: InterceptBindingDto[]
}

const intercept = ref<InterceptSettingsDto | null>(null)

async function loadIntercept() {
  try {
    intercept.value = await invoke<InterceptSettingsDto>('get_intercept_settings')
  } catch (e) {
    // Назначения — справочная строка: сбой загрузки не ломает секцию.
    debugError('[LabPanel] Failed to load intercept settings:', e)
  }
}

const MODIFIER_LABELS: Record<string, string> = { ctrl: 'Ctrl', shift: 'Shift', alt: 'Alt', super: 'Win' }

function hotkeyKeyLabel(key: string): string {
  return formatNumpadKeyLabel(key) ?? formatInterceptKey(key)
}

const hotkeyChips = computed<string[]>(() => {
  const binding = settings.value?.hotkeys.no_focus_capture
  if (!binding || !binding.key.trim()) return []
  return [...binding.modifiers.map((m) => MODIFIER_LABELS[m] ?? m), hotkeyKeyLabel(binding.key)]
})

const hotkeyOff = computed(() => settings.value?.hotkeys.no_focus_capture.enabled === false)

const interceptChips = computed<string[]>(() =>
  (intercept.value?.bindings ?? [])
    .filter((binding) => binding.action === 'no_focus_capture')
    .map((binding) => formatInterceptKey(binding.key)),
)

const interceptOff = computed(() => intercept.value?.enabled === false)

// --- уведомления панели -----------------------------------------------------

// Ошибка сигнала сеанса привязана к сигналу и сохраняется до исправления:
// пользователь во время ввода обычно находится вне Lab.
const stickyError = ref<{ cue: LabCueKind; message: string } | null>(null)
const transientMessage = ref<string | null>(null)
const transientState = ref<'error' | 'success' | 'warning' | null>(null)
const notice = computed(() => transientMessage.value ?? stickyError.value?.message ?? null)
const noticeClass = computed(() => (transientMessage.value ? transientState.value : 'error'))
let messageTimeoutId: ReturnType<typeof setTimeout> | null = null

function showMessage(msg: string, type: 'error' | 'success' | 'warning') {
  transientMessage.value = msg
  transientState.value = type
  if (messageTimeoutId !== null) clearTimeout(messageTimeoutId)
  messageTimeoutId = setTimeout(() => {
    transientMessage.value = null
    transientState.value = null
    messageTimeoutId = null
  }, 4000)
}

// --- предпрослушивание ------------------------------------------------------

const previewing = ref<LabCueKind | 'turn-taking' | null>(null)
// Остановка (а также сброс, смена файла и уход из Lab) не считается успешной
// проверкой: только полное проигрывание убирает сохранённую ошибку сигнала.
let previewWasStopped = false
const listenerScope = createAsyncCleanupScope()

async function stopPreview() {
  if (!previewing.value) return
  previewWasStopped = true
  try {
    await invoke(LAB_STOP_PREVIEW_COMMAND)
  } catch (e) {
    debugError('[LabPanel] Failed to stop preview:', e)
  }
}

// --- сохранение -------------------------------------------------------------

/** Применить правку одного сигнала к подтверждённому состоянию и сохранить. */
function applyCue(kind: LabCueKind, next: LabSoundCueDto) {
  const current = committed.value
  if (!current || !props.active) return
  committed.value = {
    background_input: {
      ...current.background_input,
      ready: kind === 'ready' ? { ...next } : { ...current.background_input.ready },
      done: kind === 'done' ? { ...next } : { ...current.background_input.done },
    },
    turn_taking: current.turn_taking,
    virtual_ptt: current.virtual_ptt,
  }
  // Правка сигнала считается исправлением его сохранённой ошибки.
  if (stickyError.value?.cue === kind) stickyError.value = null
  queueSave()
}

/** Применить общую громкость сигналов и предпрослушивания (в процентах). */
function applyVolume(percent: number) {
  const current = committed.value
  if (!current || !props.active) return
  const clamped = Math.min(100, Math.max(0, Math.round(percent)))
  committed.value = {
    background_input: {
      ...current.background_input,
      volume_percent: clamped,
    },
    turn_taking: current.turn_taking,
    virtual_ptt: current.virtual_ptt,
  }
  queueSave()
}

/**
 * Сериализованная очередь сохранений: payload собирается в момент
 * исполнения из актуального `committed`, поэтому быстрые правки подряд
 * уходят полным состоянием и не затирают друг друга. Успех обновляет
 * `confirmed`, отказ откатывает `committed` к последнему подтверждённому
 * состоянию (правка, не принятая backend'ом, не переживает ошибку) и
 * сбрасывает черновик громкости. Выбор и сброс файла идут в той же очереди
 * (см. [`runExclusive`]), поэтому сохранение не может исполниться между
 * успешной командой и переносом её результата в локальное состояние.
 */
function queueSave(): void {
  pendingSaves.value += 1
  saveChain = saveChain
    .then(async () => {
      const snapshot = committed.value
      if (!snapshot) return
      await invoke(SAVE_LAB_SETTINGS_COMMAND, { settings: snapshot })
      confirmed.value = cloneLab(snapshot)
    })
    .catch((error: unknown) => {
      showMessage(t('lab.error.save', { detail: normalizeCommandError(error).message }), 'error')
      if (confirmed.value) committed.value = cloneLab(confirmed.value)
      volumeDraft.value = null
      pttDelayDraft.value = null
    })
    .finally(() => {
      pendingSaves.value = Math.max(0, pendingSaves.value - 1)
    })
}

/**
 * Сериализовать операцию выделения файла с сохранениями (FIFO). Задача
 * отвечает за свои ошибки сама; сюда попадают только неожиданные сбои
 * цепочки.
 */
function runExclusive(task: () => Promise<void>): void {
  saveChain = saveChain.then(task).catch((error: unknown) => {
    debugError('[LabPanel] Lab file operation failed:', error)
  })
}

/** Перенести фактический результат pick/reset в подтверждённое состояние.
 * Обновляются и `committed`, и `confirmed`: backend уже сохранил выделение,
 * поэтому откат последующей ошибки сохранения возвращается к нему. */
function applyCueSelection(kind: LabCueKind, next: LabSoundCueDto) {
  const current = committed.value
  if (!current) return
  const updated = {
    background_input: {
      ...current.background_input,
      ready: kind === 'ready' ? { ...next } : { ...current.background_input.ready },
      done: kind === 'done' ? { ...next } : { ...current.background_input.done },
    },
    turn_taking: current.turn_taking,
    virtual_ptt: current.virtual_ptt,
  }
  committed.value = updated
  confirmed.value = cloneLab(updated)
}

function fileNameOf(path: string): string {
  return path.split('\\').pop() || path.split('/').pop() || path
}

/** Текст поля: «Встроенный» либо исходное имя файла (или legacy-путь). */
function fileLabelOf(cue: LabSoundCueDto): string {
  if (!cue.path) return t('lab.background_input.builtin')
  return cue.display_name || fileNameOf(cue.path)
}

/** Подсказка поля: полное имя; для managed-копии ещё и путь копии. */
function fileTitleOf(cue: LabSoundCueDto): string {
  if (!cue.path) return t('lab.background_input.builtin')
  return cue.display_name ? `${cue.display_name}\n${cue.path}` : cue.path
}

async function toggleCue(kind: LabCueKind, event: Event) {
  const input = event.target as HTMLInputElement
  const current = cueOf(kind)
  if (!committed.value || saving.value || !props.active) {
    input.checked = current.enabled
    return
  }
  input.checked = current.enabled
  applyCue(kind, { ...current, enabled: !current.enabled })
}

function pickCueFile(kind: LabCueKind) {
  if (!props.active || saving.value) return
  void (async () => {
    let picked: string
    try {
      const result = await open({
        filters: [{ name: t('audio.files.dialog_filter'), extensions: ['wav', 'mp3', 'ogg', 'flac'] }],
        multiple: false,
      })
      // Отмена диалога ничего не меняет: предыдущий выбор остаётся.
      if (!result || typeof result !== 'string') return
      picked = result
    } catch (e) {
      showMessage(t('lab.error.dialog', { detail: normalizeCommandError(e).message }), 'error')
      return
    }
    // Смена файла не должна оставлять звучащее предпрослушивание.
    void stopPreview()
    // Команда и перенос её результата идут в общей очереди с сохранениями:
    // следующее сохранение громкости или переключателя уже несёт новый
    // управляемый путь, а не прежний.
    runExclusive(async () => {
      try {
        const managedPath = await invoke<string>(LAB_PICK_SOUND_COMMAND, { cue: kind, path: picked })
        applyCueSelection(kind, {
          enabled: cueOf(kind).enabled,
          path: managedPath || null,
          display_name: fileNameOf(picked),
        })
        // Успешная замена файла считается исправлением ошибки сигнала.
        if (stickyError.value?.cue === kind) stickyError.value = null
      } catch (e) {
        // Ошибка копирования/сохранения сохраняет предыдущий выбор.
        showMessage(t('lab.error.pick', { detail: t(labPreviewErrorKey(e)) }), 'error')
      }
    })
  })()
}

function resetCue(kind: LabCueKind) {
  if (!props.active || saving.value) return
  const current = cueOf(kind)
  if (current.path === null) return
  // Сброс выбора останавливает предпрослушивание этого сигнала.
  void stopPreview()
  // Сброс сериализован с сохранениями и без ожидания settings-changed
  // обновляет локальное состояние: следующее сохранение не отправляет
  // путь уже удалённой копии.
  runExclusive(async () => {
    try {
      await invoke(LAB_RESET_SOUND_COMMAND, { cue: kind })
      applyCueSelection(kind, {
        enabled: cueOf(kind).enabled,
        path: null,
        display_name: null,
      })
      if (stickyError.value?.cue === kind) stickyError.value = null
    } catch (e) {
      showMessage(t('lab.error.reset', { detail: normalizeCommandError(e).message }), 'error')
    }
  })
}

async function previewCue(kind: LabCueKind) {
  if (!props.active || previewing.value) return
  previewWasStopped = false
  previewing.value = kind
  try {
    await invoke(LAB_PREVIEW_SOUND_COMMAND, { cue: kind })
    // Полное проигрывание — успешная проверка сигнала; остановка — нет.
    if (!previewWasStopped && stickyError.value?.cue === kind) stickyError.value = null
  } catch (e) {
    // Локализованная категория ошибки; raw-текст backend'а не показывается.
    showMessage(t('lab.error.preview', { detail: t(labPreviewErrorKey(e)) }), 'error')
  } finally {
    if (previewing.value === kind) previewing.value = null
  }
}

// --- занять очередь в разговоре (TASK-131) -----------------------------------

function turnTakingOf(): LabTurnTakingSettingsDto {
  return lab.value?.turn_taking ?? { enabled: false, path: null, display_name: null }
}

/** Текст поля файла: имя выбранного файла либо приглашение выбора. */
const ttFileLabel = computed(() => {
  const turn = turnTakingOf()
  if (!turn.path) return t('lab.turn_taking.file_missing')
  return turn.display_name || fileNameOf(turn.path)
})

/** Подсказка поля файла: имя и путь управляемой копии. */
const ttFileTitle = computed(() => {
  const turn = turnTakingOf()
  if (!turn.path) return t('lab.turn_taking.file_missing')
  return turn.display_name ? `${turn.display_name}\n${turn.path}` : turn.path
})

/** Применить правку секции turn_taking к подтверждённому состоянию и сохранить. */
function applyTurnTaking(next: LabTurnTakingSettingsDto) {
  const current = committed.value
  if (!current || !props.active) return
  committed.value = {
    background_input: current.background_input,
    turn_taking: { ...next },
    virtual_ptt: current.virtual_ptt,
  }
  queueSave()
}

/** Перенести фактический результат pick/reset в подтверждённое состояние. */
function applyTurnTakingSelection(next: LabTurnTakingSettingsDto) {
  const current = committed.value
  if (!current) return
  const updated = {
    background_input: current.background_input,
    turn_taking: { ...next },
    virtual_ptt: current.virtual_ptt,
  }
  committed.value = updated
  confirmed.value = cloneLab(updated)
}

function toggleTurnTaking(event: Event) {
  const input = event.target as HTMLInputElement
  const current = turnTakingOf()
  if (!committed.value || saving.value || !props.active) {
    input.checked = current.enabled
    return
  }
  input.checked = current.enabled
  applyTurnTaking({ ...current, enabled: !current.enabled })
}

function pickTurnTakingFile() {
  if (!props.active || saving.value) return
  void (async () => {
    let picked: string
    try {
      const result = await open({
        filters: [{ name: t('audio.files.dialog_filter'), extensions: ['wav', 'mp3', 'ogg', 'flac'] }],
        multiple: false,
      })
      // Отмена диалога ничего не меняет: предыдущий выбор остаётся.
      if (!result || typeof result !== 'string') return
      picked = result
    } catch (e) {
      showMessage(t('lab.error.dialog', { detail: normalizeCommandError(e).message }), 'error')
      return
    }
    // Смена файла не должна оставлять звучащее предпрослушивание.
    void stopPreview()
    runExclusive(async () => {
      try {
        const managedPath = await invoke<string>(LAB_TURN_TAKING_PICK_SOUND_COMMAND, { path: picked })
        applyTurnTakingSelection({
          enabled: turnTakingOf().enabled,
          path: managedPath || null,
          display_name: fileNameOf(picked),
        })
      } catch (e) {
        // Ошибка копирования/сохранения сохраняет предыдущий выбор.
        showMessage(t('lab.error.pick_turn_taking', { detail: t(labPreviewErrorKey(e)) }), 'error')
      }
    })
  })()
}

function resetTurnTaking() {
  if (!props.active || saving.value) return
  if (turnTakingOf().path === null) return
  // Сброс выбора останавливает предпрослушивание.
  void stopPreview()
  runExclusive(async () => {
    try {
      await invoke(LAB_TURN_TAKING_RESET_SOUND_COMMAND)
      applyTurnTakingSelection({
        enabled: turnTakingOf().enabled,
        path: null,
        display_name: null,
      })
    } catch (e) {
      showMessage(t('lab.error.reset_turn_taking', { detail: normalizeCommandError(e).message }), 'error')
    }
  })
}

async function previewTurnTaking() {
  if (!props.active || previewing.value) return
  previewWasStopped = false
  previewing.value = 'turn-taking'
  try {
    await invoke(LAB_TURN_TAKING_PREVIEW_SOUND_COMMAND)
  } catch (e) {
    // Локализованная категория ошибки; raw-текст backend'а не показывается.
    showMessage(t('lab.error.preview', { detail: t(labPreviewErrorKey(e)) }), 'error')
  } finally {
    if (previewing.value === 'turn-taking') previewing.value = null
  }
}

// Назначения запуска turn-taking: фактические клавиши из исходных панелей.
const turnTakingHotkeyChips = computed<string[]>(() => {
  const binding = settings.value?.hotkeys?.turn_taking
  if (!binding || !binding.key.trim()) return []
  return [...binding.modifiers.map((m) => MODIFIER_LABELS[m] ?? m), hotkeyKeyLabel(binding.key)]
})

const turnTakingHotkeyOff = computed(() => settings.value?.hotkeys?.turn_taking?.enabled === false)

const turnTakingLocalHotkeyChips = computed<string[]>(() => {
  const binding = settings.value?.hotkeys?.turn_taking_local
  if (!binding || !binding.key.trim()) return []
  return [...binding.modifiers.map((m) => MODIFIER_LABELS[m] ?? m), hotkeyKeyLabel(binding.key)]
})

const turnTakingLocalHotkeyOff = computed(
  () => settings.value?.hotkeys?.turn_taking_local?.enabled === false,
)

const turnTakingInterceptChips = computed<string[]>(() =>
  (intercept.value?.bindings ?? [])
    .filter((binding) => binding.action === 'turn_taking')
    .map((binding) => formatInterceptKey(binding.key)),
)

// --- виртуальный PTT (ROADMAP-153) ---------------------------------------------

/** PTT-комбинация без назначения — форма хранения совпадает с backend-дефолтом. */
const EMPTY_PTT_HOTKEY: VirtualPttSettingsDto['hotkey'] = { modifiers: [], key: '', enabled: false }

/** Верхняя граница задержки отпускания, мс — зеркало `RELEASE_DELAY_MS_MAX`. */
const PTT_DELAY_MAX = 2000
const pttDelayMax = PTT_DELAY_MAX

function pttOf(): VirtualPttSettingsDto {
  return (
    lab.value?.virtual_ptt ?? {
      enabled: false,
      hotkey: { ...EMPTY_PTT_HOTKEY },
      release_delay_ms: 200,
    }
  )
}

const pttKeyAssigned = computed(() => Boolean(pttOf().hotkey.key.trim()))

/** Текст поля клавиши: «Не назначено» либо фактическая комбинация. */
const pttKeyLabel = computed(() => {
  const binding = pttOf().hotkey
  if (!binding.key.trim()) return t('lab.virtual_ptt.key_missing')
  return formatPttCombo(binding)
})

/** Применить правку секции virtual_ptt к подтверждённому состоянию и сохранить. */
function applyVirtualPtt(next: VirtualPttSettingsDto) {
  const current = committed.value
  if (!current || !props.active) return
  committed.value = {
    background_input: current.background_input,
    turn_taking: current.turn_taking,
    virtual_ptt: { ...next },
  }
  queueSave()
}

function toggleVirtualPtt(event: Event) {
  const input = event.target as HTMLInputElement
  const current = pttOf()
  if (!committed.value || saving.value || !props.active) {
    input.checked = current.enabled
    return
  }
  input.checked = current.enabled
  applyVirtualPtt({ ...current, enabled: !current.enabled })
}

/** Отображение комбинации PTT: «Ctrl+Shift+F13» либо пусто, если не назначена. */
const pttHotkeyChips = computed<string[]>(() => {
  const binding = pttOf().hotkey
  if (!binding.key.trim()) return []
  return [...binding.modifiers.map((m) => MODIFIER_LABELS[m] ?? m), hotkeyKeyLabel(binding.key)]
})

/**
 * Назначение локального тоггла `toggle_virtual_ptt` — справочная строка:
 * редактирование остаётся в «Горячих клавишах», здесь показываются фактические
 * клавиши и признак отключённого сочетания.
 */
const pttLocalHotkeyChips = computed<string[]>(() => {
  const binding = settings.value?.hotkeys?.editor?.toggle_virtual_ptt
  if (!binding || !binding.key.trim()) return []
  return [...binding.modifiers.map((m) => MODIFIER_LABELS[m] ?? m), hotkeyKeyLabel(binding.key)]
})

const pttLocalHotkeyOff = computed(
  () => settings.value?.hotkeys?.editor?.toggle_virtual_ptt?.enabled === false,
)

// ── задержка отпускания ──

/** Черновик задержки на время правки: IPC уходит только на `change`. */
const pttDelayDraft = ref<number | null>(null)

const pttDelayValue = computed(() => pttDelayDraft.value ?? pttOf().release_delay_ms)

function clampPttDelay(value: number): number {
  if (!Number.isFinite(value)) return 0
  return Math.min(PTT_DELAY_MAX, Math.max(0, Math.round(value)))
}

function onPttDelayInput(event: Event) {
  if (!props.active) return
  pttDelayDraft.value = clampPttDelay((event.target as HTMLInputElement).valueAsNumber)
}

function onPttDelayChange(event: Event) {
  if (!props.active) return
  const value = clampPttDelay(
    pttDelayDraft.value ?? (event.target as HTMLInputElement).valueAsNumber,
  )
  pttDelayDraft.value = null
  const current = pttOf()
  if (value === current.release_delay_ms) return
  applyVirtualPtt({ ...current, release_delay_ms: value })
}

// ── запись клавиши PTT ──
// Тот же контракт изоляции, что в «Горячих клавишах» и «Перехвате»:
// capture-слушатели сеанса проглатывают каждое событие, после завершения
// остаются только на стекание уже зажатых клавиш; общий флаг записи
// поднимается до ответа IPC, чтобы локальные команды главного окна не сработали
// на записываемой комбинации. Клавиша PTT — editor-хранимая, поэтому DOM-фолбэк
// не трогает регистрацию глобальных хоткеев.

const recordingPttKey = ref(false)
const pttRecordingBusy = ref(false)
let pttRecordingGeneration = 0
let pttSessionActive = false
let pttSessionDraining = false
const pttSessionHeldCodes = new Set<string>()
let pttDrainTimeoutId: ReturnType<typeof setTimeout> | null = null
let pttNativeModeActive = false
let pttUsedDomFallback = false
let pttSessionClaimActive = false

/** Текущая запись DOM-фолбэка: modifiers + каноническое имя главной клавиши. */
const pttRecording = ref<{ modifiers: HotkeyDto['modifiers']; key: string } | null>(null)

const pttRecordingPreview = computed(() => (pttRecording.value ? formatPttCombo(pttRecording.value) : ''))

function claimPttRecordingGuard() {
  if (pttSessionClaimActive) return
  pttSessionClaimActive = true
  setMainWindowOutputControlsRecording('lab-panel', true)
}

function releasePttRecordingGuard() {
  if (!pttSessionClaimActive) return
  pttSessionClaimActive = false
  setMainWindowOutputControlsRecording('lab-panel', false)
}

// Чужая поверхность записи отвечает за общий backend-флаг: её заявка не
// снимается очисткой этого сеанса.
function hasOtherPttRecordingClaim(): boolean {
  return isMainWindowOutputControlsRecording() && !pttSessionClaimActive
}

function attachPttSessionListeners() {
  document.addEventListener('keydown', handlePttSessionKeyDown, true)
  document.addEventListener('keyup', handlePttSessionKeyUp, true)
  window.addEventListener('blur', handlePttWindowBlur)
}

function detachPttSessionListeners() {
  document.removeEventListener('keydown', handlePttSessionKeyDown, true)
  document.removeEventListener('keyup', handlePttSessionKeyUp, true)
  window.removeEventListener('blur', handlePttWindowBlur)
  pttSessionActive = false
  pttSessionDraining = false
  pttSessionHeldCodes.clear()
  if (pttDrainTimeoutId !== null) {
    clearTimeout(pttDrainTimeoutId)
    pttDrainTimeoutId = null
  }
}

// Проглатывание живёт, только пока зажаты клавиши конца сеанса; потерянный
// keyup не должен держать слушатели вечно.
function armPttDrainTimeout() {
  if (pttDrainTimeoutId !== null) return
  pttDrainTimeoutId = setTimeout(() => {
    detachPttSessionListeners()
    releasePttRecordingGuard()
  }, 10_000)
}

function stripPttSession() {
  if (!pttSessionActive) return
  detachPttSessionListeners()
  releasePttRecordingGuard()
}

function pttKeyLabelOf(key: string): string {
  return formatNumpadKeyLabel(key) ?? formatInterceptKey(key)
}

function formatPttCombo(combo: { modifiers: HotkeyDto['modifiers']; key: string }): string {
  if (!combo.key) return ''
  const mods = combo.modifiers.map((m) => MODIFIER_LABELS[m] ?? m)
  return mods.length > 0 ? `${mods.join('+')}+${pttKeyLabelOf(combo.key)}` : pttKeyLabelOf(combo.key)
}

/** Сохранить записанную комбинацию как клавишу PTT. Ограничений нет: таблица
 * клавиш backend'а принимает и канонические имена, и `VK_XX`; ограничений
 * «локальной команды» здесь тоже нет — комбинация нигде не регистрируется. */
function assignPttKey(candidate: { modifiers: HotkeyDto['modifiers']; key: string }) {
  applyVirtualPtt({
    ...pttOf(),
    hotkey: { modifiers: [...candidate.modifiers], key: candidate.key, enabled: true },
  })
}

function clearPttKey() {
  const current = pttOf()
  if (!props.active || saving.value || !current.hotkey.key.trim()) return
  // Смена/сброс клавиши не оставляет звучащего предпрослушивания; backend сам
  // отпустит удержание и сбросит ручной тоггл (событие состояния обновит UI).
  void stopPreview()
  applyVirtualPtt({ ...current, hotkey: { ...EMPTY_PTT_HOTKEY, enabled: false } })
}

const pttRecorder = createNativeRecorderController({
  onPreview(combo) {
    if (!pttNativeModeActive || !recordingPttKey.value) return
    pttRecording.value = {
      modifiers: modifierSetToArray(combo.modifiers),
      key: combo.key?.name ?? '',
    }
  },
  onCompleted(combo) {
    if (!pttNativeModeActive || !recordingPttKey.value) return
    pttNativeModeActive = false
    pttUsedDomFallback = false
    const keyName = combo.key?.name ?? ''
    if (!keyName) {
      finishPttRecording(true)
      return
    }
    assignPttKey({ modifiers: modifierSetToArray(combo.modifiers), key: keyName })
    finishPttRecording(true)
  },
  onCancelled() {
    if (!pttNativeModeActive && !recordingPttKey.value) return
    pttNativeModeActive = false
    pttUsedDomFallback = false
    finishPttRecording(true)
  },
})

/** Завершить запись: снять флаги сеанса, оставить проглатывание только на
 * стекание зажатых клавиш и вернуть общий флаг записи после DOM-фолбэка
 * (у нативного сеанса общий backend-флаг не поднимался). */
function finishPttRecording(drainHeldKeys: boolean) {
  recordingPttKey.value = false
  pttRecording.value = null
  if (drainHeldKeys && pttSessionHeldCodes.size > 0) {
    pttSessionDraining = true
    armPttDrainTimeout()
  } else {
    detachPttSessionListeners()
  }
  releasePttRecordingGuard()
  if (pttUsedDomFallback && !hasOtherPttRecordingClaim()) {
    pttUsedDomFallback = false
    invoke('set_hotkey_recording', { recording: false }).catch((e) => {
      debugError('[LabPanel] Failed to reset the recording flag after the save:', e)
    })
  }
}

async function startPttRecording() {
  if (!props.active || pttRecordingBusy.value || recordingPttKey.value) return
  const generation = ++pttRecordingGeneration
  pttRecordingBusy.value = true
  // Слушатели и общий флаг поднимаются до ответа IPC: окно между нажатием
  // «записать» и ответом backend'а тоже изолировано. Любой выход из сеанса
  // сносит их независимо от успеха IPC.
  claimPttRecordingGuard()
  pttSessionActive = true
  pttSessionDraining = false
  pttSessionHeldCodes.clear()
  attachPttSessionListeners()
  pttRecording.value = null
  let setRecordingFlag = false
  let started = false
  try {
    const outcome = await pttRecorder.start({ mode: 'chord' }, () => {
      pttNativeModeActive = true
      pttUsedDomFallback = false
      recordingPttKey.value = true
    })
    if (outcome === 'cancelled' || !props.active || generation !== pttRecordingGeneration) {
      if (outcome === 'native') {
        pttNativeModeActive = false
        pttRecorder.cancel()
      }
      return
    }
    if (outcome === 'native') {
      started = true
      return
    }

    // Legacy DOM-фолбэк, когда низкоуровневый хук недоступен. Комбинация
    // editor-хранимая: глобальные хоткеи не отключаются и reregister не нужен.
    pttUsedDomFallback = true
    setRecordingFlag = true
    await invoke('set_hotkey_recording', { recording: true })
    if (!props.active || generation !== pttRecordingGeneration) return
    recordingPttKey.value = true
    started = true
  } catch (e) {
    if (props.active && generation === pttRecordingGeneration) {
      showMessage(t('lab.error.save', { detail: normalizeCommandError(e).message }), 'error')
    }
  } finally {
    if (!started) {
      pttNativeModeActive = false
      pttUsedDomFallback = false
      recordingPttKey.value = false
      detachPttSessionListeners()
      releasePttRecordingGuard()
      if (setRecordingFlag && !hasOtherPttRecordingClaim()) {
        try {
          await invoke('set_hotkey_recording', { recording: false })
        } catch {}
      }
    }
    pttRecordingBusy.value = false
  }
}

async function cancelPttRecording(drainHeldKeys = false) {
  pttRecordingGeneration += 1
  const wasRecording = recordingPttKey.value
  const wasDomFallback = pttUsedDomFallback
  pttNativeModeActive = false
  pttUsedDomFallback = false
  pttRecorder.cancel()
  recordingPttKey.value = false
  pttRecording.value = null
  if (!wasRecording) {
    stripPttSession()
    return
  }
  if (drainHeldKeys && pttSessionHeldCodes.size > 0) {
    pttSessionDraining = true
    armPttDrainTimeout()
  } else {
    detachPttSessionListeners()
  }
  releasePttRecordingGuard()
  if (!wasDomFallback) return
  if (!hasOtherPttRecordingClaim()) {
    try {
      await invoke('set_hotkey_recording', { recording: false })
    } catch (e) {
      debugError('[LabPanel] Failed to reset the recording flag:', e)
    }
  }
}

// Физические имена клавиш DOM-фолбэка: тот же набор, что в «Горячих клавишах»
// (нативная запись шире и ограничений не имеет).
function pttCodeToKey(code: string): string {
  const numpad = numpadKeyNameFromCode(code)
  if (numpad !== null) return numpad
  if (code === 'Space') return 'SPACE'
  if (code === 'Enter') return 'Enter'
  if (code === 'Tab') return 'Tab'
  if (/^F\d+$/.test(code)) return code
  if (/^Key[A-Z]$/.test(code)) return code[3]
  if (/^Digit\d$/.test(code)) return code[5]
  return ''
}

function handlePttSessionKeyDown(e: KeyboardEvent) {
  if (!pttSessionActive || !props.active) return
  // Сеанс владеет клавиатурой: никакое действие по умолчанию и никакой
  // последующий обработчик окна не видит записываемые клавиши (включая повторы).
  e.preventDefault()
  e.stopImmediatePropagation()
  if (pttSessionDraining) return
  pttSessionHeldCodes.add(e.code)
  if (pttNativeModeActive) return
  if (!recordingPttKey.value || e.repeat) return

  if (e.key === 'Escape') {
    // Завершается только запись; отпускание Escape и его повторы стекают в
    // слушателях сеанса. Следующее отдельное нажатие работает как обычно.
    void cancelPttRecording(true)
    return
  }

  const modifiers: HotkeyDto['modifiers'] = []
  if (e.ctrlKey) modifiers.push('ctrl')
  if (e.shiftKey) modifiers.push('shift')
  if (e.altKey) modifiers.push('alt')
  if (e.metaKey) modifiers.push('super')

  const key = pttCodeToKey(e.code)
  // Клавиши без канонического имени (только модификаторы и прочее) не
  // становятся сохранённой комбинацией.
  pttRecording.value = { modifiers, key }
}

function handlePttSessionKeyUp(e: KeyboardEvent) {
  if (!pttSessionActive) return
  e.preventDefault()
  e.stopImmediatePropagation()
  pttSessionHeldCodes.delete(e.code)
  if (pttSessionDraining) {
    if (pttSessionHeldCodes.size === 0) {
      detachPttSessionListeners()
      releasePttRecordingGuard()
    }
    return
  }
  if (pttNativeModeActive) return
  if (!recordingPttKey.value) return

  const releasedKey = pttCodeToKey(e.code)
  if (!releasedKey) return
  const recording = pttRecording.value
  // Завершаем только отпусканием главной клавиши текущей записи.
  if (recording && recording.key && releasedKey === recording.key) {
    assignPttKey({ modifiers: [...recording.modifiers], key: releasedKey })
    finishPttRecording(true)
  }
}

// Потеря фокуса завершает сеанс: клавиши, которые завершали или отменяли бы
// запись, уходят вместе с фокусом.
function handlePttWindowBlur() {
  void cancelPttRecording()
}

watch(() => props.active, (active) => {
  if (!active) {
    void cancelPttRecording()
  }
}, { flush: 'sync' })

// ── ручное удержание и состояние контроллера ──

const pttState = ref<VirtualPttStateDto | null>(null)
const pttHoldBusy = ref(false)

const pttHoldActive = computed(() => pttState.value?.manual_hold ?? false)
const pttPressed = computed(() => pttState.value?.pressed ?? false)
const pttHoldDisabled = computed(() => {
  if (!props.active || pttHoldBusy.value) return true
  // Отпускание при активном удержании остаётся доступным, даже если режим
  // уже выключен или клавиша снята: кнопку нельзя блокировать, пока клавиша
  // может быть зажата (ревью review-110 №4). Backend при выключении сам
  // снимает удержание, это страховка на рассинхрон.
  if (pttHoldActive.value) return false
  return !pttOf().enabled || !pttKeyAssigned.value
})
/** Ошибка `SendInput` видна, пока следующее успешное нажатие её не очистит. */
const pttLastError = computed(() => pttState.value?.last_error ?? null)
/** Неопределённое состояние ОС: часть событий отпускания могла не дойти
 * (review-110 №5). Предупреждение живёт самостоятельно — оно показывается
 * и без `last_error`, пока подтверждённое отпускание не снимет долг. */
const pttUnreleasedKeys = computed(() => pttState.value?.unreleased_keys ?? false)

/** Код отказа `lab_set_virtual_ptt_hold` в ключ локали; незнакомые строки
 * получают общий ключ с деталем — raw-текст без детали не показывается. */
function pttHoldErrorKey(error: unknown): string {
  const message = typeof error === 'string'
    ? error
    : error instanceof Error
      ? error.message
      : ''
  if (/^virtual_ptt_no_key/.test(message)) return 'lab.virtual_ptt.error.no_key'
  if (/^virtual_ptt_disabled/.test(message)) return 'lab.virtual_ptt.error.disabled'
  return 'lab.virtual_ptt.error.hold'
}

async function togglePttHold() {
  if (pttHoldDisabled.value) return
  const hold = !pttHoldActive.value
  pttHoldBusy.value = true
  try {
    await invoke(LAB_SET_VIRTUAL_PTT_HOLD_COMMAND, { hold })
    // Итоговое состояние приходит событием `virtual-ptt://state`.
  } catch (e) {
    // Стабильные коды показываются сами, остальное — общий ключ с деталем.
    const key = pttHoldErrorKey(e)
    if (key === 'lab.virtual_ptt.error.hold') {
      showMessage(t(key, { detail: normalizeCommandError(e).message }), 'error')
    } else {
      showMessage(t(key), 'error')
    }
  } finally {
    pttHoldBusy.value = false
  }
}

async function loadPttState() {
  try {
    pttState.value = await invoke<VirtualPttStateDto>(LAB_GET_VIRTUAL_PTT_STATE_COMMAND)
  } catch (e) {
    // Состояние — справочное: сбой загрузки не ломает секцию.
    debugError('[LabPanel] Failed to load the virtual PTT state:', e)
  }
}

/**
 * Черновик громкости на время перетаскивания/клавиатурного ввода:
 * `input` обновляет только его (без IPC, ползунок остаётся активным),
 * `change` применяет значение к настройкам и уходит в сохранение.
 */
const volumeDraft = ref<number | null>(null)

const volumePercent = computed(
  () => volumeDraft.value ?? lab.value?.background_input.volume_percent ?? 100,
)

function onVolumeInput(event: Event) {
  if (!props.active) return
  const input = event.target as HTMLInputElement
  volumeDraft.value = Math.min(100, Math.max(0, Math.round(input.valueAsNumber)))
}

function onVolumeChange(event: Event) {
  if (!props.active) return
  const input = event.target as HTMLInputElement
  const draft = volumeDraft.value ?? input.valueAsNumber
  volumeDraft.value = null
  applyVolume(draft)
}

// Уход из Lab останавливает предпрослушивание (панель живёт в v-show) и
// обновляет справочник назначений при возврате: правки в исходных панелях
// видны без перезапуска.
watch(
  () => props.active,
  (active) => {
    if (!active) {
      // Незавершённый черновик громкости теряется: отображение возвращается
      // к последнему подтверждённому значению. То же для черновика задержки
      // отпускания PTT.
      volumeDraft.value = null
      pttDelayDraft.value = null
      void stopPreview()
    } else {
      void loadIntercept()
      void loadPttState()
    }
  },
)

onMounted(async () => {
  void loadIntercept()
  // Состояние общего переключателя перехвата приходит событием и updating
  // назначений не требует перезапуска.
  await listenerScope.track(
    listen<unknown>('interception-changed', (event) => {
      if (!intercept.value) return
      const payload = event.payload as { InterceptionChanged?: boolean } | boolean | null
      if (typeof payload === 'boolean') {
        intercept.value.enabled = payload
      } else if (payload && typeof payload.InterceptionChanged === 'boolean') {
        intercept.value.enabled = payload.InterceptionChanged
      }
    }),
  )
  // Ошибка сигнала сеанса сохраняется для соответствующего сигнала независимо
  // от того, открыта ли панель, и видна при возврате в Lab. Сбой не влияет
  // на фоновый ввод — захват продолжает работать.
  await listenerScope.track(
    listen<unknown>(LAB_SOUND_FAILED_EVENT, (event) => {
      const failure = convertLabSoundCueFailure(event.payload)
      if (!failure) return
      const cueLabel = t(`lab.background_input.${failure.cue}.column`)
      stickyError.value = {
        cue: failure.cue,
        message: `${cueLabel}: ${t(LAB_FAILURE_LOCALE_KEYS[failure.code] ?? 'lab.error.generic')}`,
      }
    }),
  )
  // Живое состояние виртуального PTT: тоггл «Зажать PTT», признак нажатой
  // комбинации и последняя ошибка `SendInput`. Панель живёт в v-show, поэтому
  // событие принимается и при скрытой панели.
  await listenerScope.track(
    listen<VirtualPttStateDto>(VIRTUAL_PTT_STATE_EVENT, (event) => {
      pttState.value = event.payload
    }),
  )
  void loadPttState()
})

onUnmounted(() => {
  listenerScope.dispose()
  void stopPreview()
  void cancelPttRecording()
  // Безусловная очистка собственного заявления на общую запись: сбой backend-
  // очистки не должен оставить заблокированные локальные команды главного окна.
  detachPttSessionListeners()
  releasePttRecordingGuard()
  pttRecorder.dispose()
  if (messageTimeoutId !== null) clearTimeout(messageTimeoutId)
})
</script>

<template>
  <div class="lab-panel">
    <!-- Панельное уведомление: общая форма ui-notice сверху по центру панели.
         Сохранённая ошибка сигнала держится до исправления. -->
    <div v-if="notice" class="ui-notice-area">
      <div class="ui-notice" :class="noticeClass && `ui-notice--${noticeClass}`" role="status">
        {{ notice }}
      </div>
    </div>

    <template v-for="section in sections" :key="section.id">
      <section v-if="section.visible" class="ui-section lab-section" :data-lab-section="section.id">
        <template v-if="section.id === 'background-input'">
        <div class="lab-section-header">
          <FlaskConical :size="18" aria-hidden="true" />
          <h2 class="ui-section-title">{{ t('lab.background_input.title') }}</h2>
        </div>

        <p class="ui-description">{{ t('lab.background_input.description') }}</p>

        <!-- Фактические назначения запуска; редактирование остаётся в исходных
             панелях. Группы показывают ключи как клавиши и различают
             отсутствие назначения, отключённое сочетание и отключённый
             перехват. -->
        <div class="lab-assignments">
          <div class="lab-assignment" data-lab-assignment="hotkeys">
            <span class="ui-label ui-label--secondary">{{ t('lab.assignments.hotkeys') }}</span>
            <div class="lab-keys" :class="{ 'lab-keys--disabled': hotkeyOff }">
              <template v-if="hotkeyChips.length">
                <span v-for="chip in hotkeyChips" :key="chip" class="lab-key">{{ chip }}</span>
              </template>
              <span v-else class="lab-unassigned">{{ t('lab.assignments.unassigned') }}</span>
            </div>
            <span v-if="hotkeyOff" class="lab-assignment-note">{{ t('lab.assignments.disabled') }}</span>
          </div>
          <div class="lab-assignment" data-lab-assignment="intercept">
            <span class="ui-label ui-label--secondary">{{ t('lab.assignments.intercept') }}</span>
            <div class="lab-keys">
              <template v-if="interceptChips.length">
                <span v-for="chip in interceptChips" :key="chip" class="lab-key">{{ chip }}</span>
              </template>
              <span v-else class="lab-unassigned">{{ t('lab.assignments.unassigned') }}</span>
            </div>
            <span v-if="interceptOff" class="lab-assignment-note">{{ t('lab.assignments.intercept_disabled') }}</span>
          </div>
        </div>

        <!-- Две колонки сигналов; на узкой ширине и при увеличенном шрифте
             колонка остаётся одна (порог в rem растёт вместе с базой html). -->
        <div class="lab-cues">
          <div
            v-for="kind in LAB_CUE_KINDS"
            :key="kind"
            class="lab-cue"
            :data-lab-cue="kind"
          >
            <label class="ui-choice-label">
              <input
                type="checkbox"
                class="ui-choice-input"
                :checked="cueOf(kind).enabled"
                :disabled="saving || !active"
                @change="toggleCue(kind, $event)"
              />
              <span>{{ t(`lab.background_input.${kind}.column`) }}</span>
            </label>

            <div class="ui-composite lab-cue-controls">
              <button
                type="button"
                class="ui-input ui-composite-field lab-cue-file"
                :title="fileTitleOf(cueOf(kind))"
                :aria-label="t(`lab.background_input.${kind}.file_aria`)"
                :disabled="saving || !active"
                @click="pickCueFile(kind)"
              >
                <span class="lab-cue-file-name">{{ fileLabelOf(cueOf(kind)) }}</span>
                <FolderOpen class="lab-cue-file-icon" :size="18" aria-hidden="true" />
              </button>
              <button
                type="button"
                class="ui-icon-button ui-icon-button--adjacent ui-composite-action"
                :title="t('lab.background_input.preview')"
                :aria-label="t('lab.background_input.preview')"
                :disabled="previewing !== null || saving || !active"
                @click="previewCue(kind)"
              >
                <Play :size="18" />
              </button>
              <button
                v-if="previewing === kind"
                type="button"
                class="ui-icon-button ui-icon-button--adjacent ui-composite-action ui-action--stop"
                :title="t('lab.background_input.stop')"
                :aria-label="t('lab.background_input.stop')"
                @click="stopPreview"
              >
                <Square :size="18" />
              </button>
              <button
                type="button"
                class="ui-icon-button ui-icon-button--adjacent ui-composite-action ui-action--danger"
                :title="t('lab.background_input.reset')"
                :aria-label="t('lab.background_input.reset')"
                :disabled="!cueOf(kind).path || saving || !active"
                @click="resetCue(kind)"
              >
                <RotateCcw :size="18" />
              </button>
            </div>
          </div>
        </div>

        <!-- Общая громкость обоих сигналов и предпрослушивания, в процентах:
             громкость речи и её выключатель на неё не влияют. -->
        <div class="lab-volume">
          <label class="ui-label" for="lab-cue-volume">{{ t('lab.background_input.volume') }}</label>
          <div class="lab-volume-control">
            <input
              id="lab-cue-volume"
              type="range"
              min="0"
              max="100"
              step="1"
              :value="volumePercent"
              :disabled="!active"
              :aria-label="t('lab.background_input.volume')"
              @input="onVolumeInput"
              @change="onVolumeChange"
            />
            <span class="lab-volume-value">{{ volumePercent }}%</span>
          </div>
        </div>
        <p class="ui-hint">{{ t('lab.background_input.output_hint') }}</p>
        </template>

        <template v-else-if="section.id === 'turn-taking'">
        <div class="lab-section-header">
          <Hand :size="18" aria-hidden="true" />
          <h2 class="ui-section-title">{{ t('lab.turn_taking.title') }}</h2>
        </div>

        <p class="ui-description">{{ t('lab.turn_taking.description') }}</p>

        <!-- Фактические назначения запуска; редактирование остаётся в исходных
             панелях. -->
        <div class="lab-assignments">
          <div class="lab-assignment" data-lab-assignment="turn-taking-hotkeys">
            <span class="ui-label ui-label--secondary">{{ t('lab.assignments.hotkeys') }}</span>
            <div class="lab-keys" :class="{ 'lab-keys--disabled': turnTakingHotkeyOff }">
              <template v-if="turnTakingHotkeyChips.length">
                <span v-for="chip in turnTakingHotkeyChips" :key="chip" class="lab-key">{{ chip }}</span>
              </template>
              <span v-else class="lab-unassigned">{{ t('lab.assignments.unassigned') }}</span>
            </div>
            <span v-if="turnTakingHotkeyOff" class="lab-assignment-note">{{ t('lab.assignments.disabled') }}</span>
          </div>
          <div class="lab-assignment" data-lab-assignment="turn-taking-local-hotkeys">
            <span class="ui-label ui-label--secondary">{{ t('lab.assignments.local_hotkeys') }}</span>
            <div class="lab-keys" :class="{ 'lab-keys--disabled': turnTakingLocalHotkeyOff }">
              <template v-if="turnTakingLocalHotkeyChips.length">
                <span v-for="chip in turnTakingLocalHotkeyChips" :key="chip" class="lab-key">{{ chip }}</span>
              </template>
              <span v-else class="lab-unassigned">{{ t('lab.assignments.unassigned') }}</span>
            </div>
            <span v-if="turnTakingLocalHotkeyOff" class="lab-assignment-note">{{ t('lab.assignments.disabled') }}</span>
          </div>
          <div class="lab-assignment" data-lab-assignment="turn-taking-intercept">
            <span class="ui-label ui-label--secondary">{{ t('lab.assignments.intercept') }}</span>
            <div class="lab-keys">
              <template v-if="turnTakingInterceptChips.length">
                <span v-for="chip in turnTakingInterceptChips" :key="chip" class="lab-key">{{ chip }}</span>
              </template>
              <span v-else class="lab-unassigned">{{ t('lab.assignments.unassigned') }}</span>
            </div>
            <span v-if="interceptOff" class="lab-assignment-note">{{ t('lab.assignments.intercept_disabled') }}</span>
          </div>
        </div>

        <!-- Переключатель команды и файл клипа: локальное предпрослушивание
             всегда играет только в локальные динамики. -->
        <div class="lab-turn-taking-controls" data-lab-turn-taking-controls>
          <label class="ui-choice-label">
            <input
              type="checkbox"
              class="ui-choice-input"
              :checked="turnTakingOf().enabled"
              :disabled="saving || !active"
              @change="toggleTurnTaking"
            />
            <span>{{ t('lab.turn_taking.enable') }}</span>
          </label>

          <div class="ui-composite lab-turn-taking-file">
            <button
              type="button"
              class="ui-input ui-composite-field lab-cue-file"
              :title="ttFileTitle"
              :aria-label="t('lab.turn_taking.file_aria')"
              :disabled="saving || !active"
              @click="pickTurnTakingFile"
            >
              <span class="lab-cue-file-name">{{ ttFileLabel }}</span>
              <FolderOpen class="lab-cue-file-icon" :size="18" aria-hidden="true" />
            </button>
            <button
              type="button"
              class="ui-icon-button ui-icon-button--adjacent ui-composite-action"
              :title="t('lab.turn_taking.preview')"
              :aria-label="t('lab.turn_taking.preview')"
              :disabled="previewing !== null || !turnTakingOf().path || saving || !active"
              @click="previewTurnTaking"
            >
              <Play :size="18" />
            </button>
            <button
              v-if="previewing === 'turn-taking'"
              type="button"
              class="ui-icon-button ui-icon-button--adjacent ui-composite-action ui-action--stop"
              :title="t('lab.turn_taking.stop')"
              :aria-label="t('lab.turn_taking.stop')"
              @click="stopPreview"
            >
              <Square :size="18" />
            </button>
            <button
              type="button"
              class="ui-icon-button ui-icon-button--adjacent ui-composite-action ui-action--danger"
              :title="t('lab.turn_taking.reset')"
              :aria-label="t('lab.turn_taking.reset')"
              :disabled="!turnTakingOf().path || saving || !active"
              @click="resetTurnTaking"
            >
              <RotateCcw :size="18" />
            </button>
          </div>
        </div>

        <p
          class="ui-hint"
          data-lab-route="turn-taking"
          :title="t('lab.turn_taking.hint')"
        >
          {{ t('lab.turn_taking.route') }}
        </p>
        </template>

        <template v-else-if="section.id === 'virtual-ptt'">
        <div class="lab-section-header">
          <Keyboard :size="18" aria-hidden="true" />
          <h2 class="ui-section-title">{{ t('lab.virtual_ptt.title') }}</h2>
        </div>

        <p class="ui-description">{{ t('lab.virtual_ptt.description') }}</p>

        <!-- Справочное назначение локального тоггла toggle_virtual_ptt;
             редактирование остаётся в «Горячих клавишах». -->
        <div class="lab-assignments">
          <div class="lab-assignment" data-lab-assignment="ptt-local-hotkeys">
            <span class="ui-label ui-label--secondary">{{ t('lab.assignments.local_hotkeys') }}</span>
            <div class="lab-keys" :class="{ 'lab-keys--disabled': pttLocalHotkeyOff }">
              <template v-if="pttLocalHotkeyChips.length">
                <span v-for="chip in pttLocalHotkeyChips" :key="chip" class="lab-key">{{ chip }}</span>
              </template>
              <span v-else class="lab-unassigned">{{ t('lab.assignments.unassigned') }}</span>
            </div>
            <span v-if="pttLocalHotkeyOff" class="lab-assignment-note">{{ t('lab.assignments.disabled') }}</span>
          </div>
        </div>

        <div class="lab-ptt-controls" data-lab-ptt-controls>
          <label class="ui-choice-label">
            <input
              type="checkbox"
              class="ui-choice-input"
              :checked="pttOf().enabled"
              :disabled="saving || !active"
              @change="toggleVirtualPtt"
            />
            <span>{{ t('lab.virtual_ptt.enable') }}</span>
          </label>

          <!-- Клавиша PTT: запись через штатный hotkey_recorder, очистка
               возвращает к «не назначено» и снимает ручное удержание. -->
          <div class="ui-composite lab-ptt-key">
            <button
              type="button"
              class="ui-input ui-composite-field lab-ptt-key-field"
              data-lab-ptt-key-field
              :title="pttHotkeyChips.length ? formatPttCombo(pttOf().hotkey) : t('lab.virtual_ptt.key_missing')"
              :aria-label="t('lab.virtual_ptt.key_aria')"
              :disabled="saving || recordingPttKey || pttRecordingBusy || !active"
              @click="startPttRecording"
            >
              <span class="lab-cue-file-name">{{ pttKeyLabel }}</span>
              <Keyboard class="lab-cue-file-icon" :size="18" aria-hidden="true" />
            </button>
            <button
              v-if="!recordingPttKey"
              type="button"
              class="ui-icon-button ui-icon-button--adjacent ui-composite-action"
              :title="t('lab.virtual_ptt.record')"
              :aria-label="t('lab.virtual_ptt.record')"
              :disabled="saving || pttRecordingBusy || !active"
              @click="startPttRecording"
            >
              <Keyboard :size="18" />
            </button>
            <button
              v-else
              type="button"
              class="ui-icon-button ui-icon-button--adjacent ui-composite-action ui-action--stop"
              :title="t('common.cancel')"
              :aria-label="t('common.cancel')"
              @click="cancelPttRecording()"
            >
              <Square :size="18" />
            </button>
            <button
              type="button"
              class="ui-icon-button ui-icon-button--adjacent ui-composite-action ui-action--danger"
              :title="t('lab.virtual_ptt.clear')"
              :aria-label="t('lab.virtual_ptt.clear')"
              :disabled="!pttKeyAssigned || saving || !active"
              @click="clearPttKey"
            >
              <RotateCcw :size="18" />
            </button>
          </div>
        </div>

        <p v-if="recordingPttKey" class="ui-hint" data-lab-ptt-recording aria-live="polite">
          {{ t('hotkeys.action.press') }}<template v-if="pttRecordingPreview"> — {{ pttRecordingPreview }}</template>
        </p>

        <!-- Задержка отпускания: 0..=2000 мс с шагом 50, черновик без IPC
             на input, сохранение на change. -->
        <div class="lab-volume">
          <label class="ui-label" for="lab-ptt-delay">{{ t('lab.virtual_ptt.delay') }}</label>
          <div class="lab-ptt-delay-control">
            <input
              id="lab-ptt-delay"
              type="number"
              min="0"
              :max="String(pttDelayMax)"
              step="50"
              :value="pttDelayValue"
              :disabled="!active"
              :aria-label="t('lab.virtual_ptt.delay')"
              @input="onPttDelayInput"
              @change="onPttDelayChange"
            />
            <span class="lab-volume-value">{{ t('lab.virtual_ptt.delay_unit') }}</span>
          </div>
        </div>
        <p class="ui-hint">{{ t('lab.virtual_ptt.delay_hint') }}</p>

        <!-- Ручное удержание для живой проверки в целевом приложении:
             активно, пока тоггл включён; без включённого режима или клавиши
             недоступно, но отпускание при активном удержании остаётся
             возможным. -->
        <div class="lab-ptt-hold" data-lab-ptt-hold>
          <button
            type="button"
            class="ui-button lab-ptt-hold-btn"
            :class="{ 'lab-ptt-hold-btn--active': pttHoldActive }"
            :aria-pressed="pttHoldActive"
            :title="t('lab.virtual_ptt.hold_title')"
            :disabled="pttHoldDisabled"
            @click="togglePttHold"
          >
            {{ t('lab.virtual_ptt.hold') }}
          </button>
          <span class="lab-ptt-state" data-lab-ptt-state>
            <template v-if="pttPressed">{{ t('lab.virtual_ptt.state.pressed') }}</template>
            <template v-else>{{ t('lab.virtual_ptt.state.released') }}</template>
          </span>
        </div>

        <p v-if="pttLastError" class="ui-hint lab-ptt-error" data-lab-ptt-error role="status">
          {{ t('lab.virtual_ptt.error.last', { detail: pttLastError }) }}
        </p>
        <!-- Неопределённое состояние клавиши: показывается и без last_error,
             снимается подтверждённым отпусканием (review-110 №5). -->
        <p v-if="pttUnreleasedKeys" class="ui-hint lab-ptt-warning" data-lab-ptt-warning role="status">
          {{ t('lab.virtual_ptt.warning.unreleased') }}
        </p>
        <p class="ui-hint">{{ t('lab.virtual_ptt.hint') }}</p>
        </template>
      </section>
    </template>
  </div>
</template>

<style scoped>
.lab-panel {
  max-width: 900px;
  margin: 0 auto;
}

.lab-section {
  background: var(--color-bg-field);
  border: 1px solid var(--color-border);
  border-radius: 12px;
  backdrop-filter: blur(8px);
}

.lab-section-header {
  display: flex;
  align-items: center;
  gap: 0.6rem;
  color: var(--color-text-primary);
  margin-bottom: var(--ui-hint-gap);
}

.lab-section-header .ui-section-title {
  margin: 0;
}

/* --- назначения запуска --- */

.lab-assignments {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 16rem), 1fr));
  gap: var(--ui-row-gap);
  margin-top: var(--ui-row-gap);
  padding: var(--ui-row-gap) var(--ui-field-group-gap);
  border: 1px solid var(--color-border);
  border-radius: var(--ui-radius);
}

.lab-assignment {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--ui-field-group-gap);
  min-width: 0;
}

.lab-keys {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.25rem;
  min-width: 0;
}

.lab-keys--disabled .lab-key {
  opacity: 0.5;
}

.lab-key {
  display: inline-flex;
  align-items: center;
  padding: 0.1rem 0.45rem;
  border: 1px solid var(--color-border-strong);
  border-radius: var(--ui-radius);
  background: var(--kbd-bg);
  font-size: var(--ui-text-size-hint);
  line-height: var(--ui-line-height-control);
  color: var(--color-text-primary);
  white-space: nowrap;
}

.lab-unassigned,
.lab-assignment-note {
  font-size: var(--ui-text-size-hint);
  color: var(--color-text-muted);
}

/* --- сигналы --- */

.lab-cues {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 12.5rem), 1fr));
  gap: var(--ui-field-group-gap);
  margin-top: var(--ui-row-gap);
}

.lab-cue {
  min-width: 0;
  display: flex;
  flex-direction: column;
}

.lab-cue-controls {
  margin-top: auto;
  padding-top: var(--ui-hint-gap);
}

/* Поле выбора — кнопка в форме поля: вся область открывает диалог, справа
   внутри поля — иконка папки. */
.lab-cue-file {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: var(--ui-field-group-gap);
  text-align: left;
  cursor: pointer;
  color: var(--color-text-primary);
}

.lab-cues .lab-cue-file {
  padding-inline: var(--ui-field-group-gap);
}

.lab-cue-file:disabled {
  cursor: not-allowed;
}

.lab-cue-file:focus-visible {
  outline: 2px solid var(--color-accent);
  outline-offset: 2px;
}

.lab-cue-file-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.lab-cue-file-icon {
  flex-shrink: 0;
  color: var(--color-text-secondary);
}

/* --- занять очередь в разговоре --- */

/* Переключатель команды и файл клипа в одну строку; на узкой ширине файл
   переносится под переключатель без горизонтального переполнения. */
.lab-turn-taking-controls {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--ui-row-gap);
  margin-top: var(--ui-row-gap);
}

.lab-turn-taking-file {
  flex: 1;
  min-width: min(100%, 18rem);
}

/* --- виртуальный PTT --- */

/* Переключатель режима и поле клавиши в одну строку; на узкой ширине поле
   переносится под переключатель без горизонтального переполнения. */
.lab-ptt-controls {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--ui-row-gap);
  margin-top: var(--ui-row-gap);
}

.lab-ptt-key {
  flex: 1;
  min-width: min(100%, 16rem);
}

/* Поле клавиши — кнопка в форме поля: клик запускает запись, справа —
   иконка клавиатуры. */
.lab-ptt-key-field {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: var(--ui-field-group-gap);
  text-align: left;
  cursor: pointer;
  color: var(--color-text-primary);
  padding-inline: var(--ui-field-group-gap);
}

.lab-ptt-key-field:disabled {
  cursor: not-allowed;
}

.lab-ptt-delay-control {
  display: flex;
  align-items: center;
  gap: var(--ui-field-group-gap);
  flex: 1;
  min-width: 10rem;
}

.lab-ptt-delay-control input[type='number'] {
  width: 7rem;
  min-width: 0;
}

/* Ручное удержание: строка из тоггла и признака фактического состояния. */
.lab-ptt-hold {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--ui-field-group-gap);
  margin-top: var(--ui-row-gap);
}

.lab-ptt-hold-btn--active {
  border-color: var(--color-accent);
  color: var(--color-accent);
}

.lab-ptt-state {
  font-size: var(--ui-text-size-hint);
  color: var(--color-text-secondary);
}

.lab-ptt-error {
  color: var(--ui-notice-text-error);
}

.lab-ptt-warning {
  color: var(--ui-notice-text-warning);
}

/* --- громкость --- */

.lab-volume {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--ui-field-group-gap);
  margin-top: var(--ui-row-gap);
}

.lab-volume-control {
  display: flex;
  align-items: center;
  gap: var(--ui-field-group-gap);
  flex: 1;
  min-width: 12rem;
}

.lab-volume-control input[type='range'] {
  flex: 1;
  min-width: 0;
  accent-color: var(--color-accent);
}

.lab-volume-value {
  min-width: 3.2rem;
  text-align: end;
  font-size: var(--ui-text-size-hint);
  color: var(--color-text-secondary);
}
</style>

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
import type { LabSettingsDto, LabSoundCueDto, LabTurnTakingSettingsDto } from '../types/settings'
import { useAppSettings } from '../composables/useAppSettings'
import { formatInterceptKey, formatNumpadKeyLabel } from '../utils/interceptKeys'
import { t } from '../i18n'
import { debugError } from '../utils/debug'
import { FlaskConical, FolderOpen, Hand, Play, RotateCcw, Square } from 'lucide-vue-next'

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
      // к последнему подтверждённому значению.
      volumeDraft.value = null
      void stopPreview()
    } else {
      void loadIntercept()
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
})

onUnmounted(() => {
  listenerScope.dispose()
  void stopPreview()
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

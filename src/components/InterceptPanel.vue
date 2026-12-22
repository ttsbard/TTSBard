<script setup lang="ts">
import { ref, computed, watch, onMounted, onUnmounted } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { createAsyncCleanupScope } from '../utils/asyncCleanup'
import { resolveInterceptKey, formatInterceptKey, isKnownInterceptKey } from '../utils/interceptKeys'
import {
  getSharedWindowHotkeyRecorder,
  HOTKEY_RECORDING_FORCE_RESTORED_EVENT,
  forceRestoredSessionId,
  presentHotkeyFailure,
  type WindowHotkeyCapture,
} from '../composables/useWindowHotkeyRecorder'
import { normalizeCommandError } from '../ipc/commandError'
import {
  setMainWindowOutputControlsRecording,
} from '../composables/useMainWindowOutputControls'
import { Crosshair, Trash2, Keyboard, Check, X, TriangleAlert } from 'lucide-vue-next'
import { t } from '../i18n'

const props = withDefaults(defineProps<{ active?: boolean }>(), { active: true })

interface InterceptBindingDto {
  key: string
  action: string
}

interface InterceptSettingsDto {
  enabled: boolean
  allow_any_key: boolean
  bindings: InterceptBindingDto[]
}

const isLoading = ref(false)
const settings = ref<InterceptSettingsDto | null>(null)
const recordingKey = ref(false)
const recordingBusy = ref(false)
let recordingOperation: Promise<void> = Promise.resolve()

// The window-level recorder shared with the other recording surfaces; this
// panel's sessions are identified by their own owner object, so a cancel
// from a stale instance never touches a newer panel's session.
const hotkeyRecorder = getSharedWindowHotkeyRecorder()
const panelOwner = { surface: 'intercept-panel' }

// Panel-level mirror of the shared recording claim: every release idempotent,
// so a cancel path and the session callbacks can both call it.
let sessionClaimActive = false

function claimRecordingGuard() {
  if (sessionClaimActive) return
  sessionClaimActive = true
  setMainWindowOutputControlsRecording('intercept-panel', true)
}

function releaseRecordingGuard() {
  if (!sessionClaimActive) return
  sessionClaimActive = false
  setMainWindowOutputControlsRecording('intercept-panel', false)
}

const keyOccupied = ref(false)
let occupiedTimeoutId: ReturnType<typeof setTimeout> | null = null

function clearOccupied() {
  if (occupiedTimeoutId !== null) clearTimeout(occupiedTimeoutId)
  occupiedTimeoutId = null
  keyOccupied.value = false
}
const recordingKeyFor = ref<string | null>(null)
const savingAllowAnyKey = ref(false)
const newBindingAction = ref<string>('show_main_window')
const errorMessage = ref<string | null>(null)
const messageState = ref<'error' | 'success' | 'warning' | null>(null)
let messageTimeoutId: ReturnType<typeof setTimeout> | null = null
const listenerScope = createAsyncCleanupScope()

// The backend session id of this panel's live recording (hotkey_sessions.rs):
// `prepare_hotkey_recording` hands it out, `restore` consumes it, and the
// force-restored event is matched against it. Recording sessions are
// serialized by the shared recorder, so at most one id lives here at a time.
let preparedSessionId: number | null = null

// The Rust recording monitor restores a session abandoned past the emergency
// timeout and announces it with `hotkey-recording://force-restored`
// (hotkey_sessions.rs). The panel that prepared that exact session cancels
// its recording without saving; foreign ids change nothing here.
listenerScope.track(
  listen(HOTKEY_RECORDING_FORCE_RESTORED_EVENT, (event) => {
    const sessionId = forceRestoredSessionId(event.payload)
    if (sessionId === null || sessionId !== preparedSessionId) return
    cancelRecordingKey()
    if (props.active) showMessage(t('hotkeys.recording_force_restored'), 'warning')
  }),
)

/** Ends the recording UI: the controller keeps draining the held keys. */
function finishRecordingUi() {
  recordingKey.value = false
  releaseRecordingGuard()
}

function showSessionError(error: unknown) {
  if (!props.active || listenerScope.disposed) return
  // Coded refusals of the recording lifecycle (PTT busy, a running background
  // capture, …) are presented through the shared localization map — codes and
  // backend text never reach the user; the benign stale-session answer stays
  // silent; anything else keeps the generic prefix with the IPC detail.
  const view = presentHotkeyFailure(error)
  if (view.message !== null) {
    showMessage(view.message, 'error')
    return
  }
  if (view.benign) return
  showMessage(t('intercept.error.generic', { detail: normalizeCommandError(error).message }), 'error')
}

/**
 * Intercept key rules on top of the captured physical key (hotkeys-contract
 * §1 «Перехват»: the stored key matches regardless of modifiers). Returns
 * `null` for a key this panel must keep waiting on: an unsuitable key in
 * restricted mode or a key already bound here — the recording continues.
 */
function resolveInterceptCandidate(capture: WindowHotkeyCapture, allowAnyKey: boolean): string | null {
  const canonicalName = resolveInterceptKey(
    { key: capture.key ?? '', code: capture.code, keyCode: capture.keyCode ?? 0, repeat: false },
    allowAnyKey,
  )
  if (canonicalName === null) {
    if (!allowAnyKey) {
      showMessage(t('intercept.error.numpad_only'), 'warning')
    }
    return null
  }
  if (settings.value?.bindings.some((binding) => binding.key === canonicalName)) {
    clearOccupied()
    keyOccupied.value = true
    occupiedTimeoutId = setTimeout(clearOccupied, 2000)
    return null
  }
  return canonicalName
}

const ACTION_IDS = [
  'show_main_window',
  'show_soundpanel_window',
  'show_playback_control_window',
  'playback_pause',
  'playback_stop',
  'playback_repeat',
  'ocr_capture',
  'no_focus_capture',
  'turn_taking',
] as const

const ACTIONS = computed<{ value: string; label: string }[]>(() =>
  ACTION_IDS.map((id) => ({ value: id, label: t(`intercept.actions.${id}`) })),
)

async function loadSettings() {
  try {
    isLoading.value = true
    settings.value = await invoke<InterceptSettingsDto>('get_intercept_settings')
  } catch (e) {
    showMessage(t('intercept.error.load', { detail: (e as Error).message }), 'error')
  } finally {
    isLoading.value = false
  }
}

async function toggleEnabled() {
  if (!settings.value) return
  try {
    const newVal = !settings.value.enabled
    await invoke('set_intercept_enabled', { enabled: newVal })
  } catch (e) {
    showMessage(t('intercept.error.generic', { detail: normalizeCommandError(e).message }), 'error')
  }
}

async function toggleAllowAnyKey(event: Event) {
  const input = event.target as HTMLInputElement
  if (!settings.value || !props.active || isLoading.value || savingAllowAnyKey.value || recordingBusy.value || recordingKey.value || recordingKeyFor.value) {
    input.checked = settings.value?.allow_any_key ?? false
    return
  }
  const next = !settings.value.allow_any_key
  input.checked = settings.value.allow_any_key
  savingAllowAnyKey.value = true
  try {
    await invoke('set_intercept_allow_any_key', { allowAnyKey: next })
    settings.value.allow_any_key = next
    await loadSettings()
  } catch (e) {
    showMessage(t('intercept.error.generic', { detail: normalizeCommandError(e).message }), 'error')
  } finally {
    savingAllowAnyKey.value = false
  }
}

function startRecordingKey(): Promise<void> {
  if (!settings.value || !props.active || listenerScope.disposed || isLoading.value || savingAllowAnyKey.value || recordingBusy.value || recordingKey.value || recordingKeyFor.value) return Promise.resolve()
  recordingBusy.value = true
  // Same frontend guard contract as the other recording surfaces: the claim
  // goes up before the backend answers, so the window between the record
  // click and the IPC response is isolated too — the root output listener
  // must not consume the key being recorded. Every exit path releases it
  // (capture, cancel, error), regardless of IPC success.
  claimRecordingGuard()
  clearOccupied()
  recordingKeyFor.value = null
  errorMessage.value = null
  const allowAnyKey = settings.value.allow_any_key
  recordingOperation = hotkeyRecorder
    .start({
      owner: panelOwner,
      // Restricted mode keeps the Escape cancel; unrestricted mode records
      // Escape like any other key.
      escapeCancels: !allowAnyKey,
      prepare: async () => {
        preparedSessionId = await invoke<number>('prepare_hotkey_recording')
      },
      restore: async () => {
        const sessionId = preparedSessionId
        preparedSessionId = null
        // A failed prepare rolled the backend back itself: nothing to restore.
        if (typeof sessionId !== 'number') return
        await invoke('restore_hotkey_recording', { sessionId })
      },
      toCandidate: (capture) => resolveInterceptCandidate(capture, allowAnyKey),
      // The intercept binding is persisted by the confirmation row after the
      // user picks an action; the session itself persists nothing.
      save: async () => {},
      onCaptured: (canonicalName) => {
        clearOccupied()
        recordingKeyFor.value = canonicalName
        finishRecordingUi()
      },
      onCancelled: () => finishRecordingUi(),
      onPrepareError: (error) => {
        finishRecordingUi()
        showSessionError(error)
      },
      onRestoreError: (error) => showSessionError(error),
    })
    .then((outcome) => {
      if (outcome === 'recording') {
        recordingKey.value = true
      } else {
        // The callbacks above already tore the UI down; keep it consistent
        // for any path that could skip them.
        finishRecordingUi()
      }
    })
    .finally(() => {
      recordingBusy.value = false
    })
  return recordingOperation
}

function cancelRecordingKey(clearSelection = true): void {
  hotkeyRecorder.cancel(panelOwner)
  clearOccupied()
  // A live session fires `onCancelled` synchronously; a start still in flight
  // (or queued behind another surface's restore) is marked cancelled and
  // finishes through the same callback when the backend settles it.
  finishRecordingUi()
  if (clearSelection) recordingKeyFor.value = null
}

watch(() => props.active, (active) => {
  if (!active) {
    cancelRecordingKey()
    recordingKeyFor.value = null
    newBindingAction.value = 'show_main_window'
  }
}, { flush: 'sync' })

async function saveBinding() {
  if (!recordingKeyFor.value || !settings.value || recordingBusy.value) return
  const key = recordingKeyFor.value
  const action = newBindingAction.value
  try {
    await invoke('set_intercept_binding', { key, action })
    await loadSettings()
  } catch (e) {
    showMessage(t('intercept.error.generic', { detail: normalizeCommandError(e).message }), 'error')
  }
  recordingKeyFor.value = null
  newBindingAction.value = 'show_main_window'
}

async function updateBindingAction(binding: InterceptBindingDto, action: string) {
  try {
    await invoke('set_intercept_binding', { key: binding.key, action })
    await loadSettings()
  } catch (e) {
    showMessage(t('intercept.error.generic', { detail: normalizeCommandError(e).message }), 'error')
  }
}

async function removeBinding(key: string) {
  try {
    await invoke('clear_intercept_binding', { key })
    await loadSettings()
  } catch (e) {
    showMessage(t('intercept.error.generic', { detail: normalizeCommandError(e).message }), 'error')
  }
}

function showMessage(msg: string, type: 'error' | 'success' | 'warning') {
  errorMessage.value = msg
  messageState.value = type
  if (messageTimeoutId !== null) clearTimeout(messageTimeoutId)
  messageTimeoutId = setTimeout(() => {
    errorMessage.value = null
    messageState.value = null
    messageTimeoutId = null
  }, 3000)
}

onMounted(async () => {
  await loadSettings()
  // Payload приходит как весь AppEvent enum ({"InterceptionChanged": <bool>}),
  // а НЕ как чистый bool. Извлекаем реальное значение, иначе toggle «залипает»
  // во включённом виде (объект всегда truthy).
  await listenerScope.track(
    listen<unknown>('interception-changed', (event) => {
      if (!settings.value) return
      const payload = event.payload as { InterceptionChanged?: boolean } | boolean | null
      if (typeof payload === 'boolean') {
        settings.value.enabled = payload
      } else if (payload && typeof payload.InterceptionChanged === 'boolean') {
        settings.value.enabled = payload.InterceptionChanged
      }
    }),
  )
})

onUnmounted(() => {
  listenerScope.dispose()
  cancelRecordingKey()
  // Unconditional: the panel's own claim is dropped even if the session book
  // above had nothing left to roll back — a failed backend cleanup must not
  // leave the main-window output toggles blocked after unmount. The shared
  // recorder itself stays alive for the other recording surfaces; its
  // session finishes (restore included) on its own.
  releaseRecordingGuard()
  clearOccupied()
  if (messageTimeoutId !== null) clearTimeout(messageTimeoutId)
})
</script>

<template>
  <div class="intercept-panel">
    <!-- Compact severity notice: shared ui-notice form in a zero-height layer
         at the top centre of this panel's own area. The legacy message-box and
         bare severity classes are kept only as compatibility hooks. -->
    <div v-if="errorMessage" class="ui-notice-area">
      <div
        class="message-box ui-notice"
        :class="[messageState, messageState && `ui-notice--${messageState}`]"
      >
        {{ errorMessage }}
      </div>
    </div>

    <div class="setting-section ui-section">
      <!-- Toggle -->
      <div class="toggle-row">
        <div class="toggle-label ui-section-title">
          <Crosshair :size="18" />
          <span>{{ t('intercept.title') }}</span>
        </div>
        <label class="toggle-switch">
          <input
            type="checkbox"
            :checked="settings?.enabled ?? false"
            @change="toggleEnabled"
          />
          <span class="toggle-slider" />
        </label>
      </div>

      <p class="hint-text ui-description">
        {{ t('intercept.description') }}
      </p>

      <p class="hint-text ui-description">
        {{ settings?.allow_any_key ? t('intercept.hint_unrestricted') : t('intercept.hint') }}
      </p>

      <div class="unrestricted-row">
        <label class="ui-choice-label">
          <input
            type="checkbox"
            class="ui-choice-input"
            :checked="settings?.allow_any_key ?? false"
      :disabled="!settings || isLoading || savingAllowAnyKey || recordingBusy || recordingKey || !!recordingKeyFor"
            @change="toggleAllowAnyKey"
          />
          <span>{{ t('intercept.allow_any_key') }}</span>
        </label>
      </div>
      <p class="unrestricted-warning ui-hint ui-hint--choice">
        {{ t('intercept.allow_any_key_warning') }}
      </p>

      <!-- Bindings list -->
      <div class="bindings-section">
        <div class="bindings-header">
          <span class="section-title ui-group-title">{{ t('intercept.bindings') }}</span>
          <div class="record-actions">
          <button
            v-if="!recordingKey && !recordingKeyFor"
            @click="startRecordingKey"
            :disabled="!settings || !active || isLoading || savingAllowAnyKey || recordingBusy"
            class="record-btn ui-icon-button"
            :title="t('intercept.record')"
            :aria-label="t('intercept.record')"
          >
            <Keyboard :size="18" />
          </button>
          <button
            v-if="recordingKey"
            class="record-btn recording ui-icon-button"
            disabled
            aria-live="polite"
          >
            <TriangleAlert v-if="keyOccupied" :size="18" />
            <Keyboard v-else :size="18" />
            <span>{{ keyOccupied ? t('intercept.key_occupied') : t('hotkeys.action.press') }}</span>
          </button>
          <button
            v-if="recordingKey || recordingBusy"
            @click="cancelRecordingKey()"
            class="ui-icon-button"
            :title="t('common.cancel')"
            :aria-label="t('common.cancel')"
          >
            <X :size="18" />
          </button>
          </div>
        </div>

        <!-- New binding confirmation -->
        <div v-if="recordingKeyFor" class="new-binding-row">
          <span class="key-badge">{{ formatInterceptKey(recordingKeyFor) }}</span>
          <span class="arrow">→</span>
          <select v-model="newBindingAction" class="ui-select action-select">
            <option v-for="a in ACTIONS" :key="a.value" :value="a.value">
              {{ a.label }}
            </option>
          </select>
          <button @click="saveBinding" :disabled="recordingBusy" class="ui-icon-button" :title="t('common.add')" :aria-label="t('common.add')">
            <Check :size="18" />
          </button>
          <button @click="(recordingKeyFor = null, newBindingAction = 'show_main_window')" class="ui-icon-button" :title="t('common.cancel')" :aria-label="t('common.cancel')">
            <X :size="18" />
          </button>
        </div>

        <div v-if="settings && settings.bindings.length === 0 && !recordingKeyFor" class="empty-hint ui-hint">
          {{ settings.allow_any_key ? t('intercept.empty_hint_unrestricted') : t('intercept.empty_hint') }}
        </div>

        <div v-if="settings?.bindings.length" class="ui-menu ui-menu--embedded">
        <div v-for="binding in settings?.bindings ?? []" :key="binding.key" class="binding-row">
          <span
            class="key-badge"
            :class="{ 'unknown-key': !isKnownInterceptKey(binding.key) }"
            :title="!isKnownInterceptKey(binding.key) ? t('intercept.unknown_key') : undefined"
          >
            {{ formatInterceptKey(binding.key) }}
            <span v-if="!isKnownInterceptKey(binding.key)" class="hotkey-unknown-badge">({{ t('intercept.unknown_key') }})</span>
          </span>
          <span class="arrow">→</span>
          <select
            :value="binding.action"
            @change="updateBindingAction(binding, ($event.target as HTMLSelectElement).value)"
            class="ui-select action-select"
          >
            <option v-for="a in ACTIONS" :key="a.value" :value="a.value">
              {{ a.label }}
            </option>
          </select>
          <button
            @click="removeBinding(binding.key)"
            class="remove-btn ui-icon-button ui-icon-button--adjacent ui-action--danger"
            :title="t('intercept.clear_binding')"
            :aria-label="t('intercept.clear_binding')"
          >
            <Trash2 :size="18" />
          </button>
        </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.intercept-panel {
  max-width: 900px;
  margin: 0 auto;
}

.setting-section {
  background: var(--color-bg-field);
  border: 1px solid var(--color-border);
  border-radius: 12px;
  backdrop-filter: blur(8px);
}

.toggle-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding-bottom: 8px;
  border-bottom: 1px solid var(--color-border);
  margin-bottom: 1rem;
}

.toggle-label {
  display: flex;
  align-items: center;
  gap: 0.6rem;
  color: var(--color-text-primary);
}

.toggle-switch {
  position: relative;
  display: inline-block;
  width: 44px;
  height: 24px;
}

.toggle-switch input {
  opacity: 0;
  width: 0;
  height: 0;
}

.toggle-slider {
  position: absolute;
  cursor: pointer;
  inset: 0;
  background: var(--color-bg-elevated);
  border: 1px solid var(--color-border);
  border-radius: 24px;
  transition: 0.25s;
}

.toggle-slider::before {
  content: '';
  position: absolute;
  height: 18px;
  width: 18px;
  left: 2px;
  bottom: 2px;
  background: var(--color-text-secondary);
  border-radius: 50%;
  transition: 0.25s;
}

.toggle-switch input:checked + .toggle-slider {
  background: var(--color-accent);
  border-color: var(--color-accent);
}

.toggle-switch input:checked + .toggle-slider::before {
  transform: translateX(20px);
  background: var(--color-text-white);
}

.hint-text {
  margin: 0 0 var(--ui-row-gap);
}

.unrestricted-row {
  margin-bottom: var(--ui-hint-gap);
}

.unrestricted-warning {
  margin-top: 0;
  margin-bottom: var(--ui-row-gap);
}

.bindings-section {
  margin-top: 8px;
}

.bindings-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 12px;
}

.section-title {
  color: var(--color-text-primary);
}

.record-btn {
  gap: var(--ui-field-group-gap);
}

.record-actions {
  display: flex;
  align-items: center;
  gap: var(--ui-field-group-gap);
}

.record-btn.recording {
  width: auto;
  padding: 0 var(--ui-control-padding-x);
  animation: pulse 1s infinite;
  background: var(--warning-bg);
  border-color: var(--warning-border);
}

.record-btn.recording:disabled {
  opacity: 1;
}

.new-binding-row {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 12px;
  padding: var(--ui-menu-item-padding-y) calc(var(--ui-menu-item-padding-x) + var(--ui-menu-padding));
  background: var(--color-bg-field);
  border: 1px solid var(--color-accent);
  border-radius: 8px;
}

.empty-hint {
  padding: 12px 0;
}

.binding-row {
  display: flex;
  align-items: center;
  gap: var(--ui-field-group-gap);
  padding: var(--ui-menu-item-padding-y) var(--ui-menu-item-padding-x);
}

.key-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-height: var(--ui-control-min-height);
  box-sizing: border-box;
  flex-shrink: 0;
  padding: 0.25rem 0.6rem;
  background: var(--color-bg-field);
  border: 1px solid var(--color-border);
  border-radius: 6px;
  font-family: var(--font-mono);
  font-size: 0.85rem;
  color: var(--color-text-primary);
  min-width: 80px;
  text-align: center;
}

.arrow {
  color: var(--color-text-muted);
  font-size: 0.9rem;
}

.action-select {
  flex: 1;
  min-width: 0;
}

@keyframes pulse {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.7; }
}
</style>

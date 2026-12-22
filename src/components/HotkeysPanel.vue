<script setup lang="ts">
import { ref, computed, onUnmounted, watch, type Component } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { Keyboard, RotateCcw, AppWindow, Music, MonitorPlay, SquarePen, ScanLine, Crosshair, Hand, RefreshCw, Eraser } from 'lucide-vue-next'
import type { HotkeyDto } from '../types/settings'
import { useAppSettings } from '../composables/useAppSettings'
import { debugError } from '../utils/debug'
import { normalizeCommandError } from '../ipc/commandError'
import { numpadKeyNameFromCode, formatNumpadKeyLabel } from '../utils/interceptKeys'
import { isKnownHotkeyKey, isValidMainWindowLocalCombo } from '../utils/localHotkeys'
import {
  getSharedWindowHotkeyRecorder,
  HOTKEY_RECORDING_FORCE_RESTORED_EVENT,
  forceRestoredSessionId,
  presentHotkeyFailure,
} from '../composables/useWindowHotkeyRecorder'
import { setMainWindowOutputControlsRecording } from '../composables/useMainWindowOutputControls'
import { t } from '../i18n'

const { settings, isLoading, reload } = useAppSettings()

const props = withDefaults(defineProps<{ active?: boolean }>(), { active: true })
// Generation of the panel's recording sessions: every click on a record
// field starts the next session and makes the previous one stale, so its
// terminal callbacks cannot touch the field that replaced it.
let recordingGeneration = 0
// Starts of this panel whose `recorder.start` has not settled yet.
let recordingStartsPending = 0

// Shared window-level recorder (hotkeys-contract.md §3): a single instance
// serves every recording surface of the window, the last session supersedes
// the previous one, and the recorder owns the keyboard from the click on a
// field until the session ends — capture-phase swallow, modifier preview,
// first-main-keydown capture with no release wait, Escape/blur cancellation
// and the release drain. The panel only brackets the backend session
// (prepare/restore) and persists what the recorder captures.
const recorder = getSharedWindowHotkeyRecorder()
// Stable identity for this panel's sessions: an owner-scoped cancel never
// touches a recording of another surface (the intercept panel, OCR).
const PANEL_OWNER = { surface: 'hotkeys-panel' }

// Panel-level claim of the shared main-window recording guard: while it is
// held, the titlebar/editor output toggles do not fire. Exactly one claim per
// panel, every release idempotent, so concurrent session ends cannot double
// it.
let sessionClaimActive = false

function claimRecordingGuard() {
  if (sessionClaimActive) return
  sessionClaimActive = true
  setMainWindowOutputControlsRecording('hotkeys-panel', true)
}

function releaseRecordingGuard() {
  if (!sessionClaimActive) return
  sessionClaimActive = false
  setMainWindowOutputControlsRecording('hotkeys-panel', false)
}

// Keep the guard in step with this panel's activity: a superseded session's
// terminal callback must not strip the protection of the session that
// replaced it, so the guard drops only when neither a pending start nor a
// live session of this panel remains.
function syncRecordingGuard() {
  if (recordingStartsPending > 0 || recorder.isActive(PANEL_OWNER)) {
    claimRecordingGuard()
  } else {
    releaseRecordingGuard()
  }
}

watch(() => props.active, active => {
  if (!active) {
    // Leaving the panel ends this panel's recording without saving; a session
    // of another surface is left alone (owner-scoped cancel).
    recorder.cancel(PANEL_OWNER)
    syncRecordingGuard()
  } else {
    // Coming back: the registrations may have changed while the panel was
    // hidden (another surface recorded, the general switch flipped).
    void refreshStatuses()
  }
}, { flush: 'sync' })

// Focus loss ends this panel's recording (§3). The recorder's own blur path
// covers a live session, but cancelling a preparing session detaches its
// swallow when no keys are held, and a start queued behind the settle window
// would survive a blur that lands there and begin capturing afterwards.
// While a start of this panel is still unsettled, the panel owner-cancels as
// a backstop; with settled starts the recorder keeps its own blur semantics,
// and with no session the cancel is a no-op.
function onWindowBlur() {
  if (recordingStartsPending > 0) recorder.cancel(PANEL_OWNER)
}
window.addEventListener('blur', onWindowBlur)

const hotkeys = computed(() => settings.value?.hotkeys)

// ROADMAP-154 §5: the four contract states (contract §4: «Различать состояния
// „Не назначено", „Выключено", „Активно", „Недоступно"»). The backend
// verdict (`get_hotkey_status`, keyed by the global name) is the truth for
// every row it covers; rows outside it (editor actions, editor-stored output
// toggles) are derived from the stored binding alone — they never touch the
// OS, so «Недоступно» can only come from an unparseable legacy key.
//
// The simplified row renders only «Недоступно» as a status text (with its
// retry): «Не назначено» lives in the value field and the switch carries
// on/off — but every state still steers its row (retry, reset, dimming).
type HotkeyRuntimeStatus = 'unassigned' | 'disabled' | 'active' | 'unavailable'

const HOTKEY_STATUSES: readonly HotkeyRuntimeStatus[] = ['unassigned', 'disabled', 'active', 'unavailable']

const backendStatuses = ref<Partial<Record<HotkeyName | EditorHotkeyName, HotkeyRuntimeStatus>>>({})

// Whether a `get_hotkey_status` snapshot has landed. Until then the live OS
// state of the OS-registered rows is unknown: a row may not claim «Активно»
// (that would be the false success the contract forbids, §4 «Нет ложного
// успеха»), so it keeps «Недоступно» with its retry instead. Main-window-local
// and editor rows never touch the OS and stay derived.
const statusesVerified = ref(false)

// One refresh = one `get_hotkey_status` call. Before the status backend
// answers (or if it fails) the panel keeps the last snapshot and the derived
// statuses — the display never blocks on this call. Refreshes fire from many
// lifecycle points and can overlap, so every call carries a generation: only
// the newest one may apply its answer, and a late stale response never
// overwrites a fresh snapshot.
let statusRefreshGeneration = 0

async function refreshStatuses() {
  const generation = ++statusRefreshGeneration
  try {
    const raw = await invoke<Record<string, string>>('get_hotkey_status')
    if (generation !== statusRefreshGeneration) return
    const next: Partial<Record<HotkeyName | EditorHotkeyName, HotkeyRuntimeStatus>> = {}
    for (const [hotkeyName, status] of Object.entries(raw ?? {})) {
      if ((HOTKEY_STATUSES as readonly string[]).includes(status)) {
        next[hotkeyName as HotkeyName | EditorHotkeyName] = status as HotkeyRuntimeStatus
      }
    }
    backendStatuses.value = next
    statusesVerified.value = true
  } catch (e) {
    if (generation !== statusRefreshGeneration) return
    debugError('Hotkeys panel: hotkey status refresh failed:', e)
  }
}

function statusFor(name: HotkeyName | EditorHotkeyName): HotkeyRuntimeStatus {
  const backend = backendStatuses.value[name]
  if (backend) return backend
  const binding = displayedBinding(name)
  if (!binding?.key) return 'unassigned'
  if (hasUnknownKey(name)) return 'unavailable'
  // The switch state comes from the stored snapshot, not from the displayed
  // binding: a just-confirmed save carries no `enabled` flag, and a save
  // never changes the switch anyway.
  if (!isHotkeyEnabled(getBinding(name))) return 'disabled'
  // The OS-registered rows report «Активно» only on a verified backend
  // verdict: before the first snapshot (or when the status backend keeps
  // failing with none to fall back on) the live registration is unknown.
  if (!statusesVerified.value && isGlobalOsHotkeyName(name)) return 'unavailable'
  return 'active'
}

type HotkeyName = 'main_window' | 'sound_panel' | 'playback_control_window' | 'return_previous_window' | 'toggle_minimal_mode' | 'ocr_capture' | 'no_focus_capture' | 'turn_taking' | 'turn_taking_local'

const EDITOR_HOTKEY_NAMES = ['edit_word', 'submit_continue', 'submit_keep_text', 'submit_keep_focus', 'next_spelling_error', 'previous_spelling_error', 'next_tab', 'previous_tab', 'cycle_route', 'toggle_typing', 'cycle_quick_mode', 'toggle_history', 'accent_homographs', 'approve_next_incoming', 'edit_next_incoming', 'toggle_virtual_mic', 'toggle_vban', 'toggle_virtual_ptt'] as const
type EditorHotkeyName = (typeof EDITOR_HOTKEY_NAMES)[number]

function isEditorHotkeyName(name: string): name is EditorHotkeyName {
  return (EDITOR_HOTKEY_NAMES as readonly string[]).includes(name)
}

type HotkeyMessageType = 'error' | 'success' | 'warning' | null

interface HotkeyRow {
  name: HotkeyName | EditorHotkeyName
  icon?: Component
}

const GLOBAL_HOTKEY_ROWS: HotkeyRow[] = [
  { name: 'main_window', icon: AppWindow },
  { name: 'sound_panel', icon: Music },
  { name: 'playback_control_window', icon: MonitorPlay },
  { name: 'ocr_capture', icon: ScanLine },
  { name: 'no_focus_capture', icon: Crosshair },
  // TASK-131: вторая экспериментальная команда под общим разделителем —
  // класс hotkey-subgroup остаётся на строке no_focus_capture.
  { name: 'turn_taking', icon: Hand },
]

// The output toggles are main-window-local actions (matched at the main
// window level on every section); their bindings stay editor-stored for
// storage compatibility, so recording/save/reset still use the editor path.
const MAIN_WINDOW_HOTKEY_ROWS: HotkeyRow[] = [
  { name: 'toggle_minimal_mode' },
  { name: 'return_previous_window' },
  { name: 'toggle_virtual_mic' },
  { name: 'toggle_vban' },
  // Локальный экспериментальный turn-taking — последняя подгруппа группы под
  // общей чертой (как no_focus_capture в глобальной группе); класс
  // hotkey-subgroup остаётся на строке turn_taking_local.
  { name: 'turn_taking_local' },
  // ROADMAP-153: the virtual PTT switch lives in the Lab section, this row is
  // its quick main-window shortcut.
  { name: 'toggle_virtual_ptt' },
]

const EDITOR_HOTKEY_ROWS: HotkeyRow[] = [
  { name: 'edit_word' },
  { name: 'submit_continue' },
  { name: 'submit_keep_text' },
  { name: 'submit_keep_focus' },
  { name: 'next_spelling_error' },
  { name: 'previous_spelling_error' },
  { name: 'next_tab' },
  { name: 'previous_tab' },
  { name: 'cycle_route' },
  { name: 'toggle_typing' },
  { name: 'cycle_quick_mode' },
  { name: 'toggle_history' },
  { name: 'accent_homographs' },
]

const INCOMING_HOTKEY_ROWS: HotkeyRow[] = [
  { name: 'approve_next_incoming' },
  { name: 'edit_next_incoming' },
]

// These editor actions ship switched off. Their visible hints explain the
// actual effect of the combination, which the short row label cannot carry.
const HINTED_EDITOR_HOTKEYS: readonly EditorHotkeyName[] = [
  'cycle_route',
  'toggle_typing',
  'cycle_quick_mode',
  'toggle_virtual_mic',
  'toggle_vban',
  'toggle_virtual_ptt',
]

const recordingFor = ref<HotkeyName | EditorHotkeyName | null>(null)
const pendingToggle = ref<HotkeyName | EditorHotkeyName | null>(null)

// One recording session of this panel: the row it records into and the
// backend session id it owns (hotkey_sessions.rs) — `prepare_hotkey_recording`
// hands the id out and `restore` consumes it. The id belongs to the session:
// a replaced session restores its own id even when the session that replaced
// it already owns the display, and its late prepare answer cannot rewrite
// the id of the new session.
interface PanelRecordingSession {
  name: HotkeyName | EditorHotkeyName
  backendSessionId: number | null
  // Resolves when this session can no longer touch its backend session:
  // either the backend session was restored (the panel's `restore` callback
  // settled) or the session ended without ever preparing one. The clear
  // inside a recording waits for it — a profile write issued while the
  // session was still live could race the suspended registrations.
  windDown: Promise<void>
}

// The session that currently owns the panel's recording display; the
// force-restored event is matched against its id.
let activeRecordingSession: PanelRecordingSession | null = null

// The Rust recording monitor restores a session abandoned past the emergency
// timeout and announces it with `hotkey-recording://force-restored`
// (hotkey_sessions.rs). The panel that prepared that exact session cancels
// its recording without saving; foreign ids (another surface's session) and
// already-consumed ids change nothing here.
let unlistenForceRestored: (() => void) | null = null
let forceRestoredListenDisposed = false

function onRecordingForceRestored(sessionId: number | null) {
  if (sessionId === null || activeRecordingSession?.backendSessionId !== sessionId) return
  // Owner-scoped: only this panel's session ends, without saving. The restore
  // invoked through the recorder converges to the safe backend no-op (the
  // session was already restored) and refreshes the statuses.
  recorder.cancel(PANEL_OWNER)
  if (props.active) showMessage(t('hotkeys.recording_force_restored'), 'warning')
}

void listen(HOTKEY_RECORDING_FORCE_RESTORED_EVENT, (event) => {
  onRecordingForceRestored(forceRestoredSessionId(event.payload))
}).then((unlisten) => {
  if (forceRestoredListenDisposed) unlisten()
  else unlistenForceRestored = unlisten
})

// A capture that is being persisted. The captured value stays visible in its
// own row until the save settles, so the row never blanks out between the end
// of recording and the end of the async save/reload.
const saving = ref<{ name: HotkeyName | EditorHotkeyName; binding: { modifiers: HotkeyDto['modifiers']; key: string } } | null>(null)
let saveGeneration = 0

// Bindings already confirmed by a successful save whose settings refresh has
// not landed yet. The row keeps showing them even if the refresh or the
// recording-flag cleanup fails, and a real failure cannot resurrect the old
// value for a binding the backend has already stored.
const confirmedBindings = ref<Partial<Record<HotkeyName | EditorHotkeyName, { modifiers: HotkeyDto['modifiers']; key: string }>>>({})

// A fresh settings snapshot was loaded after the overrides were recorded, so
// the stored values are authoritative again and the overrides expire.
watch(settings, () => {
  confirmedBindings.value = {}
})

function getBinding(name: HotkeyName | EditorHotkeyName): HotkeyDto | undefined {
  const all = hotkeys.value
  if (!all) return undefined
  return isEditorHotkeyName(name) ? all.editor[name] : all[name]
}

// A missing `enabled` comes from a legacy payload and means "enabled": the
// backend omits the default `true` on the wire.
function isHotkeyEnabled(binding: HotkeyDto | undefined | null): boolean {
  return binding?.enabled !== false
}

// What the row should display as its confirmed binding: a just-saved value the
// settings snapshot does not reflect yet, or the stored binding itself.
function displayedBinding(name: HotkeyName | EditorHotkeyName): { modifiers: HotkeyDto['modifiers']; key: string } | undefined {
  return confirmedBindings.value[name] ?? getBinding(name)
}

function formattedHotkey(name: HotkeyName | EditorHotkeyName): string {
  const binding = displayedBinding(name)
  // The empty combination renders as «Не назначено» inside the value field
  // itself; no separate status text repeats it.
  return binding?.key ? formatHotkey(binding) : t('hotkeys.status.unassigned')
}

function isMainWindowHotkeyName(name: HotkeyName | EditorHotkeyName): boolean {
  return MAIN_WINDOW_HOTKEY_ROWS.some((row) => row.name === name)
}

// Only these rows are registered with Windows (contract §1 «Глобальная
// команда»); the main-window-local and editor rows never touch the OS, so the
// new-global hints of §2 do not apply to them.
function isGlobalOsHotkeyName(name: HotkeyName | EditorHotkeyName): boolean {
  return GLOBAL_HOTKEY_ROWS.some((row) => row.name === name)
}

function hasUnknownKey(name: HotkeyName | EditorHotkeyName): boolean {
  const binding = displayedBinding(name)
  return Boolean(binding?.key && !isKnownHotkeyKey(binding.key))
}

function savingLabel(name: HotkeyName | EditorHotkeyName): string {
  if (saving.value?.name !== name) return ''
  return formatHotkey(saving.value.binding)
}

function hotkeyName(name: HotkeyName | EditorHotkeyName): string {
  return t(`hotkeys.name.${name}`)
}

function hotkeyHint(name: HotkeyName | EditorHotkeyName): string {
  return HINTED_EDITOR_HOTKEYS.includes(name as EditorHotkeyName)
    ? t(`hotkeys.hint.${name}`)
    : ''
}

function hotkeyHintId(name: HotkeyName | EditorHotkeyName): string {
  return `hotkey-hint-${name}`
}

function toggleTitle(name: HotkeyName | EditorHotkeyName): string {
  const state = isHotkeyEnabled(getBinding(name)) ? t('editor.typing.on') : t('editor.typing.off')
  return `${hotkeyName(name)}: ${state}`
}

interface HotkeyOwnerInfo {
  label: string
  section: string
}

// Sections of every row group in display order; an internal conflict names
// the owning action and its section (contract §4: «Для внутреннего конфликта
// называть действие и раздел»). The check stays client-side and generic —
// Rust re-validates every candidate against the same table on save.
const ROW_SECTIONS: ReadonlyArray<{ rows: readonly HotkeyRow[]; sectionKey: string }> = [
  { rows: GLOBAL_HOTKEY_ROWS, sectionKey: 'hotkeys.section.global' },
  { rows: MAIN_WINDOW_HOTKEY_ROWS, sectionKey: 'hotkeys.section.main_window' },
  { rows: EDITOR_HOTKEY_ROWS, sectionKey: 'hotkeys.section.editor' },
  { rows: INCOMING_HOTKEY_ROWS, sectionKey: 'hotkeys.subgroup.incoming' },
]

function findOccupant(
  candidate: PanelCandidate,
  excludeName: HotkeyName | EditorHotkeyName,
  candidateEnabled: boolean,
): HotkeyOwnerInfo | null {
  // §4: «Выключенная обычная привязка — не резервирует сочетание». Recording
  // into a switched-off row stores an inactive binding, so an ordinary active
  // command must not block it; Rust re-validates the candidate when the row
  // is enabled and stays the authority for keys occupied by the intercept —
  // such a refusal surfaces through the save's coded failure, not here.
  if (!candidateEnabled) return null
  const matches = (binding: { modifiers: HotkeyDto['modifiers']; key: string } | undefined) => {
    if (!binding) return false
    return isHotkeyEnabled(binding as HotkeyDto)
      && binding.key.toUpperCase() === candidate.key.toUpperCase()
      && binding.modifiers.length === candidate.modifiers.length
      && binding.modifiers.every(modifier => candidate.modifiers.includes(modifier))
  }
  for (const group of ROW_SECTIONS) {
    for (const row of group.rows) {
      if (row.name === excludeName) continue
      // `displayedBinding` also sees a just-confirmed value the settings
      // snapshot does not reflect yet.
      if (matches(displayedBinding(row.name))) {
        return { label: hotkeyName(row.name), section: t(group.sectionKey) }
      }
    }
  }
  return null
}

const errorMessage = ref<string | null>(null)
const messageState = ref<HotkeyMessageType>(null)
const currentRecording = ref<{ modifiers: HotkeyDto['modifiers']; key: string } | null>(null)
let messageTimeoutId: ReturnType<typeof setTimeout> | null = null

interface PanelCandidate {
  modifiers: HotkeyDto['modifiers']
  key: string
}

// One recording session for a row: the recorder owns the keys, the backend
// session is bracketed by prepare/restore, and the capture is validated and
// persisted exactly once (hotkeys-contract.md §3.3/§4). Choosing another
// field — while this start is still preparing, too — cancels this session at
// once and starts the next one; the generation token keeps the replaced
// session's callbacks from touching the field that replaced it.
async function beginRecordingSession(name: HotkeyName | EditorHotkeyName) {
  // A clear of this panel is in flight: no new recording may start behind it
  // (the disabled attribute lags one render behind, so the guard must also
  // hold for a click that lands before the patch).
  if (!props.active || recordingFor.value === name || pendingClear.value !== null) return
  const generation = ++recordingGeneration
  recordingStartsPending += 1
  // The previous recording of this panel ends here — before its prepare has
  // settled, too: the cancelled session captures nothing and restores its
  // own backend session as soon as its prepare answers; the recorder
  // serializes the starts, so the new prepare begins only after that
  // restore (§3.1 «При активации поля завершить предыдущую запись»).
  recorder.cancel(PANEL_OWNER)
  // The main-window guard goes up before the backend answers: the window
  // between the record click and the prepare IPC response is protected too.
  claimRecordingGuard()
  // Immediate feedback: the row switches to its recording chip while prepare
  // is still in flight. Input is already isolated — the recorder swallows
  // every key from the click until the session ends, and captures nothing
  // before prepare resolves.
  // Wind-down completion of this session: resolved by the `restore` callback
  // once the backend session is settled, or after the start reports a session
  // that never prepared an id.
  let settleWindDown: () => void = () => {}
  const session: PanelRecordingSession = {
    name,
    backendSessionId: null,
    windDown: new Promise<void>((resolve) => { settleWindDown = resolve }),
  }
  activeRecordingSession = session
  recordingFor.value = name
  errorMessage.value = null
  currentRecording.value = { modifiers: [], key: '' }

  // Backend session bracket (§3.1/§4): prepare suspends this app's own
  // commands and temporarily lifts interfering registrations, returning the
  // session id; restore brings them back by that id. Without an id there is
  // nothing this panel can address — Rust remains responsible for its own
  // abandoned-session timeout. The id lives in this session's record and
  // `activeRecordingSession` points at it, so the force-restored event can
  // match it.
  // The capture this session may persist: set only when the candidate passed
  // the panel's validation, and re-checked against the newest save generation
  // so a late answer of a stale session saves nothing.
  let approvedSave: { generation: number; binding: PanelCandidate } | null = null

  function endRecordingDisplay() {
    // Generation guard: a terminal callback of a replaced session (a fast
    // A→B→A switch records into the same row twice) must not clear the chip
    // of the session that owns the row now.
    if (generation === recordingGeneration && recordingFor.value === name) {
      recordingFor.value = null
      currentRecording.value = null
    }
  }

  try {
    const outcome = await recorder.start({
      owner: PANEL_OWNER,
      prepare: async () => {
        const id = await invoke<number>('prepare_hotkey_recording')
        if (typeof id !== 'number') {
          throw new Error('prepare_hotkey_recording returned no session id')
        }
        // The id belongs to this session; a late answer of a replaced
        // session never rewrites the id of the session that owns the display.
        session.backendSessionId = id
      },
      restore: async () => {
        if (session.backendSessionId === null) return
        const id = session.backendSessionId
        session.backendSessionId = null
        try {
          await invoke('restore_hotkey_recording', { sessionId: id })
        } finally {
          // During the session the suspended registrations read «Недоступно»;
          // after the restore (failed or not) the statuses must tell the
          // truth again — a failed restore must never leave the panel
          // reporting the pre-session state.
          void refreshStatuses()
          // The backend session of this recording has been restored (failed
          // or not): the clear inside this recording may start its profile
          // write now.
          settleWindDown()
        }
      },
      toCandidate: ({ code, modifiers }): PanelCandidate | null => {
        // §2 «Num Lock»: a new global Num Lock binding — bare or with any
        // modifier set, Ctrl included — must not be silently ignored. The
        // sentinel candidate ends the recording with the localized refusal in
        // `onCaptured` and never reaches a save. NumpadEnter and the other
        // unmapped keys keep being ignored and never fix a combination.
        if (isGlobalOsHotkeyName(name) && code === 'NumLock') {
          return { modifiers, key: NUMLOCK_REFUSED_KEY }
        }
        const key = codeToKey(code)
        // Modifier-only and unsupported keys must never become a saved
        // shortcut: the recorder keeps waiting and shows the modifiers.
        return key === '' ? null : { modifiers, key }
      },
      onPreview: (modifiers) => {
        currentRecording.value = { modifiers, key: '' }
      },
      onCaptured: (candidate) => {
        // §3.3: the capture closed the recording; verification and saving
        // start exactly once. A rejected candidate shows the reason and saves
        // nothing — both assignments stay as they are (§4).
        endRecordingDisplay()
        syncRecordingGuard()
        if (candidate.key === NUMLOCK_REFUSED_KEY) {
          // §2 «Num Lock»: the explicit refusal — the assignment is unchanged.
          showMessage(t('hotkeys.reject.numlock'), 'warning')
          return
        }
        const owner = findOccupant(candidate, name, isHotkeyEnabled(getBinding(name)))
        if (owner) {
          // §4: an internal conflict names the owning action and its section;
          // the key is not moved and nothing fires.
          showMessage(
            t('hotkeys.occupied_by', { action: owner.label, section: owner.section }),
            'warning',
          )
          return
        }
        if (isMainWindowHotkeyName(name) && !isValidMainWindowLocalCombo(candidate.modifiers, candidate.key)) {
          showMessage(t('hotkeys.local_modifier_required'), 'warning')
          return
        }
        // §2, new global assignments only: F12 keeps a non-blocking reserved
        // hint; a bare global key warns that its usual action elsewhere may
        // become unavailable. Both hints do not block the save — Rust
        // validates the candidate and reports a refusal itself.
        if (isGlobalOsHotkeyName(name)) {
          if (candidate.key === 'F12' && candidate.modifiers.length > 0) {
            showMessage(t('hotkeys.f12_reserved_warning'), 'warning')
          } else if (candidate.modifiers.length === 0 && candidate.key.startsWith('NUMPAD')) {
            showMessage(t('hotkeys.single_key_warning'), 'warning')
          }
        }
        // The captured value stays visible in its own row until the save
        // settles; the persistence itself starts from the recorder's `save`
        // step, after the backend session has been restored.
        approvedSave = { generation: ++saveGeneration, binding: candidate }
        saving.value = { name, binding: candidate }
      },
      onCancelled: () => {
        endRecordingDisplay()
        syncRecordingGuard()
      },
      onPrepareError: (e) => {
        endRecordingDisplay()
        syncRecordingGuard()
        if (props.active) {
          showCommandFailure(e)
        }
      },
      onRestoreError: (e) => {
        syncRecordingGuard()
        // The restore failed: say so instead of reporting a clean end (the
        // benign stale-session answer stays silent — the backend already
        // restored the session). A replaced session's late restore failure
        // stays quiet as well: the message would flash over the field that
        // replaced it, and the refresh inside `restore` keeps the statuses
        // honest.
        if (generation === recordingGeneration && props.active) {
          showCommandFailure(e)
        }
      },
      save: async () => {
        const approved = approvedSave
        if (!approved || approved.generation !== saveGeneration) return
        await saveHotkey(name, approved.binding, approved.generation)
      },
    })
    // A session that never prepared a backend session (cancelled while
    // queued, failed readiness) has nothing to restore: its wind-down
    // completes here. A session that prepared an id settles its wind-down
    // in the `restore` callback.
    if (outcome !== 'recording' && session.backendSessionId === null) {
      settleWindDown()
    }
  } finally {
    recordingStartsPending -= 1
    syncRecordingGuard()
  }
}

function startRecordingFor(name: HotkeyName | EditorHotkeyName) {
  void beginRecordingSession(name)
}

// Cancel this panel's live session without saving; a session of another
// recording surface is left alone (owner-scoped). The recorder drains the
// releases of the keys still held, and the backend session is restored
// through `restore`.
function cancelRecording() {
  recorder.cancel(PANEL_OWNER)
}

// ROADMAP-140: NumPad records in every scope — the OS-registered globals, the
// main-window-local rows and the editor actions share the canonical names and
// labels. NumpadEnter stays outside the restricted set everywhere.
// §2 «Num Lock»: sentinel key for the refused global Num Lock capture — it
// matches no stored binding and never reaches a save; `onCaptured` turns it
// into the localized refusal.
const NUMLOCK_REFUSED_KEY = 'NUMLOCK_REFUSED'

function codeToKey(code: string): string {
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

async function saveHotkey(
  name: HotkeyName | EditorHotkeyName,
  hotkey: { modifiers: HotkeyDto['modifiers']; key: string },
  generation: number,
) {
  // Phase 1 — persist. Only this call decides whether the assignment changed;
  // a failure here returns the last confirmed value and explains why. The
  // backend session has already been restored by the recorder at this point,
  // so no extra registration cleanup belongs to the save.
  try {
    // Persist the current switch state explicitly so the backend never has to
    // infer it while replacing the combination.
    const payload: HotkeyDto = { ...hotkey, enabled: isHotkeyEnabled(getBinding(name)) }
    if (isEditorHotkeyName(name)) {
      await invoke('set_editor_hotkey', { actionId: name, hotkey: payload })
    } else {
      await invoke('set_hotkey', { name, hotkey: payload })
    }
  } catch (e) {
    // A newer save owns the row; its completion will settle the state.
    if (generation !== saveGeneration) return
    // Restore the last confirmed value immediately and explain why. A coded
    // refusal (§2 rejection, §4 conflict) names the reason localized.
    saving.value = null
    showCommandFailure(e)
    return
  }
  // Phase 2 — confirmed. The backend has stored the new binding, so the row
  // must show it from now on even if the refresh below fails.
  if (generation === saveGeneration) {
    saving.value = null
    confirmedBindings.value = { ...confirmedBindings.value, [name]: hotkey }
  }
  // Phase 3 — refresh. reload() never rejects: it logs into the settings
  // error state and leaves the old snapshot in place on failure, so a failed
  // refresh must not undo the assignment on screen; the override above keeps
  // the stored value visible until the next successful snapshot.
  try {
    await reload()
  } catch (e) {
    // Defensive only: the composable is documented not to throw.
    debugError('Hotkeys panel: settings refresh after save failed:', e)
  }
  // §4: the stored binding and the live registration can disagree only
  // briefly — after every save the status snapshot is taken anew.
  void refreshStatuses()
}

// Toggle one hotkey without touching its stored combination.
async function toggleHotkeyEnabled(name: HotkeyName | EditorHotkeyName, event: Event) {
  if (pendingToggle.value !== null) return
  const input = event.target as HTMLInputElement | null
  if (!input) return
  const next = input.checked

  pendingToggle.value = name
  try {
    if (isEditorHotkeyName(name)) {
      await invoke('set_editor_hotkey_enabled', { actionId: name, enabled: next })
    } else {
      await invoke('set_hotkey_binding_enabled', { name, enabled: next })
    }
    await reload()

    if (name === 'ocr_capture' && !next && settings.value?.ocr?.enabled) {
      // OCR itself stays enabled; only its global shortcut is released until
      // the hotkey is switched back on, so the notice must not claim that
      // recognition is unavailable.
      showMessage(
        t('hotkeys.ocr_capture_disabled', { name: t('hotkeys.name.ocr_capture') }),
        'warning',
      )
    }
  } catch (e) {
    // The backend rejected the transition (for example an enabled hotkey
    // already owns this combination): put the switch back and show the error.
    input.checked = !next
    showCommandFailure(e)
    await reload()
  } finally {
    pendingToggle.value = null
    void refreshStatuses()
  }
}

// ROADMAP-154 §5: the honest way back from «Недоступно» — register the stored
// combination again. The profile is never touched by a retry; the backend
// refuses it during a recording session, so the row actions stay locked here
// too.
const pendingRetry = ref<HotkeyName | EditorHotkeyName | null>(null)

async function retryHotkey(name: HotkeyName | EditorHotkeyName) {
  if (pendingRetry.value !== null) return
  pendingRetry.value = name
  try {
    await invoke('retry_hotkey', { name })
  } catch (e) {
    showCommandFailure(e)
  } finally {
    pendingRetry.value = null
    // A successful retry flips the row to «Активно», a refusal keeps it
    // honest — either way the snapshot must be re-read.
    void refreshStatuses()
  }
}

const pendingClear = ref<HotkeyName | EditorHotkeyName | null>(null)

// Clearing with the empty key (contract §4: «Очистка … остаётся доступна при
// конфликте»): the combination is gone, the switch state is kept and the row
// reads «Не назначено». The button lives inside this row's recording, next to
// the cancel button: the session ends first — the recorder cancels it without
// saving and settles its backend restore in the settlement queue — and the
// profile write waits for that wind-down, because a write issued while the
// session was still live could race the suspended registrations. The lock is
// taken before the first await, so a repeated click cannot start a second
// clear, and a refusal of the write keeps the previous binding.
async function clearDuringRecording(name: HotkeyName | EditorHotkeyName) {
  if (pendingClear.value !== null) return
  pendingClear.value = name
  try {
    recorder.cancel(PANEL_OWNER)
    await activeRecordingSession?.windDown
    const payload: HotkeyDto = { modifiers: [], key: '', enabled: isHotkeyEnabled(getBinding(name)) }
    if (isEditorHotkeyName(name)) {
      await invoke('set_editor_hotkey', { actionId: name, hotkey: payload })
    } else {
      await invoke('set_hotkey', { name, hotkey: payload })
    }
    // Same contract as the save path: the backend has stored the cleared
    // binding, so the row reads «Не назначено» even if the refresh below
    // fails.
    confirmedBindings.value = { ...confirmedBindings.value, [name]: { modifiers: [], key: '' } }
    await reload()
    showMessage(t('hotkeys.clear_success'), 'success')
  } catch (e) {
    // No false success: the previous binding stays and the reason shows.
    showCommandFailure(e)
  } finally {
    pendingClear.value = null
    void refreshStatuses()
  }
}

// While a retry or a clear is in flight no other row action may start: their
// IPC answers and the recording/save flow must not interleave.
function isRowActionLocked(): boolean {
  return pendingClear.value !== null || pendingRetry.value !== null
    || recordingFor.value !== null || saving.value !== null || isLoading.value || !hotkeys.value
}

// The clear inside an active recording must stay clickable while that
// recording is live (isRowActionLocked includes the recording state), so
// this lock omits only the recording itself.
function recordingClearLocked(): boolean {
  return pendingClear.value !== null || pendingRetry.value !== null
    || saving.value !== null || isLoading.value || !hotkeys.value
}

// Visibility of the clear action: only inside the recording of its own row,
// and only while a stored combination exists. Outside a recording the record
// button's hint points at changing or clearing the combination.
function clearVisible(name: HotkeyName | EditorHotkeyName): boolean {
  return recordingFor.value === name && Boolean(displayedBinding(name)?.key)
}

function retryVisible(name: HotkeyName | EditorHotkeyName): boolean {
  // Only the OS-registered rows can be unavailable in the retry's sense; the
  // main-window-local names never report it from the backend either.
  return isGlobalOsHotkeyName(name) && statusFor(name) === 'unavailable'
}

// Reset to default
async function resetToDefault(name: HotkeyName) {
  try {
    await invoke('reset_hotkey_to_default', { name })
    await reload()
    showMessage(t('hotkeys.reset_success'), 'success')
  } catch (e) {
    showCommandFailure(e)
  } finally {
    // The reset re-registers on the backend; a refusal there must surface as
    // the honest status («Недоступно»), never as a false success.
    void refreshStatuses()
  }
}

// Reset editor hotkey to default
async function resetEditorToDefault(name: EditorHotkeyName) {
  try {
    await invoke('reset_editor_hotkey', { actionId: name })
    await reload()
    showMessage(t('hotkeys.reset_success'), 'success')
  } catch (e) {
    showCommandFailure(e)
  } finally {
    void refreshStatuses()
  }
}

function resetToDefaultFor(name: HotkeyName | EditorHotkeyName) {
  if (isEditorHotkeyName(name)) {
    void resetEditorToDefault(name)
  } else {
    void resetToDefault(name)
  }
}

function hotkeyKeyLabel(key: string): string {
  return formatNumpadKeyLabel(key) ?? key
}

function formatHotkey(hotkey: Pick<HotkeyDto, 'modifiers' | 'key'>): string {
  const modMap: Record<string, string> = { ctrl: 'Ctrl', shift: 'Shift', alt: 'Alt', super: 'Win' }
  const mods = hotkey.modifiers.map(m => modMap[m])
  if (mods.length === 0) {
    return hotkeyKeyLabel(hotkey.key)
  }
  return `${mods.join('+')}+${hotkeyKeyLabel(hotkey.key)}`
}

function formatCurrentRecording(): string {
  if (!currentRecording.value) return ''
  const modMap: Record<string, string> = { ctrl: 'Ctrl', shift: 'Shift', alt: 'Alt', super: 'Win' }
  const mods = currentRecording.value.modifiers.map(m => modMap[m])
  if (mods.length === 0 && currentRecording.value.key === '') {
    return '...'
  }
  if (currentRecording.value.key === '') {
    return mods.length > 0 ? `${mods.join('+')}+?` : '...'
  }
  return formatHotkey(currentRecording.value)
}

function showMessage(msg: string, type: Exclude<HotkeyMessageType, null>) {
  errorMessage.value = msg
  messageState.value = type

  if (messageTimeoutId !== null) {
    clearTimeout(messageTimeoutId)
  }
  messageTimeoutId = setTimeout(() => {
    errorMessage.value = null
    messageState.value = null
    messageTimeoutId = null
  }, 3000)
}

// Coded backend refusals (`hotkey_reject_*|…`, `hotkey_conflict_*|…`, the
// recording lifecycle of hotkey_sessions.rs) are presented through the
// shared localization map — codes and backend-authored text never reach the
// user, and the conflict verdicts keep naming the owning area. The benign
// stale-session answer stays silent; anything else keeps the generic prefix
// with the IPC detail.
function showCommandFailure(e: unknown) {
  const view = presentHotkeyFailure(e)
  if (view.message !== null) {
    showMessage(view.message, 'error')
    return
  }
  if (view.benign) return
  showMessage(t('hotkeys.error_prefix', { detail: normalizeCommandError(e).message }), 'error')
}

// Initial status snapshot; every lifecycle change (save, toggle, reset,
// retry, clear, the end of a recording session) refreshes it again.
void refreshStatuses()

onUnmounted(() => {
  if (messageTimeoutId !== null) {
    clearTimeout(messageTimeoutId)
    messageTimeoutId = null
  }
  // The force-restored subscription dies with the panel; a registration that
  // resolves after the unmount unsubscribes itself immediately.
  forceRestoredListenDisposed = true
  unlistenForceRestored?.()
  unlistenForceRestored = null
  window.removeEventListener('blur', onWindowBlur)
  // Cancel only this panel's session; the shared recorder keeps serving other
  // surfaces. Rust restores the registrations even if the WebView is
  // destroyed, so no extra backend cleanup runs here. An in-flight saveHotkey
  // finishes its own sequence (idempotent).
  recorder.cancel(PANEL_OWNER)
  syncRecordingGuard()
})
</script>

<template>
  <div class="hotkeys-panel">
    <!-- Compact severity notice: shared ui-notice form in a zero-height layer
         at the top centre of this panel's own area. The legacy message-box and
         bare severity classes stay only as hooks used by existing tests. -->
    <div v-if="errorMessage" class="ui-notice-area">
      <div
        class="message-box ui-notice"
        :class="[messageState, messageState && `ui-notice--${messageState}`]"
      >
        {{ errorMessage }}
      </div>
    </div>

    <!-- Single section for all hotkeys -->
    <div class="setting-section">
      <div class="section-header">
        <Keyboard :size="18" class="section-icon" />
        <span class="section-title ui-section-title">{{ t('hotkeys.section.global') }}</span>
      </div>

      <div
        v-for="row in GLOBAL_HOTKEY_ROWS"
        :key="row.name"
        class="hotkey-row"
        :class="{ 'hotkey-subgroup': row.name === 'no_focus_capture' }"
      >
        <label class="toggle-switch" :title="toggleTitle(row.name)">
          <input
            type="checkbox"
            :data-hotkey="row.name"
            :checked="isHotkeyEnabled(getBinding(row.name))"
            :disabled="isLoading || recordingFor !== null || pendingToggle !== null || saving !== null || pendingClear !== null || pendingRetry !== null || !hotkeys"
            :aria-label="toggleTitle(row.name)"
            @change="toggleHotkeyEnabled(row.name, $event)"
          />
          <span class="toggle-slider" />
        </label>
        <div class="hotkey-label ui-label">
          <component :is="row.icon" v-if="row.icon" :size="16" />
          <span>{{ hotkeyName(row.name) }}</span>
        </div>
        <div class="hotkey-actions">
          <span
            v-if="hotkeys && recordingFor !== row.name && saving?.name !== row.name"
            class="hotkey-value"
            :class="{ disabled: !isHotkeyEnabled(getBinding(row.name)), 'unknown-key': hasUnknownKey(row.name), placeholder: !displayedBinding(row.name)?.key }"
            :title="hasUnknownKey(row.name) ? t('hotkeys.unknown_key') : undefined"
          >
            {{ formattedHotkey(row.name) }}
            <span v-if="hasUnknownKey(row.name)" class="hotkey-unknown-badge">({{ t('hotkeys.unknown_key') }})</span>
          </span>
          <span v-else-if="!hotkeys" class="hotkey-value placeholder">{{ t('hotkeys.loading') }}</span>

          <!-- Recording state -->
          <div v-if="recordingFor === row.name && currentRecording" class="hotkey-value recording">
            {{ formatCurrentRecording() }}
          </div>

          <!-- Save in flight: the captured value stays visible in its row -->
          <div v-else-if="saving?.name === row.name" class="hotkey-value saving">
            {{ savingLabel(row.name) }}
          </div>

          <span v-if="hotkeys && statusFor(row.name) === 'unavailable'" class="hotkey-status ui-hint hotkey-status--unavailable">{{ t('hotkeys.status.unavailable') }}</span>

          <button
            v-if="recordingFor !== row.name"
            @click="startRecordingFor(row.name)"
            :disabled="saving !== null || pendingClear !== null || pendingRetry !== null || isLoading || !hotkeys"
            class="record-btn ui-icon-button"
           :title="t('hotkeys.action.change')" :aria-label="t('hotkeys.action.change')">
            <Keyboard :size="18" />
          </button>

          <button
            v-if="recordingFor === row.name"
            @click="cancelRecording()"
            class="cancel-btn"
            :title="t('hotkeys.action.cancel_esc')"
            :aria-label="t('hotkeys.action.cancel_aria')"
          >
            ✕
          </button>

          <button
            v-if="clearVisible(row.name)"
            @click="clearDuringRecording(row.name)"
            :disabled="recordingClearLocked()"
            class="clear-btn ui-icon-button"
            :title="t('hotkeys.action.clear')" :aria-label="t('hotkeys.action.clear')">
            <Eraser :size="18" />
          </button>

          <button
            v-if="retryVisible(row.name)"
            @click="retryHotkey(row.name)"
            :disabled="isRowActionLocked()"
            class="retry-btn ui-icon-button"
            :title="t('hotkeys.action.retry')" :aria-label="t('hotkeys.action.retry')">
            <RefreshCw :size="18" />
          </button>

          <button
            @click="resetToDefaultFor(row.name)"
            :disabled="!hotkeys || saving !== null || pendingClear !== null || !isHotkeyEnabled(getBinding(row.name))"
            class="reset-btn ui-icon-button"
           :title="t('hotkeys.reset_title')" :aria-label="t('hotkeys.reset_title')">
            <RotateCcw :size="18" />
          </button>
        </div>
      </div>

    </div>

    <!-- Main window local hotkey section -->
    <div class="setting-section" style="margin-top: 1rem;">
      <div class="section-header">
        <AppWindow :size="18" class="section-icon" />
        <span class="section-title ui-section-title">{{ t('hotkeys.section.main_window') }}</span>
      </div>

      <div
        v-for="row in MAIN_WINDOW_HOTKEY_ROWS"
        :key="row.name"
        class="hotkey-row"
        :class="{ 'hotkey-subgroup': row.name === 'turn_taking_local' }"
      >
        <label class="toggle-switch" :title="toggleTitle(row.name)">
          <input
            type="checkbox"
            :data-hotkey="row.name"
            :checked="isHotkeyEnabled(getBinding(row.name))"
            :disabled="isLoading || recordingFor !== null || pendingToggle !== null || saving !== null || pendingClear !== null || pendingRetry !== null || !hotkeys"
            :aria-label="toggleTitle(row.name)"
            @change="toggleHotkeyEnabled(row.name, $event)"
          />
          <span class="toggle-slider" />
        </label>
        <div class="hotkey-label ui-label">
          <span>{{ hotkeyName(row.name) }}</span>
        </div>
        <div class="hotkey-actions">
          <span
            v-if="hotkeys && recordingFor !== row.name && saving?.name !== row.name"
            class="hotkey-value"
            :class="{ disabled: !isHotkeyEnabled(getBinding(row.name)), 'unknown-key': hasUnknownKey(row.name), placeholder: !displayedBinding(row.name)?.key }"
            :title="hasUnknownKey(row.name) ? t('hotkeys.unknown_key') : undefined"
          >
            {{ formattedHotkey(row.name) }}
            <span v-if="hasUnknownKey(row.name)" class="hotkey-unknown-badge">({{ t('hotkeys.unknown_key') }})</span>
          </span>
          <span v-else-if="!hotkeys" class="hotkey-value placeholder">{{ t('hotkeys.loading') }}</span>

          <div v-if="recordingFor === row.name && currentRecording" class="hotkey-value recording">
            {{ formatCurrentRecording() }}
          </div>

          <!-- Save in flight: the captured value stays visible in its row -->
          <div v-else-if="saving?.name === row.name" class="hotkey-value saving">
            {{ savingLabel(row.name) }}
          </div>

          <span v-if="hotkeys && statusFor(row.name) === 'unavailable'" class="hotkey-status ui-hint hotkey-status--unavailable">{{ t('hotkeys.status.unavailable') }}</span>

          <button
            v-if="recordingFor !== row.name"
            @click="startRecordingFor(row.name)"
            :disabled="saving !== null || pendingClear !== null || pendingRetry !== null || isLoading || !hotkeys"
            class="record-btn ui-icon-button"
           :title="t('hotkeys.action.change')" :aria-label="t('hotkeys.action.change')">
            <Keyboard :size="18" />
          </button>

          <button
            v-if="recordingFor === row.name"
            @click="cancelRecording()"
            class="cancel-btn"
            :title="t('hotkeys.action.cancel_esc')"
            :aria-label="t('hotkeys.action.cancel_aria')"
          >
            ✕
          </button>

          <button
            v-if="clearVisible(row.name)"
            @click="clearDuringRecording(row.name)"
            :disabled="recordingClearLocked()"
            class="clear-btn ui-icon-button"
            :title="t('hotkeys.action.clear')" :aria-label="t('hotkeys.action.clear')">
            <Eraser :size="18" />
          </button>

          <button
            v-if="retryVisible(row.name)"
            @click="retryHotkey(row.name)"
            :disabled="isRowActionLocked()"
            class="retry-btn ui-icon-button"
            :title="t('hotkeys.action.retry')" :aria-label="t('hotkeys.action.retry')">
            <RefreshCw :size="18" />
          </button>

          <button
            @click="resetToDefaultFor(row.name)"
            :disabled="!hotkeys || saving !== null || pendingClear !== null || !isHotkeyEnabled(getBinding(row.name))"
            class="reset-btn ui-icon-button"
           :title="t('hotkeys.reset_title')" :aria-label="t('hotkeys.reset_title')">
            <RotateCcw :size="18" />
          </button>
        </div>
      </div>
    </div>

    <!-- Editor hotkey section -->
    <div class="setting-section" style="margin-top: 1rem;">
      <div class="section-header">
        <SquarePen :size="18" class="section-icon" />
        <span class="section-title ui-section-title">{{ t('hotkeys.section.editor') }}</span>
      </div>

      <p class="section-note">
        {{ t('hotkeys.editor_note') }}
      </p>

      <div v-for="row in EDITOR_HOTKEY_ROWS" :key="row.name" class="hotkey-row">
        <label class="toggle-switch" :title="toggleTitle(row.name)">
          <input
            type="checkbox"
            :data-hotkey="row.name"
            :checked="isHotkeyEnabled(getBinding(row.name))"
            :disabled="isLoading || recordingFor !== null || pendingToggle !== null || saving !== null || pendingClear !== null || pendingRetry !== null || !hotkeys"
            :aria-label="toggleTitle(row.name)"
            :aria-describedby="hotkeyHint(row.name) ? hotkeyHintId(row.name) : undefined"
            @change="toggleHotkeyEnabled(row.name, $event)"
          />
          <span class="toggle-slider" />
        </label>
        <div class="hotkey-label ui-label" :class="{ 'hotkey-label--with-hint': hotkeyHint(row.name) }">
          <span>{{ hotkeyName(row.name) }}</span>
          <span
            v-if="hotkeyHint(row.name)"
            :id="hotkeyHintId(row.name)"
            class="hotkey-hint ui-hint"
          >
            {{ hotkeyHint(row.name) }}
          </span>
        </div>
        <div class="hotkey-actions">
          <span
            v-if="hotkeys && recordingFor !== row.name && saving?.name !== row.name"
            class="hotkey-value"
            :class="{ disabled: !isHotkeyEnabled(getBinding(row.name)), 'unknown-key': hasUnknownKey(row.name), placeholder: !displayedBinding(row.name)?.key }"
            :title="hasUnknownKey(row.name) ? t('hotkeys.unknown_key') : undefined"
          >
            {{ formattedHotkey(row.name) }}
            <span v-if="hasUnknownKey(row.name)" class="hotkey-unknown-badge">({{ t('hotkeys.unknown_key') }})</span>
          </span>
          <span v-else-if="!hotkeys" class="hotkey-value placeholder">{{ t('hotkeys.loading') }}</span>

          <div v-if="recordingFor === row.name && currentRecording" class="hotkey-value recording">
            {{ formatCurrentRecording() }}
          </div>

          <!-- Save in flight: the captured value stays visible in its row -->
          <div v-else-if="saving?.name === row.name" class="hotkey-value saving">
            {{ savingLabel(row.name) }}
          </div>

          <span v-if="hotkeys && statusFor(row.name) === 'unavailable'" class="hotkey-status ui-hint hotkey-status--unavailable">{{ t('hotkeys.status.unavailable') }}</span>

          <button
            v-if="recordingFor !== row.name"
            @click="startRecordingFor(row.name)"
            :disabled="saving !== null || pendingClear !== null || pendingRetry !== null || isLoading || !hotkeys"
            class="record-btn ui-icon-button"
           :title="t('hotkeys.action.change')" :aria-label="t('hotkeys.action.change')">
            <Keyboard :size="18" />
          </button>

          <button
            v-if="recordingFor === row.name"
            @click="cancelRecording()"
            class="cancel-btn"
            :title="t('hotkeys.action.cancel_esc')"
            :aria-label="t('hotkeys.action.cancel_aria')"
          >
            ✕
          </button>

          <button
            v-if="clearVisible(row.name)"
            @click="clearDuringRecording(row.name)"
            :disabled="recordingClearLocked()"
            class="clear-btn ui-icon-button"
            :title="t('hotkeys.action.clear')" :aria-label="t('hotkeys.action.clear')">
            <Eraser :size="18" />
          </button>

          <button
            v-if="retryVisible(row.name)"
            @click="retryHotkey(row.name)"
            :disabled="isRowActionLocked()"
            class="retry-btn ui-icon-button"
            :title="t('hotkeys.action.retry')" :aria-label="t('hotkeys.action.retry')">
            <RefreshCw :size="18" />
          </button>

          <button
            @click="resetToDefaultFor(row.name)"
            :disabled="!hotkeys || saving !== null || pendingClear !== null || !isHotkeyEnabled(getBinding(row.name))"
            class="reset-btn ui-icon-button"
           :title="t('hotkeys.reset_title')" :aria-label="t('hotkeys.reset_title')">
            <RotateCcw :size="18" />
          </button>
        </div>
      </div>

      <div class="hotkey-subgroup">
        <div class="subgroup-title">{{ t('hotkeys.subgroup.incoming') }}</div>
        <div v-for="row in INCOMING_HOTKEY_ROWS" :key="row.name" class="hotkey-row">
          <label class="toggle-switch" :title="toggleTitle(row.name)">
            <input
              type="checkbox"
              :data-hotkey="row.name"
              :checked="isHotkeyEnabled(getBinding(row.name))"
              :disabled="isLoading || recordingFor !== null || pendingToggle !== null || saving !== null || pendingClear !== null || pendingRetry !== null || !hotkeys"
              :aria-label="toggleTitle(row.name)"
              @change="toggleHotkeyEnabled(row.name, $event)"
            />
            <span class="toggle-slider" />
          </label>
          <div class="hotkey-label ui-label">
            <span>{{ hotkeyName(row.name) }}</span>
          </div>
          <div class="hotkey-actions">
            <span
              v-if="hotkeys && recordingFor !== row.name && saving?.name !== row.name"
              class="hotkey-value"
              :class="{ disabled: !isHotkeyEnabled(getBinding(row.name)), 'unknown-key': hasUnknownKey(row.name), placeholder: !displayedBinding(row.name)?.key }"
              :title="hasUnknownKey(row.name) ? t('hotkeys.unknown_key') : undefined"
            >
              {{ formattedHotkey(row.name) }}
              <span v-if="hasUnknownKey(row.name)" class="hotkey-unknown-badge">({{ t('hotkeys.unknown_key') }})</span>
            </span>
            <span v-else-if="!hotkeys" class="hotkey-value placeholder">{{ t('hotkeys.loading') }}</span>

            <div v-if="recordingFor === row.name && currentRecording" class="hotkey-value recording">
              {{ formatCurrentRecording() }}
            </div>

            <!-- Save in flight: the captured value stays visible in its row -->
            <div v-else-if="saving?.name === row.name" class="hotkey-value saving">
              {{ savingLabel(row.name) }}
            </div>

            <span v-if="hotkeys && statusFor(row.name) === 'unavailable'" class="hotkey-status ui-hint hotkey-status--unavailable">{{ t('hotkeys.status.unavailable') }}</span>

            <button
              v-if="recordingFor !== row.name"
              @click="startRecordingFor(row.name)"
              :disabled="saving !== null || pendingClear !== null || pendingRetry !== null || isLoading || !hotkeys"
              class="record-btn ui-icon-button"
             :title="t('hotkeys.action.change')" :aria-label="t('hotkeys.action.change')">
              <Keyboard :size="18" />
            </button>

            <button
              v-if="recordingFor === row.name"
              @click="cancelRecording()"
              class="cancel-btn"
              :title="t('hotkeys.action.cancel_esc')"
              :aria-label="t('hotkeys.action.cancel_aria')"
            >
              ✕
            </button>

            <button
              v-if="clearVisible(row.name)"
              @click="clearDuringRecording(row.name)"
              :disabled="recordingClearLocked()"
              class="clear-btn ui-icon-button"
              :title="t('hotkeys.action.clear')" :aria-label="t('hotkeys.action.clear')">
              <Eraser :size="18" />
            </button>

            <button
              v-if="retryVisible(row.name)"
              @click="retryHotkey(row.name)"
              :disabled="isRowActionLocked()"
              class="retry-btn ui-icon-button"
              :title="t('hotkeys.action.retry')" :aria-label="t('hotkeys.action.retry')">
              <RefreshCw :size="18" />
            </button>

            <button
              @click="resetToDefaultFor(row.name)"
              :disabled="!hotkeys || saving !== null || pendingClear !== null || !isHotkeyEnabled(getBinding(row.name))"
              class="reset-btn ui-icon-button"
             :title="t('hotkeys.reset_title')" :aria-label="t('hotkeys.reset_title')">
              <RotateCcw :size="18" />
            </button>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.hotkeys-panel {
  max-width: 900px;
  margin: 0 auto;
}

.setting-section {
  background: var(--color-bg-field);
  border: 1px solid var(--color-border);
  border-radius: 12px;
  padding: 12px 16px;
  backdrop-filter: blur(8px);
}

.section-header {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  margin-bottom: 1rem;
  padding-bottom: 0.75rem;
  border-bottom: 1px solid var(--color-border);
}

.section-icon {
  color: var(--color-text-secondary);
  flex-shrink: 0;
}

.section-title {
  color: var(--color-text-primary);
}

.section-note {
  margin: 0 0 1rem;
  font-size: 0.85rem;
  color: var(--color-text-muted);
}

.hotkey-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 1rem;
  margin-bottom: 1rem;
}

.hotkey-row:last-child {
  margin-bottom: 0;
}

.hotkey-label {
  /* The name column owns the remaining row width and wraps inside it. A zero
     flex basis keeps the label's hypothetical line-break size small, so line
     breaking is decided by the right group and this floor: the group drops to
     its own line once the container cannot hold switch + gap + a readable
     label (110 px) + gap + group, and never because the name or its hint is
     long. */
  flex: 1 1 0;
  min-width: 110px;
  display: flex;
  align-items: center;
  gap: 0.6rem;
  color: var(--color-text-primary);
}

/* Editor rows with a contextual hint stack the name and the secondary text.
   The switch and the grouped actions keep their places; both text lines wrap
   inside the label's own column. */
.hotkey-label--with-hint {
  flex-direction: column;
  align-items: flex-start;
  gap: 0;
}

.hotkey-hint {
  max-width: 34rem;
}

/* Shortcut value, record/cancel and reset form one unsplittable group.
   nowrap + the automatic min-width (min-content of the inner controls) make
   the whole group indivisible: the parent row wraps it as a single unit based
   on the container width, so the buttons never separate from the shortcut. */
.hotkey-actions {
  margin-left: auto;
  display: flex;
  align-items: center;
  flex-wrap: nowrap;
  justify-content: flex-end;
  gap: 0.5rem;
}

.hotkey-value {
  padding: 0.25rem 0.6rem;
  background: var(--color-bg-elevated);
  border: 1px solid var(--color-border);
  border-radius: 6px;
  font-family: var(--font-mono);
  font-size: 0.85rem;
  min-width: 80px;
  text-align: center;
  color: var(--color-text-primary);
}

.hotkey-value.disabled {
  opacity: 0.45;
}

/* ROADMAP-154 §5: the per-row status text — only «Недоступно» renders (the
   other contract states show through the switch and the value field). The
   role styling (size/weight/muted color) comes from the shared ui-hint. */
.hotkey-status {
  flex-shrink: 0;
  white-space: nowrap;
}

/* «Недоступно» is a bare status text on the section background, so it uses
   the per-theme warning text color: the raw `--color-warning` token loses
   contrast on the light theme (review 16, rulight.png). */
.hotkey-status--unavailable {
  color: var(--warning-text-bright);
}

.hotkey-value.placeholder {
  color: var(--color-text-muted);
}

.hotkey-value.recording {
  background: var(--warning-bg);
  border-color: var(--warning-border);
  color: var(--warning-text-bright);
  animation: pulse 1s infinite;
}

/* Save in flight: same in-progress language as the recording chip. */
.hotkey-value.saving {
  background: var(--warning-bg);
  border-color: var(--warning-border);
  color: var(--warning-text-bright);
  animation: pulse 1s infinite;
}

@keyframes pulse {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.7; }
}

.cancel-btn {
  padding: 0.35rem 0.5rem;
  background: var(--danger-bg-weak);
  border: 1px solid var(--danger-border);
  border-radius: 4px;
  color: var(--danger-text-bright);
  cursor: pointer;
  transition: all 0.2s ease;
  font-size: 1rem;
  line-height: 1;
}

.cancel-btn:hover {
  background: var(--danger-bg-hover);
}

.hotkey-subgroup {
  margin-top: 1rem;
  padding-top: 0.85rem;
  border-top: 1px dashed var(--color-border);
}

.subgroup-title {
  margin-bottom: 0.85rem;
  font-size: var(--ui-text-size-hint);
  font-weight: var(--ui-text-weight-hint);
  letter-spacing: 0.03em;
  color: var(--color-text-muted);
}

/* Compact per-hotkey switch, aligned with the shared .toggle-switch pattern. */
.toggle-switch {
  position: relative;
  display: inline-block;
  flex: 0 0 36px;
  width: 36px;
  height: 20px;
}

.toggle-switch input {
  opacity: 0;
  width: 0;
  height: 0;
}

.toggle-slider {
  position: absolute;
  cursor: pointer;
  top: 0;
  left: 0;
  right: 0;
  bottom: 0;
  background: var(--color-bg-elevated);
  border: 1px solid var(--color-border);
  transition: 0.25s;
  border-radius: 20px;
}

.toggle-slider:before {
  position: absolute;
  content: "";
  height: 14px;
  width: 14px;
  left: 2px;
  bottom: 2px;
  background: var(--color-text-secondary);
  transition: 0.25s;
  border-radius: 50%;
}

.toggle-switch input:checked + .toggle-slider {
  background: var(--color-accent);
  border-color: var(--color-accent);
}

.toggle-switch input:checked + .toggle-slider:before {
  transform: translateX(16px);
  background: var(--color-text-white);
}

.toggle-switch input:focus-visible + .toggle-slider {
  outline: 2px solid var(--color-accent);
  outline-offset: 2px;
}

.toggle-switch input:disabled + .toggle-slider {
  opacity: 0.55;
  cursor: not-allowed;
}
</style>

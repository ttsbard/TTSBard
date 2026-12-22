import { computed, onMounted, onUnmounted, ref } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { createAsyncCleanupScope } from '../utils/asyncCleanup'
import { setNoFocusCaptureActive } from './noFocusCaptureState'
import type { CaptureEditorResult, CaptureEndedPayload, CaptureKeyPayload, CaptureRequestPayload, CaptureStateDto, CaptureStatus } from '../types/capture'

export interface NoFocusCaptureEditor {
  beginCapture(): void
  endCapture(): void
  applyCapture(payload: CaptureKeyPayload): CaptureEditorResult
}
export interface NoFocusCaptureDeps {
  getEditor: () => NoFocusCaptureEditor | null
  prepareEditor: () => Promise<void>
  canCapture: () => boolean
  /** Called synchronously to snapshot the document, before release resolves. */
  onSubmit: (intent: 'quick' | 'continue', released: Promise<void>, isCurrent: () => boolean) => Promise<void>
}
export const captureStatus = ref<CaptureStatus>('off')
export const captureSessionId = ref<number | null>(null)
export const captureLayout = ref('')
export const captureErrorKey = ref<string | null>(null)
export const captureErrorDetail = ref('')
export const captureEpoch = ref(0)
export const captureActive = computed(() => captureStatus.value === 'active')

interface Controller { start(): Promise<void>; stop(): Promise<void> }
let controller: Controller | null = null
export function toggleNoFocusCapture(): void {
  if (captureStatus.value === 'stopping') return
  void (captureStatus.value === 'active' || captureStatus.value === 'arming'
    ? controller?.stop() : controller?.start())
}
function clearError() { captureErrorKey.value = null; captureErrorDetail.value = '' }
export function dismissCaptureError(): void {
  if (captureStatus.value !== 'error') return
  clearError()
  captureStatus.value = 'off'
}
function messageOf(error: unknown): string {
  if (typeof error === 'string') return error
  if (error instanceof Error) return error.message
  return 'no_focus_capture_unknown_error'
}
const ERROR_CODES = ['no_previous_window', 'target_invalid', 'already_active', 'no_foreground', 'restore_failed', 'state_unavailable', 'stale', 'ack_timeout', 'heartbeat_expired', 'foreground_lost', 'target_closed', 'queue_overflow', 'editor_not_ready', 'dispatcher_failed']
function errorKeyFor(detail: string): string {
  const code = ERROR_CODES.find(value => detail.includes(value))
  return code ? `capture.error.${code}` : 'capture.error.generic'
}

export function useNoFocusCapture(deps: NoFocusCaptureDeps) {
  const scope = createAsyncCleanupScope()
  let disposed = false
  let generation = 0
  let lastRequest = 0
  let lastSequence = 0
  let editor: NoFocusCaptureEditor | null = null
  let heartbeatPending: number | null = null
  let rejectPendingStart = false
  // Armed session whose request event has not been processed yet: without it an
  // ended for that session (e.g. ack_timeout) would be dropped and arming would hang.
  let pendingArmId: number | null = null
  // Ended events that outran the still-in-flight arm reply, by session id; start()
  // settles one once the reply names that id. A Map instead of a plain optional so
  // reads in start() cannot be narrowed away from assignments made in handleEnded.
  const earlyEnded = new Map<number, string>()
  const waiting = new Map<number, { reason: string; resolve(): void; reject(error: Error): void }>()

  function showError(detail: string) {
    captureErrorDetail.value = detail
    captureErrorKey.value = errorKeyFor(detail)
    captureStatus.value = 'error'
  }
  function finishLocal() {
    heartbeatPending = null
    editor?.endCapture()
    editor = null
    setNoFocusCaptureActive(false)
    captureSessionId.value = null
    captureLayout.value = ''
  }
  // Wait for native key drain/window restoration, not just command delivery.
  function release(id: number, reason: string): Promise<void> {
    return new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => {
        waiting.delete(id)
        reject(new Error('no_focus_capture_heartbeat_expired'))
      }, 2500)
      const done = (error?: Error) => {
        clearTimeout(timer)
        waiting.delete(id)
        if (error) reject(error); else resolve()
      }
      waiting.set(id, { reason, resolve: () => done(), reject: error => done(error) })
      void invoke('stop_no_focus_capture', { sessionId: id, reason }).catch(error => {
        if (messageOf(error).includes('stale')) done()
        else done(new Error(messageOf(error)))
      })
    })
  }
  async function stopFor(reason: string) {
    const id = captureSessionId.value
    const token = ++generation
    if (id === null) {
      const pending = pendingArmId
      pendingArmId = null
      earlyEnded.clear()
      finishLocal()
      captureStatus.value = 'off'
      if (pending !== null) {
        // The arm reply already arrived: stop the armed session directly and keep
        // rejectPendingStart clear, or the next fresh request would be rejected too.
        lastRequest = Math.max(lastRequest, pending)
        void invoke('stop_no_focus_capture', { sessionId: pending, reason }).catch(() => {})
      } else {
        rejectPendingStart = true
      }
      return
    }
    captureStatus.value = 'stopping'
    finishLocal()
    try {
      await release(id, reason)
      if (token !== generation || disposed) return
      if (reason === 'cancelled') { captureStatus.value = 'off'; clearError() }
      else showError(reason)
    } catch (error) {
      if (token === generation && !disposed) showError(messageOf(error))
    }
  }
  function respondHeartbeat(id: number) {
    if (disposed || captureStatus.value !== 'active' || captureSessionId.value !== id || heartbeatPending === id) return
    const token = generation
    heartbeatPending = id
    void invoke('heartbeat_no_focus_capture', { sessionId: id }).catch(() => {
      if (!disposed && token === generation) void stopFor('heartbeat_expired')
    }).finally(() => { if (heartbeatPending === id) heartbeatPending = null })
  }
  async function handleRequest(payload: CaptureRequestPayload) {
    if (disposed || payload.session_id <= lastRequest) return
    lastRequest = payload.session_id
    pendingArmId = null
    earlyEnded.clear()
    if (rejectPendingStart) {
      rejectPendingStart = false
      void invoke('stop_no_focus_capture', { sessionId: payload.session_id, reason: 'cancelled' }).catch(() => {})
      return
    }
    const token = ++generation
    finishLocal()
    captureEpoch.value++
    captureSessionId.value = payload.session_id
    captureLayout.value = payload.layout_name
    captureStatus.value = 'arming'
    lastSequence = 0
    clearError()
    // This precedes panel/tab changes so mount/watch paths cannot focus.
    setNoFocusCaptureActive(true)
    try {
      await deps.prepareEditor()
      if (disposed || token !== generation) return
      editor = deps.canCapture() ? deps.getEditor() : null
      if (!editor) throw new Error('no_focus_capture_editor_not_ready')
      editor.beginCapture()
      await invoke('ack_no_focus_capture', { sessionId: payload.session_id })
      if (disposed || token !== generation || captureSessionId.value !== payload.session_id) return
      captureStatus.value = 'active'
    } catch (error) {
      if (disposed || token !== generation) return
      finishLocal()
      showError(messageOf(error))
      void invoke('stop_no_focus_capture', { sessionId: payload.session_id, reason: 'editor_not_ready' }).catch(() => {})
    }
  }
  function handleKey(payload: CaptureKeyPayload) {
    if (payload.session_id !== captureSessionId.value || !['active', 'arming'].includes(captureStatus.value)) return
    if (payload.seq <= lastSequence) return
    if (payload.seq !== lastSequence + 1) { void stopFor('queue_overflow'); return }
    lastSequence = payload.seq
    if (payload.kind === 'layout') { captureLayout.value = payload.layout_name; return }
    if (!editor) { void stopFor('editor_not_ready'); return }
    try {
      const result = editor.applyCapture(payload)
      if (result.action === 'cancel') void stopFor('cancelled')
      else if (result.action === 'submit' || result.action === 'submit_continue') {
        void submitFor(result.action === 'submit' ? 'quick' : 'continue')
      }
    } catch { void stopFor('editor_not_ready') }
  }
  async function submitFor(intent: 'quick' | 'continue') {
    const id = captureSessionId.value
    if (id === null) return
    const token = ++generation
    const epoch = captureEpoch.value
    captureStatus.value = 'stopping'
    finishLocal()
    const released = release(id, 'submitted').then(() => {
      if (token === generation && !disposed) { captureStatus.value = 'off'; clearError() }
    })
    // Observe failure even if an empty/busy submission is declined by the editor.
    void released.catch(error => {
      if (token === generation && !disposed) showError(messageOf(error))
    })
    try { await deps.onSubmit(intent, released, () => !disposed && captureEpoch.value === epoch) }
    catch (error) { if (token === generation && !disposed) showError(messageOf(error)) }
  }
  function settleSessionEnd(reason: string) {
    pendingArmId = null
    earlyEnded.clear()
    ++generation
    finishLocal()
    if (['cancelled', 'submitted', 'shutdown'].includes(reason)) captureStatus.value = 'off'
    else showError(reason)
  }
  function handleEnded(payload: CaptureEndedPayload) {
    const pending = waiting.get(payload.session_id)
    if (pending) {
      if (pending.reason === payload.reason) pending.resolve()
      else pending.reject(new Error(payload.reason))
    }
    const knownNew = payload.session_id > lastRequest
    // The session is over either way: its late request must not start a new capture.
    lastRequest = Math.max(lastRequest, payload.session_id)
    if (payload.session_id !== captureSessionId.value && payload.session_id !== pendingArmId) {
      if (knownNew && captureStatus.value === 'arming' && captureSessionId.value === null && pendingArmId === null) {
        earlyEnded.set(payload.session_id, payload.reason)
      }
      return
    }
    settleSessionEnd(payload.reason)
  }
  async function start() {
    if (disposed || ['arming', 'active', 'stopping'].includes(captureStatus.value)) return
    const token = ++generation
    rejectPendingStart = false
    earlyEnded.clear()
    clearError()
    captureStatus.value = 'arming'
    try {
      const id = await invoke<number>('arm_no_focus_capture')
      if (rejectPendingStart || disposed) {
        lastRequest = Math.max(lastRequest, id)
        void invoke('stop_no_focus_capture', { sessionId: id, reason: 'cancelled' }).catch(() => {})
        rejectPendingStart = false
        return
      }
      if (token !== generation) {
        // A newer start/request superseded this one; release the orphaned armed session
        // unless it already became the live or pending session.
        if (captureSessionId.value !== id && pendingArmId !== id) {
          lastRequest = Math.max(lastRequest, id)
          void invoke('stop_no_focus_capture', { sessionId: id, reason: 'cancelled' }).catch(() => {})
        }
        return
      }
      const early = earlyEnded.get(id)
      if (early !== undefined) {
        // Its ended event outran this reply: settle now instead of waiting for a lost request.
        settleSessionEnd(early)
        return
      }
      earlyEnded.clear()
      pendingArmId = id
    } catch (error) {
      if (!disposed && token === generation) showError(messageOf(error))
    } finally {
      if (captureSessionId.value === null) rejectPendingStart = false
    }
  }
  const localController = { start, stop: () => stopFor('cancelled') }
  controller = localController
  onMounted(async () => {
    await Promise.all([
      scope.track(listen<CaptureKeyPayload>('no-focus-capture-key', event => handleKey(event.payload))),
      scope.track(listen<CaptureEndedPayload>('no-focus-capture-ended', event => handleEnded(event.payload))),
      scope.track(listen<number>('no-focus-capture-ping', event => respondHeartbeat(event.payload))),
    ])
    if (disposed) return
    await scope.track(listen<CaptureRequestPayload>('no-focus-capture-request', event => { void handleRequest(event.payload) }))
    if (disposed) return
    try {
      const current = await invoke<CaptureStateDto>('get_no_focus_capture_state')
      if (!disposed && current?.phase === 'armed' && current.session_id !== null) {
        void handleRequest({ session_id: current.session_id, target_hwnd: current.target_hwnd ?? 0, layout_id: 0, layout_name: current.layout_name ?? '' })
      }
    } catch { /* A hotkey can retry after startup; no keyboard is ACKed here. */ }
  })
  onUnmounted(() => {
    disposed = true
    ++generation
    const id = captureSessionId.value
    const armed = pendingArmId
    pendingArmId = null
    earlyEnded.clear()
    finishLocal()
    captureStatus.value = 'off'
    if (controller === localController) controller = null
    if (id !== null) void invoke('stop_no_focus_capture', { sessionId: id, reason: 'cancelled' }).catch(() => {})
    if (armed !== null && armed !== id) void invoke('stop_no_focus_capture', { sessionId: armed, reason: 'cancelled' }).catch(() => {})
    for (const pending of waiting.values()) pending.reject(new Error('editor_not_ready'))
    waiting.clear()
    scope.dispose()
  })
  return {
    cancelForEditorChange: async () => { if (captureStatus.value === 'active') await stopFor('editor_not_ready') },
    cancelForUi: () => stopFor('cancelled'),
  }
}

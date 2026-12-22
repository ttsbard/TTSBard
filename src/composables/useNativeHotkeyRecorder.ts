import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import type { HotkeyDto } from '../types/settings'

export const HOTKEY_RECORDER_EVENT = 'hotkey-recorder-event'
const MAX_PRE_START_BUFFER = 32

export type RecordModeWire =
  | { mode: 'chord' }
  | { mode: 'intercept'; allow_any_key: boolean }

export interface RecorderStartDto {
  id: number | null
  hook_available: boolean
}

export interface ModifierSetDto {
  ctrl: boolean
  alt: boolean
  shift: boolean
  win: boolean
}

export interface RecordedKeyDto {
  name: string
  vk: number
  extended: boolean
}

export interface CapturedComboDto {
  modifiers: ModifierSetDto
  key: RecordedKeyDto | null
}

export type RecorderEventDto =
  | { kind: 'preview'; session: number; combo: CapturedComboDto }
  | { kind: 'completed'; session: number; combo: CapturedComboDto }
  | { kind: 'cancelled'; session: number }

export function modifierSetToArray(set: ModifierSetDto): HotkeyDto['modifiers'] {
  const mods: HotkeyDto['modifiers'] = []
  if (set.ctrl) mods.push('ctrl')
  if (set.shift) mods.push('shift')
  if (set.alt) mods.push('alt')
  if (set.win) mods.push('super')
  return mods
}

export interface NativeRecorderHandlers {
  onPreview?: (combo: CapturedComboDto) => void
  onCompleted: (combo: CapturedComboDto) => void
  onCancelled: () => void
}

export type NativeStartOutcome = 'native' | 'fallback' | 'cancelled'

export interface NativeHotkeyRecorderController {
  prepare: () => Promise<void>
  start: (mode: RecordModeWire, onNativeStarted?: () => void) => Promise<NativeStartOutcome>
  cancel: () => void
  isActive: () => boolean
  dispose: () => void
}

/**
 * Coordinates one panel's native `hotkey-recorder-event` subscription and
 * session lifecycle:
 * - Buffers events that arrive while `start_hotkey_recording` is in flight and
 *   replays only those matching the confirmed session id.
 * - Ignores events from foreign, replaced, or already-closed sessions.
 * - Returns `'fallback'` when the backend reports `hook_available: false` so
 *   the panel can keep its legacy DOM recording path.
 */
export function createNativeRecorderController(
  handlers: NativeRecorderHandlers,
): NativeHotkeyRecorderController {
  let activeSessionId: number | null = null
  let pendingStart = false
  let cancelledWhilePending = false
  let disposed = false
  let unlisten: UnlistenFn | null = null
  let listenPromise: Promise<void> | null = null
  const preStartBuffer: RecorderEventDto[] = []

  function dispatchEvent(event: RecorderEventDto) {
    if (event.kind === 'preview') {
      handlers.onPreview?.(event.combo)
      return
    }
    if (event.kind === 'completed') {
      activeSessionId = null
      handlers.onCompleted(event.combo)
      return
    }
    if (event.kind === 'cancelled') {
      activeSessionId = null
      handlers.onCancelled()
    }
  }

  function handleIncoming(payload: unknown) {
    if (disposed || !payload || typeof payload !== 'object') return
    const event = payload as Partial<RecorderEventDto>
    if (typeof event.kind !== 'string' || typeof event.session !== 'number') return
    if (pendingStart) {
      if (preStartBuffer.length >= MAX_PRE_START_BUFFER) {
        preStartBuffer.shift()
      }
      preStartBuffer.push(event as RecorderEventDto)
      return
    }
    if (activeSessionId === null || event.session !== activeSessionId) return
    dispatchEvent(event as RecorderEventDto)
  }

  async function ensureListener(): Promise<void> {
    if (unlisten || disposed) return
    if (!listenPromise) {
      listenPromise = listen<RecorderEventDto>(HOTKEY_RECORDER_EVENT, (ev) => {
        handleIncoming(ev.payload)
      })
        .then((fn) => {
          if (disposed) {
            fn()
          } else {
            unlisten = fn
          }
        })
        .catch(() => {
          // Tolerated so a failed prepare() does not throw; start() re-checks
          // `unlisten` below and falls back before starting the IPC session.
        })
        .finally(() => {
          listenPromise = null
        })
    }
    await listenPromise
  }

  async function start(
    mode: RecordModeWire,
    onNativeStarted?: () => void,
  ): Promise<NativeStartOutcome> {
    if (disposed) return 'cancelled'
    pendingStart = true
    cancelledWhilePending = false
    preStartBuffer.length = 0

    try {
      await ensureListener()
      if (disposed || cancelledWhilePending) return 'cancelled'
      // Without a live event channel completion, cancellation and the backend
      // timeout would be lost, leaving the panel stuck in recording mode:
      // fall back to the legacy DOM path before starting the IPC session.
      if (!unlisten) return 'fallback'

      const res = await invoke<RecorderStartDto | undefined>('start_hotkey_recording', { mode })
      if (disposed || cancelledWhilePending) {
        if (res?.hook_available && typeof res.id === 'number') {
          void invoke('cancel_hotkey_recording', { sessionId: res.id }).catch(() => {})
        }
        return 'cancelled'
      }
      if (!res || !res.hook_available || res.id === null || res.id === undefined) {
        return 'fallback'
      }
      activeSessionId = res.id
      pendingStart = false
      onNativeStarted?.()

      const buffered = preStartBuffer.splice(0, preStartBuffer.length)
      for (const ev of buffered) {
        if (activeSessionId !== res.id) break
        if (ev.session === res.id) {
          dispatchEvent(ev)
        }
      }
      return 'native'
    } finally {
      pendingStart = false
      preStartBuffer.length = 0
    }
  }

  function cancel() {
    if (pendingStart) {
      cancelledWhilePending = true
    }
    const id = activeSessionId
    activeSessionId = null
    preStartBuffer.length = 0
    if (id !== null) {
      void invoke('cancel_hotkey_recording', { sessionId: id }).catch(() => {})
    }
  }

  function isActive(): boolean {
    return activeSessionId !== null || pendingStart
  }

  function dispose() {
    disposed = true
    cancel()
    if (unlisten) {
      const fn = unlisten
      unlisten = null
      fn()
    }
  }

  return {
    prepare: ensureListener,
    start,
    cancel,
    isActive,
    dispose,
  }
}

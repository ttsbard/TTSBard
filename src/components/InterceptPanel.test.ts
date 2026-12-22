// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { createApp, h, nextTick, ref } from 'vue'
import InterceptPanel from './InterceptPanel.vue'
import { invoke } from '@tauri-apps/api/core'
import { t } from '../i18n'
import { getSharedWindowHotkeyRecorder } from '../composables/useWindowHotkeyRecorder'
import {
  disposeMainWindowOutputControls,
  getMainWindowOutputControls,
  isMainWindowOutputControlsRecording,
  setMainWindowOutputControlsRecording,
} from '../composables/useMainWindowOutputControls'
import type { AppSettingsContext } from '../types/settings'

const { eventHandlers, emitTauriEvent } = vi.hoisted(() => {
  const handlers = new Map<string, Array<(event: { payload: unknown }) => void>>()
  return {
    eventHandlers: handlers,
    emitTauriEvent: (event: string, payload: unknown) => {
      for (const handler of handlers.get(event) ?? []) handler({ payload })
    },
  }
})

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, handler: (event: { payload: unknown }) => void) => {
    const list = eventHandlers.get(event) ?? []
    list.push(handler)
    eventHandlers.set(event, list)
    return () => {
      const current = eventHandlers.get(event) ?? []
      const index = current.indexOf(handler)
      if (index >= 0) current.splice(index, 1)
    }
  }),
}))

function deferred<T = void>() {
  let resolve!: (value: T | PromiseLike<T>) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

async function flushAsync() {
  for (let i = 0; i < 10; i++) {
    await Promise.resolve()
    await nextTick()
  }
}

function dispatchKeyEvent(eventInit: { code: string; key: string; keyCode?: number }) {
  return dispatchKey('keydown', eventInit)
}

function dispatchKey(
  type: 'keydown' | 'keyup',
  eventInit: { code: string; key: string; keyCode?: number; repeat?: boolean },
  target: EventTarget = document,
) {
  const event = new KeyboardEvent(type, {
    code: eventInit.code,
    key: eventInit.key,
    repeat: eventInit.repeat ?? false,
    bubbles: true,
    cancelable: true,
  })
  if (eventInit.keyCode !== undefined) {
    Object.defineProperty(event, 'keyCode', { value: eventInit.keyCode })
  }
  target.dispatchEvent(event)
  return event
}

const prepareCallsOf = (mocked: ReturnType<typeof vi.fn>) =>
  mocked.mock.calls.filter(([cmd]) => cmd === 'prepare_hotkey_recording')

const restoreCallsOf = (mocked: ReturnType<typeof vi.fn>) =>
  mocked.mock.calls
    .filter(([cmd]) => cmd === 'restore_hotkey_recording')
    .map(([, args]) => (args as { sessionId: number }).sessionId)

let appInstance: ReturnType<typeof createApp> | null = null
let container: HTMLDivElement | null = null

async function mountPanel(options: {
  active?: boolean
  allowAnyKey?: boolean
  bindings?: Array<{ key: string; action: string }>
} = {}) {
  container = document.createElement('div')
  document.body.appendChild(container)

  const activeRef = ref(options.active ?? true)
  const mockedInvoke = vi.mocked(invoke)

  let sessionSeq = 100
  const defaultHandler = async (cmd: string): Promise<unknown> => {
    if (cmd === 'get_intercept_settings') {
      return {
        enabled: true,
        allow_any_key: options.allowAnyKey ?? false,
        bindings: options.bindings ?? [{ key: 'NUMPAD1', action: 'playback_stop' }],
      }
    }
    if (cmd === 'prepare_hotkey_recording') {
      sessionSeq += 1
      return sessionSeq
    }
    return undefined
  }

  mockedInvoke.mockImplementation(defaultHandler)

  appInstance = createApp({
    render() {
      return h(InterceptPanel, { active: activeRef.value })
    },
  })

  appInstance.mount(container)

  await flushAsync()
  mockedInvoke.mockClear()

  return {
    container,
    activeRef,
    mockedInvoke,
    defaultHandler,
    getRecordBtn: () => container?.querySelector('.record-btn') as HTMLButtonElement | null,
    getRecordingIndicator: () => container?.querySelector('.record-btn.recording') as HTMLButtonElement | null,
    getCancelBtn: () => container?.querySelector('.record-actions button:last-child') as HTMLButtonElement | null,
    getNewBindingRow: () => container?.querySelector('.new-binding-row') as HTMLDivElement | null,
    getErrorMessage: () => container?.querySelector('.message-box') as HTMLDivElement | null,
    async unmount() {
      if (appInstance) {
        appInstance.unmount()
        appInstance = null
      }
      if (container) {
        container.remove()
        container = null
      }
      await flushAsync()
    },
  }
}

afterEach(async () => {
  if (appInstance) {
    appInstance.unmount()
    appInstance = null
  }
  if (container) {
    container.remove()
    container = null
  }
  eventHandlers.clear()
  vi.clearAllTimers()
  vi.useRealTimers()
  vi.clearAllMocks()
  document.body.innerHTML = ''
})

describe('InterceptPanel mounted lifecycle and recording', () => {
  it('waits for backend preparation before capturing input', async () => {
    const { getRecordBtn, getRecordingIndicator, getNewBindingRow, mockedInvoke, defaultHandler } =
      await mountPanel()
    const gate = deferred()
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'prepare_hotkey_recording') return gate.promise.then(() => 101)
      return defaultHandler(cmd)
    })

    getRecordBtn()!.click()
    await nextTick()

    // While the backend preparation is pending there is no indicator yet…
    expect(getRecordingIndicator()).toBeNull()
    // …but the window is already isolated: the keydown is swallowed, not captured.
    const early = dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    expect(early.defaultPrevented).toBe(true)
    expect(getNewBindingRow()).toBeNull()

    gate.resolve()
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('prepare_hotkey_recording')
    expect(getRecordingIndicator()).not.toBeNull()

    // Now the session is live: the keydown fixes the combination at once.
    const down = dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await flushAsync()

    expect(down.defaultPrevented).toBe(true)
    expect(getNewBindingRow()).not.toBeNull()
    expect(getNewBindingRow()!.textContent).toContain('NUMPAD2')
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 101 })
  })

  it('keeps recording on an occupied key and restores after a free one', async () => {
    const { getRecordBtn, getRecordingIndicator, getNewBindingRow, mockedInvoke } = await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()

    expect(getRecordingIndicator()).not.toBeNull()

    // Numpad1 is already bound in the initial settings: the indicator says so…
    dispatchKeyEvent({ code: 'Numpad1', key: '1', keyCode: 97 })
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()
    expect(getRecordingIndicator()!.textContent).toContain('Already assigned')
    // …and the session keeps waiting: no restore ran.
    expect(restoreCallsOf(mockedInvoke)).toEqual([])

    // Now press a free key Numpad2.
    dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await flushAsync()

    // Recording finished, new binding row shown, restore ran.
    expect(getRecordingIndicator()).toBeNull()
    expect(getNewBindingRow()).not.toBeNull()
    expect(getNewBindingRow()!.textContent).toContain('NUMPAD2')
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', expect.anything())
  })

  it('restores an active session on cancel button click', async () => {
    const { getRecordBtn, getRecordingIndicator, getCancelBtn, mockedInvoke } = await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()

    expect(getRecordingIndicator()).not.toBeNull()

    // Click cancel button
    getCancelBtn()!.click()
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', expect.anything())

    // Further keydown passes through untouched and records nothing.
    mockedInvoke.mockClear()
    const down = dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await flushAsync()
    expect(down.defaultPrevented).toBe(false)
    expect(mockedInvoke).not.toHaveBeenCalled()
  })

  it('restores an active session on props.active = false (hide)', async () => {
    const { getRecordBtn, getRecordingIndicator, activeRef, mockedInvoke } = await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()

    expect(getRecordingIndicator()).not.toBeNull()

    // Deactivate panel
    activeRef.value = false
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', expect.anything())

    // Dispatched keydown does not trigger anything
    mockedInvoke.mockClear()
    const down = dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await flushAsync()
    expect(down.defaultPrevented).toBe(false)
    expect(mockedInvoke).not.toHaveBeenCalled()
  })

  it('restores an active session on unmount', async () => {
    const { getRecordBtn, getRecordingIndicator, unmount, mockedInvoke } = await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()

    expect(getRecordingIndicator()).not.toBeNull()

    // Unmount
    await unmount()

    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', expect.anything())

    // Dispatched keydown does not trigger anything
    mockedInvoke.mockClear()
    const down = dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await flushAsync()
    expect(down.defaultPrevented).toBe(false)
    expect(mockedInvoke).not.toHaveBeenCalled()
  })

  it.each(['cancel', 'leave', 'unmount'] as const)(
    'rolls back a delayed start after %s',
    async (reason) => {
      const { getRecordBtn, getRecordingIndicator, getCancelBtn, activeRef, unmount, mockedInvoke, defaultHandler } =
        await mountPanel()
      const gate = deferred()
      mockedInvoke.mockImplementation(async (cmd) => {
        if (cmd === 'prepare_hotkey_recording') return gate.promise.then(() => 301)
        return defaultHandler(cmd)
      })

      getRecordBtn()!.click()
      await flushAsync()

      if (reason === 'cancel') {
        getCancelBtn()!.click()
      } else if (reason === 'leave') {
        activeRef.value = false
      } else {
        await unmount()
      }
      await nextTick()

      // Now the delayed preparation settles: the session finishes cancelled
      // and the prepared registrations are restored with the session id.
      gate.resolve()
      await flushAsync()

      expect(getRecordingIndicator() ?? null).toBeNull()
      expect(restoreCallsOf(mockedInvoke)).toEqual([301])
    },
  )

  it('a cancelled in-flight start cannot re-prepare until it settles, then a fresh start works', async () => {
    const { getRecordBtn, getRecordingIndicator, getCancelBtn, mockedInvoke, defaultHandler } =
      await mountPanel()
    const gate = deferred()
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'prepare_hotkey_recording') return gate.promise.then(() => 201)
      return defaultHandler(cmd)
    })

    getRecordBtn()!.click()
    await flushAsync()

    // The start is in flight: the record button cannot prepare a second session.
    expect(getRecordBtn()!.disabled).toBe(true)
    getRecordBtn()!.click()
    expect(prepareCallsOf(mockedInvoke)).toHaveLength(1)

    getCancelBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).toBeNull()

    mockedInvoke.mockImplementation(defaultHandler)
    gate.resolve()
    await flushAsync()

    expect(restoreCallsOf(mockedInvoke)).toEqual([201])
    expect(getRecordBtn()!.disabled).toBe(false)

    // A fresh clean session starts after the rollback settled.
    getRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()
    expect(prepareCallsOf(mockedInvoke)).toHaveLength(2)
  })

  it('rolls back a failed prepare and permits retry', async () => {
    const { getRecordBtn, getRecordingIndicator, getErrorMessage, mockedInvoke, defaultHandler } =
      await mountPanel()
    let fail = true
    mockedInvoke.mockImplementation(async (cmd) => {
      if (fail && cmd === 'prepare_hotkey_recording') {
        fail = false
        throw new Error('setup failed')
      }
      return defaultHandler(cmd)
    })

    getRecordBtn()!.click()
    await flushAsync()

    expect(getErrorMessage()?.textContent).toContain('setup failed')
    expect(getRecordingIndicator()).toBeNull()
    // The backend rolls a failed prepare back itself: the panel restores nothing.
    expect(restoreCallsOf(mockedInvoke)).toEqual([])

    // Retry succeeds
    getRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()
  })

  it('reports a failed restore after cancel and still ends the session', async () => {
    const { getRecordBtn, getRecordingIndicator, getCancelBtn, getErrorMessage, mockedInvoke, defaultHandler } =
      await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'restore_hotkey_recording') throw new Error('reset failed')
      return defaultHandler(cmd)
    })

    getCancelBtn()!.click()
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', expect.anything())
    expect(getRecordingIndicator()).toBeNull()
    expect(getErrorMessage()?.textContent).toContain('reset failed')
  })

  it('defers a new start until the previous restore settles', async () => {
    const { getRecordBtn, getRecordingIndicator, getCancelBtn, mockedInvoke, defaultHandler } =
      await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    const gate = deferred()
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'restore_hotkey_recording') return gate.promise
      return defaultHandler(cmd)
    })

    getCancelBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).toBeNull()

    // While the restore is in flight the new start queues behind it…
    getRecordBtn()!.click()
    await flushAsync()
    expect(prepareCallsOf(mockedInvoke)).toHaveLength(1)

    // …and begins only after the restore completes.
    mockedInvoke.mockImplementation(defaultHandler)
    gate.resolve()
    await flushAsync()
    expect(prepareCallsOf(mockedInvoke)).toHaveLength(2)
    expect(getRecordingIndicator()).not.toBeNull()
  })

  it.each([false, true] as const)(
    'preserves Escape semantics with allow_any_key=%s',
    async (allowAnyKey) => {
      const { getRecordBtn, getNewBindingRow, getRecordingIndicator } = await mountPanel({
        allowAnyKey,
      })
      getRecordBtn()!.click()
      await flushAsync()

      dispatchKeyEvent({ code: 'Escape', key: 'Escape', keyCode: 27 })
      await flushAsync()

      if (allowAnyKey) {
        // With unrestricted mode, Escape is recorded as a key binding (label Escape)
        expect(getNewBindingRow()).not.toBeNull()
        expect(getNewBindingRow()!.textContent).toContain('Escape')
      } else {
        // With restricted mode, Escape cancels recording
        expect(getRecordingIndicator()).toBeNull()
        expect(getNewBindingRow()).toBeNull()
      }
    },
  )

  it('records navigation NumPad events as nothing and waits for a digit', async () => {
    const { getRecordBtn, getRecordingIndicator, getNewBindingRow, mockedInvoke } = await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    // Num Lock off: the numpad digit reports End — navigation passes through
    // unsuppressed and the recording keeps waiting.
    const nav = dispatchKeyEvent({ code: 'Numpad1', key: 'End', keyCode: 35 })
    expect(nav.defaultPrevented).toBe(false)
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()
    expect(getNewBindingRow()).toBeNull()
    expect(restoreCallsOf(mockedInvoke)).toEqual([])

    dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await flushAsync()
    expect(getNewBindingRow()).not.toBeNull()
    expect(getNewBindingRow()!.textContent).toContain('NUMPAD2')
  })
})

describe('InterceptPanel recording vs the main-window output toggles', () => {
  /** Settings for the real root controller: F8 is assigned to the mic toggle. */
  function makeRootSettings(): Record<string, unknown> {
    return {
      audio: {
        output_format: 'default',
        speaker_device: null,
        speaker_enabled: true,
        speaker_volume: 100,
        virtual_mic_device: 'CABLE Input',
        virtual_mic_enabled: true,
        virtual_mic_volume: 100,
        vban: {
          enabled: true,
          address: '192.168.1.50',
          port: 6980,
          stream_name: 'TTSBard',
          volume: 100,
          ping_interval: 30,
        },
      },
      hotkeys: {
        editor: {
          toggle_virtual_mic: { modifiers: [], key: 'F8' },
          toggle_vban: { modifiers: [], key: '' },
        },
        return_previous_window: { modifiers: [], key: '' },
        toggle_minimal_mode: { modifiers: [], key: '' },
      },
    }
  }

  function makeRootController(settingsValue: unknown) {
    const settings = ref(settingsValue)
    const controls = getMainWindowOutputControls({
      settings: settings as AppSettingsContext['settings'],
      isLoading: ref(false),
      error: ref<string | null>(null),
      reload: async () => {},
    })
    controls.attachListener()
    return controls
  }

  it('the intercept recording captures a key assigned to an output; the output does not fire', async () => {
    // The regression order matters: the root capture listener exists BEFORE
    // the panel mounts (App.vue wiring), yet the recorder's window capture
    // still owns the key first.
    vi.mocked(invoke).mockImplementation(async (cmd: string) =>
      cmd === 'get_virtual_mic_devices'
        ? [{ id: 'CABLE Input', name: 'CABLE Input', is_default: false }]
        : undefined,
    )
    makeRootController(makeRootSettings())
    try {
      const panel = await mountPanel()
      await flushAsync() // the controller's init device refresh settles

      panel.getRecordBtn()!.click()
      await flushAsync()
      // The panel claimed the shared recording guard.
      expect(isMainWindowOutputControlsRecording()).toBe(true)
      // Another surface releasing its own claim must not touch this one.
      setMainWindowOutputControlsRecording('hotkeys-panel', false)
      expect(isMainWindowOutputControlsRecording()).toBe(true)

      // F8 is assigned to the virtual mic (no modifiers): the recording, not
      // the output action, must own this keydown.
      dispatchKeyEvent({ code: 'F8', key: 'F8', keyCode: 119 })
      await flushAsync()
      expect(vi.mocked(invoke)).not.toHaveBeenCalledWith('set_virtual_mic_enabled', expect.anything())
      expect(panel.getNewBindingRow()).not.toBeNull()
      expect(panel.getNewBindingRow()!.textContent).toContain('F8')

      // The capture ended the session (its cleanup ran): the guard is down
      // and the shortcut belongs to the output toggle again.
      expect(isMainWindowOutputControlsRecording()).toBe(false)
      vi.mocked(invoke).mockClear()
      dispatchKeyEvent({ code: 'F8', key: 'F8', keyCode: 119 })
      await vi.waitFor(() =>
        expect(vi.mocked(invoke)).toHaveBeenCalledWith('set_virtual_mic_enabled', { enabled: false }),
      )
      expect(vi.mocked(invoke)).toHaveBeenCalledTimes(1)

      await panel.unmount()
    } finally {
      disposeMainWindowOutputControls()
    }
  })

  it('a failed recording start releases the guard: the output toggle stays usable', async () => {
    const panel = await mountPanel()
    await flushAsync()
    // Throw only from now on: mountPanel installs its own default handler,
    // which must stay in charge of the panel's own load.
    let failStart = true
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (failStart && cmd === 'prepare_hotkey_recording') {
        failStart = false
        throw new Error('setup failed')
      }
      if (cmd === 'get_virtual_mic_devices') {
        return [{ id: 'CABLE Input', name: 'CABLE Input', is_default: false }]
      }
      return undefined
    })

    makeRootController(makeRootSettings())
    try {
      panel.getRecordBtn()!.click()
      await flushAsync()

      // The start failed and rolled back: no stuck guard, error explained.
      expect(isMainWindowOutputControlsRecording()).toBe(false)
      expect(panel.getErrorMessage()?.textContent).toContain('setup failed')

      // The assigned output shortcut works again (consumed no output invoke
      // happened before this point either).
      vi.mocked(invoke).mockClear()
      dispatchKeyEvent({ code: 'F8', key: 'F8', keyCode: 119 })
      await vi.waitFor(() =>
        expect(vi.mocked(invoke)).toHaveBeenCalledWith('set_virtual_mic_enabled', { enabled: false }),
      )

      await panel.unmount()
    } finally {
      disposeMainWindowOutputControls()
    }
  })
})

describe('InterceptPanel binding save error reporting', () => {
  it('shows the full conflict text when set_intercept_binding rejects with a string', async () => {
    const { getRecordBtn, getNewBindingRow, getErrorMessage, mockedInvoke, defaultHandler } =
      await mountPanel()

    // Record NumPad 9, which the backend will reject as already assigned globally.
    getRecordBtn()!.click()
    await flushAsync()
    dispatchKeyEvent({ code: 'Numpad9', key: '9', keyCode: 105 })
    await flushAsync()
    expect(getNewBindingRow()).not.toBeNull()
    expect(getNewBindingRow()!.textContent).toContain('NUMPAD9')

    // Tauri Result<(), String> rejects with a plain string, not an Error instance.
    const conflictMessage =
      'Клавиша NUMPAD9 уже назначена в разделе «Глобальные» (действие: Пауза воспроизведения)'
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'set_intercept_binding') throw conflictMessage
      return defaultHandler(cmd)
    })

    const confirmBtn = container?.querySelector('.new-binding-row button') as HTMLButtonElement | null
    expect(confirmBtn).not.toBeNull()
    confirmBtn!.click()
    await flushAsync()

    // The localized prefix survives and the backend detail names key, section and action.
    const message = getErrorMessage()?.textContent ?? ''
    expect(message).toContain('Error:')
    expect(message).toContain(conflictMessage)
    expect(message).toContain('NUMPAD9')
    expect(message).toContain('Глобальные')
    expect(message).toContain('Пауза воспроизведения')
  })
})

describe('InterceptPanel recording input isolation', () => {
  // Window-level consumers registered AFTER the session listeners — the same
  // order any real Escape/keyup consumer has relative to a live recording.
  function addWindowConsumers() {
    const keydown = vi.fn()
    const keyup = vi.fn()
    document.addEventListener('keydown', keydown)
    document.addEventListener('keyup', keyup)
    return {
      keydown,
      keyup,
      release() {
        document.removeEventListener('keydown', keydown)
        document.removeEventListener('keyup', keyup)
      },
    }
  }

  it('swallows keydown and keyup while recording and drains the assigned key release', async () => {
    const panel = await mountPanel({ bindings: [] })
    panel.getRecordBtn()!.click()
    await flushAsync()
    const consumers = addWindowConsumers()
    try {
      const down = dispatchKey('keydown', { code: 'Numpad2', key: '2', keyCode: 98 })
      await flushAsync()
      expect(down.defaultPrevented).toBe(true)
      expect(panel.getNewBindingRow()).not.toBeNull()
      // The capture ended the session: the guard is down...
      expect(isMainWindowOutputControlsRecording()).toBe(false)
      // ...yet the held key is still drained: its release and repeats leak nowhere.
      const repeat = dispatchKey('keydown', { code: 'Numpad2', key: '2', keyCode: 98, repeat: true })
      expect(repeat.defaultPrevented).toBe(true)
      const up = dispatchKey('keyup', { code: 'Numpad2', key: '2', keyCode: 98 })
      expect(up.defaultPrevented).toBe(true)
      expect(consumers.keydown).not.toHaveBeenCalled()
      expect(consumers.keyup).not.toHaveBeenCalled()

      // After the key is physically released the window sees keys again.
      const later = dispatchKey('keydown', { code: 'Numpad5', key: '5', keyCode: 101 })
      expect(later.defaultPrevented).toBe(false)
      expect(consumers.keydown).toHaveBeenCalledTimes(1)
    } finally {
      consumers.release()
      await panel.unmount()
    }
  })

  it('drains the Escape release and repeats after cancelling; the next separate Escape passes', async () => {
    const panel = await mountPanel()
    panel.getRecordBtn()!.click()
    await flushAsync()
    const consumers = addWindowConsumers()
    try {
      const down = dispatchKey('keydown', { code: 'Escape', key: 'Escape', keyCode: 27 })
      await flushAsync()
      expect(panel.getRecordingIndicator()).toBeNull()
      expect(down.defaultPrevented).toBe(true)

      // Held Escape: repeats and the release stay swallowed after the cancel.
      const repeat = dispatchKey('keydown', { code: 'Escape', key: 'Escape', keyCode: 27, repeat: true })
      const up = dispatchKey('keyup', { code: 'Escape', key: 'Escape', keyCode: 27 })
      expect(repeat.defaultPrevented).toBe(true)
      expect(up.defaultPrevented).toBe(true)
      expect(consumers.keydown).not.toHaveBeenCalled()
      expect(consumers.keyup).not.toHaveBeenCalled()

      // The drain ended: the next separate Escape reaches the window again.
      const next = dispatchKey('keydown', { code: 'Escape', key: 'Escape', keyCode: 27 })
      expect(consumers.keydown).toHaveBeenCalledTimes(1)
      expect(next.defaultPrevented).toBe(false)
    } finally {
      consumers.release()
      await panel.unmount()
    }
  })

  it('records Escape with allow_any_key and still drains its release', async () => {
    const panel = await mountPanel({ allowAnyKey: true, bindings: [] })
    panel.getRecordBtn()!.click()
    await flushAsync()
    const consumers = addWindowConsumers()
    try {
      const down = dispatchKey('keydown', { code: 'Escape', key: 'Escape', keyCode: 27 })
      await flushAsync()
      // With unrestricted mode the Escape is assigned, not a cancel.
      expect(panel.getNewBindingRow()).not.toBeNull()
      expect(panel.getNewBindingRow()!.textContent).toContain('Escape')
      expect(down.defaultPrevented).toBe(true)

      // The assigned key's release is swallowed before the window sees it.
      const up = dispatchKey('keyup', { code: 'Escape', key: 'Escape', keyCode: 27 })
      expect(up.defaultPrevented).toBe(true)
      expect(consumers.keyup).not.toHaveBeenCalled()

      const later = dispatchKey('keydown', { code: 'Numpad5', key: '5', keyCode: 101 })
      expect(later.defaultPrevented).toBe(false)
      expect(consumers.keydown).toHaveBeenCalledTimes(1)
    } finally {
      consumers.release()
      await panel.unmount()
    }
  })

  it('cancels the session on window blur and restores registrations', async () => {
    const panel = await mountPanel()
    panel.getRecordBtn()!.click()
    await flushAsync()
    const consumers = addWindowConsumers()
    try {
      window.dispatchEvent(new Event('blur'))
      await flushAsync()

      expect(panel.getRecordingIndicator()).toBeNull()
      expect(panel.mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', expect.anything())

      // No stuck listeners and no recording: the next key is not swallowed
      // and not captured.
      const after = dispatchKey('keydown', { code: 'Numpad2', key: '2', keyCode: 98 })
      expect(after.defaultPrevented).toBe(false)
      expect(consumers.keydown).toHaveBeenCalledTimes(1)
      expect(panel.mockedInvoke).not.toHaveBeenCalledWith('set_intercept_binding', expect.anything())
    } finally {
      consumers.release()
      await panel.unmount()
    }
  })

  it('rolls a deferred start back when the window loses focus before the IPC answers', async () => {
    const panel = await mountPanel()
    const gate = deferred()
    panel.mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'prepare_hotkey_recording') return gate.promise.then(() => 401)
      return panel.defaultHandler(cmd)
    })

    panel.getRecordBtn()!.click()
    await flushAsync()

    window.dispatchEvent(new Event('blur'))
    await nextTick()

    gate.resolve()
    await flushAsync()

    expect(panel.getRecordingIndicator() ?? null).toBeNull()
    expect(restoreCallsOf(panel.mockedInvoke)).toEqual([401])
  })

  it('a foreign surface starting on the shared recorder supersedes the panel session', async () => {
    const panel = await mountPanel({ bindings: [] })
    panel.getRecordBtn()!.click()
    await flushAsync()
    expect(panel.getRecordingIndicator()).not.toBeNull()

    const recorder = getSharedWindowHotkeyRecorder()
    const foreign = recorder.start({
      owner: 'foreign-surface',
      prepare: async () => {},
      restore: async () => {},
      toCandidate: () => null,
      save: async () => {},
    })
    await flushAsync()

    // The panel session was superseded: the recording UI is gone and the
    // prepared registrations were restored.
    expect(panel.getRecordingIndicator()).toBeNull()
    expect(panel.mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', expect.anything())

    // Give the window back before the test ends.
    recorder.cancel('foreign-surface')
    await foreign
    await flushAsync()
  })
})

describe('InterceptPanel turn-taking action (TASK-131)', () => {
  it('offers the turn-taking action and saves a binding with it', async () => {
    const { getRecordBtn, getNewBindingRow, mockedInvoke, defaultHandler } = await mountPanel()

    getRecordBtn()!.click()
    await flushAsync()
    dispatchKeyEvent({ code: 'Numpad5', key: '5', keyCode: 101 })
    await flushAsync()
    const row = getNewBindingRow()
    expect(row).not.toBeNull()

    // Действие «Занять очередь в разговоре» есть в списке доступных действий
    // с локализованной подписью из каталога intercept.actions (в тестовой
    // среде активна EN-локаль).
    const select = row!.querySelector<HTMLSelectElement>('.action-select')
    expect(select).not.toBeNull()
    const option = [...select!.options].find(o => o.value === 'turn_taking')
    expect(option, 'turn_taking option must be offered').toBeTruthy()
    expect(option!.textContent).toBe('Claim your turn in the conversation')

    select!.value = 'turn_taking'
    select!.dispatchEvent(new Event('change'))
    await flushAsync()

    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'set_intercept_binding') return undefined
      return defaultHandler(cmd)
    })
    const confirmBtn = row!.querySelector('button') as HTMLButtonElement | null
    expect(confirmBtn).not.toBeNull()
    confirmBtn!.click()
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('set_intercept_binding', {
      key: 'NUMPAD5',
      action: 'turn_taking',
    })
  })
})

describe('InterceptPanel ROADMAP-152 legacy keys and enable conflict check', () => {
  it('marks unknown legacy intercept keys as inactive without removing them', async () => {
    const { container } = await mountPanel({
      bindings: [{ key: 'LEGACY_KEY', action: 'show_main_window' }],
    })
    const badge = container?.querySelector('.binding-row .key-badge')
    expect(badge?.classList.contains('unknown-key')).toBe(true)
    expect(badge?.textContent).toContain('LEGACY_KEY')
    expect(badge?.querySelector('.hotkey-unknown-badge')).not.toBeNull()
  })

  it('shows conflict error when enabling intercept is rejected by backend', async () => {
    const { container, getErrorMessage, mockedInvoke, defaultHandler } = await mountPanel()
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'set_intercept_enabled') {
        throw new Error('Клавиша F1 уже назначена в разделе «Глобальные»')
      }
      return defaultHandler(cmd)
    })

    const toggle = container?.querySelector('.toggle-row input[type="checkbox"]') as HTMLInputElement
    toggle.click()
    await flushAsync()

    expect(getErrorMessage()?.classList.contains('error')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain('Клавиша F1')
  })
})

describe('InterceptPanel review 16: force restore and coded refusals', () => {
  it('force-restored: cancels the matching session and shows the notice', async () => {
    const { getRecordBtn, getRecordingIndicator, getNewBindingRow, getErrorMessage, mockedInvoke, defaultHandler } =
      await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    // The default prepare mock handed out session id 101.
    emitTauriEvent('hotkey-recording://force-restored', { session_id: 101 })
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    expect(getNewBindingRow()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 101 })
    expect(getErrorMessage()?.classList.contains('warning')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain(t('hotkeys.recording_force_restored'))

    // A fresh start works after the forced restore.
    mockedInvoke.mockImplementation(defaultHandler)
    getRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()
  })

  it('force-restored: a foreign session id leaves the recording alone', async () => {
    const { getRecordBtn, getRecordingIndicator, getNewBindingRow, getErrorMessage, mockedInvoke, defaultHandler } =
      await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    emitTauriEvent('hotkey-recording://force-restored', { session_id: 402 })
    await flushAsync()

    expect(getRecordingIndicator()).not.toBeNull()
    expect(mockedInvoke).not.toHaveBeenCalledWith('restore_hotkey_recording', expect.anything())
    expect(getErrorMessage()).toBeNull()

    // The recording still captures.
    mockedInvoke.mockImplementation(defaultHandler)
    dispatchKeyEvent({ code: 'Numpad7', key: '7', keyCode: 103 })
    await flushAsync()
    expect(getNewBindingRow()).not.toBeNull()
  })

  it('localizes the PTT-busy prepare refusal without showing the code', async () => {
    const { getRecordBtn, getRecordingIndicator, getErrorMessage, mockedInvoke, defaultHandler } =
      await mountPanel()
    mockedInvoke.mockImplementation(async (cmd) => {
      // Tauri Result<(), String> rejects with the bare string.
      if (cmd === 'prepare_hotkey_recording') throw 'virtual_ptt_held'
      return defaultHandler(cmd)
    })

    getRecordBtn()!.click()
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    const message = getErrorMessage()?.textContent ?? ''
    expect(message).toContain(t('hotkeys.error.virtual_ptt_held'))
    expect(message).not.toContain('virtual_ptt_held')
  })
})

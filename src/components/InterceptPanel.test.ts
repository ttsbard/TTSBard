// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { createApp, h, nextTick, ref } from 'vue'
import InterceptPanel from './InterceptPanel.vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import {
  disposeMainWindowOutputControls,
  getMainWindowOutputControls,
  isMainWindowOutputControlsRecording,
  setMainWindowOutputControlsRecording,
} from '../composables/useMainWindowOutputControls'
import type { AppSettingsContext } from '../types/settings'

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async () => () => {}),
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

  const defaultHandler = async (cmd: string): Promise<unknown> => {
    if (cmd === 'get_intercept_settings') {
      return {
        enabled: true,
        allow_any_key: options.allowAnyKey ?? false,
        bindings: options.bindings ?? [{ key: 'NUMPAD1', action: 'playback_stop' }],
      }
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
  vi.clearAllTimers()
  vi.useRealTimers()
  vi.clearAllMocks()
  document.body.innerHTML = ''
})

describe('InterceptPanel mounted lifecycle and recording', () => {
  it('waits for backend preparation before installing the recording listener', async () => {
    const { getRecordBtn, getRecordingIndicator, mockedInvoke, defaultHandler } = await mountPanel()
    const gate = deferred()
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'set_hotkey_recording') return gate.promise
      return defaultHandler(cmd)
    })

    const recordBtn = getRecordBtn()!
    recordBtn.click()
    await nextTick()

    // While backend preparation is pending, indicator is not active
    expect(getRecordingIndicator()).toBeNull()

    // Dispatching keydown does not register key because listener is not yet attached
    dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await nextTick()

    // Now let backend preparation resolve
    gate.resolve()
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey_recording', { recording: true })
    expect(mockedInvoke).toHaveBeenCalledWith('unregister_hotkeys')
    expect(getRecordingIndicator()).not.toBeNull()

    // Now listener is active, dispatch keydown
    dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
    expect(mockedInvoke).toHaveBeenCalledWith('reregister_hotkeys_cmd')
  })

  it('keeps recording on an occupied key and restores after a free one', async () => {
    const { getRecordBtn, getRecordingIndicator, getNewBindingRow, mockedInvoke } = await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()

    expect(getRecordingIndicator()).not.toBeNull()

    // Numpad1 is already bound in initial settings
    dispatchKeyEvent({ code: 'Numpad1', key: '1', keyCode: 97 })
    await flushAsync()

    // Still recording, and set_hotkey_recording(false) was not called
    expect(getRecordingIndicator()).not.toBeNull()
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey_recording', { recording: false })

    // Now press a free key Numpad2
    dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await flushAsync()

    // Recording finished, new binding row shown
    expect(getRecordingIndicator()).toBeNull()
    expect(getNewBindingRow()).not.toBeNull()
    expect(getNewBindingRow()!.textContent).toContain('NUMPAD2')
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
    expect(mockedInvoke).toHaveBeenCalledWith('reregister_hotkeys_cmd')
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
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
    expect(mockedInvoke).toHaveBeenCalledWith('reregister_hotkeys_cmd')

    // Further keydown should do nothing
    mockedInvoke.mockClear()
    dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await flushAsync()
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
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
    expect(mockedInvoke).toHaveBeenCalledWith('reregister_hotkeys_cmd')

    // Dispatched keydown does not trigger anything
    mockedInvoke.mockClear()
    dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await flushAsync()
    expect(mockedInvoke).not.toHaveBeenCalled()
  })

  it('restores an active session on unmount', async () => {
    const { getRecordBtn, getRecordingIndicator, unmount, mockedInvoke } = await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()

    expect(getRecordingIndicator()).not.toBeNull()

    // Unmount
    await unmount()

    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
    expect(mockedInvoke).toHaveBeenCalledWith('reregister_hotkeys_cmd')

    // Dispatched keydown does not trigger anything
    mockedInvoke.mockClear()
    dispatchKeyEvent({ code: 'Numpad2', key: '2', keyCode: 98 })
    await flushAsync()
    expect(mockedInvoke).not.toHaveBeenCalled()
  })

  it.each(['cancel', 'leave', 'unmount'] as const)(
    'rolls back a delayed start after %s',
    async (reason) => {
      const { getRecordBtn, getRecordingIndicator, getCancelBtn, activeRef, unmount, mockedInvoke, defaultHandler } =
        await mountPanel()
      const gate = deferred()
      mockedInvoke.mockImplementation(async (cmd) => {
        if (cmd === 'set_hotkey_recording') return gate.promise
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

      // Now delayed start resolves
      gate.resolve()
      await flushAsync()

      expect(getRecordingIndicator() ?? null).toBeNull()
      expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
    },
  )

  it('restores registrations when cancelled during unregister and blocks a competing start', async () => {
    const { getRecordBtn, getRecordingIndicator, getCancelBtn, mockedInvoke, defaultHandler } = await mountPanel()
    const gate = deferred()
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'unregister_hotkeys') return gate.promise
      return defaultHandler(cmd)
    })

    getRecordBtn()!.click()
    await flushAsync()

    // Cancel while unregister_hotkeys is pending
    getCancelBtn()!.click()
    await flushAsync()

    // A competing native click must be disabled and cannot prepare another session.
    const recordBtn = getRecordBtn()!
    expect(recordBtn).not.toBeNull()
    expect(recordBtn.disabled).toBe(true)
    recordBtn.click()
    await flushAsync()
    const startCalls = () => mockedInvoke.mock.calls.filter(
      ([cmd, args]) => cmd === 'set_hotkey_recording' && (args as { recording: boolean })?.recording,
    )
    const unregisterCalls = () => mockedInvoke.mock.calls.filter(([cmd]) => cmd === 'unregister_hotkeys')
    expect(startCalls()).toHaveLength(1)
    expect(unregisterCalls()).toHaveLength(1)

    mockedInvoke.mockImplementation(defaultHandler)
    gate.resolve()
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('reregister_hotkeys_cmd')
    expect(startCalls()).toHaveLength(1)
    expect(unregisterCalls()).toHaveLength(1)

    // Now clicking record starts a fresh clean session
    expect(getRecordBtn()!.disabled).toBe(false)
    getRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()
    expect(startCalls()).toHaveLength(2)
    expect(unregisterCalls()).toHaveLength(2)
  })

  it.each(['set_hotkey_recording', 'unregister_hotkeys'] as const)(
    'rolls back failed %s and permits retry',
    async (failedCmd) => {
      const { getRecordBtn, getRecordingIndicator, getErrorMessage, mockedInvoke, defaultHandler } =
        await mountPanel()
      let fail = true
      mockedInvoke.mockImplementation(async (cmd, args) => {
        if (
          fail &&
          cmd === failedCmd &&
          (failedCmd !== 'set_hotkey_recording' || (args as { recording: boolean })?.recording)
        ) {
          fail = false
          throw new Error('setup failed')
        }
        return defaultHandler(cmd)
      })

      getRecordBtn()!.click()
      await flushAsync()

      expect(getErrorMessage()?.textContent).toContain('setup failed')
      expect(getRecordingIndicator()).toBeNull()
      expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
      if (failedCmd === 'unregister_hotkeys') {
        expect(mockedInvoke).toHaveBeenCalledWith('reregister_hotkeys_cmd')
      }

      // Retry succeeds
      mockedInvoke.mockImplementation(defaultHandler)
      getRecordBtn()!.click()
      await flushAsync()

      expect(getRecordingIndicator()).not.toBeNull()
    },
  )

  it('attempts registration restoration even if the flag reset fails', async () => {
    const { getRecordBtn, getCancelBtn, getErrorMessage, mockedInvoke, defaultHandler } = await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()

    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'set_hotkey_recording') throw new Error('reset failed')
      return defaultHandler(cmd)
    })

    getCancelBtn()!.click()
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('reregister_hotkeys_cmd')
    expect(getErrorMessage()?.textContent).toContain('reset failed')
  })

  it('blocks a new session until restoration completes', async () => {
    const { getRecordBtn, getRecordingIndicator, getCancelBtn, mockedInvoke, defaultHandler } = await mountPanel()
    getRecordBtn()!.click()
    await flushAsync()

    const gate = deferred()
    mockedInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'set_hotkey_recording' && !(args as { recording: boolean })?.recording) {
        return gate.promise
      }
      return defaultHandler(cmd)
    })

    getCancelBtn()!.click()
    await flushAsync()

    // While restoration is in progress, record button is disabled or not recording
    const recordBtn = getRecordBtn()
    if (recordBtn && !recordBtn.disabled) {
      recordBtn.click()
    }
    await flushAsync()

    // set_hotkey_recording(true) was not called again
    const startCalls = mockedInvoke.mock.calls.filter(
      ([cmd, args]) => cmd === 'set_hotkey_recording' && (args as { recording: boolean })?.recording,
    )
    expect(startCalls).toHaveLength(1)

    // Complete restoration
    mockedInvoke.mockImplementation(defaultHandler)
    gate.resolve()
    await flushAsync()

    // Now start works
    getRecordBtn()!.click()
    await flushAsync()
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
    // the panel mounts (App.vue wiring), exactly the setup where the
    // unguarded handler used to swallow the recorded key.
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
    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) => {
      if (
        failStart &&
        cmd === 'set_hotkey_recording' &&
        (args as { recording: boolean })?.recording
      ) {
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
      expect(panel.mockedInvoke).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
      expect(panel.mockedInvoke).toHaveBeenCalledWith('reregister_hotkeys_cmd')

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
      if (cmd === 'set_hotkey_recording') return gate.promise
      return panel.defaultHandler(cmd)
    })

    panel.getRecordBtn()!.click()
    await flushAsync()

    window.dispatchEvent(new Event('blur'))
    await nextTick()

    gate.resolve()
    await flushAsync()

    expect(panel.getRecordingIndicator() ?? null).toBeNull()
    expect(panel.mockedInvoke).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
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

describe('InterceptPanel native Rust recorder (ROADMAP-151.4)', () => {
  function setupNativeRecorderMock() {
    let emitEvent: ((payload: unknown) => void) | null = null
    vi.mocked(listen).mockImplementation(async (eventName, cb) => {
      if (eventName === 'hotkey-recorder-event') {
        emitEvent = (payload) => cb({ event: eventName, id: 1, payload } as never)
      }
      return () => {}
    })
    return {
      emit(payload: unknown) {
        emitEvent?.(payload)
      },
    }
  }

  it('records NumPad key via native events without DOM fallback IPC and detects occupied keys', async () => {
    const bus = setupNativeRecorderMock()
    const { getRecordBtn, getRecordingIndicator, getNewBindingRow, getErrorMessage, mockedInvoke, defaultHandler } =
      await mountPanel()
    let nextId = 200
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'start_hotkey_recording') return { id: ++nextId, hook_available: true }
      return defaultHandler(cmd)
    })

    getRecordBtn()!.click()
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('start_hotkey_recording', {
      mode: { mode: 'intercept', allow_any_key: false },
    })
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey_recording', expect.anything())
    expect(mockedInvoke).not.toHaveBeenCalledWith('unregister_hotkeys')
    expect(getRecordingIndicator()).not.toBeNull()

    // NUMPAD1 is already bound in defaultHandler -> warns and closes recording
    bus.emit({
      kind: 'completed',
      session: 201,
      combo: {
        modifiers: { ctrl: false, alt: false, shift: false, win: false },
        key: { name: 'NUMPAD1', vk: 97, extended: false },
      },
    })
    await flushAsync()
    expect(getRecordingIndicator()).toBeNull()
    expect(getNewBindingRow()).toBeNull()
    expect(getErrorMessage()?.classList.contains('warning')).toBe(true)

    // Retry with unoccupied NUMPAD5 -> opens confirmation row
    getRecordBtn()!.click()
    await flushAsync()
    bus.emit({
      kind: 'completed',
      session: 202,
      combo: {
        modifiers: { ctrl: false, alt: false, shift: false, win: false },
        key: { name: 'NUMPAD5', vk: 101, extended: false },
      },
    })
    await flushAsync()
    expect(getNewBindingRow()?.querySelector('.key-badge')?.textContent).toBe('NUMPAD5')
  })

  it('cancels native session on Escape event, blur, panel leave, and unmount', async () => {
    const bus = setupNativeRecorderMock()
    const { getRecordBtn, getRecordingIndicator, activeRef, unmount, mockedInvoke, defaultHandler } =
      await mountPanel()
    let nextId = 300
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'start_hotkey_recording') return { id: ++nextId, hook_available: true }
      return defaultHandler(cmd)
    })

    // 1. Rust cancelled (Escape)
    getRecordBtn()!.click()
    await flushAsync()
    const esc = dispatchKeyEvent({ key: 'Escape', code: 'Escape' })
    expect(esc.defaultPrevented).toBe(true)
    bus.emit({ kind: 'cancelled', session: 301 })
    await flushAsync()
    expect(getRecordingIndicator()).toBeNull()

    // 2. Blur
    getRecordBtn()!.click()
    await flushAsync()
    window.dispatchEvent(new Event('blur'))
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('cancel_hotkey_recording', { sessionId: 302 })

    // 3. Panel leave
    getRecordBtn()!.click()
    await flushAsync()
    activeRef.value = false
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('cancel_hotkey_recording', { sessionId: 303 })

    // 4. Unmount
    activeRef.value = true
    await nextTick()
    getRecordBtn()!.click()
    await flushAsync()
    await unmount()
    expect(mockedInvoke).toHaveBeenCalledWith('cancel_hotkey_recording', { sessionId: 304 })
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

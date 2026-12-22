// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { createApp, h, nextTick, ref } from 'vue'
import HotkeysPanel from './HotkeysPanel.vue'
import { invoke } from '@tauri-apps/api/core'
import { t } from '../i18n'
import { APP_SETTINGS_KEY, type AppSettingsDto } from '../types/settings'
import { getSharedWindowHotkeyRecorder } from '../composables/useWindowHotkeyRecorder'
import {
  isMainWindowOutputControlsRecording,
  setMainWindowOutputControlsRecording,
} from '../composables/useMainWindowOutputControls'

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

function dispatchKey(
  type: 'keydown' | 'keyup',
  eventInit: {
    key: string
    code: string
    ctrlKey?: boolean
    shiftKey?: boolean
    altKey?: boolean
    metaKey?: boolean
    repeat?: boolean
  },
  target: EventTarget = document,
) {
  const event = new KeyboardEvent(type, {
    key: eventInit.key,
    code: eventInit.code,
    ctrlKey: eventInit.ctrlKey ?? false,
    shiftKey: eventInit.shiftKey ?? false,
    altKey: eventInit.altKey ?? false,
    metaKey: eventInit.metaKey ?? false,
    repeat: eventInit.repeat ?? false,
    bubbles: true,
    cancelable: true,
  })
  target.dispatchEvent(event)
  return event
}

function createInitialSettings(hotkeysOverrides?: Record<string, unknown>): AppSettingsDto {
  return {
    hotkeys: {
      main_window: { key: 'M', modifiers: ['ctrl'] },
      sound_panel: { key: 'F', modifiers: ['shift', 'ctrl'] },
      playback_control_window: { key: 'P', modifiers: ['ctrl'] },
      return_previous_window: { key: 'B', modifiers: ['ctrl'] },
      toggle_minimal_mode: { key: 'N', modifiers: ['ctrl'] },
      ocr_capture: { key: 'O', modifiers: ['ctrl'] },
      no_focus_capture: { key: 'F8', modifiers: ['ctrl', 'shift'] },
      turn_taking: { key: '', modifiers: [], enabled: false },
      turn_taking_local: { key: '', modifiers: [], enabled: false },
      editor: {
        edit_word: { key: 'E', modifiers: ['ctrl'] },
        submit_continue: { key: 'J', modifiers: ['ctrl'] },
        submit_keep_text: { key: 'K', modifiers: ['ctrl', 'shift'] },
        submit_keep_focus: { key: 'L', modifiers: ['alt'] },
        next_spelling_error: { key: 'F8', modifiers: [] },
        previous_spelling_error: { key: 'F8', modifiers: ['shift'] },
        next_tab: { key: 'Tab', modifiers: ['ctrl'] },
        previous_tab: { key: 'Tab', modifiers: ['ctrl', 'shift'] },
        cycle_route: { key: 'R', modifiers: ['ctrl'] },
        toggle_typing: { key: 'T', modifiers: ['ctrl'] },
        cycle_quick_mode: { key: 'Q', modifiers: ['ctrl'] },
        toggle_history: { key: 'H', modifiers: ['ctrl'] },
        accent_homographs: { key: 'A', modifiers: ['ctrl'] },
        approve_next_incoming: { key: 'Y', modifiers: ['ctrl'] },
        edit_next_incoming: { key: 'I', modifiers: ['ctrl'] },
        toggle_virtual_mic: { key: '', modifiers: [] },
        toggle_vban: { key: '', modifiers: [] },
      },
      ...hotkeysOverrides,
    },
  } as unknown as AppSettingsDto
}

let appInstance: ReturnType<typeof createApp> | null = null
let container: HTMLDivElement | null = null

// Backend session ids handed out by the default prepare mock; every recording
// session gets a fresh id so restore assertions can rely on a number.
let nextPrepareSessionId = 300

async function mountHotkeysPanel(options: {
  active?: boolean
  hotkeys?: Record<string, unknown>
  onReload?: () => void
  /**
   * Snapshot returned by `get_hotkey_status` (ROADMAP-154 §5). May return a
   * pending promise to hold the refresh in flight (stale-answer tests).
   */
  hotkeyStatuses?: () =>
    | Record<string, unknown>
    | undefined
    | Promise<Record<string, unknown> | undefined>
} = {}) {
  container = document.createElement('div')
  document.body.appendChild(container)

  const activeRef = ref(options.active ?? true)
  const settingsRef = ref<AppSettingsDto | null>(createInitialSettings(options.hotkeys))
  const mockedInvoke = vi.mocked(invoke)
  mockedInvoke.mockImplementation(async (cmd: string) => {
    if (cmd === 'prepare_hotkey_recording') return ++nextPrepareSessionId
    if (cmd === 'get_hotkey_status') return options.hotkeyStatuses?.()
    return undefined
  })

  appInstance = createApp({
    render() {
      return h(HotkeysPanel, { active: activeRef.value })
    },
  })

  appInstance.provide(APP_SETTINGS_KEY, {
    settings: settingsRef,
    isLoading: ref(false),
    error: ref(null),
    reload: vi.fn(async () => {
      options.onReload?.()
    }),
  })

  appInstance.mount(container)

  await flushAsync()
  mockedInvoke.mockClear()

  return {
    container,
    activeRef,
    settingsRef,
    mockedInvoke,
    getMainRecordBtn: () => container?.querySelector('.record-btn') as HTMLButtonElement | null,
    getRecordingIndicator: () => container?.querySelector('.hotkey-value.recording') as HTMLDivElement | null,
    getCancelBtn: () => container?.querySelector('.cancel-btn') as HTMLButtonElement | null,
    getErrorMessage: () => container?.querySelector('.message-box') as HTMLDivElement | null,
    getToggle: (name: string) => container?.querySelector(`input[data-hotkey="${name}"]`) as HTMLInputElement | null,
    getRow: (name: string) => container?.querySelector(`input[data-hotkey="${name}"]`)?.closest('.hotkey-row') as HTMLDivElement | null,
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
  setMainWindowOutputControlsRecording('hotkeys-panel', false)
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

describe('HotkeysPanel mounted lifecycle and recording', () => {
  it('closes the recording on a duplicate capture, shows the reason, and saves nothing', async () => {
    const { getMainRecordBtn, getRecordingIndicator, getRow, getErrorMessage, mockedInvoke } = await mountHotkeysPanel({
      hotkeys: {
        sound_panel: { key: 'F', modifiers: ['shift', 'ctrl'] },
      },
    })

    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    // Press the duplicate Ctrl+Shift+F: per §3.3 the capture closes the
    // recording, per §4 the reason shows and both bindings stay.
    dispatchKey('keydown', { key: 'F', code: 'KeyF', ctrlKey: true, shiftKey: true })
    dispatchKey('keyup', { key: 'F', code: 'KeyF', ctrlKey: true, shiftKey: true })
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    expect(getErrorMessage()?.classList.contains('warning')).toBe(true)
    // §4: the conflict names the owning action and its section.
    expect(getErrorMessage()?.textContent).toContain('already taken')
    expect(getErrorMessage()?.textContent).toContain('Sound panel')
    expect(getErrorMessage()?.textContent).toContain('Global')
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
    expect(getRow('main_window')!.querySelector('.hotkey-value')?.textContent).toContain('Ctrl+M')
    expect(getRow('sound_panel')!.querySelector('.hotkey-value')?.textContent).toContain('Shift+Ctrl+F')

    // A fresh recording accepts another shortcut.
    getMainRecordBtn()!.click()
    await flushAsync()
    dispatchKey('keydown', { key: 'G', code: 'KeyG', ctrlKey: true, shiftKey: true })
    dispatchKey('keyup', { key: 'G', code: 'KeyG' })
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'G', modifiers: ['ctrl', 'shift'], enabled: true },
    })
  })

  it('cancels recording when the panel is hidden', async () => {
    const { getMainRecordBtn, getRecordingIndicator, activeRef, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    activeRef.value = false
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: expect.any(Number) })
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())

    mockedInvoke.mockClear()
    dispatchKey('keydown', { key: 'R', code: 'KeyR', ctrlKey: true, shiftKey: true })
    dispatchKey('keyup', { key: 'R', code: 'KeyR' })
    await flushAsync()
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
  })

  it('does not start recording after leaving during prepare IPC setup', async () => {
    const { getMainRecordBtn, getRecordingIndicator, activeRef, mockedInvoke } = await mountHotkeysPanel()
    const gate = deferred<number>()
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'prepare_hotkey_recording') return gate.promise
      return undefined
    })

    getMainRecordBtn()!.click()
    await flushAsync()

    activeRef.value = false
    await nextTick()

    mockedInvoke.mockImplementation(async () => undefined)
    gate.resolve(41)
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 41 })
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
  })

  it.each([
    ['К', 'KeyR', 'R'],
    ['R', 'KeyR', 'R'],
    ['!', 'Digit1', '1'],
    ['F3', 'F3', 'F3'],
    [' ', 'Space', 'SPACE'],
    ['Enter', 'Enter', 'Enter'],
  ])('records physical %s / %s as %s', async (key, code, expected) => {
    const { getMainRecordBtn, getRecordingIndicator, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    dispatchKey('keydown', { key, code, ctrlKey: true, shiftKey: true })
    dispatchKey('keyup', { key: key.toLowerCase(), code, ctrlKey: false, shiftKey: false })
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { modifiers: ['ctrl', 'shift'], key: expected, enabled: true },
    })
  })

  it.each([
    ['Control', 'ControlLeft'],
    [';', 'Semicolon'],
  ])('ignores %s', async (key, code) => {
    const { getMainRecordBtn, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()

    dispatchKey('keydown', { key, code })
    dispatchKey('keyup', { key, code })
    await flushAsync()

    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
  })

  it('previews held modifiers and saves only when a main key fixes the combination', async () => {
    const { getMainRecordBtn, getRecordingIndicator, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()?.textContent).toContain('...')

    // Modifier presses refresh the preview and never save.
    dispatchKey('keydown', { key: 'Control', code: 'ControlLeft', ctrlKey: true })
    await flushAsync()
    expect(getRecordingIndicator()?.textContent).toContain('Ctrl+?')
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())

    // Releasing the modifier only refreshes the preview.
    dispatchKey('keyup', { key: 'Control', code: 'ControlLeft' })
    await flushAsync()
    expect(getRecordingIndicator()?.textContent).toContain('...')
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())

    // The first main-key keydown fixes the combination — no release wait.
    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    dispatchKey('keyup', { key: 'K', code: 'KeyK' })
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'K', modifiers: ['ctrl'], enabled: true },
    })
  })

  it('cancels on Escape and restores the backend session', async () => {
    const { getMainRecordBtn, getRecordingIndicator, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    dispatchKey('keydown', { key: 'Escape', code: 'Escape' })
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: expect.any(Number) })
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
  })

  it.each(['Этот хоткей уже используется', new Error('Registration failed')])(
    'shows IPC error details: %s',
    async (error) => {
      const { getMainRecordBtn, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
      getMainRecordBtn()!.click()
      await flushAsync()

      mockedInvoke.mockImplementation(async (cmd) => {
        if (cmd === 'set_hotkey') throw error
        return undefined
      })

      dispatchKey('keydown', { key: 'К', code: 'KeyR', ctrlKey: true, shiftKey: true })
      dispatchKey('keyup', { key: 'К', code: 'KeyR' })
      await flushAsync()

      const detail = typeof error === 'string' ? error : error.message
      expect(getErrorMessage()?.textContent).toContain(detail)
      // The backend session was restored before the save attempt; no legacy
      // registration cleanup commands exist anymore.
      expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: expect.any(Number) })
    },
  )

  it('reports a failed prepare and never starts capturing', async () => {
    const { getMainRecordBtn, getRecordingIndicator, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'prepare_hotkey_recording') throw new Error('no_focus_capture_active')
      return undefined
    })

    getMainRecordBtn()!.click()
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    // The coded refusal is localized: no raw code reaches the user.
    expect(getErrorMessage()?.textContent).toContain(t('hotkeys.error.no_focus_capture_active'))
    expect(getErrorMessage()?.textContent).not.toContain('no_focus_capture_active')

    // Input is never captured by a session whose readiness failed.
    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    dispatchKey('keyup', { key: 'K', code: 'KeyK' })
    await flushAsync()
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
  })

  it('unmount cleans up the session and stops in-flight recording', async () => {
    const { getMainRecordBtn, getRecordingIndicator, unmount, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    await unmount()

    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: expect.any(Number) })

    mockedInvoke.mockClear()
    dispatchKey('keydown', { key: 'R', code: 'KeyR', ctrlKey: true, shiftKey: true })
    dispatchKey('keyup', { key: 'R', code: 'KeyR' })
    await flushAsync()
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
  })
})

describe('HotkeysPanel per-hotkey enable switch', () => {
  it('separates background capture from the other global bindings', async () => {
    const { getRow } = await mountHotkeysPanel()
    const capture = getRow('no_focus_capture')!
    expect(capture.previousElementSibling).toBe(getRow('ocr_capture'))
    expect(capture.parentElement!.querySelectorAll('.hotkey-subgroup')).toHaveLength(1)
    expect(capture.classList.contains('hotkey-subgroup')).toBe(true)
  })

  it('places the turn-taking row right after background capture under one subgroup separator', async () => {
    const { getRow } = await mountHotkeysPanel()
    const capture = getRow('no_focus_capture')!
    const turnTaking = getRow('turn_taking')!
    // Порядок: сразу после фонового ввода.
    expect(turnTaking.previousElementSibling).toBe(capture)
    // Общий разделитель обеих экспериментальных команд остаётся на строке
    // фонового ввода; своя строка turn_taking его не дублирует.
    expect(capture.classList.contains('hotkey-subgroup')).toBe(true)
    expect(turnTaking.classList.contains('hotkey-subgroup')).toBe(false)
    expect(capture.parentElement!.querySelectorAll('.hotkey-subgroup')).toHaveLength(1)
    // Команда поставляется без сочетания и выключенной.
    expect(turnTaking.querySelector('.hotkey-value')?.classList.contains('disabled')).toBe(true)
  })

  it('places turn_taking_local after toggle_vban under the single main-window subgroup separator', async () => {
    const { getRow } = await mountHotkeysPanel()
    const vban = getRow('toggle_vban')!
    const turnTakingLocal = getRow('turn_taking_local')!
    const ptt = getRow('toggle_virtual_ptt')!
    // Порядок: сразу после toggle_vban, перед PTT-тогглом — две последние
    // строки группы основного окна под одной чертой.
    expect(turnTakingLocal.previousElementSibling).toBe(vban)
    expect(turnTakingLocal.nextElementSibling).toBe(ptt)
    // Единственный разделитель подгруппы остаётся на строке turn_taking_local.
    expect(turnTakingLocal.classList.contains('hotkey-subgroup')).toBe(true)
    expect(vban.classList.contains('hotkey-subgroup')).toBe(false)
    expect(ptt.classList.contains('hotkey-subgroup')).toBe(false)
    expect(turnTakingLocal.parentElement!.querySelectorAll('.hotkey-subgroup')).toHaveLength(1)
  })

  it('renders one accessible toggle per hotkey row', async () => {
    const { container } = await mountHotkeysPanel()
    const toggles = container.querySelectorAll('.toggle-switch input')

    expect(toggles).toHaveLength(27)
    expect(container.querySelectorAll('input[data-hotkey="no_focus_capture"]')).toHaveLength(1)
    expect(container.querySelectorAll('input[data-hotkey="turn_taking"]')).toHaveLength(1)
    expect(container.querySelectorAll('input[data-hotkey="turn_taking_local"]')).toHaveLength(1)
    expect(container.querySelectorAll('input[data-hotkey="toggle_virtual_ptt"]')).toHaveLength(1)
    for (const toggle of Array.from(toggles)) {
      expect(toggle.getAttribute('aria-label')).toBeTruthy()
    }
    expect((toggles[0] as HTMLInputElement).getAttribute('data-hotkey')).toBe('main_window')
  })

  it('dims a disabled binding, keeps recording available and disables only reset', async () => {
    const { getRow, getToggle } = await mountHotkeysPanel({
      hotkeys: {
        main_window: { key: 'M', modifiers: ['ctrl'], enabled: false },
      },
    })

    const toggle = getToggle('main_window')!
    const row = getRow('main_window')!
    expect(toggle.checked).toBe(false)
    expect(row.querySelector('.hotkey-value')?.classList.contains('disabled')).toBe(true)
    // ROADMAP-154 §5: recording into a switched-off binding stays possible
    // and saves the captured combination without enabling it.
    expect((row.querySelector('.record-btn') as HTMLButtonElement).disabled).toBe(false)
    expect((row.querySelector('.reset-btn') as HTMLButtonElement).disabled).toBe(true)
    // The simplified row renders no status text for the switched-off state:
    // the switch itself carries it.
    expect(row.querySelector('.hotkey-status')).toBeNull()
  })

  it('persists a global toggle without changing the combination', async () => {
    const { getToggle, mockedInvoke } = await mountHotkeysPanel()
    const toggle = getToggle('sound_panel')!

    toggle.checked = false
    toggle.dispatchEvent(new Event('change'))
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey_binding_enabled', {
      name: 'sound_panel',
      enabled: false,
    })
  })

  it('persists an editor toggle through the editor command', async () => {
    const { getToggle, mockedInvoke } = await mountHotkeysPanel()
    const toggle = getToggle('edit_word')!

    toggle.checked = false
    toggle.dispatchEvent(new Event('change'))
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('set_editor_hotkey_enabled', {
      actionId: 'edit_word',
      enabled: false,
    })
  })

  it('labels the default-off editor actions with action verbs and contextual hints', async () => {
    const { getRow } = await mountHotkeysPanel()
    const rows = [
      ['cycle_route', 'Cycle the send route', 'Everywhere → No Twitch'],
      ['toggle_typing', 'Toggle typing status sharing', 'WebView, VTube Studio and VRChat'],
      ['cycle_quick_mode', 'Cycle quick editor mode', 'the window hides after sending'],
    ] as const

    for (const [name, label, hintFragment] of rows) {
      const row = getRow(name)!
      expect(row.querySelector('.hotkey-label')?.textContent).toContain(label)

      const hint = row.querySelector('.hotkey-hint') as HTMLElement | null
      expect(hint?.classList.contains('ui-hint')).toBe(true)
      expect(hint?.textContent).toContain(hintFragment)
      expect(row.querySelector(`input[data-hotkey="${name}"]`)?.getAttribute('aria-describedby'))
        .toBe(`hotkey-hint-${name}`)
    }
  })

  it('renders backend default-off editor actions as switched off with actions disabled', async () => {
    const { getToggle, getRow, settingsRef } = await mountHotkeysPanel()
    const editor = (settingsRef.value as AppSettingsDto).hotkeys!.editor
    const defaultOff = ['cycle_route', 'toggle_typing', 'cycle_quick_mode'] as const

    for (const name of defaultOff) {
      editor[name] = { ...editor[name], enabled: false }
    }
    await flushAsync()

    for (const name of defaultOff) {
      expect(getToggle(name)!.checked).toBe(false)
      const row = getRow(name)!
      expect(row.querySelector('.hotkey-value')?.classList.contains('disabled')).toBe(true)
      expect((row.querySelector('.record-btn') as HTMLButtonElement).disabled).toBe(false)
      expect((row.querySelector('.reset-btn') as HTMLButtonElement).disabled).toBe(true)
    }
  })

  it('persists enabling a default-off editor action without changing its combination', async () => {
    const { getToggle, settingsRef, mockedInvoke } = await mountHotkeysPanel()
    const editor = (settingsRef.value as AppSettingsDto).hotkeys!.editor
    editor.cycle_route = { ...editor.cycle_route, enabled: false }
    await flushAsync()

    const toggle = getToggle('cycle_route')!
    expect(toggle.checked).toBe(false)

    toggle.checked = true
    toggle.dispatchEvent(new Event('change'))
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('set_editor_hotkey_enabled', {
      actionId: 'cycle_route',
      enabled: true,
    })
  })

  it('shows a warning when disabling ocr_capture while OCR is enabled', async () => {
    const { getToggle, getErrorMessage, settingsRef } = await mountHotkeysPanel()
    settingsRef.value = {
      ...(settingsRef.value as AppSettingsDto),
      ocr: { enabled: true, model_id: null, capture_target: { type: 'all' } },
    } as AppSettingsDto
    await flushAsync()

    const toggle = getToggle('ocr_capture')!
    toggle.checked = false
    toggle.dispatchEvent(new Event('change'))
    await flushAsync()

    const message = getErrorMessage()
    expect(message?.classList.contains('warning')).toBe(true)
    expect(message?.classList.contains('ui-notice--warning')).toBe(true)
    // Only the shortcut is released: the notice must not claim that OCR itself
    // became unavailable.
    expect(message?.textContent).toContain(
      t('hotkeys.ocr_capture_disabled', { name: t('hotkeys.name.ocr_capture') }),
    )
    expect(message?.textContent).not.toContain(t('ocr.failure.runtime_unavailable'))
  })

  it('reverts the switch and shows the conflict when the backend rejects enabling', async () => {
    const { getToggle, getErrorMessage, mockedInvoke } = await mountHotkeysPanel({
      hotkeys: {
        main_window: { key: 'M', modifiers: ['ctrl'], enabled: false },
      },
    })
    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'set_hotkey_binding_enabled') {
        throw new Error('Этот хоткей уже используется для главного окна')
      }
      return undefined
    })

    const toggle = getToggle('main_window')!
    toggle.checked = true
    toggle.dispatchEvent(new Event('change'))
    await flushAsync()

    expect(toggle.checked).toBe(false)
    expect(getErrorMessage()?.classList.contains('error')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain('Этот хоткей уже используется')
  })

  it('does not treat a disabled hotkey as occupied while recording', async () => {
    const { getMainRecordBtn, getRecordingIndicator, mockedInvoke } = await mountHotkeysPanel({
      hotkeys: {
        sound_panel: { key: 'G', modifiers: ['ctrl', 'shift'], enabled: false },
      },
    })

    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    dispatchKey('keydown', { key: 'G', code: 'KeyG', ctrlKey: true, shiftKey: true })
    dispatchKey('keyup', { key: 'G', code: 'KeyG' })
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'G', modifiers: ['ctrl', 'shift'], enabled: true },
    })
  })
})

describe('HotkeysPanel NumPad capture and save-in-flight', () => {
  it('records a bare NumPad digit with an empty modifier list', async () => {
    const { getMainRecordBtn, getRecordingIndicator, getRow, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    // The first main-key keydown fixes the combination (§3.3) — no release
    // wait; after the settled save the row shows the captured value.
    dispatchKey('keydown', { key: '7', code: 'Numpad7' })
    dispatchKey('keyup', { key: '7', code: 'Numpad7' })
    await flushAsync()

    const row = getRow('main_window')!
    expect(row.querySelector('.hotkey-value.recording')).toBeNull()
    expect(row.querySelector('.hotkey-value')?.textContent).toContain('Num 7')
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'NUMPAD7', modifiers: [], enabled: true },
    })
  })

  it('keeps a captured NumPad binding visible while the save is in flight and swaps it in on success', async () => {
    const gate = deferred<{ key: string; modifiers: string[] } | undefined>()
    let savedHotkey: { key: string; modifiers: string[] } | null = null
    let applySaved: (() => void) | null = null
    const { getMainRecordBtn, getRecordingIndicator, getRow, getToggle, settingsRef, mockedInvoke } = await mountHotkeysPanel({
      onReload: () => applySaved?.(),
    })
    applySaved = () => {
      if (!savedHotkey) return
      settingsRef.value = {
        ...(settingsRef.value as AppSettingsDto),
        hotkeys: {
          ...(settingsRef.value as AppSettingsDto).hotkeys,
          main_window: savedHotkey,
        },
      } as AppSettingsDto
    }

    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    mockedInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === 'set_hotkey') {
        savedHotkey = (args as { hotkey: { key: string; modifiers: string[] } }).hotkey
        return gate.promise
      }
      return undefined
    })

    // Capture NumPad 5 with Ctrl: physical code decides, modifier is real.
    dispatchKey('keydown', { key: '5', code: 'Numpad5', ctrlKey: true })
    await nextTick()

    // Between capture and the settled save the row shows the captured value;
    // before the fix this window rendered neither the old nor the new value.
    const row = getRow('main_window')!
    const pending = row.querySelector('.hotkey-value.saving') as HTMLElement | null
    expect(pending).not.toBeNull()
    expect(pending?.textContent).toContain('Ctrl+Num 5')
    expect(row.querySelector('.hotkey-value.recording')).toBeNull()

    // The panel stays locked while the save is in flight.
    expect((getRow('sound_panel')!.querySelector('.record-btn') as HTMLButtonElement).disabled).toBe(true)
    expect(getToggle('sound_panel')!.disabled).toBe(true)

    gate.resolve(undefined)
    await flushAsync()

    // Settled: the confirmed value replaces the pending chip without a blank frame.
    expect(row.querySelector('.hotkey-value.saving')).toBeNull()
    expect(row.querySelector('.hotkey-value')?.textContent).toContain('Ctrl+Num 5')
    expect((getRow('sound_panel')!.querySelector('.record-btn') as HTMLButtonElement).disabled).toBe(false)
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'NUMPAD5', modifiers: ['ctrl'], enabled: true },
    })
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: expect.any(Number) })
  })

  it('restores the confirmed value and shows the conflict when an in-flight save fails', async () => {
    const gate = deferred<void>()
    const { getMainRecordBtn, getRow, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()

    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'set_hotkey') return gate.promise
      return undefined
    })

    // Ctrl+K is free in the default settings (Ctrl+R is taken by cycle_route).
    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    await nextTick()

    const row = getRow('main_window')!
    expect((row.querySelector('.hotkey-value.saving') as HTMLElement | null)?.textContent).toContain('Ctrl+K')

    gate.reject(new Error('Этот хоткей уже используется для «Перехвата»'))
    await flushAsync()

    // The pending chip is gone, the last confirmed binding is back and the
    // backend conflict stays visible — no false success.
    expect(row.querySelector('.hotkey-value.saving')).toBeNull()
    expect(row.querySelector('.hotkey-value')?.textContent).toContain('Ctrl+M')
    expect(getErrorMessage()?.classList.contains('error')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain('Этот хоткей уже используется')
  })

  it('records NumPad on main-window-local and editor rows, ignores NumpadEnter everywhere', async () => {
    const { getRow, getRecordingIndicator, mockedInvoke } = await mountHotkeysPanel()
    const recordInRow = (name: string) => getRow(name)!.querySelector('.record-btn') as HTMLButtonElement

    // Editor rows record NumPad through the editor command.
    recordInRow('edit_word').click()
    await flushAsync()
    dispatchKey('keydown', { key: '5', code: 'Numpad5' })
    dispatchKey('keyup', { key: '5', code: 'Numpad5' })
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('set_editor_hotkey', {
      actionId: 'edit_word',
      hotkey: { key: 'NUMPAD5', modifiers: [], enabled: true },
    })

    // Main-window-local rows record NumPad through the global command.
    recordInRow('toggle_minimal_mode').click()
    await flushAsync()
    // Ctrl+NumPad5: physical code decides, the modifier is real.
    dispatchKey('keydown', { key: '5', code: 'Numpad5', ctrlKey: true })
    dispatchKey('keyup', { key: '5', code: 'Numpad5', ctrlKey: true })
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'toggle_minimal_mode',
      hotkey: { key: 'NUMPAD5', modifiers: ['ctrl'], enabled: true },
    })

    // NumpadEnter is excluded from every scope: recording keeps waiting.
    mockedInvoke.mockClear()
    recordInRow('return_previous_window').click()
    await flushAsync()
    dispatchKey('keydown', { key: 'Enter', code: 'NumpadEnter' })
    dispatchKey('keyup', { key: 'Enter', code: 'NumpadEnter' })
    await flushAsync()
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
    dispatchKey('keydown', { key: 'Escape', code: 'Escape' })
    dispatchKey('keyup', { key: 'Escape', code: 'Escape' })
    await flushAsync()

    recordInRow('edit_word').click()
    await flushAsync()
    dispatchKey('keydown', { key: 'Enter', code: 'NumpadEnter' })
    dispatchKey('keyup', { key: 'Enter', code: 'NumpadEnter' })
    await flushAsync()
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_editor_hotkey', expect.anything())
    expect(getRecordingIndicator()).not.toBeNull()
  })

  it('shows the captured NumPad label while saving an editor row', async () => {
    const { getRow, getRecordingIndicator, mockedInvoke } = await mountHotkeysPanel()
    const recordInRow = (name: string) => getRow(name)!.querySelector('.record-btn') as HTMLButtonElement

    recordInRow('cycle_route').click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    dispatchKey('keydown', { key: '-', code: 'NumpadSubtract' })
    dispatchKey('keyup', { key: '-', code: 'NumpadSubtract' })
    await flushAsync()
    const row = getRow('cycle_route')!
    expect(row.querySelector('.hotkey-value.recording')).toBeNull()
    expect(row.querySelector('.hotkey-value')?.textContent).toContain('Num -')
    expect(mockedInvoke).toHaveBeenCalledWith('set_editor_hotkey', {
      actionId: 'cycle_route',
      hotkey: { key: 'NUMPAD_SUBTRACT', modifiers: [], enabled: true },
    })
  })

  it('blocks a NumPad capture occupied by an enabled local binding and allows a different modifier set', async () => {
    const { getMainRecordBtn, getRecordingIndicator, getErrorMessage, mockedInvoke } = await mountHotkeysPanel({
      hotkeys: {
        toggle_minimal_mode: { key: 'NUMPAD5', modifiers: [] },
      },
    })

    // Bare NumPad5 is taken by toggle_minimal_mode: the capture is rejected
    // before any save, the reason shows and the session is over.
    getMainRecordBtn()!.click()
    await flushAsync()
    dispatchKey('keydown', { key: '5', code: 'Numpad5' })
    dispatchKey('keyup', { key: '5', code: 'Numpad5' })
    await flushAsync()
    expect(getRecordingIndicator()).toBeNull()
    // The reason names the owning main-window-local action and its section.
    expect(getErrorMessage()?.textContent).toContain('Compact mode')
    expect(getErrorMessage()?.textContent).toContain('Main window')
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())

    // A different modifier set does not shadow the bare local binding.
    getMainRecordBtn()!.click()
    await flushAsync()
    dispatchKey('keydown', { key: '5', code: 'Numpad5', ctrlKey: true })
    dispatchKey('keyup', { key: '5', code: 'Numpad5', ctrlKey: true })
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'NUMPAD5', modifiers: ['ctrl'], enabled: true },
    })
  })

  it('keeps the top digit row separate when a NumPad binding is taken', async () => {
    const { getMainRecordBtn, mockedInvoke } = await mountHotkeysPanel({
      hotkeys: {
        sound_panel: { key: 'NUMPAD5', modifiers: [] },
      },
    })

    getMainRecordBtn()!.click()
    await flushAsync()
    // Digit5 on the top row is a different physical key: recorded, not blocked
    // (the capture finishes into a save, so no occupied notice ever shows).
    dispatchKey('keydown', { key: '5', code: 'Digit5' })
    dispatchKey('keyup', { key: '5', code: 'Digit5' })
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: '5', modifiers: [], enabled: true },
    })
  })
})

describe('HotkeysPanel review: save and refresh separation', () => {
  it('keeps the saved binding when the settings refresh after a successful save fails', async () => {
    let failRefresh = false
    const { getMainRecordBtn, getRow, getErrorMessage, mockedInvoke } = await mountHotkeysPanel({
      onReload: () => {
        if (failRefresh) throw new Error('refresh failed')
      },
    })
    getMainRecordBtn()!.click()
    await flushAsync()

    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'set_hotkey') return undefined
      return undefined
    })
    failRefresh = true

    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    dispatchKey('keyup', { key: 'K', code: 'KeyK' })
    await flushAsync()

    const row = getRow('main_window')!
    expect(row.querySelector('.hotkey-value.saving')).toBeNull()
    expect(row.querySelector('.hotkey-value')?.textContent).toContain('Ctrl+K')
    expect(getErrorMessage()).toBeNull()
  })

  it('records the decimal key and an operator with their NumPad labels', async () => {
    const { getMainRecordBtn, getRow, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()

    // The decimal key is captured like the digits: physical code decides.
    dispatchKey('keydown', { key: '.', code: 'NumpadDecimal' })
    dispatchKey('keyup', { key: '.', code: 'NumpadDecimal' })
    await flushAsync()
    let row = getRow('main_window')!
    expect(row.querySelector('.hotkey-value')?.textContent).toContain('Num .')
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'NUMPAD_DECIMAL', modifiers: [], enabled: true },
    })

    // A new recording captures the operator the same way.
    getMainRecordBtn()!.click()
    await flushAsync()
    dispatchKey('keydown', { key: '+', code: 'NumpadAdd' })
    dispatchKey('keyup', { key: '+', code: 'NumpadAdd' })
    await flushAsync()
    row = getRow('main_window')!
    expect(row.querySelector('.hotkey-value')?.textContent).toContain('Num +')
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'NUMPAD_ADD', modifiers: [], enabled: true },
    })
  })
})


describe('main output recording guard lifecycle (ROADMAP-142 move)', () => {
  function micHotkeyOverride(): Record<string, unknown> {
    const base = {
      edit_word: { key: '', modifiers: [] },
      submit_continue: { key: '', modifiers: [] },
      submit_keep_text: { key: '', modifiers: [] },
      submit_keep_focus: { key: '', modifiers: [] },
      next_spelling_error: { key: '', modifiers: [] },
      previous_spelling_error: { key: '', modifiers: [] },
      next_tab: { key: '', modifiers: [] },
      previous_tab: { key: '', modifiers: [] },
      cycle_route: { key: '', modifiers: [] },
      toggle_typing: { key: '', modifiers: [] },
      cycle_quick_mode: { key: '', modifiers: [] },
      toggle_history: { key: '', modifiers: [] },
      accent_homographs: { key: '', modifiers: [] },
      approve_next_incoming: { key: '', modifiers: [] },
      edit_next_incoming: { key: '', modifiers: [] },
      toggle_virtual_mic: { key: 'M', modifiers: ['ctrl'] },
      toggle_vban: { key: '', modifiers: [] },
    }
    return { editor: base }
  }

  async function clickMicRecordButton() {
    const checkbox = document.querySelector<HTMLInputElement>(
      'input[data-hotkey="toggle_virtual_mic"]',
    )!
    const row = checkbox.closest('.hotkey-row')!
    ;(row.querySelector<HTMLButtonElement>('.record-btn')!).click()
    await flushAsync()
  }

  it('blocks the output action window during a deferred recording start', async () => {
    // The backend start never resolves at first: the frontend guard must
    // already be up while the prepare IPC is pending.
    const panel = await mountHotkeysPanel({ hotkeys: micHotkeyOverride() })
    const gate = deferred<number>()
    panel.mockedInvoke.mockImplementation((cmd: string) =>
      cmd === 'prepare_hotkey_recording' ? gate.promise : Promise.resolve(undefined))
    expect(isMainWindowOutputControlsRecording()).toBe(false)

    await clickMicRecordButton()
    expect(isMainWindowOutputControlsRecording()).toBe(true)

    // Unblock the shared recorder's start chain so later tests stay clean.
    gate.resolve(91)
    await flushAsync()
    expect(isMainWindowOutputControlsRecording()).toBe(true)

    await panel.unmount()
    expect(isMainWindowOutputControlsRecording()).toBe(false)
  })

  it('releases the guard when a failed backend cleanup cancels recording', async () => {
    let failRestore = false
    const panel = await mountHotkeysPanel({ hotkeys: micHotkeyOverride() })
    panel.mockedInvoke.mockImplementation((cmd: string) => {
      if (cmd === 'prepare_hotkey_recording') return Promise.resolve(77)
      if (cmd === 'restore_hotkey_recording') {
        return failRestore ? Promise.reject(new Error('cleanup IPC failed')) : Promise.resolve(undefined)
      }
      return Promise.resolve(undefined)
    })

    await clickMicRecordButton()
    expect(isMainWindowOutputControlsRecording()).toBe(true)

    // Cancel (Escape) while the backend restore IPC fails: the frontend
    // guard is released regardless, so the output action stays usable.
    failRestore = true
    ;(document.querySelector<HTMLButtonElement>('.cancel-btn')!).click()
    await flushAsync()
    expect(isMainWindowOutputControlsRecording()).toBe(false)
  })

  it('places turn_taking_local in the Main Window group with toggle, record, and reset', async () => {
    mountHotkeysPanel()
    const row = document.querySelector<HTMLInputElement>('input[data-hotkey="turn_taking_local"]')
    expect(row).toBeTruthy()
    expect(row!.checked).toBe(false)
  })
})

describe('HotkeysPanel recording input isolation', () => {
  // Window-level consumers registered AFTER the session listeners — the same
  // order the real app has for any Escape consumer (modals open later, local
  // command handlers live in the bubble leg behind the capture swallow).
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

  it('swallows every key while recording; the first Escape cancels only the recording', async () => {
    const { getMainRecordBtn, getRecordingIndicator, getRow, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()
    const consumers = addWindowConsumers()
    try {
      // Shift+Escape: the recording cancels, the events reach neither the
      // window consumers nor the default actions (auto-repeat included).
      const downShift = dispatchKey('keydown', { key: 'Shift', code: 'ShiftLeft' })
      const downEscape = dispatchKey('keydown', { key: 'Escape', code: 'Escape', shiftKey: true })
      const repeatEscape = dispatchKey('keydown', { key: 'Escape', code: 'Escape', shiftKey: true, repeat: true })
      await flushAsync()

      expect(getRecordingIndicator()).toBeNull()
      expect(downShift.defaultPrevented).toBe(true)
      expect(downEscape.defaultPrevented).toBe(true)
      expect(repeatEscape.defaultPrevented).toBe(true)
      expect(consumers.keydown).not.toHaveBeenCalled()
      expect(consumers.keyup).not.toHaveBeenCalled()
      expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: expect.any(Number) })
      // Отмена сохранила прежнюю привязку.
      expect(getRow('main_window')!.querySelector('.hotkey-value')?.textContent).toContain('Ctrl+M')

      // Held Escape: the release in this order is drained too.
      const upEscape = dispatchKey('keyup', { key: 'Escape', code: 'Escape' })
      const upShift = dispatchKey('keyup', { key: 'Shift', code: 'ShiftLeft' })
      expect(upEscape.defaultPrevented).toBe(true)
      expect(upShift.defaultPrevented).toBe(true)
      expect(consumers.keyup).not.toHaveBeenCalled()

      // The drain ended: the next separate Escape reaches the window again.
      const nextEscape = dispatchKey('keydown', { key: 'Escape', code: 'Escape' })
      expect(consumers.keydown).toHaveBeenCalledTimes(1)
      expect(nextEscape.defaultPrevented).toBe(false)
    } finally {
      consumers.release()
    }
  })

  it('drains Shift+Escape when Shift is released before Escape', async () => {
    const { getMainRecordBtn, getRecordingIndicator } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    const consumers = addWindowConsumers()
    try {
      dispatchKey('keydown', { key: 'Shift', code: 'ShiftLeft' })
      dispatchKey('keydown', { key: 'Escape', code: 'Escape', shiftKey: true })
      await flushAsync()
      expect(getRecordingIndicator()).toBeNull()

      // Release order Shift-then-Escape: both releases stay swallowed and the
      // session isolation ends only after the last one.
      dispatchKey('keyup', { key: 'Shift', code: 'ShiftLeft' })
      const upEscape = dispatchKey('keyup', { key: 'Escape', code: 'Escape' })
      expect(upEscape.defaultPrevented).toBe(true)
      expect(consumers.keyup).not.toHaveBeenCalled()

      const nextKeydown = dispatchKey('keydown', { key: 'R', code: 'KeyR', ctrlKey: true, shiftKey: true })
      expect(consumers.keydown).toHaveBeenCalledTimes(1)
      expect(nextKeydown.defaultPrevented).toBe(false)
    } finally {
      consumers.release()
    }
  })

  it('keeps a form element isolated: no typing, no submit, no propagation to window handlers', async () => {
    const { container, getMainRecordBtn, getRecordingIndicator, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    const consumers = addWindowConsumers()
    try {
      const input = document.createElement('input')
      container.appendChild(input)
      input.focus()

      // While the recording waits for a main key, nothing reaches the form
      // element or the window consumers.
      const ctrl = dispatchKey('keydown', { key: 'Control', code: 'ControlLeft' }, input)
      expect(ctrl.defaultPrevented).toBe(true)
      expect(getRecordingIndicator()).not.toBeNull()
      expect(input.value).toBe('')

      // Enter is captured on the way down — through the recorder's own save
      // path, never as a form submit or a button activation, and the window
      // handlers saw none of it.
      const enter = dispatchKey('keydown', { key: 'Enter', code: 'Enter' }, input)
      const enterUp = dispatchKey('keyup', { key: 'Enter', code: 'Enter' }, input)
      expect(enter.defaultPrevented).toBe(true)
      expect(enterUp.defaultPrevented).toBe(true)
      await flushAsync()
      expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
        name: 'main_window',
        hotkey: { key: 'Enter', modifiers: [], enabled: true },
      })
      expect(consumers.keydown).not.toHaveBeenCalled()
      expect(consumers.keyup).not.toHaveBeenCalled()
      expect(input.value).toBe('')

      // The still-held modifier drains its release before the swallow ends.
      const upCtrl = dispatchKey('keyup', { key: 'Control', code: 'ControlLeft' }, input)
      expect(upCtrl.defaultPrevented).toBe(true)
      expect(consumers.keyup).not.toHaveBeenCalled()

      input.remove()
      // The capture completed: the window consumers see keys normally again.
      const afterLetter = dispatchKey('keydown', { key: 'x', code: 'KeyX' })
      expect(afterLetter.defaultPrevented).toBe(false)
      expect(consumers.keydown).toHaveBeenCalledTimes(1)
    } finally {
      consumers.release()
    }
  })

  it('swallows the modifier releases that follow a finished capture', async () => {
    const { getMainRecordBtn, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    const consumers = addWindowConsumers()
    try {
      // Physical order: Ctrl goes down before the main key.
      dispatchKey('keydown', { key: 'Control', code: 'ControlLeft' })
      dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
      dispatchKey('keyup', { key: 'K', code: 'KeyK' })
      await flushAsync()
      expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', expect.anything())

      // Ctrl is still physically held: its release stays swallowed and the
      // window consumers see nothing.
      const upCtrl = dispatchKey('keyup', { key: 'Control', code: 'ControlLeft' })
      expect(upCtrl.defaultPrevented).toBe(true)
      expect(consumers.keyup).not.toHaveBeenCalled()

      // The drain ended with the release: normal key handling is back.
      const nextUp = dispatchKey('keyup', { key: 'Shift', code: 'ShiftLeft' })
      expect(nextUp.defaultPrevented).toBe(false)
      expect(consumers.keyup).toHaveBeenCalledTimes(1)
    } finally {
      consumers.release()
    }
  })

  it('cancels the session and restores the backend session when the window loses focus', async () => {
    const { getMainRecordBtn, getRecordingIndicator, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    const consumers = addWindowConsumers()
    try {
      // Mid-recording state with a captured candidate.
      dispatchKey('keydown', { key: 'R', code: 'KeyR', ctrlKey: true })

      window.dispatchEvent(new Event('blur'))
      await flushAsync()

      expect(getRecordingIndicator()).toBeNull()
      expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: expect.any(Number) })
      expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())

      // No stuck listeners: a later key reaches the window consumers unsaved.
      const after = dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
      expect(after.defaultPrevented).toBe(false)
      expect(consumers.keydown).toHaveBeenCalledTimes(1)
      expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
    } finally {
      consumers.release()
    }
  })

  it('rolls a deferred start back when the window loses focus before the prepare IPC answers', async () => {
    const { getMainRecordBtn, getRecordingIndicator, mockedInvoke } = await mountHotkeysPanel()
    const gate = deferred<number>()
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'prepare_hotkey_recording') return gate.promise
      return undefined
    })

    getMainRecordBtn()!.click()
    await flushAsync()

    window.dispatchEvent(new Event('blur'))
    await nextTick()

    mockedInvoke.mockImplementation(async () => undefined)
    gate.resolve(87)
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 87 })
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
  })

  it('a foreign surface starting through the shared recorder supersedes this panel without saving', async () => {
    const { getMainRecordBtn, getRecordingIndicator, getRow, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    // Another recording surface (the intercept panel) starts through the same
    // shared recorder: this panel's session is superseded — its backend
    // session is restored, nothing is saved, the row keeps its binding.
    const sharedRecorder = getSharedWindowHotkeyRecorder()
    const outcome = await sharedRecorder.start({
      owner: { surface: 'intercept-panel' },
      prepare: async () => {},
      restore: async () => {},
      toCandidate: () => null,
      save: async () => {},
    })
    expect(outcome).toBe('recording')
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: expect.any(Number) })
    expect(getRow('main_window')!.querySelector('.hotkey-value')?.textContent).toContain('Ctrl+M')

    // The foreign recording is live; this test cancels it so the shared
    // recorder stays clean for the next tests.
    expect(sharedRecorder.isActive()).toBe(true)
    sharedRecorder.cancel()
    await flushAsync()
    expect(sharedRecorder.isActive()).toBe(false)
  })

  it('reports a failed backend restore instead of reporting a clean cancel', async () => {
    const { getMainRecordBtn, getRecordingIndicator, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()

    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'restore_hotkey_recording') throw new Error('restore failed')
      return undefined
    })

    dispatchKey('keydown', { key: 'Escape', code: 'Escape' })
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: expect.any(Number) })
    expect(getErrorMessage()?.classList.contains('error')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain('restore failed')
  })

  it('editor recording uses the same prepare/restore bracket and never global registration commands', async () => {
    const { getRow, mockedInvoke } = await mountHotkeysPanel()
    const recordInRow = (name: string) => getRow(name)!.querySelector('.record-btn') as HTMLButtonElement

    recordInRow('edit_word').click()
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('prepare_hotkey_recording')
    expect(mockedInvoke).not.toHaveBeenCalledWith('unregister_hotkeys')
    expect(getRow('edit_word')!.querySelector('.hotkey-value.recording')).not.toBeNull()

    dispatchKey('keydown', { key: 'Escape', code: 'Escape' })
    dispatchKey('keyup', { key: 'Escape', code: 'Escape' })
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: expect.any(Number) })
    expect(mockedInvoke).not.toHaveBeenCalledWith('reregister_hotkeys_cmd')
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
    expect(getRow('edit_word')!.querySelector('.hotkey-value.recording')).toBeNull()
  })
})

describe('HotkeysPanel ROADMAP-152 rules and legacy unknown keys', () => {
  it('marks legacy unknown key names as inactive without dropping them', async () => {
    const { getRow } = await mountHotkeysPanel({
      hotkeys: {
        main_window: { modifiers: ['ctrl'], key: 'F15', enabled: true },
      },
    })
    const valueEl = getRow('main_window')!.querySelector('.hotkey-value')
    expect(valueEl?.classList.contains('unknown-key')).toBe(true)
    expect(valueEl?.textContent).toContain('Ctrl+F15')
    expect(valueEl?.querySelector('.hotkey-unknown-badge')).not.toBeNull()
  })

  it('rejects a bare printable key for a main-window-local action and saves a modified one', async () => {
    const { getRow, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    const getRecordBtn = () => getRow('toggle_minimal_mode')!.querySelector('.record-btn') as HTMLButtonElement

    getRecordBtn().click()
    await flushAsync()

    // Shift alone is not enough for a printable main-window-local key: the
    // capture is rejected with the warning and nothing is saved.
    dispatchKey('keydown', { key: 'A', code: 'KeyA', shiftKey: true })
    dispatchKey('keyup', { key: 'A', code: 'KeyA' })
    await flushAsync()

    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
    expect(getErrorMessage()?.classList.contains('warning')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain(t('hotkeys.local_modifier_required'))

    getRecordBtn().click()
    await flushAsync()
    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    dispatchKey('keyup', { key: 'K', code: 'KeyK' })
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'toggle_minimal_mode',
      hotkey: { modifiers: ['ctrl'], key: 'K', enabled: true },
    })
  })

  /// ROADMAP-153: строка тоггла PTT живёт в группе «Основного окна», но
  /// сохраняется по editor-пути; правило печатных клавиш локальных действий
  /// действует и для неё.
  it('renders the virtual PTT row as a main-window-local action saved through the editor command', async () => {
    const { getRow, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    const row = getRow('toggle_virtual_ptt')
    expect(row).not.toBeNull()
    expect(row!.textContent).toContain('Toggle the virtual Push-to-Talk')
    const getRecordBtn = () => row!.querySelector('.record-btn') as HTMLButtonElement

    // Bare printable key: rejected by the main-window-local rule before any save.
    getRecordBtn().click()
    await flushAsync()
    dispatchKey('keydown', { key: 'P', code: 'KeyP', shiftKey: true })
    dispatchKey('keyup', { key: 'P', code: 'KeyP' })
    await flushAsync()
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_editor_hotkey', expect.anything())
    expect(getErrorMessage()?.classList.contains('warning')).toBe(true)

    // Alt+P is free of stored bindings and accepted through the editor path.
    getRecordBtn().click()
    await flushAsync()
    dispatchKey('keydown', { key: 'P', code: 'KeyP', altKey: true })
    dispatchKey('keyup', { key: 'P', code: 'KeyP' })
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('set_editor_hotkey', {
      actionId: 'toggle_virtual_ptt',
      hotkey: { modifiers: ['alt'], key: 'P', enabled: true },
    })
  })
})

describe('HotkeysPanel ROADMAP-154: statuses, retry and clearing', () => {
  it('renders «Не назначено» in the value field and keeps status text for unavailable rows only', async () => {
    const { getRow } = await mountHotkeysPanel()
    // No backend snapshot yet: the panel derives every verdict from the
    // stored binding alone, and only «Недоступно» renders as a status text.
    // turn_taking ships without a combination: the value field itself reads
    // «Не назначено», no separate status repeats it.
    const turnTakingValue = getRow('turn_taking')!.querySelector('.hotkey-value')
    expect(turnTakingValue?.textContent).toContain('Not assigned')
    expect(turnTakingValue?.classList.contains('placeholder')).toBe(true)
    expect(getRow('turn_taking')!.querySelector('.hotkey-status')).toBeNull()
    // A default-off main-window-local row (turn_taking_local) stays honest in
    // its value field.
    expect(getRow('turn_taking_local')!.querySelector('.hotkey-value')?.textContent).toContain('Not assigned')
    expect(getRow('turn_taking_local')!.querySelector('.hotkey-status')).toBeNull()
    // Rows with stored combinations render no status text at all.
    expect(getRow('main_window')!.querySelector('.hotkey-status')).toBeNull()
    expect(getRow('edit_word')!.querySelector('.hotkey-status')).toBeNull()
  })

  it('follows the backend verdict: only «Недоступно» gets a status text and a retry', async () => {
    const statusMap: Record<string, unknown> = {
      main_window: 'unavailable',
      toggle_minimal_mode: 'disabled',
    }
    const { getRow } = await mountHotkeysPanel({ hotkeyStatuses: () => statusMap })
    // Covered rows trust the live-backend verdict over the derived one;
    // «Недоступно» keeps its status text and its retry button.
    expect(getRow('main_window')!.querySelector('.hotkey-status')?.textContent).toContain('Unavailable')
    expect(getRow('main_window')!.querySelector('.retry-btn')).not.toBeNull()
    // Other verdicts render no status text.
    expect(getRow('toggle_minimal_mode')!.querySelector('.hotkey-status')).toBeNull()
    // Rows outside the snapshot keep the client-side derivation.
    expect(getRow('edit_word')!.querySelector('.hotkey-status')).toBeNull()
    // An unassigned row shows the placeholder in its value field.
    const micValue = getRow('toggle_virtual_mic')!.querySelector('.hotkey-value')
    expect(micValue?.textContent).toContain('Not assigned')
    expect(micValue?.classList.contains('placeholder')).toBe(true)
    expect(getRow('toggle_virtual_mic')!.querySelector('.hotkey-status')).toBeNull()
  })

  it('keeps derived statuses when the status backend fails', async () => {
    const { getRow, getErrorMessage } = await mountHotkeysPanel({
      hotkeyStatuses: () => {
        throw new Error('status backend down')
      },
    })
    // The failure never blocks the panel and shows no error of its own.
    expect(getErrorMessage()).toBeNull()
    // Review 16: an OS-registered row never claims «Активно» while the live
    // OS state is unverified — it keeps «Недоступно» with its retry instead.
    expect(getRow('main_window')!.querySelector('.hotkey-status')?.textContent).toContain('Unavailable')
    expect(getRow('main_window')!.querySelector('.retry-btn')).not.toBeNull()
    // Rows that never touch the OS stay derived and show no status text.
    expect(getRow('edit_word')!.querySelector('.hotkey-status')).toBeNull()
    expect(getRow('toggle_minimal_mode')!.querySelector('.hotkey-status')).toBeNull()
  })

  it('offers retry only for an unavailable OS-global row and refreshes after success', async () => {
    let statusMap: Record<string, unknown> = { sound_panel: 'unavailable' }
    const { getRow, mockedInvoke } = await mountHotkeysPanel({ hotkeyStatuses: () => statusMap })
    const row = getRow('sound_panel')!
    expect(row.querySelector('.hotkey-status')?.textContent).toContain('Unavailable')
    const retry = row.querySelector('.retry-btn') as HTMLButtonElement
    expect(retry).not.toBeNull()
    // Rows that are not «Недоступно» offer no retry and no status text.
    expect(getRow('main_window')!.querySelector('.retry-btn')).toBeNull()
    expect(getRow('main_window')!.querySelector('.hotkey-status')).toBeNull()

    // The retry re-registers the stored combination and re-reads the verdict.
    statusMap = { sound_panel: 'active' }
    retry.click()
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('retry_hotkey', { name: 'sound_panel' })
    // Back to «Активно»: the status text and the retry disappear.
    expect(row.querySelector('.hotkey-status')).toBeNull()
    expect(row.querySelector('.retry-btn')).toBeNull()
  })

  it('reports a refused retry and keeps the honest unavailable status', async () => {
    const statusMap: Record<string, unknown> = { sound_panel: 'unavailable' }
    const { getRow, getErrorMessage, mockedInvoke } = await mountHotkeysPanel({ hotkeyStatuses: () => statusMap })
    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'get_hotkey_status') return statusMap
      if (cmd === 'retry_hotkey') throw new Error('registration refused')
      if (cmd === 'prepare_hotkey_recording') return ++nextPrepareSessionId
      return undefined
    })

    const retry = getRow('sound_panel')!.querySelector('.retry-btn') as HTMLButtonElement
    retry.click()
    await flushAsync()
    expect(getErrorMessage()?.classList.contains('error')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain('registration refused')
    expect(getRow('sound_panel')!.querySelector('.hotkey-status')?.textContent).toContain('Unavailable')
  })

  it('warns about a modified F12 on a global row without blocking the save', async () => {
    const { getMainRecordBtn, getRow, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()

    dispatchKey('keydown', { key: 'F12', code: 'F12', ctrlKey: true })
    dispatchKey('keyup', { key: 'F12', code: 'F12' })
    await flushAsync()

    expect(getErrorMessage()?.classList.contains('warning')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain('reserved by Windows')
    // The hint is non-blocking: the save itself runs.
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'F12', modifiers: ['ctrl'], enabled: true },
    })

    expect(getRow('main_window')!.querySelector('.hotkey-value')?.textContent?.trim()).toBe('Ctrl+F12')
  })

  it('warns about a bare global NumPad key but still saves it', async () => {
    const { getMainRecordBtn, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()

    dispatchKey('keydown', { key: '7', code: 'Numpad7' })
    dispatchKey('keyup', { key: '7', code: 'Numpad7' })
    await flushAsync()

    expect(getErrorMessage()?.classList.contains('warning')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain('without modifiers')
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'NUMPAD7', modifiers: [], enabled: true },
    })
  })

  it('does not spread the global F12 hint to an editor row', async () => {
    const { getRow, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    ;(getRow('edit_word')!.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()

    dispatchKey('keydown', { key: 'F12', code: 'F12', ctrlKey: true })
    dispatchKey('keyup', { key: 'F12', code: 'F12' })
    await flushAsync()

    expect(getErrorMessage()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('set_editor_hotkey', {
      actionId: 'edit_word',
      hotkey: { key: 'F12', modifiers: ['ctrl'], enabled: true },
    })
  })

  it('records into a switched-off binding without enabling it', async () => {
    const { getRow, mockedInvoke } = await mountHotkeysPanel({
      hotkeys: { main_window: { key: 'M', modifiers: ['ctrl'], enabled: false } },
    })
    const recordBtn = getRow('main_window')!.querySelector('.record-btn') as HTMLButtonElement
    expect(recordBtn.disabled).toBe(false)
    recordBtn.click()
    await flushAsync()

    dispatchKey('keydown', { key: 'G', code: 'KeyG', ctrlKey: true })
    dispatchKey('keyup', { key: 'G', code: 'KeyG' })
    await flushAsync()

    // The captured combination is stored with the switch state kept as is.
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'G', modifiers: ['ctrl'], enabled: false },
    })
    // The switch keeps carrying the off state: no status text renders.
    expect(getRow('main_window')!.querySelector('.hotkey-status')).toBeNull()
    expect(getRow('main_window')!.querySelector('.hotkey-value')?.classList.contains('disabled')).toBe(true)
  })

  it('moves the recording to another field without saving until capture', async () => {
    const { getRow, mockedInvoke } = await mountHotkeysPanel()
    const recordBtnOf = (name: string) => getRow(name)!.querySelector('.record-btn') as HTMLButtonElement
    recordBtnOf('main_window').click()
    await flushAsync()

    // Another field stays clickable during the live recording; starting it
    // supersedes the first session without saving anything.
    expect(recordBtnOf('sound_panel').disabled).toBe(false)
    recordBtnOf('sound_panel').click()
    await flushAsync()

    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    dispatchKey('keyup', { key: 'K', code: 'KeyK' })
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'sound_panel',
      hotkey: { key: 'K', modifiers: ['ctrl'], enabled: true },
    })
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.objectContaining({ name: 'main_window' }))
    expect(getRow('main_window')!.querySelector('.hotkey-value')?.textContent).toContain('Ctrl+M')
  })

  it('offers the clear action only inside the recording of a row with a combination', async () => {
    const { container, getRow, getCancelBtn, getRecordingIndicator } = await mountHotkeysPanel()
    // Outside a recording no row shows a clear button.
    expect(container.querySelectorAll('.clear-btn')).toHaveLength(0)

    // Recording a row with a combination: the clear button appears next to
    // the cancel button, with the shared clear icon and title.
    ;(getRow('main_window')!.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()
    const row = getRow('main_window')!
    const clear = row.querySelector('.clear-btn') as HTMLButtonElement
    expect(clear).not.toBeNull()
    expect(getCancelBtn()).not.toBeNull()
    expect(clear.title).toBe(t('hotkeys.action.clear'))
    expect(clear.querySelector('svg')).not.toBeNull()
    expect((clear as HTMLButtonElement).disabled).toBe(false)

    // Leaving the recording removes the clear button with it.
    getCancelBtn()!.click()
    await flushAsync()
    expect(container.querySelectorAll('.clear-btn')).toHaveLength(0)

    // A row without a combination never offers the clear action — there is
    // nothing to clear.
    ;(getRow('turn_taking')!.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()
    expect(getRow('turn_taking')!.querySelector('.clear-btn')).toBeNull()
  })

  it('clears the combination from inside its recording: the session ends, the restore settles, then the empty key is stored', async () => {
    const { getRow, getRecordingIndicator, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    ;(getRow('main_window')!.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()
    const row = getRow('main_window')!

    ;(row.querySelector('.clear-btn') as HTMLButtonElement).click()
    await flushAsync()

    // The recording ended safely: the backend session was restored before
    // the profile write, exactly one clear write ran.
    const relevant = mockedInvoke.mock.calls
      .map(([cmd]) => cmd)
      .filter(cmd => cmd !== 'get_hotkey_status')
    expect(relevant).toEqual([
      'prepare_hotkey_recording',
      'restore_hotkey_recording',
      'set_hotkey',
    ])
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: '', modifiers: [], enabled: true },
    })
    expect(getErrorMessage()?.textContent).toContain('cleared')
    // The recording chip is gone and the row reads «Не назначено» in its
    // value field; no more clear button exists.
    expect(row.querySelector('.hotkey-value.recording')).toBeNull()
    expect(row.querySelector('.hotkey-value')?.textContent).toContain('Not assigned')
    expect(row.querySelector('.clear-btn')).toBeNull()
  })

  it('waits for the backend restore to settle before the clear write', async () => {
    const gate = deferred<void>()
    let restoreCalls = 0
    const { getRow, getRecordingIndicator, mockedInvoke } = await mountHotkeysPanel()
    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'prepare_hotkey_recording') return ++nextPrepareSessionId
      if (cmd === 'restore_hotkey_recording') {
        restoreCalls += 1
        if (restoreCalls === 1) return gate.promise
        return undefined
      }
      return undefined
    })

    ;(getRow('main_window')!.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()

    ;(getRow('main_window')!.querySelector('.clear-btn') as HTMLButtonElement).click()
    await flushAsync()

    // The restore IPC is still in flight: the clear write waits for the
    // session's wind-down instead of racing the suspended registrations.
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())

    const row = getRow('main_window')!
    // While the clear is in flight the row stays locked: the reset button is
    // disabled and a click on the record button starts no new session.
    expect((row.querySelector('.reset-btn') as HTMLButtonElement).disabled).toBe(true)
    mockedInvoke.mockClear()
    ;(row.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()
    expect(mockedInvoke).not.toHaveBeenCalledWith('prepare_hotkey_recording')
    expect(getRecordingIndicator()).toBeNull()

    gate.resolve(undefined)
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: '', modifiers: [], enabled: true },
    })

    // After the clear settled, recording this row works again.
    mockedInvoke.mockClear()
    ;(row.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('prepare_hotkey_recording')
    expect(getRecordingIndicator()).not.toBeNull()
    dispatchKey('keydown', { key: 'Escape', code: 'Escape' })
    await flushAsync()
    expect(getRecordingIndicator()).toBeNull()
  })

  it('blocks a repeated clear click while a clear is in flight', async () => {
    const gate = deferred<void>()
    const { getRow, mockedInvoke } = await mountHotkeysPanel()
    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'prepare_hotkey_recording') return ++nextPrepareSessionId
      if (cmd === 'set_hotkey') return gate.promise
      return undefined
    })

    ;(getRow('main_window')!.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()
    const clearBtn = () => getRow('main_window')!.querySelector('.clear-btn') as HTMLButtonElement

    // Two clicks in a row before any await: the lock is taken synchronously,
    // the second click must not start a second clear.
    clearBtn().click()
    clearBtn().click()
    gate.resolve(undefined)
    await flushAsync()

    const clears = mockedInvoke.mock.calls.filter(([cmd]) => cmd === 'set_hotkey')
    expect(clears).toHaveLength(1)
    const restores = mockedInvoke.mock.calls.filter(([cmd]) => cmd === 'restore_hotkey_recording')
    expect(restores).toHaveLength(1)
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: '', modifiers: [], enabled: true },
    })
  })

  it('keeps the switch state when clearing from a recording', async () => {
    const { getRow, mockedInvoke } = await mountHotkeysPanel({
      hotkeys: { main_window: { key: 'M', modifiers: ['ctrl'], enabled: false } },
    })
    ;(getRow('main_window')!.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()
    ;(getRow('main_window')!.querySelector('.clear-btn') as HTMLButtonElement).click()
    await flushAsync()

    // The cleared binding is stored with the switch state kept off.
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: '', modifiers: [], enabled: false },
    })
  })

  it('clears an editor row through the editor command from inside its recording', async () => {
    const { getRow, mockedInvoke } = await mountHotkeysPanel()
    ;(getRow('edit_word')!.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()
    ;(getRow('edit_word')!.querySelector('.clear-btn') as HTMLButtonElement).click()
    await flushAsync()

    expect(mockedInvoke).toHaveBeenCalledWith('set_editor_hotkey', {
      actionId: 'edit_word',
      hotkey: { key: '', modifiers: [], enabled: true },
    })
    expect(getRow('edit_word')!.querySelector('.hotkey-value')?.textContent).toContain('Not assigned')
  })

  it('hints the record button about changing or clearing the combination', async () => {
    const { getRow } = await mountHotkeysPanel()
    const title = (getRow('main_window')!.querySelector('.record-btn') as HTMLButtonElement).title
    expect(title).toBe(t('hotkeys.action.change'))
    expect(/change/i.test(title)).toBe(true)
    expect(/clear/i.test(title)).toBe(true)
  })

  it('keeps the binding and shows the reason when the backend refuses the clear from a recording', async () => {
    const { getRow, getRecordingIndicator, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'set_hotkey') throw new Error('Invalid key: ')
      if (cmd === 'prepare_hotkey_recording') return ++nextPrepareSessionId
      return undefined
    })

    ;(getRow('main_window')!.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    ;(getRow('main_window')!.querySelector('.clear-btn') as HTMLButtonElement).click()
    await flushAsync()

    // The recording ended safely even though the clear was refused.
    expect(getRecordingIndicator()).toBeNull()
    expect(getErrorMessage()?.classList.contains('error')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain('Invalid key')
    // No false success: the previous binding stays.
    expect(getRow('main_window')!.querySelector('.hotkey-value')?.textContent).toContain('Ctrl+M')
    expect(getRow('main_window')!.querySelector('.clear-btn')).toBeNull()
  })

  it('refreshes the statuses after a failed backend restore', async () => {
    const { getMainRecordBtn, getRecordingIndicator, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'restore_hotkey_recording') throw new Error('restore failed')
      if (cmd === 'prepare_hotkey_recording') return ++nextPrepareSessionId
      return undefined
    })

    dispatchKey('keydown', { key: 'Escape', code: 'Escape' })
    await flushAsync()

    expect(getErrorMessage()?.textContent).toContain('restore failed')
    // The honest status refresh runs even though the restore failed.
    expect(mockedInvoke).toHaveBeenCalledWith('get_hotkey_status')
  })
})

describe('HotkeysPanel review 16: force restore and coded refusals', () => {
  it('force-restored: cancels the matching session without saving and restores', async () => {
    let sessionId = 0
    const { getMainRecordBtn, getRecordingIndicator, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'prepare_hotkey_recording') {
        sessionId += 1
        return sessionId
      }
      return undefined
    })

    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    // The Rust monitor announces the abandoned session by its id.
    emitTauriEvent('hotkey-recording://force-restored', { session_id: sessionId })
    await flushAsync()

    // The recording ends without saving; the panel's restore of the same id
    // converges to the safe backend no-op.
    expect(getRecordingIndicator()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId })
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
    expect(getErrorMessage()?.classList.contains('warning')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain(t('hotkeys.recording_force_restored'))

    // The keyboard is free again: nothing is captured after the cancel.
    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    await flushAsync()
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
  })

  it('force-restored: a foreign session id leaves the recording alone', async () => {
    let sessionId = 0
    const { getMainRecordBtn, getRecordingIndicator, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'prepare_hotkey_recording') {
        sessionId += 1
        return sessionId
      }
      return undefined
    })

    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    emitTauriEvent('hotkey-recording://force-restored', { session_id: sessionId + 500 })
    await flushAsync()

    expect(getRecordingIndicator()).not.toBeNull()
    expect(mockedInvoke).not.toHaveBeenCalledWith('restore_hotkey_recording', expect.anything())
    expect(getErrorMessage()).toBeNull()

    // The recording still captures and saves.
    dispatchKey('keydown', { key: 'G', code: 'KeyG', ctrlKey: true })
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'main_window',
      hotkey: { key: 'G', modifiers: ['ctrl'], enabled: true },
    })
  })

  it('force-restored after unmount is a no-op', async () => {
    let sessionId = 0
    const { getMainRecordBtn, mockedInvoke, unmount } = await mountHotkeysPanel()
    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'prepare_hotkey_recording') {
        sessionId += 1
        return sessionId
      }
      return undefined
    })

    getMainRecordBtn()!.click()
    await flushAsync()
    await unmount()

    mockedInvoke.mockClear()
    emitTauriEvent('hotkey-recording://force-restored', { session_id: sessionId })
    await flushAsync()
    expect(mockedInvoke).not.toHaveBeenCalled()
  })

  it('localizes the PTT-busy prepare refusal without showing the code', async () => {
    const { getMainRecordBtn, getRecordingIndicator, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    mockedInvoke.mockImplementation(async (cmd: string) => {
      // Tauri Result<(), String> rejects with the bare string.
      if (cmd === 'prepare_hotkey_recording') throw 'virtual_ptt_held'
      return undefined
    })

    getMainRecordBtn()!.click()
    await flushAsync()

    expect(getRecordingIndicator()).toBeNull()
    const message = getErrorMessage()?.textContent ?? ''
    expect(message).toContain(t('hotkeys.error.virtual_ptt_held'))
    expect(message).not.toContain('virtual_ptt_held')
  })

  it('presents a coded save refusal localized, without codes or backend text', async () => {
    const { getMainRecordBtn, getRow, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()

    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'set_hotkey') {
        throw new Error('hotkey_reject_numlock|Num Lock запрещена для новых глобальных назначений')
      }
      return undefined
    })

    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    await flushAsync()

    const message = getErrorMessage()?.textContent ?? ''
    expect(message).toContain(t('hotkeys.reject.numlock'))
    expect(message).not.toContain('hotkey_reject_numlock')
    expect(message).not.toContain('запрещена')
    // No false success: the previous binding stays.
    expect(getRow('main_window')!.querySelector('.hotkey-value')?.textContent).toContain('Ctrl+M')
  })

  it('presents a coded conflict with the owning area, without codes', async () => {
    const { getMainRecordBtn, getRow, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()

    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'set_hotkey') {
        throw 'hotkey_conflict_intercept|Клавиша Ctrl+K уже назначена в разделе «Перехват клавиш»'
      }
      return undefined
    })

    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    await flushAsync()

    const message = getErrorMessage()?.textContent ?? ''
    expect(message).toContain(t('hotkeys.conflict.intercept'))
    expect(message).not.toContain('hotkey_conflict_intercept')
    expect(getRow('main_window')!.querySelector('.hotkey-value')?.textContent).toContain('Ctrl+M')
  })
})

describe('HotkeysPanel review 19: NumLock refusal, F12 hint, disabled candidate, stale statuses', () => {
  it('ends the recording with a localized refusal on Ctrl+NumLock for a global row', async () => {
    const { getMainRecordBtn, getRecordingIndicator, getErrorMessage, getRow, mockedInvoke } = await mountHotkeysPanel()
    getMainRecordBtn()!.click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    // §2 «Num Lock»: Num Lock is refused for a new global assignment with any
    // modifier set — Ctrl included — instead of being silently ignored.
    dispatchKey('keydown', { key: 'NumLock', code: 'NumLock', ctrlKey: true })
    dispatchKey('keyup', { key: 'NumLock', code: 'NumLock', ctrlKey: true })
    await flushAsync()

    // The recording ends, the reason shows and nothing is saved.
    expect(getRecordingIndicator()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: expect.any(Number) })
    expect(getErrorMessage()?.classList.contains('warning')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain(t('hotkeys.reject.numlock'))
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
    // §6: the previous assignment stays as it was.
    expect(getRow('main_window')!.querySelector('.hotkey-value')?.textContent).toContain('Ctrl+M')
  })

  it('refuses bare NumLock on a global row and keeps ignoring it on a main-window-local row', async () => {
    const { getMainRecordBtn, getRow, getRecordingIndicator, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    const localRecordBtn = () => getRow('toggle_minimal_mode')!.querySelector('.record-btn') as HTMLButtonElement

    // Ctrl+NumLock on a main-window-local row: silently ignored, recording
    // keeps waiting (like NumpadEnter) — the refusal is a global-only rule.
    localRecordBtn().click()
    await flushAsync()
    dispatchKey('keydown', { key: 'NumLock', code: 'NumLock', ctrlKey: true })
    dispatchKey('keyup', { key: 'NumLock', code: 'NumLock', ctrlKey: true })
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()
    expect(getErrorMessage()).toBeNull()
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())

    dispatchKey('keydown', { key: 'Escape', code: 'Escape' })
    await flushAsync()
    expect(getRecordingIndicator()).toBeNull()

    // Bare NumLock on a global row: refused with the localized reason.
    mockedInvoke.mockClear()
    getMainRecordBtn()!.click()
    await flushAsync()
    dispatchKey('keydown', { key: 'NumLock', code: 'NumLock' })
    dispatchKey('keyup', { key: 'NumLock', code: 'NumLock' })
    await flushAsync()
    expect(getRecordingIndicator()).toBeNull()
    expect(getErrorMessage()?.classList.contains('warning')).toBe(true)
    expect(getErrorMessage()?.textContent).toContain(t('hotkeys.reject.numlock'))
    expect(mockedInvoke).not.toHaveBeenCalledWith('set_hotkey', expect.anything())
  })

  it('displays stored F12 shortcuts without extra labels', async () => {
    const { getRow } = await mountHotkeysPanel({
      hotkeys: {
        main_window: { key: 'F12', modifiers: [] },
        ocr_capture: { key: 'F12', modifiers: ['ctrl'] },
        toggle_minimal_mode: { key: 'F12', modifiers: [] },
        editor: { edit_word: { key: 'F12', modifiers: [] } },
      },
    })
    expect(getRow('main_window')!.querySelector('.hotkey-value')?.textContent?.trim()).toBe('F12')
    expect(getRow('ocr_capture')!.querySelector('.hotkey-value')?.textContent?.trim()).toBe('Ctrl+F12')
    expect(getRow('toggle_minimal_mode')!.querySelector('.hotkey-value')?.textContent?.trim()).toBe('F12')
    expect(getRow('edit_word')!.querySelector('.hotkey-value')?.textContent?.trim()).toBe('F12')
  })

  it('lets a switched-off row store a combination that matches an active command', async () => {
    const { getRow, getRecordingIndicator, getErrorMessage, mockedInvoke } = await mountHotkeysPanel({
      hotkeys: {
        // The candidate row is switched off: its binding reserves nothing
        // (§4 «Выключенная обычная привязка»), so the active main_window
        // binding must not block the save; Rust re-validates when the row is
        // enabled and stays the authority for intercept-occupied keys.
        toggle_minimal_mode: { key: 'NUMPAD5', modifiers: [], enabled: false },
        main_window: { key: 'NUMPAD5', modifiers: [] },
      },
    })

    ;(getRow('toggle_minimal_mode')!.querySelector('.record-btn') as HTMLButtonElement).click()
    await flushAsync()
    expect(getRecordingIndicator()).not.toBeNull()

    dispatchKey('keydown', { key: '5', code: 'Numpad5' })
    dispatchKey('keyup', { key: '5', code: 'Numpad5' })
    await flushAsync()

    // No conflict verdict: the save runs with the switch state kept off.
    expect(getErrorMessage()).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('set_hotkey', {
      name: 'toggle_minimal_mode',
      hotkey: { key: 'NUMPAD5', modifiers: [], enabled: false },
    })
    // The switch keeps carrying the off state: no status text renders.
    expect(getRow('toggle_minimal_mode')!.querySelector('.hotkey-status')).toBeNull()
    expect(getRow('toggle_minimal_mode')!.querySelector('.hotkey-value')?.classList.contains('disabled')).toBe(true)
  })

  it('ignores a stale get_hotkey_status answer that lands after a newer one', async () => {
    const pending: Array<{
      promise: Promise<Record<string, unknown>>
      resolve: (value: Record<string, unknown>) => void
      reject: (reason?: unknown) => void
    }> = []
    const { getRow, activeRef } = await mountHotkeysPanel({
      hotkeyStatuses: () => {
        const gate = deferred<Record<string, unknown>>()
        pending.push(gate)
        return gate.promise
      },
    })

    // The mount fired the first refresh; re-entering the panel fires another
    // while the first is still in flight.
    expect(pending).toHaveLength(1)
    activeRef.value = false
    await flushAsync()
    activeRef.value = true
    await flushAsync()
    expect(pending).toHaveLength(2)

    // The newer answer lands first and owns the snapshot: «Активно» renders
    // no status text and offers no retry.
    pending[1]!.resolve({ main_window: 'active' })
    await flushAsync()
    expect(getRow('main_window')!.querySelector('.hotkey-status')).toBeNull()
    expect(getRow('main_window')!.querySelector('.retry-btn')).toBeNull()

    // The late older answer must not overwrite the fresh snapshot: the
    // «Недоступно» status and its retry never come back from it.
    pending[0]!.resolve({ main_window: 'unavailable' })
    await flushAsync()
    expect(getRow('main_window')!.querySelector('.hotkey-status')).toBeNull()
    expect(getRow('main_window')!.querySelector('.retry-btn')).toBeNull()
  })
})

describe('HotkeysPanel review 22: switching fields while the first prepare is pending', () => {
  const recordBtnOf = (row: HTMLDivElement) => row.querySelector('.record-btn') as HTMLButtonElement
  const recordingChipOf = (row: HTMLDivElement) => row.querySelector('.hotkey-value.recording')

  /** Holds every `prepare_hotkey_recording` answer in a resolvable gate. */
  function gatePrepareCalls(
    mockedInvoke: { mockImplementation(impl: (cmd: string) => Promise<unknown>): unknown },
  ) {
    const gates: Array<{ resolve: (id: number) => void }> = []
    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'prepare_hotkey_recording') {
        const gate = deferred<number>()
        gates.push({ resolve: (id) => gate.resolve(id) })
        return gate.promise
      }
      return undefined
    })
    return gates
  }

  function saveCalls(mockedInvoke: { mock: { calls: Array<Array<unknown>> } }) {
    return mockedInvoke.mock.calls.filter((call) => call[0] === 'set_hotkey')
  }

  it('moves the recording to the new field while the first prepare is pending and saves only the new field', async () => {
    const { getRow, mockedInvoke } = await mountHotkeysPanel()
    const gates = gatePrepareCalls(mockedInvoke)
    const rowOf = (name: string) => getRow(name)!

    // Field A enters its prepare; the IPC answer is held back.
    recordBtnOf(rowOf('main_window')).click()
    await flushAsync()
    expect(recordingChipOf(rowOf('main_window'))).not.toBeNull()
    expect(gates).toHaveLength(1)

    // Field B stays clickable while A's prepare is in flight, and the click
    // is not dropped: A is cancelled at once and B takes the display.
    expect(recordBtnOf(rowOf('sound_panel')).disabled).toBe(false)
    recordBtnOf(rowOf('sound_panel')).click()
    await flushAsync()
    expect(recordingChipOf(rowOf('sound_panel'))).not.toBeNull()
    expect(recordingChipOf(rowOf('main_window'))).toBeNull()
    // B waits behind A's settlement: nothing else prepared yet.
    expect(gates).toHaveLength(1)

    // A's late prepare answer restores A's own backend session and leaves
    // the new field's chip alone; only then does B's prepare begin.
    gates[0]!.resolve(41)
    await flushAsync()
    expect(gates).toHaveLength(2)
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 41 })
    expect(recordingChipOf(rowOf('sound_panel'))).not.toBeNull()

    // B's own prepare settles: the capture saves into B — exactly once,
    // nothing into A.
    gates[1]!.resolve(42)
    await flushAsync()
    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    dispatchKey('keyup', { key: 'K', code: 'KeyK' })
    await flushAsync()
    expect(saveCalls(mockedInvoke)).toEqual([
      ['set_hotkey', { name: 'sound_panel', hotkey: { key: 'K', modifiers: ['ctrl'], enabled: true } }],
    ])
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 42 })
    // Sequential start chain: the second prepare began only after the first
    // session's restore settled (status refreshes filtered out).
    const relevant = mockedInvoke.mock.calls
      .map(([cmd]) => cmd)
      .filter(cmd => cmd !== 'get_hotkey_status')
    expect(relevant).toEqual([
      'prepare_hotkey_recording',
      'restore_hotkey_recording',
      'prepare_hotkey_recording',
      'restore_hotkey_recording',
      'set_hotkey',
    ])
    expect(rowOf('main_window').querySelector('.hotkey-value')?.textContent).toContain('Ctrl+M')
  })

  it('survives a fast A→B→A switch: the queued middle session never prepares and the last one owns the row', async () => {
    const { getRow, mockedInvoke } = await mountHotkeysPanel()
    const gates = gatePrepareCalls(mockedInvoke)
    const rowOf = (name: string) => getRow(name)!

    // Two synchronous clicks into the same field are one start, not a
    // duplicate session.
    recordBtnOf(rowOf('main_window')).click()
    recordBtnOf(rowOf('main_window')).click()
    await flushAsync()
    expect(gates).toHaveLength(1)
    expect(recordingChipOf(rowOf('main_window'))).not.toBeNull()

    recordBtnOf(rowOf('sound_panel')).click()
    await flushAsync()
    expect(recordingChipOf(rowOf('sound_panel'))).not.toBeNull()

    // Back to A while both earlier starts are unsettled.
    recordBtnOf(rowOf('main_window')).click()
    await flushAsync()
    expect(recordingChipOf(rowOf('main_window'))).not.toBeNull()
    expect(recordingChipOf(rowOf('sound_panel'))).toBeNull()

    // The first session's late answer restores its own id; only then the
    // start chain reaches the queued middle session — cancelled before it
    // ever prepared — and the last session's prepare begins: three clicks,
    // exactly two prepare calls. The replaced middle session's terminal
    // callback must not clear the new chip on A.
    gates[0]!.resolve(41)
    await flushAsync()
    expect(gates).toHaveLength(2)
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 41 })
    expect(recordingChipOf(rowOf('main_window'))).not.toBeNull()

    // The last session owns the row: its capture saves exactly once.
    gates[1]!.resolve(43)
    await flushAsync()
    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    dispatchKey('keyup', { key: 'K', code: 'KeyK' })
    await flushAsync()
    expect(saveCalls(mockedInvoke)).toEqual([
      ['set_hotkey', { name: 'main_window', hotkey: { key: 'K', modifiers: ['ctrl'], enabled: true } }],
    ])
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 43 })
    expect(rowOf('main_window').querySelector('.hotkey-value')?.textContent).toContain('Ctrl+K')
  })

  it('blur during a pending chain cancels every session without saving and frees the keyboard', async () => {
    const { getRow, mockedInvoke } = await mountHotkeysPanel()
    const gates = gatePrepareCalls(mockedInvoke)
    const rowOf = (name: string) => getRow(name)!

    recordBtnOf(rowOf('main_window')).click()
    await flushAsync()
    recordBtnOf(rowOf('sound_panel')).click()
    await flushAsync()
    expect(recordingChipOf(rowOf('sound_panel'))).not.toBeNull()

    window.dispatchEvent(new Event('blur'))
    await nextTick()
    gates[0]!.resolve(41)
    await flushAsync()

    expect(recordingChipOf(rowOf('sound_panel'))).toBeNull()
    expect(recordingChipOf(rowOf('main_window'))).toBeNull()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 41 })
    // The queued session never prepared and nothing was saved.
    expect(gates).toHaveLength(1)
    expect(saveCalls(mockedInvoke)).toEqual([])

    // The keyboard is free: a later key passes through uncaptured.
    const after = dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    expect(after.defaultPrevented).toBe(false)
    dispatchKey('keyup', { key: 'K', code: 'KeyK' })
    await flushAsync()
    expect(saveCalls(mockedInvoke)).toEqual([])
  })

  it('unmount during a pending chain restores the first session id and never saves', async () => {
    const { getRow, mockedInvoke, unmount } = await mountHotkeysPanel()
    const gates = gatePrepareCalls(mockedInvoke)
    const rowOf = (name: string) => getRow(name)!

    recordBtnOf(rowOf('main_window')).click()
    await flushAsync()
    recordBtnOf(rowOf('sound_panel')).click()
    await flushAsync()

    await unmount()

    mockedInvoke.mockClear()
    gates[0]!.resolve(41)
    await flushAsync()

    // The first session's own id is restored even though the panel is gone;
    // the queued session never prepares and nothing is saved.
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 41 })
    expect(saveCalls(mockedInvoke)).toEqual([])
    expect(mockedInvoke.mock.calls.filter(([cmd]) => cmd === 'prepare_hotkey_recording')).toHaveLength(0)

    dispatchKey('keydown', { key: 'R', code: 'KeyR', ctrlKey: true, shiftKey: true })
    dispatchKey('keyup', { key: 'R', code: 'KeyR' })
    await flushAsync()
    expect(saveCalls(mockedInvoke)).toEqual([])
  })

  it('stays quiet when a replaced session\'s restore fails and keeps the new field recording', async () => {
    const { getRow, getErrorMessage, mockedInvoke } = await mountHotkeysPanel()
    const gates: Array<{ resolve: (id: number) => void }> = []
    let restoreCalls = 0
    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'prepare_hotkey_recording') {
        if (gates.length === 0) {
          const gate = deferred<number>()
          gates.push({ resolve: (id) => gate.resolve(id) })
          return gate.promise
        }
        return 42
      }
      if (cmd === 'restore_hotkey_recording') {
        restoreCalls += 1
        if (restoreCalls === 1) throw new Error('restore failed')
        return undefined
      }
      return undefined
    })
    const rowOf = (name: string) => getRow(name)!

    recordBtnOf(rowOf('main_window')).click()
    await flushAsync()
    recordBtnOf(rowOf('sound_panel')).click()
    await flushAsync()
    expect(recordingChipOf(rowOf('sound_panel'))).not.toBeNull()

    // The replaced session's prepare answers after the replacement took the
    // display, and its restore fails: no error flashes over the new field's
    // recording.
    gates[0]!.resolve(41)
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 41 })
    expect(getErrorMessage()).toBeNull()
    expect(recordingChipOf(rowOf('sound_panel'))).not.toBeNull()

    // The new field still captures and saves normally with its own id.
    dispatchKey('keydown', { key: 'K', code: 'KeyK', ctrlKey: true })
    dispatchKey('keyup', { key: 'K', code: 'KeyK' })
    await flushAsync()
    expect(mockedInvoke).toHaveBeenCalledWith('restore_hotkey_recording', { sessionId: 42 })
    expect(saveCalls(mockedInvoke)).toEqual([
      ['set_hotkey', { name: 'sound_panel', hotkey: { key: 'K', modifiers: ['ctrl'], enabled: true } }],
    ])
  })
})

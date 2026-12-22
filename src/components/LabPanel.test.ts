// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, h, nextTick, provide, ref } from 'vue'

const { invokeMock, openMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  openMock: vi.fn(),
  listenMock: vi.fn(),
}))

vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))
vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }))
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: openMock }))

import LabPanel, {
  LAB_GET_VIRTUAL_PTT_STATE_COMMAND,
  LAB_PLAY_PTT_TEST_SOUND_COMMAND,
  LAB_SET_VIRTUAL_PTT_HOLD_COMMAND,
  VIRTUAL_PTT_STATE_EVENT,
} from './LabPanel.vue'
import { APP_SETTINGS_KEY, type AppSettingsContext, type AppSettingsDto } from '../types/settings'
import type { LabSettingsDto, VirtualPttSettingsDto, VirtualPttStateDto } from '../types/settings'
import {
  LAB_PICK_SOUND_COMMAND,
  LAB_PREVIEW_SOUND_COMMAND,
  LAB_RESET_SOUND_COMMAND,
  LAB_SOUND_FAILED_EVENT,
  LAB_STOP_PREVIEW_COMMAND,
  LAB_TURN_TAKING_PICK_SOUND_COMMAND,
  LAB_TURN_TAKING_PREVIEW_SOUND_COMMAND,
  LAB_TURN_TAKING_RESET_SOUND_COMMAND,
  SAVE_LAB_SETTINGS_COMMAND,
} from '../ipc/lab'

const mounted: Array<{ unmount(): void }> = []
const listeners = new Map<string, (event: { payload: unknown }) => void>()

/** PTT-секция по умолчанию: выключена, клавиши нет, задержка 200 мс. */
function pttSettings(
  overrides: Partial<VirtualPttSettingsDto> = {},
): VirtualPttSettingsDto {
  return {
    enabled: false,
    hotkey: { modifiers: [], key: '', enabled: false },
    release_delay_ms: 200,
    ...overrides,
  }
}

function labSettings(
  overrides: Partial<LabSettingsDto['background_input']> = {},
  turnTaking: Partial<LabSettingsDto['turn_taking']> = {},
  virtualPtt: Partial<VirtualPttSettingsDto> = {},
): LabSettingsDto {
  return {
    background_input: {
      ready: { enabled: false, path: null, display_name: null },
      done: { enabled: false, path: null, display_name: null },
      volume_percent: 100,
      ...overrides,
    },
    turn_taking: {
      enabled: false,
      path: null,
      display_name: null,
      ...turnTaking,
    },
    virtual_ptt: pttSettings(virtualPtt),
  }
}

function interceptSettings(
  overrides: Partial<{ enabled: boolean; bindings: Array<{ key: string; action: string }> }> = {},
) {
  return {
    enabled: true,
    allow_any_key: false,
    bindings: [{ key: 'NUMPAD0', action: 'no_focus_capture' }],
    ...overrides,
  }
}

async function flush() {
  await Promise.resolve()
  await nextTick()
  await new Promise(resolve => setTimeout(resolve, 0))
  await nextTick()
}

function hotkeySettings(
  noFocus: { modifiers: string[]; key: string; enabled: boolean },
): AppSettingsDto['hotkeys'] {
  return {
    no_focus_capture: noFocus,
  } as AppSettingsDto['hotkeys']
}

async function mountPanel(
  lab: LabSettingsDto | null,
  options: {
    onNavigate?: (panel: string) => void
    intercept?: ReturnType<typeof interceptSettings> | null
    hotkeys?: AppSettingsDto['hotkeys']
    audio?: AppSettingsDto['audio']
  } = {},
) {
  const active = ref(true)
  const host = document.createElement('div')
  document.body.appendChild(host)
  const settings = ref({
    lab,
    hotkeys: options.hotkeys ?? hotkeySettings({ modifiers: ['ctrl', 'shift'], key: 'F8', enabled: true }),
    audio: options.audio ?? null,
  } as unknown as AppSettingsDto)
  const context: AppSettingsContext = {
    settings,
    isLoading: ref(false),
    error: ref(null),
    reload: async () => {},
  }
  if (options.intercept !== undefined) {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'get_intercept_settings') return options.intercept
      return undefined
    })
  }
  const app = createApp({
    setup() {
      provide(APP_SETTINGS_KEY, context)
      return () => h(LabPanel, { active: active.value, onNavigate: options.onNavigate })
    },
  })
  app.mount(host)
  mounted.push(app)
  await flush()
  return { host, settings, active }
}

function cueRoot(host: HTMLElement, kind: 'ready' | 'done'): HTMLElement {
  const root = host.querySelector<HTMLElement>(`[data-lab-cue="${kind}"]`)
  expect(root, `cue row ${kind}`).not.toBeNull()
  return root as HTMLElement
}

function assignmentRoot(host: HTMLElement, id: 'hotkeys' | 'intercept'): HTMLElement {
  const root = host.querySelector<HTMLElement>(`[data-lab-assignment="${id}"]`)
  expect(root, `assignment group ${id}`).not.toBeNull()
  return root as HTMLElement
}

function saveCalls(): Array<[string, { settings: LabSettingsDto }]> {
  return invokeMock.mock.calls.filter(
    (call: unknown[]) => call[0] === SAVE_LAB_SETTINGS_COMMAND,
  ) as Array<[string, { settings: LabSettingsDto }]>
}

function stopCalls(): number {
  return invokeMock.mock.calls.filter(([name]) => name === LAB_STOP_PREVIEW_COMMAND).length
}

beforeEach(() => {
  vi.clearAllMocks()
  listeners.clear()
  invokeMock.mockImplementation(async (command: string) => {
    if (command === 'get_intercept_settings') return interceptSettings()
    if (command === LAB_GET_VIRTUAL_PTT_STATE_COMMAND) return pttSettings()
    return undefined
  })
  openMock.mockResolvedValue(null)
  listenMock.mockImplementation(async (name: string, handler: (event: { payload: unknown }) => void) => {
    listeners.set(name, handler)
    return () => { listeners.delete(name) }
  })
})

afterEach(async () => {
  for (const app of mounted.splice(0)) app.unmount()
  await flush()
  document.body.replaceChildren()
})

describe('LabPanel', () => {
  it('renders the background-input section with two independent cue columns', async () => {
    const { host } = await mountPanel(labSettings())
    expect(host.querySelector('[data-lab-section="background-input"]')).not.toBeNull()
    expect(cueRoot(host, 'ready')).not.toBeNull()
    expect(cueRoot(host, 'done')).not.toBeNull()
    // Оба сигнала по умолчанию выключены; сохранений нет.
    const ready = cueRoot(host, 'ready').querySelector<HTMLInputElement>('.ui-choice-input')
    const done = cueRoot(host, 'done').querySelector<HTMLInputElement>('.ui-choice-input')
    expect(ready?.checked).toBe(false)
    expect(done?.checked).toBe(false)
    expect(saveCalls()).toHaveLength(0)
  })

  it('hides the whole section when lab settings are missing', async () => {
    const { host } = await mountPanel(null)
    expect(host.querySelector('[data-lab-section="background-input"]')).toBeNull()
    expect(saveCalls()).toHaveLength(0)
  })

  it('shows the actual invocation assignments as keys', async () => {
    const { host } = await mountPanel(labSettings())
    const hotkeys = assignmentRoot(host, 'hotkeys')
    const chips = [...hotkeys.querySelectorAll<HTMLElement>('.lab-key')].map(el => el.textContent)
    expect(chips).toEqual(['Ctrl', 'Shift', 'F8'])
    // Включённое сочетание не помечено отключением.
    expect(hotkeys.textContent).not.toContain('Disabled')
    const interceptGroup = assignmentRoot(host, 'intercept')
    const interceptChips = [...interceptGroup.querySelectorAll<HTMLElement>('.lab-key')].map(el => el.textContent)
    expect(interceptChips).toEqual(['NUMPAD0'])
    expect(interceptGroup.textContent).not.toContain('Interception disabled')
  })

  it('distinguishes an unassigned combo, a disabled combo and a disabled interception', async () => {
    const { host } = await mountPanel(labSettings(), {
      hotkeys: hotkeySettings({ modifiers: ['ctrl'], key: 'W', enabled: false }),
      intercept: interceptSettings({ enabled: false, bindings: [] }),
    })
    const hotkeys = assignmentRoot(host, 'hotkeys')
    // Выключенное сочетание видно приглушёнными клавишами с пометкой.
    expect(hotkeys.querySelectorAll('.lab-key').length).toBeGreaterThan(0)
    expect(hotkeys.querySelector('.lab-keys')?.classList.contains('lab-keys--disabled')).toBe(true)
    expect(hotkeys.textContent).toContain('Disabled')
    const interceptGroup = assignmentRoot(host, 'intercept')
    // Отключённый перехват: назначений нет и есть подпись состояния.
    expect(interceptGroup.querySelectorAll('.lab-key')).toHaveLength(0)
    expect(interceptGroup.textContent).toContain('Not assigned')
    expect(interceptGroup.textContent).toContain('Interception disabled')
  })

  it('reloads the interception assignments without a restart when Lab becomes active', async () => {
    const { host, active } = await mountPanel(labSettings())
    expect(assignmentRoot(host, 'intercept').textContent).toContain('NUMPAD0')
    invokeMock.mockClear().mockImplementation(async (command: string) => {
      if (command === 'get_intercept_settings')
        return interceptSettings({ bindings: [{ key: 'F5', action: 'no_focus_capture' }] })
      return undefined
    })
    active.value = false
    await flush()
    active.value = true
    await flush()
    expect(invokeMock).toHaveBeenCalledWith('get_intercept_settings')
    const chips = [...assignmentRoot(host, 'intercept').querySelectorAll<HTMLElement>('.lab-key')]
    expect(chips.map(el => el.textContent)).toEqual(['F5'])
  })

  it('shows the built-in sound and keeps the reset unavailable for it', async () => {
    const { host } = await mountPanel(labSettings())
    for (const kind of ['ready', 'done'] as const) {
      const root = cueRoot(host, kind)
      expect(root.querySelector<HTMLElement>('.lab-cue-file-name')?.textContent).toBe('Built-in')
      expect(root.querySelector<HTMLButtonElement>('button[aria-label="Restore the built-in sound"]')?.disabled).toBe(true)
      // Встроенный звук доступен для прослушивания без выбранного файла.
      expect(root.querySelector<HTMLButtonElement>('button[aria-label="Preview"]')?.disabled).toBe(false)
    }
  })

  it('labels the two file fields with distinct accessible names', async () => {
    const { host } = await mountPanel(labSettings())
    const readyInput = cueRoot(host, 'ready').querySelector<HTMLButtonElement>('.lab-cue-file')
    const doneInput = cueRoot(host, 'done').querySelector<HTMLButtonElement>('.lab-cue-file')
    expect(readyInput?.getAttribute('aria-label')).toBe('Sound of the Input start cue')
    expect(doneInput?.getAttribute('aria-label')).toBe('Sound of the Input end cue')
    expect(readyInput?.getAttribute('aria-label')).not.toBe(doneInput?.getAttribute('aria-label'))
  })

  it('keeps the first edit when the second save runs before the settings event', async () => {
    // Включить ready, затем done до прихода settings-changed: второе
    // сохранение строится поверх подтверждённого локального состояния и не
    // затирает первое старым снимком.
    const { host } = await mountPanel(labSettings())
    for (const kind of ['ready', 'done'] as const) {
      cueRoot(host, kind).querySelector<HTMLInputElement>('input[type=checkbox]')?.click()
      await flush()
    }
    expect(saveCalls()).toHaveLength(2)
    expect(saveCalls()[0][1].settings).toEqual(labSettings({
      ready: { enabled: true, path: null, display_name: null },
    }))
    expect(saveCalls()[1][1].settings).toEqual(labSettings({
      ready: { enabled: true, path: null, display_name: null },
      done: { enabled: true, path: null, display_name: null },
    }))
  })

  it('rolls back to the last confirmed settings when a save fails', async () => {
    // Включение ready не принято backend'ом: состояние возвращается к
    // подтверждённому, и следующая правка не повторяет отклонённую.
    invokeMock.mockImplementation(async (command: string) => {
      if (command === SAVE_LAB_SETTINGS_COMMAND) throw 'ipc down'
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings())
    cueRoot(host, 'ready').querySelector<HTMLInputElement>('input[type=checkbox]')?.click()
    await flush()
    expect(host.querySelector<HTMLElement>('.ui-notice')?.textContent).toContain('Failed to save Labs settings')
    const ready = cueRoot(host, 'ready').querySelector<HTMLInputElement>('input[type=checkbox]')
    expect(ready?.checked).toBe(false)

    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    cueRoot(host, 'done').querySelector<HTMLInputElement>('input[type=checkbox]')?.click()
    await flush()
    // Отклонённое включение ready не возвращается следующим сохранением.
    expect(saveCalls()).toHaveLength(2)
    const retry = saveCalls()[1][1].settings.background_input
    expect(retry.ready.enabled).toBe(false)
    expect(retry.done.enabled).toBe(true)
  })

  it('picks a sound through the managed storage command and shows the original name', async () => {
    openMock.mockResolvedValue('C:\\Sounds\\ready.wav')
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_PICK_SOUND_COMMAND) return 'sounds/background-input/ready-1a2b3c4d5e6f7a8b.wav'
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const { host, settings } = await mountPanel(labSettings())
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('.lab-cue-file')?.click()
    await flush()
    expect(openMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).toHaveBeenCalledWith(LAB_PICK_SOUND_COMMAND, { cue: 'ready', path: 'C:\\Sounds\\ready.wav' })
    // Выбор уходит в отдельную команду: общий save_lab_settings не нужен.
    expect(saveCalls()).toHaveLength(0)
    // Фактический результат команды виден сразу, без settings-changed.
    const field = cueRoot(host, 'ready').querySelector<HTMLElement>('.lab-cue-file')
    expect(field?.querySelector<HTMLElement>('.lab-cue-file-name')?.textContent).toBe('ready.wav')
    expect(field?.getAttribute('title')).toContain('sounds/background-input/ready-1a2b3c4d5e6f7a8b.wav')
    expect(cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Restore the built-in sound"]')?.disabled).toBe(false)
    // Снапшот settings-changed подтверждает то же состояние: исходное имя и
    // управляемая копия.
    settings.value = {
      ...settings.value,
      lab: labSettings({
        ready: { enabled: false, path: 'sounds/background-input/ready-1a2b3c4d5e6f7a8b.wav', display_name: 'ready.wav' },
      }),
    } as AppSettingsDto
    await flush()
    expect(field?.querySelector<HTMLElement>('.lab-cue-file-name')?.textContent).toBe('ready.wav')
  })

  it('saves nothing when the file dialog is cancelled', async () => {
    const { host } = await mountPanel(labSettings())
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('.lab-cue-file')?.click()
    await flush()
    expect(openMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).not.toHaveBeenCalledWith(LAB_PICK_SOUND_COMMAND, expect.anything())
    expect(saveCalls()).toHaveLength(0)
  })

  it('keeps the previous selection when the managed copy fails and reports the error', async () => {
    openMock.mockResolvedValue('C:\\Sounds\\broken.wav')
    const { host, settings } = await mountPanel(labSettings({
      ready: { enabled: true, path: 'sounds/background-input/ready-1a2b3c4d5e6f7a8b.wav', display_name: 'ready.wav' },
    }))
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_PICK_SOUND_COMMAND) throw 'lab_sound_decode_failed'
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('.lab-cue-file')?.click()
    await flush()
    const notice = host.querySelector<HTMLElement>('.ui-notice')
    expect(notice?.textContent).toContain('Failed to choose the sound')
    expect(notice?.textContent).toContain('the file format is not supported')
    expect(notice?.textContent).not.toContain('lab_sound_decode_failed')
    // Предыдущий выбор остаётся подтверждённым состоянием панели.
    expect(settings.value.lab?.background_input.ready.display_name).toBe('ready.wav')
  })

  it('resets the selection to the built-in sound through the dedicated command', async () => {
    const { host } = await mountPanel(labSettings({
      ready: { enabled: true, path: 'sounds/background-input/ready-1a2b3c4d5e6f7a8b.wav', display_name: 'ready.wav' },
      done: { enabled: false, path: 'sounds/background-input/done-1a2b3c4d5e6f7a8b.mp3', display_name: 'done.mp3' },
    }))
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_PREVIEW_SOUND_COMMAND) await new Promise(() => {})
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const preview = cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Preview"]')
    preview?.click()
    await flush()
    expect(stopCalls()).toBe(0)

    const reset = cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Restore the built-in sound"]')
    expect(reset?.disabled).toBe(false)
    reset?.click()
    await flush()
    // Сброс останавливает предпрослушивание этого сигнала и уходит в
    // отдельную команду; второй сигнал не тронут.
    expect(stopCalls()).toBe(1)
    expect(invokeMock).toHaveBeenCalledWith(LAB_RESET_SOUND_COMMAND, { cue: 'ready' })
    expect(invokeMock).not.toHaveBeenCalledWith(LAB_RESET_SOUND_COMMAND, { cue: 'done' })
  })

  it.each([
    ['lab_sound_device_unavailable', 'the local audio output is unavailable'],
    ['lab_sound_speaker_disabled', 'enable Speakers in Audio'],
  ])('reports a localized preview failure for %s', async (code, detail) => {
    invokeMock.mockImplementation(async (command: string, args?: { cue?: string }) => {
      if (command === LAB_PREVIEW_SOUND_COMMAND) {
        expect(args?.cue).toBe('ready')
        throw code
      }
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings())
    const preview = cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Preview"]')
    expect(preview?.disabled).toBe(false)
    preview?.click()
    await flush()
    const notice = host.querySelector<HTMLElement>('.ui-notice')
    expect(notice?.textContent).toContain('Failed to play the sound')
    expect(notice?.textContent).toContain(detail)
    // Raw-текст backend'а не показывается.
    expect(notice?.textContent).not.toContain(code)
  })

  it('offers an accessible stop control while a preview is playing', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_PREVIEW_SOUND_COMMAND) await new Promise(() => {})
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings())
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Preview"]')?.click()
    await flush()
    const stop = cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Stop playback"]')
    expect(stop).not.toBeNull()
    expect(stop?.getAttribute('title')).toBe('Stop playback')
    stop?.click()
    await flush()
    expect(stopCalls()).toBe(1)
  })

  it('clears a saved cue failure after an uninterrupted preview but not after a stop', async () => {
    // Завершение воспроизведения управляется тестом вручную: гонки
    // реального таймера под нагрузкой недетерминированы. Вызываемая
    // заглушка вместо nullable-переменной: TS сужает «null только из
    // присваивания в колбэке» до never и не даёт её вызвать.
    let finishPreview = (): void => {}
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_PREVIEW_SOUND_COMMAND) {
        await new Promise<void>(resolve => {
          finishPreview = resolve
        })
        return undefined
      }
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings())
    listeners.get(LAB_SOUND_FAILED_EVENT)?.({
      payload: { session_id: 1, cue: 'ready', code: 'file_unreadable' },
    })
    await flush()
    expect(host.querySelector<HTMLElement>('[role="status"]')?.textContent).toContain('Input start')

    // Остановленное прослушивание проверкой не считается: стоп завершает
    // воспроизведение, но ошибка сигнала остаётся.
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Preview"]')?.click()
    await flush()
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Stop playback"]')?.click()
    await flush()
    finishPreview()
    await flush()
    expect(host.querySelector<HTMLElement>('[role="status"]')?.textContent).toContain('Input start')

    // Полное проигрывание убирает сохранённую ошибку сигнала.
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Preview"]')?.click()
    await flush()
    finishPreview()
    await flush()
    expect(host.querySelector('[role="status"]')).toBeNull()
  })

  it('saves the common cue volume as percent on change, independent of speech settings', async () => {
    const { host } = await mountPanel(labSettings())
    const volume = host.querySelector<HTMLInputElement>('#lab-cue-volume')
    expect(volume).not.toBeNull()
    expect(volume?.value).toBe('100')
    // Изменение принимается локально на input, IPC уходит на change.
    volume!.value = '40'
    volume!.dispatchEvent(new Event('input'))
    await flush()
    expect(saveCalls()).toHaveLength(0)
    volume!.dispatchEvent(new Event('change'))
    await flush()
    expect(saveCalls()).toHaveLength(1)
    expect(saveCalls()[0][1].settings.background_input.volume_percent).toBe(40)
    // Сигналы правкой громкости не затрагиваются.
    expect(saveCalls()[0][1].settings.background_input.ready).toEqual({ enabled: false, path: null, display_name: null })
  })

  it('sends no stale path when the volume changes after a reset before the settings event', async () => {
    // Сброс уже удалил managed-копию на backend, а settings-changed ещё не
    // пришёл: правка громкости должна уйти с фактическим состоянием (без
    // пути), а не с путём удалённой копии.
    const { host } = await mountPanel(labSettings({
      ready: { enabled: true, path: 'sounds/background-input/ready-1a2b3c4d5e6f7a8b.wav', display_name: 'ready.wav' },
    }))
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Restore the built-in sound"]')?.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith(LAB_RESET_SOUND_COMMAND, { cue: 'ready' })
    const volume = host.querySelector<HTMLInputElement>('#lab-cue-volume')
    volume!.value = '40'
    volume!.dispatchEvent(new Event('input'))
    volume!.dispatchEvent(new Event('change'))
    await flush()
    expect(saveCalls()).toHaveLength(1)
    const payload = saveCalls()[0][1].settings.background_input
    expect(payload.volume_percent).toBe(40)
    expect(payload.ready).toEqual({ enabled: true, path: null, display_name: null })
  })

  it('sends the new managed path when the volume changes after a pick before the settings event', async () => {
    // Выбор файла уже сохранил новую копию и освободил прежнюю: правка
    // громкости без settings-changed уходит с фактическим путём копии.
    openMock.mockResolvedValue('C:\\Sounds\\ready.wav')
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_PICK_SOUND_COMMAND) return 'sounds/background-input/ready-9c8d7e6f5a4b3c2d.wav'
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings({
      ready: { enabled: true, path: 'sounds/background-input/ready-1a2b3c4d5e6f7a8b.wav', display_name: 'ready.wav' },
    }))
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('.lab-cue-file')?.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith(LAB_PICK_SOUND_COMMAND, { cue: 'ready', path: 'C:\\Sounds\\ready.wav' })
    const volume = host.querySelector<HTMLInputElement>('#lab-cue-volume')
    volume!.value = '55'
    volume!.dispatchEvent(new Event('input'))
    volume!.dispatchEvent(new Event('change'))
    await flush()
    expect(saveCalls()).toHaveLength(1)
    const payload = saveCalls()[0][1].settings.background_input
    expect(payload.volume_percent).toBe(55)
    expect(payload.ready).toEqual({
      enabled: true,
      path: 'sounds/background-input/ready-9c8d7e6f5a4b3c2d.wav',
      display_name: 'ready.wav',
    })
  })

  it('keeps the reset selection when a toggle is saved before the settings event', async () => {
    const { host } = await mountPanel(labSettings({
      ready: { enabled: true, path: 'sounds/background-input/ready-1a2b3c4d5e6f7a8b.wav', display_name: 'ready.wav' },
    }))
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Restore the built-in sound"]')?.click()
    await flush()
    cueRoot(host, 'done').querySelector<HTMLInputElement>('input[type=checkbox]')?.click()
    await flush()
    expect(saveCalls()).toHaveLength(1)
    const payload = saveCalls()[0][1].settings.background_input
    // Сброшенный сигнал не воскресает, включение done применено.
    expect(payload.ready).toEqual({ enabled: true, path: null, display_name: null })
    expect(payload.done.enabled).toBe(true)
  })

  it('accepts continuous dragging locally and saves once on change', async () => {
    const { host } = await mountPanel(labSettings())
    const volume = host.querySelector<HTMLInputElement>('#lab-cue-volume')
    for (const value of ['80', '60', '40']) {
      volume!.value = value
      volume!.dispatchEvent(new Event('input'))
      await flush()
      // Ползунок не отключается во время перетаскивания, процент виден
      // сразу, IPC ещё нет.
      expect(volume!.disabled).toBe(false)
      expect(host.querySelector<HTMLElement>('.lab-volume-value')?.textContent).toBe(`${value}%`)
      expect(saveCalls()).toHaveLength(0)
    }
    volume!.dispatchEvent(new Event('change'))
    await flush()
    expect(saveCalls()).toHaveLength(1)
    expect(saveCalls()[0][1].settings.background_input.volume_percent).toBe(40)
  })

  it('keeps the slider enabled and saves on each committed step during keyboard navigation', async () => {
    const { host } = await mountPanel(labSettings())
    const volume = host.querySelector<HTMLInputElement>('#lab-cue-volume')
    // Клавиатурный шаг: каждое нажатие даёт пару input -> change.
    volume!.value = '95'
    volume!.dispatchEvent(new Event('input'))
    // Между input и change ползунок активен, IPC ещё не было.
    expect(volume!.disabled).toBe(false)
    expect(saveCalls()).toHaveLength(0)
    volume!.dispatchEvent(new Event('change'))
    await flush()
    expect(saveCalls()).toHaveLength(1)
    expect(saveCalls()[0][1].settings.background_input.volume_percent).toBe(95)

    volume!.value = '90'
    volume!.dispatchEvent(new Event('input'))
    volume!.dispatchEvent(new Event('change'))
    await flush()
    expect(volume!.disabled).toBe(false)
    expect(saveCalls()).toHaveLength(2)
    expect(saveCalls()[1][1].settings.background_input.volume_percent).toBe(90)
  })

  it('rolls the volume draft back to the confirmed value when the save fails', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === SAVE_LAB_SETTINGS_COMMAND) throw 'ipc down'
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings())
    const volume = host.querySelector<HTMLInputElement>('#lab-cue-volume')
    volume!.value = '30'
    volume!.dispatchEvent(new Event('input'))
    volume!.dispatchEvent(new Event('change'))
    await flush()
    expect(host.querySelector<HTMLElement>('.ui-notice')?.textContent).toContain('Failed to save Labs settings')
    // Локальное значение и ползунок возвращаются к подтверждённым 100%.
    expect(host.querySelector<HTMLElement>('.lab-volume-value')?.textContent).toBe('100%')
    expect(volume!.value).toBe('100')
  })

  it('stops the preview playback when Lab is hidden', async () => {
    const { host, active } = await mountPanel(labSettings())
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_PREVIEW_SOUND_COMMAND) await new Promise(() => {})
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Preview"]')?.click()
    await flush()
    active.value = false
    await flush()
    expect(invokeMock).toHaveBeenCalledWith(LAB_STOP_PREVIEW_COMMAND)
  })

  it('keeps a failure raised while hidden and shows it on the next visit to Lab', async () => {
    const { host, active } = await mountPanel(labSettings())
    // Пользователь в редакторе: событие приходит при inactive.
    active.value = false
    await flush()
    listeners.get(LAB_SOUND_FAILED_EVENT)?.({
      payload: { session_id: 1, cue: 'ready', code: 'file_unreadable' },
    })
    await flush()
    active.value = true
    await flush()
    const notice = host.querySelector<HTMLElement>('[role="status"]')
    expect(notice).not.toBeNull()
    expect(notice?.textContent).toContain('Input start')
    expect(notice?.textContent).toContain('the file cannot be read')
  })

  it('shows a session cue failure for a valid payload and clears it after the cue is fixed', async () => {
    const { host } = await mountPanel(labSettings({
      done: { enabled: true, path: 'sounds/background-input/done-1a2b3c4d5e6f7a8b.mp3', display_name: 'done.mp3' },
    }))
    listeners.get(LAB_SOUND_FAILED_EVENT)?.({
      payload: { session_id: 3, cue: 'done', code: 'file_unreadable' },
    })
    await flush()
    const notice = host.querySelector<HTMLElement>('[role="status"]')
    expect(notice?.textContent).toContain('Input end')
    expect(notice?.textContent).toContain('the file cannot be read')

    // Некорректный payload игнорируется: сообщение не меняется.
    notice!.textContent = 'sentinel'
    listeners.get(LAB_SOUND_FAILED_EVENT)?.({ payload: { cue: 'ready' } })
    await flush()
    expect(host.querySelector<HTMLElement>('[role="status"]')?.textContent).toContain('sentinel')

    // Исправление сигнала (новый файл) убирает сохранённую ошибку.
    openMock.mockResolvedValue('C:\\Sounds\\fixed.mp3')
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_PICK_SOUND_COMMAND) return 'sounds/background-input/done-9c8d7e6f5a4b3c2d.mp3'
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    cueRoot(host, 'done').querySelector<HTMLButtonElement>('.lab-cue-file')?.click()
    await flush()
    expect(host.querySelector('[role="status"]')).toBeNull()
    expect(invokeMock).toHaveBeenCalledWith(LAB_PICK_SOUND_COMMAND, { cue: 'done', path: 'C:\\Sounds\\fixed.mp3' })
  })

  it('stops the preview playback when the panel unmounts', async () => {
    const { host } = await mountPanel(labSettings())
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_PREVIEW_SOUND_COMMAND) await new Promise(() => {})
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    cueRoot(host, 'ready').querySelector<HTMLButtonElement>('button[aria-label="Preview"]')?.click()
    await flush()
    invokeMock.mockClear()
    for (const app of mounted.splice(0)) app.unmount()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith(LAB_STOP_PREVIEW_COMMAND)
  })

  // ── Занять очередь в разговоре (TASK-131) ──

  function turnTakingRoot(host: HTMLElement): HTMLElement {
    const root = host.querySelector<HTMLElement>('[data-lab-section="turn-taking"]')
    expect(root, 'turn-taking section').not.toBeNull()
    return root as HTMLElement
  }

  it('renders the turn-taking section disabled and without a file by default', async () => {
    const { host } = await mountPanel(labSettings())
    const root = turnTakingRoot(host)
    expect(root.querySelector<HTMLInputElement>('.ui-choice-input')?.checked).toBe(false)
    expect(root.querySelector<HTMLElement>('.lab-cue-file-name')?.textContent).toBe('No file selected')
    // Без файла недоступны и прослушивание, и сброс: встроенного звука нет.
    expect(root.querySelector<HTMLButtonElement>('button[aria-label="Preview"]')?.disabled).toBe(true)
    expect(root.querySelector<HTMLButtonElement>('button[aria-label="Remove the file"]')?.disabled).toBe(true)
    expect(saveCalls()).toHaveLength(0)
  })

  it('shows the actual turn-taking assignments as keys', async () => {
    const { host } = await mountPanel(labSettings(), {
      hotkeys: {
        no_focus_capture: { modifiers: ['ctrl', 'shift'], key: 'F8', enabled: true },
        turn_taking: { modifiers: ['ctrl', 'shift'], key: 'F9', enabled: true },
        turn_taking_local: { modifiers: ['alt'], key: 'T', enabled: true },
      } as AppSettingsDto['hotkeys'],
      intercept: interceptSettings({
        bindings: [
          { key: 'NUMPAD0', action: 'no_focus_capture' },
          { key: 'NUMPAD5', action: 'turn_taking' },
        ],
      }),
    })
    const hotkeys = turnTakingRoot(host).querySelector<HTMLElement>(
      '[data-lab-assignment="turn-taking-hotkeys"]',
    )
    expect([...hotkeys!.querySelectorAll<HTMLElement>('.lab-key')].map(el => el.textContent)).toEqual([
      'Ctrl',
      'Shift',
      'F9',
    ])
    const interceptGroup = turnTakingRoot(host).querySelector<HTMLElement>(
      '[data-lab-assignment="turn-taking-intercept"]',
    )
    expect([...interceptGroup!.querySelectorAll<HTMLElement>('.lab-key')].map(el => el.textContent)).toEqual([
      'NUMPAD5',
    ])
    const localHotkeys = turnTakingRoot(host).querySelector<HTMLElement>(
      '[data-lab-assignment="turn-taking-local-hotkeys"]',
    )
    expect([...localHotkeys!.querySelectorAll<HTMLElement>('.lab-key')].map(el => el.textContent)).toEqual([
      'Alt',
      'T',
    ])
  })

  it('saves the turn-taking switch without touching the cue section', async () => {
    const { host } = await mountPanel(labSettings())
    turnTakingRoot(host).querySelector<HTMLInputElement>('input[type=checkbox]')?.click()
    await flush()
    expect(saveCalls()).toHaveLength(1)
    expect(saveCalls()[0][1].settings.turn_taking.enabled).toBe(true)
    // Сигналы фонового ввода правкой не затрагиваются.
    expect(saveCalls()[0][1].settings.background_input).toEqual(labSettings().background_input)
  })

  it('picks the turn-taking clip through the dedicated command and shows the original name', async () => {
    openMock.mockResolvedValue('C:\\Sounds\\one-sec.mp3')
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_TURN_TAKING_PICK_SOUND_COMMAND)
        return 'sounds/background-input/turn-taking-1a2b3c4d5e6f7a8b.mp3'
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings())
    turnTakingRoot(host).querySelector<HTMLButtonElement>('.lab-cue-file')?.click()
    await flush()
    expect(openMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).toHaveBeenCalledWith(LAB_TURN_TAKING_PICK_SOUND_COMMAND, {
      path: 'C:\\Sounds\\one-sec.mp3',
    })
    expect(saveCalls()).toHaveLength(0)
    const field = turnTakingRoot(host).querySelector<HTMLElement>('.lab-cue-file')
    expect(field?.querySelector<HTMLElement>('.lab-cue-file-name')?.textContent).toBe('one-sec.mp3')
    expect(field?.getAttribute('title')).toContain('sounds/background-input/turn-taking-1a2b3c4d5e6f7a8b.mp3')
    expect(turnTakingRoot(host).querySelector<HTMLButtonElement>('button[aria-label="Remove the file"]')?.disabled).toBe(false)
    expect(turnTakingRoot(host).querySelector<HTMLButtonElement>('button[aria-label="Preview"]')?.disabled).toBe(false)
  })

  it('keeps the previous turn-taking clip when the pick fails and reports the error', async () => {
    openMock.mockResolvedValue('C:\\Sounds\\broken.wav')
    const { host, settings } = await mountPanel(labSettings({}, {
      enabled: true,
      path: 'sounds/background-input/turn-taking-1a2b3c4d5e6f7a8b.wav',
      display_name: 'one-sec.mp3',
    }))
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_TURN_TAKING_PICK_SOUND_COMMAND) throw 'lab_sound_file_unreadable'
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    turnTakingRoot(host).querySelector<HTMLButtonElement>('.lab-cue-file')?.click()
    await flush()
    const notice = host.querySelector<HTMLElement>('.ui-notice')
    expect(notice?.textContent).toContain('Failed to pick the clip')
    expect(notice?.textContent).toContain('the file cannot be read')
    expect(notice?.textContent).not.toContain('lab_sound_file_unreadable')
    // Предыдущий выбор остаётся подтверждённым состоянием панели.
    expect(settings.value.lab?.turn_taking.display_name).toBe('one-sec.mp3')
  })

  it('removes the turn-taking clip through the dedicated command and stops the preview', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_TURN_TAKING_PREVIEW_SOUND_COMMAND) await new Promise(() => {})
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings({}, {
      enabled: true,
      path: 'sounds/background-input/turn-taking-1a2b3c4d5e6f7a8b.wav',
      display_name: 'one-sec.mp3',
    }))
    turnTakingRoot(host).querySelector<HTMLButtonElement>('button[aria-label="Preview"]')?.click()
    await flush()
    expect(stopCalls()).toBe(0)

    turnTakingRoot(host).querySelector<HTMLButtonElement>('button[aria-label="Remove the file"]')?.click()
    await flush()
    expect(stopCalls()).toBe(1)
    expect(invokeMock).toHaveBeenCalledWith(LAB_TURN_TAKING_RESET_SOUND_COMMAND)
    expect(turnTakingRoot(host).querySelector<HTMLElement>('.lab-cue-file-name')?.textContent).toBe('No file selected')
  })

  it('previews the turn-taking clip only after a file is picked and reports a localized failure', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_TURN_TAKING_PREVIEW_SOUND_COMMAND) throw 'lab_sound_virtual_mic_conflict'
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings({}, {
      enabled: true,
      path: 'sounds/background-input/turn-taking-1a2b3c4d5e6f7a8b.wav',
      display_name: 'one-sec.mp3',
    }))
    const preview = turnTakingRoot(host).querySelector<HTMLButtonElement>('button[aria-label="Preview"]')
    expect(preview?.disabled).toBe(false)
    preview?.click()
    await flush()
    const notice = host.querySelector<HTMLElement>('.ui-notice')
    expect(notice?.textContent).toContain('Failed to play the sound')
    expect(notice?.textContent).toContain('the local output matches the virtual microphone')
    expect(notice?.textContent).not.toContain('lab_sound_virtual_mic_conflict')
  })

  it('carries the turn-taking selection into the next regular save', async () => {
    // После выбора клипа правка переключателя сигнала уходит с фактическим
    // состоянием turn_taking, а не с устаревшим пустым.
    openMock.mockResolvedValue('C:\\Sounds\\one-sec.mp3')
    invokeMock.mockImplementation(async (command: string) => {
      if (command === LAB_TURN_TAKING_PICK_SOUND_COMMAND)
        return 'sounds/background-input/turn-taking-9c8d7e6f5a4b3c2d.wav'
      if (command === 'get_intercept_settings') return interceptSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings({}, {
      enabled: true,
      path: 'sounds/background-input/turn-taking-1a2b3c4d5e6f7a8b.wav',
      display_name: 'one-sec.mp3',
    }))
    turnTakingRoot(host).querySelector<HTMLButtonElement>('.lab-cue-file')?.click()
    await flush()
    cueRoot(host, 'ready').querySelector<HTMLInputElement>('input[type=checkbox]')?.click()
    await flush()
    expect(saveCalls()).toHaveLength(1)
    const payload = saveCalls()[0][1].settings
    expect(payload.background_input.ready.enabled).toBe(true)
    expect(payload.turn_taking).toEqual({
      enabled: true,
      path: 'sounds/background-input/turn-taking-9c8d7e6f5a4b3c2d.wav',
      display_name: 'one-sec.mp3',
    })
  })

  it.each([
    [true, false, false],
    [true, true, true],
    [false, false, false],
  ])('keeps the speech route hint independent of output switches (%s, %s, %s)', async (speaker, mic, vban) => {
    const { host } = await mountPanel(labSettings(), {
      audio: {
        speaker_enabled: speaker,
        virtual_mic_enabled: mic,
        vban: { enabled: vban },
      } as AppSettingsDto['audio'],
    })
    const route = turnTakingRoot(host).querySelector<HTMLElement>('[data-lab-route="turn-taking"]')
    expect(route?.textContent?.trim()).toBe('The signal plays through the outputs enabled in Audio.')
  })

  // ── Push-to-Talk (ROADMAP-153) ──

  function pttRoot(host: HTMLElement): HTMLElement {
    const root = host.querySelector<HTMLElement>('[data-lab-section="virtual-ptt"]')
    expect(root, 'virtual-ptt section').not.toBeNull()
    return root as HTMLElement
  }

  function pttControls(host: HTMLElement): HTMLElement {
    const root = pttRoot(host).querySelector<HTMLElement>('[data-lab-ptt-controls]')
    expect(root, 'ptt controls').not.toBeNull()
    return root as HTMLElement
  }

  /** Состояние контроллера: тест управляет им вручную событием, как
   * настоящий backend. */
  function emitPttState(state: Partial<VirtualPttStateDto>) {
    listeners.get(VIRTUAL_PTT_STATE_EVENT)?.({
      payload: {
        enabled: false,
        key_configured: false,
        pressed: false,
        manual_hold: false,
        active_sources: 0,
        release_pending: false,
        release_delay_ms: 200,
        unreleased_keys: false,
        last_error: null,
        ...state,
      },
    })
  }

  it('renders the virtual-ptt section disabled and unassigned by default', async () => {
    const { host } = await mountPanel(labSettings())
    const root = pttRoot(host)
    expect(root.querySelector<HTMLInputElement>('[data-lab-ptt-controls] .ui-choice-input')?.checked).toBe(false)
    expect(root.querySelector<HTMLElement>('[data-lab-ptt-key-field]')?.textContent?.trim()).toBe('No key assigned')
    // Очистка недоступна без назначенной клавиши, как и запись при скрытой панели.
    expect(root.querySelector<HTMLButtonElement>('button[aria-label="Clear the key"]')?.disabled).toBe(true)
    expect(root.querySelector<HTMLInputElement>('#lab-ptt-delay.ui-input')?.value).toBe('200')
    expect(root.querySelector<HTMLLabelElement>('label[for="lab-ptt-delay"]')?.control)
      .toBe(root.querySelector('#lab-ptt-delay'))
    expect(root.querySelectorAll('.lab-ptt-key svg.lucide-keyboard')).toHaveLength(1)
    expect(saveCalls()).toHaveLength(0)
  })

  it('shows the main-window toggle_virtual_ptt assignment as keys', async () => {
    const { host } = await mountPanel(labSettings(), {
      hotkeys: {
        no_focus_capture: { modifiers: ['ctrl', 'shift'], key: 'F8', enabled: true },
        editor: {
          toggle_virtual_ptt: { modifiers: ['ctrl'], key: 'P', enabled: true },
        },
      } as AppSettingsDto['hotkeys'],
    })
    const group = pttRoot(host).querySelector<HTMLElement>('[data-lab-assignment="ptt-local-hotkeys"]')
    expect([...group!.querySelectorAll<HTMLElement>('.lab-key')].map(el => el.textContent)).toEqual([
      'Ctrl',
      'P',
    ])
    expect(group?.textContent).not.toContain('Disabled')

    // Выключенное сочетание показывается приглушённым с пометкой.
    const { host: offHost } = await mountPanel(labSettings(), {
      hotkeys: {
        no_focus_capture: { modifiers: ['ctrl', 'shift'], key: 'F8', enabled: true },
        editor: {
          toggle_virtual_ptt: { modifiers: ['ctrl'], key: 'P', enabled: false },
        },
      } as AppSettingsDto['hotkeys'],
    })
    const offGroup = offHost.querySelector<HTMLElement>('[data-lab-assignment="ptt-local-hotkeys"]')
    expect(offGroup?.querySelector('.lab-keys')?.classList.contains('lab-keys--disabled')).toBe(true)
    expect(offGroup?.textContent).toContain('Disabled')
  })

  it('saves the virtual-ptt switch and keeps the other Lab sections intact', async () => {
    const { host } = await mountPanel(labSettings({}, {
      enabled: true,
      path: 'sounds/background-input/turn-taking-1a2b3c4d5e6f7a8b.wav',
      display_name: 'one-sec.mp3',
    }, { hotkey: { modifiers: ['ctrl'], key: 'F13', enabled: true } }))
    pttControls(host).querySelector<HTMLInputElement>('input[type=checkbox]')?.click()
    await flush()
    expect(saveCalls()).toHaveLength(1)
    const payload = saveCalls()[0][1].settings
    // Секция virtual_ptt уходит в payload целиком: включение при сохранённой комбинации.
    expect(payload.virtual_ptt.enabled).toBe(true)
    expect(payload.virtual_ptt.hotkey.key).toBe('F13')
    expect(payload.virtual_ptt.release_delay_ms).toBe(200)
    // Остальные секции не тронуты.
    expect(payload.background_input).toEqual(labSettings().background_input)
    expect(payload.turn_taking.enabled).toBe(true)
    expect(payload.turn_taking.path).toBe('sounds/background-input/turn-taking-1a2b3c4d5e6f7a8b.wav')
  })

  it('carries the virtual-ptt section through a cue edit before the settings event', async () => {
    // Регрессия строителей committed: правка сигнала не должна терять
    // (и тем более обнулять) секцию virtual_ptt в payload.
    const { host } = await mountPanel(labSettings({}, {}, {
      enabled: true,
      hotkey: { modifiers: ['alt'], key: 'F14', enabled: true },
      release_delay_ms: 350,
    }))
    cueRoot(host, 'ready').querySelector<HTMLInputElement>('input[type=checkbox]')?.click()
    await flush()
    expect(saveCalls()).toHaveLength(1)
    expect(saveCalls()[0][1].settings.virtual_ptt).toEqual(pttSettings({
      enabled: true,
      hotkey: { modifiers: ['alt'], key: 'F14', enabled: true },
      release_delay_ms: 350,
    }))
  })

  it('saves the release delay on change, clamped, with a local draft on input', async () => {
    const { host } = await mountPanel(labSettings())
    const delay = pttRoot(host).querySelector<HTMLInputElement>('#lab-ptt-delay')
    expect(delay?.value).toBe('200')
    // Черновик на input: без IPC.
    delay!.value = '450'
    delay!.dispatchEvent(new Event('input'))
    await flush()
    expect(saveCalls()).toHaveLength(0)
    delay!.dispatchEvent(new Event('change'))
    await flush()
    expect(saveCalls()).toHaveLength(1)
    expect(saveCalls()[0][1].settings.virtual_ptt.release_delay_ms).toBe(450)
    // Выход за верхнюю границу зажимается до 2000.
    delay!.value = '50000'
    delay!.dispatchEvent(new Event('input'))
    expect(delay!.value).toBe('2000')
    delay!.dispatchEvent(new Event('change'))
    await flush()
    expect(saveCalls()).toHaveLength(2)
    expect(saveCalls()[1][1].settings.virtual_ptt.release_delay_ms).toBe(2000)
    // Отрицательное значение зажимается до нуля.
    delay!.value = '-20'
    delay!.dispatchEvent(new Event('input'))
    delay!.dispatchEvent(new Event('change'))
    await flush()
    expect(saveCalls()).toHaveLength(3)
    expect(saveCalls()[2][1].settings.virtual_ptt.release_delay_ms).toBe(0)
  })

  it('records the PTT key through the DOM session and saves it', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'get_intercept_settings') return interceptSettings()
      if (command === LAB_GET_VIRTUAL_PTT_STATE_COMMAND) return pttSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings())
    pttControls(host).querySelector<HTMLButtonElement>('button[aria-label="Record the PTT key"]')?.click()
    await flush()
    // Запись идёт в самом поле: флаг записи поднят, глобальные хоткеи
    // не трогаются (комбинация editor-хранимая).
    expect(invokeMock).toHaveBeenCalledWith('set_hotkey_recording', { recording: true })
    expect(invokeMock).not.toHaveBeenCalledWith('unregister_hotkeys')

    // Ctrl+F13: preview на keydown, сохранение на keyup главной клавиши.
    document.dispatchEvent(new KeyboardEvent('keydown', { code: 'F13', ctrlKey: true, bubbles: true }))
    document.dispatchEvent(new KeyboardEvent('keyup', { code: 'F13', ctrlKey: true, bubbles: true }))
    await flush()
    expect(saveCalls()).toHaveLength(1)
    expect(saveCalls()[0][1].settings.virtual_ptt.hotkey).toEqual({
      modifiers: ['ctrl'],
      key: 'F13',
      enabled: true,
    })
    // Флаг записи снят после завершения сеанса.
    expect(invokeMock).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
  })

  it('starts recording from the PTT key label', async () => {
    const { host } = await mountPanel(labSettings())
    const controls = pttControls(host)
    const label = controls.querySelector<HTMLLabelElement>('label[for="lab-ptt-key"]')
    expect(label?.control).toBe(controls.querySelector('[data-lab-ptt-key-field]'))
    label!.click()
    await flush()
    expect(controls.querySelector('[data-lab-ptt-recording]')).not.toBeNull()
  })

  it('records the PTT key from the key field button itself', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'get_intercept_settings') return interceptSettings()
      if (command === LAB_GET_VIRTUAL_PTT_STATE_COMMAND) return pttSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings())
    pttControls(host).querySelector<HTMLButtonElement>('[data-lab-ptt-key-field]')?.click()
    await flush()
    document.dispatchEvent(new KeyboardEvent('keydown', { code: 'KeyX', altKey: true, bubbles: true }))
    document.dispatchEvent(new KeyboardEvent('keyup', { code: 'KeyX', altKey: true, bubbles: true }))
    await flush()
    expect(saveCalls()).toHaveLength(1)
    expect(saveCalls()[0][1].settings.virtual_ptt.hotkey).toEqual({
      modifiers: ['alt'],
      key: 'X',
      enabled: true,
    })
  })

  it('cancels the PTT recording on Escape without saving', async () => {
    const { host } = await mountPanel(labSettings())
    pttControls(host).querySelector<HTMLButtonElement>('button[aria-label="Record the PTT key"]')?.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith('set_hotkey_recording', { recording: true })

    // Escape до фиксации отменяет запись: сохранения нет, флаг записи снят.
    document.dispatchEvent(new KeyboardEvent('keydown', { code: 'Escape', key: 'Escape', bubbles: true }))
    await flush()
    expect(saveCalls()).toHaveLength(0)
    expect(invokeMock).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
    // Поле снова доступно, подсказка записи исчезла.
    expect(pttRoot(host).querySelector('[data-lab-ptt-recording]')).toBeNull()
    const field = pttControls(host).querySelector<HTMLButtonElement>('[data-lab-ptt-key-field]')
    expect(field?.disabled).toBe(false)
    // Повторный запуск записи работает после отмены.
    field?.click()
    await flush()
    expect(pttRoot(host).querySelector('[data-lab-ptt-recording]')).not.toBeNull()
  })

  it('keeps recording when only modifiers are pressed and does not save them', async () => {
    const { host } = await mountPanel(labSettings())
    pttControls(host).querySelector<HTMLButtonElement>('button[aria-label="Record the PTT key"]')?.click()
    await flush()

    // Только модификаторы: предпросмотр меняется, сохранения нет, запись жива.
    document.dispatchEvent(new KeyboardEvent('keydown', { code: 'ControlLeft', ctrlKey: true, bubbles: true }))
    await flush()
    expect(pttRoot(host).querySelector('[data-lab-ptt-recording]')?.textContent).toBe('Ctrl')
    document.dispatchEvent(new KeyboardEvent('keyup', { code: 'ControlLeft', bubbles: true }))
    await flush()
    expect(saveCalls()).toHaveLength(0)
    expect(pttRoot(host).querySelector('[data-lab-ptt-recording]')).not.toBeNull()
    expect(invokeMock).not.toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
  })

  it('cancels the PTT recording on window blur without saving', async () => {
    const { host } = await mountPanel(labSettings())
    pttControls(host).querySelector<HTMLButtonElement>('button[aria-label="Record the PTT key"]')?.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith('set_hotkey_recording', { recording: true })

    window.dispatchEvent(new Event('blur'))
    await flush()
    expect(saveCalls()).toHaveLength(0)
    expect(invokeMock).toHaveBeenCalledWith('set_hotkey_recording', { recording: false })
    expect(pttRoot(host).querySelector('[data-lab-ptt-recording]')).toBeNull()
  })

  it('shows an error and leaves no session when the recording flag fails to raise', async () => {
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === 'get_intercept_settings') return interceptSettings()
      if (command === LAB_GET_VIRTUAL_PTT_STATE_COMMAND) return pttSettings()
      if (command === 'set_hotkey_recording' && (args as { recording: boolean })?.recording) {
        throw new Error('recording flag unavailable')
      }
      return undefined
    })
    const { host } = await mountPanel(labSettings())
    pttControls(host).querySelector<HTMLButtonElement>('button[aria-label="Record the PTT key"]')?.click()
    await flush()
    // Ошибка видна в панельном уведомлении, запись не началась, сохранений нет.
    const notice = host.querySelector<HTMLElement>('.ui-notice')
    expect(notice?.textContent).toContain('recording flag unavailable')
    expect(pttRoot(host).querySelector('[data-lab-ptt-recording]')).toBeNull()
    expect(pttControls(host).querySelector<HTMLButtonElement>('[data-lab-ptt-key-field]')?.disabled).toBe(false)
    expect(saveCalls()).toHaveLength(0)
  })

  it('clears the PTT key through the dedicated control', async () => {
    const { host } = await mountPanel(labSettings({}, {}, {
      enabled: true,
      hotkey: { modifiers: ['shift'], key: 'F15', enabled: true },
    }))
    const clear = pttControls(host).querySelector<HTMLButtonElement>('button[aria-label="Clear the key"]')
    expect(clear?.disabled).toBe(false)
    clear?.click()
    await flush()
    expect(saveCalls()).toHaveLength(1)
    expect(saveCalls()[0][1].settings.virtual_ptt.hotkey).toEqual({
      modifiers: [],
      key: '',
      enabled: false,
    })
    expect(saveCalls()[0][1].settings.virtual_ptt.enabled).toBe(true)
    // Поле возвращается к «Клавиша не назначена», очистка снова недоступна.
    expect(pttControls(host).querySelector<HTMLElement>('[data-lab-ptt-key-field]')?.textContent?.trim()).toBe('No key assigned')
    expect(pttControls(host).querySelector<HTMLButtonElement>('button[aria-label="Clear the key"]')?.disabled).toBe(true)
  })

  it('toggles the manual hold and reflects the controller state', async () => {
    const { host } = await mountPanel(labSettings({}, {}, {
      enabled: true,
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    // Состояние приходит событием и при скрытой панели тоже.
    expect(invokeMock).toHaveBeenCalledWith(LAB_GET_VIRTUAL_PTT_STATE_COMMAND)
    const stateLine = pttRoot(host).querySelector<HTMLElement>('[data-lab-ptt-state]')
    expect(stateLine?.textContent?.trim()).toBe('Key released')
    const holdBtn = pttRoot(host).querySelector<HTMLButtonElement>('[data-lab-ptt-hold] button')
    expect(holdBtn?.disabled).toBe(false)
    holdBtn?.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith(LAB_SET_VIRTUAL_PTT_HOLD_COMMAND, { hold: true })
    // Backend подтвердил удержание событием состояния.
    emitPttState({ enabled: true, key_configured: true, manual_hold: true, pressed: true })
    await flush()
    expect(holdBtn?.getAttribute('aria-pressed')).toBe('true')
    expect(holdBtn?.classList.contains('lab-ptt-hold-btn--active')).toBe(true)
    expect(stateLine?.textContent?.trim()).toBe('Key held down')
    // Повторное нажатие снимает удержание.
    holdBtn?.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith(LAB_SET_VIRTUAL_PTT_HOLD_COMMAND, { hold: false })
  })

  it('allows manual hold with the mode off, requires a key and localizes refusals', async () => {
    // Режим выключен, ручная проверка доступна.
    const { host } = await mountPanel(labSettings({}, {}, {
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    const holdBtn = pttRoot(host).querySelector<HTMLButtonElement>('[data-lab-ptt-hold] button')
    expect(holdBtn?.disabled).toBe(false)

    // Режим включён, клавиши нет: тоже недоступен.
    const { host: enabledHost } = await mountPanel(labSettings({}, {}, { enabled: true }))
    const enabledBtn = pttRoot(enabledHost).querySelector<HTMLButtonElement>('[data-lab-ptt-hold] button')
    expect(enabledBtn?.disabled).toBe(true)

    // Отказ backend'а при рассинхронизации (клавишу убрали между кликом и
    // командой) локализуется стабильным кодом без raw-текста.
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'get_intercept_settings') return interceptSettings()
      if (command === LAB_GET_VIRTUAL_PTT_STATE_COMMAND) return pttSettings({ enabled: true })
      if (command === LAB_SET_VIRTUAL_PTT_HOLD_COMMAND) throw 'virtual_ptt_no_key'
      return undefined
    })
    const { host: readyHost } = await mountPanel(labSettings({}, {}, {
      enabled: true,
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    const readyBtn = pttRoot(readyHost).querySelector<HTMLButtonElement>('[data-lab-ptt-hold] button')
    expect(readyBtn?.disabled).toBe(false)
    readyBtn?.click()
    await flush()
    const notice = readyHost.querySelector<HTMLElement>('.ui-notice')
    expect(notice?.textContent).toContain('no PTT key is assigned')
    expect(notice?.textContent).not.toContain('virtual_ptt_no_key')
  })

  it('keeps the hold button available for release while a hold survives', async () => {
    // Страховка review-110 №4: если ручное удержание ещё активно (рассинхрон
    // после выключения режима или снятия клавиши), кнопка отпускает его,
    // а не блокируется выключенным режимом.
    const { host } = await mountPanel(labSettings({}, {}, {
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    emitPttState({ enabled: false, key_configured: false, manual_hold: true, pressed: true })
    await flush()
    const holdBtn = pttRoot(host).querySelector<HTMLButtonElement>('[data-lab-ptt-hold] button')
    expect(holdBtn?.disabled).toBe(false)
    expect(holdBtn?.getAttribute('aria-pressed')).toBe('true')
    holdBtn?.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith(LAB_SET_VIRTUAL_PTT_HOLD_COMMAND, { hold: false })
  })

  it('reflects the backend release when the mode is switched off while held', async () => {
    // Выключение из Lab или локальным хоткеем: backend снимает ручное
    // удержание и отпускает клавишу; события состояния и settings-changed
    // возвращают кнопку в неактивное и недоступное состояние.
    const { host, settings } = await mountPanel(labSettings({}, {}, {
      enabled: true,
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    emitPttState({ enabled: true, key_configured: true, manual_hold: true, pressed: true })
    await flush()
    const holdBtn = pttRoot(host).querySelector<HTMLButtonElement>('[data-lab-ptt-hold] button')
    const stateLine = pttRoot(host).querySelector<HTMLElement>('[data-lab-ptt-state]')
    expect(holdBtn?.classList.contains('lab-ptt-hold-btn--active')).toBe(true)
    expect(stateLine?.textContent?.trim()).toBe('Key held down')

    // settings-changed после выключения плюс событие состояния: удержание
    // снято, клавиша отпущена.
    settings.value = {
      ...settings.value,
      lab: labSettings({}, {}, {
        enabled: false,
        hotkey: { modifiers: [], key: 'F13', enabled: true },
      }),
    } as AppSettingsDto
    emitPttState({ enabled: false, key_configured: true, manual_hold: false, pressed: false })
    await flush()
    expect(holdBtn?.classList.contains('lab-ptt-hold-btn--active')).toBe(false)
    expect(holdBtn?.getAttribute('aria-pressed')).toBe('false')
    expect(holdBtn?.disabled).toBe(false)
    expect(stateLine?.textContent?.trim()).toBe('Key released')
  })

  it('plays the manual test sound only during the manual hold without changing it', async () => {
    const { host } = await mountPanel(labSettings({}, {}, {
      enabled: true,
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    const sound = pttRoot(host).querySelector<HTMLButtonElement>('[data-lab-ptt-test-sound]')
    // Без ручного удержания звук недоступен.
    expect(sound?.disabled).toBe(true)

    emitPttState({ enabled: true, key_configured: true, manual_hold: true, pressed: false })
    await flush()
    expect(sound?.disabled).toBe(true)
    expect(pttRoot(host).querySelector<HTMLButtonElement>('[data-lab-ptt-hold] button')?.disabled).toBe(false)

    emitPttState({ enabled: true, key_configured: true, manual_hold: true, pressed: true })
    await flush()
    expect(sound?.disabled).toBe(false)
    sound?.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith(LAB_PLAY_PTT_TEST_SOUND_COMMAND, { auto: false })
    // Звук не меняет удержание: команда hold не отправляется.
    expect(invokeMock).not.toHaveBeenCalledWith(LAB_SET_VIRTUAL_PTT_HOLD_COMMAND, { hold: false })
    // После завершения команды кнопка снова доступна (удержание живо).
    expect(sound?.disabled).toBe(false)
  })

  it('allows the automatic check with a free assigned key regardless of mode', async () => {
    const { host } = await mountPanel(labSettings({}, {}, {
      enabled: true,
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    const check = pttRoot(host).querySelector<HTMLButtonElement>('[data-lab-ptt-auto-check]')
    // Включённый режим с назначенной свободной клавишей.
    expect(check?.disabled).toBe(false)
    // Ручное удержание мешает проверить новое нажатие.
    emitPttState({ enabled: true, key_configured: true, manual_hold: true, pressed: true })
    await flush()
    expect(check?.disabled).toBe(true)
    // Уже зажатая клавиша (боевые источники, окно задержки) — тоже.
    emitPttState({ enabled: true, key_configured: true, pressed: true })
    await flush()
    expect(check?.disabled).toBe(true)
    // Свободная клавиша: доступна, клик уходит в команду auto.
    emitPttState({ enabled: true, key_configured: true })
    await flush()
    expect(check?.disabled).toBe(false)
    check?.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith(LAB_PLAY_PTT_TEST_SOUND_COMMAND, { auto: true })

    // Режим выключен при назначенной клавише.
    const { host: offHost } = await mountPanel(labSettings({}, {}, {
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    expect(pttRoot(offHost).querySelector<HTMLButtonElement>('[data-lab-ptt-auto-check]')?.disabled).toBe(false)

    // Клавиши нет.
    const { host: noKeyHost } = await mountPanel(labSettings({}, {}, { enabled: true }))
    expect(pttRoot(noKeyHost).querySelector<HTMLButtonElement>('[data-lab-ptt-auto-check]')?.disabled).toBe(true)
  })

  it('blocks both test buttons while a test is running and releases them after', async () => {
    // Каждая команда теста ждёт своего разрешения: busy видно в UI.
    const pending: Array<{ resolve: () => void }> = []
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'get_intercept_settings') return interceptSettings()
      if (command === LAB_GET_VIRTUAL_PTT_STATE_COMMAND) return pttSettings({
        enabled: true,
        hotkey: { modifiers: [], key: 'F13', enabled: true },
      })
      if (command === LAB_PLAY_PTT_TEST_SOUND_COMMAND) {
        return new Promise<void>((resolve) => pending.push({ resolve }))
      }
      return undefined
    })
    const { host } = await mountPanel(labSettings({}, {}, {
      enabled: true,
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    const check = pttRoot(host).querySelector<HTMLButtonElement>('[data-lab-ptt-auto-check]')
    const sound = pttRoot(host).querySelector<HTMLButtonElement>('[data-lab-ptt-test-sound]')
    check?.click()
    await flush()
    expect(check?.disabled).toBe(true)
    expect(sound?.disabled).toBe(true)
    // Повторный запуск во время теста не уходит в IPC.
    check?.click()
    await flush()
    const testCalls = invokeMock.mock.calls.filter(
      ([name]) => name === LAB_PLAY_PTT_TEST_SOUND_COMMAND,
    )
    expect(testCalls).toHaveLength(1)
    pending[0]!.resolve()
    await flush()
    expect(check?.disabled).toBe(false)

    // Ручной звук делит тот же слот.
    emitPttState({ enabled: true, key_configured: true, manual_hold: true, pressed: true })
    await flush()
    expect(sound?.disabled).toBe(false)
    sound?.click()
    await flush()
    expect(sound?.disabled).toBe(true)
    pending[1]!.resolve()
    await flush()
    expect(sound?.disabled).toBe(false)
  })

  it('localizes the stable refusals of the test sound without raw codes', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'get_intercept_settings') return interceptSettings()
      if (command === LAB_GET_VIRTUAL_PTT_STATE_COMMAND) return pttSettings({
        enabled: true,
        hotkey: { modifiers: [], key: 'F13', enabled: true },
      })
      // Рассинхрон: клавишу зажали боевые источники между отрисовкой и кликом.
      if (command === LAB_PLAY_PTT_TEST_SOUND_COMMAND) throw 'virtual_ptt_key_busy'
      return undefined
    })
    const { host } = await mountPanel(labSettings({}, {}, {
      enabled: true,
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    const check = pttRoot(host).querySelector<HTMLButtonElement>('[data-lab-ptt-auto-check]')
    check?.click()
    await flush()
    const notice = host.querySelector<HTMLElement>('.ui-notice')
    expect(notice?.textContent).toContain('The PTT key is currently held down')
    expect(notice?.textContent).not.toContain('virtual_ptt_key_busy')

    invokeMock.mockRejectedValueOnce('lab_ptt_mic_failed')
    check?.click()
    await flush()
    expect(host.querySelector('.ui-notice')?.textContent).toContain('Could not play sound through the virtual microphone')

    // Незнакомая ошибка — общий ключ с деталем; busy снят, повтор возможен.
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'get_intercept_settings') return interceptSettings()
      if (command === LAB_GET_VIRTUAL_PTT_STATE_COMMAND) return pttSettings({
        enabled: true,
        hotkey: { modifiers: [], key: 'F13', enabled: true },
      })
      if (command === LAB_PLAY_PTT_TEST_SOUND_COMMAND) throw new Error('device gone')
      return undefined
    })
    check?.click()
    await flush()
    expect(host.querySelector<HTMLElement>('.ui-notice')?.textContent).toContain('device gone')
  })

  it('shows the last SendInput failure from the state event and clears it on recovery', async () => {
    const { host } = await mountPanel(labSettings({}, {}, {
      enabled: true,
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    emitPttState({
      enabled: true,
      key_configured: true,
      pressed: false,
      last_error: 'PTT: SendInput delivered 1 of 2 events (the target window may run with elevated rights)',
    })
    await flush()
    const errorLine = pttRoot(host).querySelector<HTMLElement>('[data-lab-ptt-error]')
    expect(errorLine?.textContent).toContain('the target window may run with elevated rights')
    // Успешное нажатие очищает ошибку: строка исчезает.
    emitPttState({ enabled: true, key_configured: true, pressed: true, last_error: null })
    await flush()
    expect(pttRoot(host).querySelector('[data-lab-ptt-error]')).toBeNull()
  })

  it('warns about the indeterminate key state even without last_error and clears it on recovery', async () => {
    // Review-110 №5: частично доставленный батч отпускания оставляет долг
    // неотпущенных клавиш; предупреждение показывается и без last_error.
    const { host } = await mountPanel(labSettings({}, {}, {
      enabled: true,
      hotkey: { modifiers: [], key: 'F13', enabled: true },
    }))
    emitPttState({ enabled: true, key_configured: true, pressed: false, unreleased_keys: true })
    await flush()
    const warning = pttRoot(host).querySelector<HTMLElement>('[data-lab-ptt-warning]')
    expect(warning).not.toBeNull()
    expect(warning?.textContent).toContain('The key may remain down in the system')
    // last_error отсутствует — строка ошибки не показывается, предупреждение самостоятельное.
    expect(pttRoot(host).querySelector('[data-lab-ptt-error]')).toBeNull()

    // Ошибка и долг одновременно: обе строки видны.
    emitPttState({
      enabled: true,
      key_configured: true,
      unreleased_keys: true,
      last_error: 'PTT: SendInput delivered 1 of 2 events (the target window may run with elevated rights)',
    })
    await flush()
    expect(pttRoot(host).querySelector('[data-lab-ptt-error]')).not.toBeNull()
    expect(pttRoot(host).querySelector('[data-lab-ptt-warning]')).not.toBeNull()

    // Подтверждённое отпускание снимает долг: предупреждение исчезает,
    // сохранённая ошибка остаётся, пока успешное нажатие её не очистит.
    emitPttState({
      enabled: true,
      key_configured: true,
      unreleased_keys: false,
      last_error: 'PTT: SendInput delivered 1 of 2 events (the target window may run with elevated rights)',
    })
    await flush()
    expect(pttRoot(host).querySelector('[data-lab-ptt-warning]')).toBeNull()
    expect(pttRoot(host).querySelector('[data-lab-ptt-error]')).not.toBeNull()
  })

  it('rolls the delay draft back to the confirmed value when the save fails', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === SAVE_LAB_SETTINGS_COMMAND) throw 'ipc down'
      if (command === 'get_intercept_settings') return interceptSettings()
      if (command === LAB_GET_VIRTUAL_PTT_STATE_COMMAND) return pttSettings()
      return undefined
    })
    const { host } = await mountPanel(labSettings())
    const delay = pttRoot(host).querySelector<HTMLInputElement>('#lab-ptt-delay')
    delay!.value = '700'
    delay!.dispatchEvent(new Event('input'))
    delay!.dispatchEvent(new Event('change'))
    await flush()
    expect(host.querySelector<HTMLElement>('.ui-notice')?.textContent).toContain('Failed to save Labs settings')
    // Черновик сброшен, поле возвращается к подтверждённым 200 мс.
    expect(delay!.value).toBe('200')
  })
})

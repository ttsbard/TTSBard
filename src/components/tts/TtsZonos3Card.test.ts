// @vitest-environment jsdom
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, h, nextTick } from 'vue'
import { i18n } from '../../i18n'
import {
  convertZonos3RuntimeChanged,
  convertZonos3Status,
  convertZonos3VoicesChanged,
  zonos3LanguageBadge,
  zonos3LoadStatusKind,
  zonos3ProviderActivatable,
} from './zonos3Card'
import type { Zonos3StatusDto, Zonos3VoiceDto } from '../../ipc/zonos3Types'

const { invokeMock, openMock, confirmMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  openMock: vi.fn(),
  confirmMock: vi.fn(),
  listenMock: vi.fn(),
}))

vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))
vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }))
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: openMock, confirm: confirmMock }))

import TtsZonos3Card from './TtsZonos3Card.vue'

// The card ships its own keys; until task 015 merges them into locales/*.json
// the test injects exactly the proposed English texts from report 008.
const ZONOS3_EN_MESSAGES: Record<string, string> = {
  'tts.zonos3.title': 'ZONOS3 (voice cloning)',
  'tts.zonos3.refresh': 'Refresh ZONOS3 status',
  'tts.zonos3.loading': 'Loading ZONOS3 status…',
  'tts.zonos3.retry': 'Retry',
  'tts.zonos3.models': 'ZONOS3 models',
  'tts.zonos3.model_missing': 'The {name} model is not installed.',
  'tts.zonos3.model_missing_hint': 'Install the kit in Settings → Models → ZONOS3.',
  'tts.zonos3.open_install': 'Open installation',
  'tts.zonos3.model_broken_hint': 'The kit is damaged. Reinstall the model in Settings.',
  'tts.zonos3.hint.outdated': 'A newer kit version is available. Reinstalling is recommended.',
  'tts.zonos3.engine_label': 'Engine',
  'tts.zonos3.install.missing': 'Not installed',
  'tts.zonos3.install.installing': 'Downloading…',
  'tts.zonos3.install.installed': 'On disk',
  'tts.zonos3.install.installed_outdated': 'Reinstall recommended',
  'tts.zonos3.install.broken': 'Damaged kit',
  'tts.zonos3.install.unknown': 'Unknown state',
  'tts.zonos3.load.unloaded': 'not loaded',
  'tts.zonos3.load.loading': 'loading…',
  'tts.zonos3.load.loaded': 'ready',
  'tts.zonos3.load.busy': 'synthesizing',
  'tts.zonos3.load.unloading': 'unloading…',
  'tts.zonos3.load.load_failed': 'load failed',
  'tts.zonos3.load.unknown': 'unknown',
  'tts.zonos3.voice_label': 'Voice',
  'tts.zonos3.voices': 'ZONOS3 voices',
  'tts.zonos3.no_voices': 'No voices yet.',
  'tts.zonos3.no_voices_hint': 'Import a WAV voice sample to clone it.',
  'tts.zonos3.voice_hint': 'The selected voice is used for cloning during synthesis.',
  'tts.zonos3.import_wav': 'Import WAV',
  'tts.zonos3.dialog_filter': 'WAV audio',
  'tts.zonos3.listen': 'Listen to the voice',
  'tts.zonos3.stop': 'Stop playback',
  'tts.zonos3.rename': 'Rename the voice',
  'tts.zonos3.rename_save': 'Save the name',
  'tts.zonos3.rename_cancel': 'Cancel renaming',
  'tts.zonos3.rename_placeholder': 'Voice name',
  'tts.zonos3.delete': 'Delete the voice',
  'tts.zonos3.duration': '{seconds} s',
  'tts.zonos3.voice_selected': 'Voice saved.',
  'tts.zonos3.voice_imported': 'Voice imported.',
  'tts.zonos3.voice_renamed': 'Voice renamed.',
  'tts.zonos3.voice_deleted': 'Voice deleted.',
  'tts.zonos3.needs_voice': 'Select a voice to enable synthesis.',
  'tts.zonos3.voice_unavailable': 'Voice file is unavailable',
  'tts.zonos3.hint.voice_unavailable': 'The selected voice file is missing. Import the WAV again or choose another voice.',
  'tts.zonos3.language.ru': 'Russian',
  'tts.zonos3.backbone.label': 'Main model',
  'tts.zonos3.backbone.stock': 'Stock',
  'tts.zonos3.backbone.refresh': 'Refresh the model list',
  'tts.zonos3.backbone.pick_file': 'Pick GGUF file…',
  'tts.zonos3.backbone.dialog_filter': 'GGUF model',
  'tts.zonos3.backbone.hint': 'The selected model is loaded at the next synthesis. The kit files stay untouched.',
  'tts.zonos3.backbone.unavailable': 'The selected model file is missing. Choose another model.',
  'tts.zonos3.backbone.missing': 'File missing',
  'tts.zonos3.backbone.selected': 'Main model saved. The engine switches at the next synthesis.',
  'tts.zonos3.error.dialog': 'Could not open the WAV dialog',
  'tts.zonos3.error.backbone_dialog': 'Could not open the model file dialog',
  'tts.zonos3.error.select_backbone': 'Could not select the main model',
  'tts.zonos3.error.refresh': 'Could not load the ZONOS3 status',
  'tts.zonos3.error.contract': 'The ZONOS3 response does not match the expected format.',
  'tts.zonos3.error.import': 'Could not import the WAV. Use mono 44.1 kHz or 16 kHz, 16-bit or float.',
  'tts.zonos3.error.select': 'Could not select the voice',
  'tts.zonos3.error.rename': 'Could not rename the voice',
  'tts.zonos3.error.delete': 'Could not delete the voice',
  'tts.zonos3.error.play': 'Could not play the voice sample',
  'tts.zonos3.error.activate': 'Could not enable ZONOS3',
}

const PROVIDER_ID = 'local-zonos3:zonos3-mini'
const VOICE_A = 'zv_a'
const VOICE_B = 'zv_b'

const mounted: Array<{ unmount(): void }> = []

function voice(overrides: Partial<Zonos3VoiceDto> = {}): Zonos3VoiceDto {
  return {
    voice_id: VOICE_A,
    display_name: 'Мой голос',
    duration_seconds: 6.2,
    available: true,
    ...overrides,
  }
}

function zonosStatus(
  overrides: Partial<Zonos3StatusDto> = {},
  modelOverrides: Partial<Zonos3StatusDto['model']> = {},
): Zonos3StatusDto {
  const model = {
    package_id: 'zonos3-mini',
    provider_id: PROVIDER_ID,
    display_name: 'ZONOS3-Mini',
    language: 'ru',
    install_state: 'installed' as const,
    outdated: false,
    components: [],
    disk_bytes: 3221225472,
    error_code: null,
    ...modelOverrides,
  }
  return {
    model,
    runtime: { load_state: 'unloaded', active_request_id: null, error_code: null },
    voices: [],
    selected_voice_id: null,
    backbone: {
      options: [
        { value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 663150624 },
        { value: 'alt.gguf', display_name: 'alt', stock: false, size_bytes: 4 },
      ],
      selected_value: null,
      available: true,
    },
    ...overrides,
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise
    reject = rejectPromise
  })
  return { promise, resolve, reject }
}

async function flush() {
  await Promise.resolve()
  await nextTick()
  await new Promise(resolve => setTimeout(resolve, 0))
  await nextTick()
}

function statusResponses(value: () => Zonos3StatusDto | Promise<Zonos3StatusDto>) {
  invokeMock.mockImplementation((command: string) => {
    if (command === 'zonos3_status') return Promise.resolve(value())
    return Promise.resolve()
  })
}

interface MountedCard {
  host: HTMLElement
  activate: ReturnType<typeof vi.fn>
  openInstall: ReturnType<typeof vi.fn>
}

async function mountCard(activeProviderId: string | null = null): Promise<MountedCard> {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const activate = vi.fn()
  const openInstall = vi.fn()
  const app = createApp({
    render: () => h(TtsZonos3Card, {
      activeProviderId,
      speakerDevice: null,
      speakerVolume: 80,
      onActivate: activate,
      onOpenInstall: openInstall,
    }),
  })
  app.mount(host)
  mounted.push({
    unmount() {
      app.unmount()
      host.remove()
    },
  })
  await flush()
  return { host, activate, openInstall }
}

function providerRadio(host: HTMLElement) {
  return host.querySelector<HTMLInputElement>('input[name="zonos3-provider"]')
}

function voiceRadios(host: HTMLElement) {
  return [...host.querySelectorAll<HTMLInputElement>('input[name="zonos3-voice"]')]
}

function eventHandler(eventName: string) {
  const call = listenMock.mock.calls.find(([event]) => event === eventName)
  expect(call, `listen('${eventName}') was not registered`).toBeDefined()
  // Real Tauri delivers the full Event envelope; the card must unwrap
  // `payload` itself (task-015 addendum regression: the old code passed the
  // whole envelope to the merge helpers and dropped every event).
  return (payload?: unknown) =>
    (call![1] as (envelope: unknown) => void)({ event: eventName, id: 1, payload })
}

beforeAll(() => {
  i18n.global.mergeLocaleMessage('en', ZONOS3_EN_MESSAGES)
})

describe('TtsZonos3Card', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    openMock.mockReset()
    confirmMock.mockReset()
    listenMock.mockReset().mockResolvedValue(vi.fn())
  })

  afterEach(() => {
    for (const item of mounted.splice(0)) item.unmount()
  })

  it('shows the missing-model install hint, keeps voices usable and requests the install screen', async () => {
    statusResponses(() => zonosStatus({}, { install_state: 'missing' }))
    const { host, openInstall } = await mountCard()

    expect(host.querySelector('.zonos3-install-missing')).not.toBeNull()
    expect(host.textContent).toContain('The ZONOS3-Mini model is not installed.')
    expect(host.textContent).toContain('Install the kit in Settings → Models → ZONOS3.')
    expect(providerRadio(host)).toBeNull()

    const refresh = host.querySelector('.zonos3-refresh-button') as HTMLButtonElement
    expect(refresh.getAttribute('title')).toBeTruthy()
    expect(refresh.getAttribute('aria-label')).toBeTruthy()

    expect(host.textContent).toContain('No voices yet.')
    const importButton = host.querySelector('.zonos3-import-button') as HTMLButtonElement
    expect(importButton).not.toBeNull()
    expect(importButton.disabled).toBe(false)

    ;(host.querySelector('.zonos3-open-install-button') as HTMLButtonElement).click()
    await flush()
    expect(openInstall).toHaveBeenCalledTimes(1)
  })

  it('shows a list error with a working retry', async () => {
    let failures = 0
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') {
        failures += 1
        return failures === 1
          ? Promise.reject({ code: 'ipc.unknown', message: 'boom', retryable: false })
          : Promise.resolve(zonosStatus())
      }
      return Promise.resolve()
    })

    const { host } = await mountCard()
    const alert = host.querySelector('[role="alert"]')
    expect(alert).not.toBeNull()
    expect(alert?.textContent).toContain('Could not load the ZONOS3 status')

    ;(host.querySelector('.ui-button--compact') as HTMLButtonElement).click()
    await flush()

    expect(failures).toBe(2)
    expect(host.querySelector('[role="alert"]')).toBeNull()
    expect(providerRadio(host)).not.toBeNull()
  })

  it('renders the installed model row with badge, install label and the engine line', async () => {
    statusResponses(() => zonosStatus({
      voices: [voice()],
      selected_voice_id: VOICE_A,
    }))
    const { host } = await mountCard(PROVIDER_ID)

    const radio = providerRadio(host)
    expect(radio).not.toBeNull()
    expect(radio!.checked).toBe(true)
    expect(host.querySelector('.zonos3-model-language')?.textContent).toContain('RU')
    expect(host.textContent).toContain('On disk')
    expect(host.querySelector('.zonos3-runtime-line')?.textContent).toContain('Engine')
    expect(host.querySelector('.zonos3-runtime-line')?.textContent).toContain('not loaded')
    expect(host.querySelector('[role="alert"]')).toBeNull()
  })

  it('activates the provider from the model row and emits activate', async () => {
    statusResponses(() => zonosStatus())
    const { host, activate } = await mountCard()

    providerRadio(host)!.click()
    await flush()

    expect(invokeMock).toHaveBeenCalledWith('select_tts_provider_by_id', { id: PROVIDER_ID })
    expect(activate).toHaveBeenCalledWith(PROVIDER_ID)
    expect(host.querySelector('.local-model-row--active')).not.toBeNull()
  })

  it('restores the radio and reports an alert when activation fails', async () => {
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') return Promise.resolve(zonosStatus())
      if (command === 'select_tts_provider_by_id') {
        return Promise.reject({ code: 'tts_provider.selection_failed', message: 'no', retryable: false })
      }
      return Promise.resolve()
    })

    const { host, activate } = await mountCard()
    const radio = providerRadio(host)!
    radio.click()
    await flush()

    expect(activate).not.toHaveBeenCalled()
    expect(radio.checked).toBe(false)
    const alert = host.querySelector('[role="alert"]')
    expect(alert).not.toBeNull()
    expect(alert?.textContent).toContain('Could not enable ZONOS3')
  })

  it('serializes provider activation while a request is pending', async () => {
    const select = deferred<void>()
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') return Promise.resolve(zonosStatus())
      if (command === 'select_tts_provider_by_id') return select.promise
      return Promise.resolve()
    })

    const { host, activate } = await mountCard()
    const radio = providerRadio(host)!
    radio.click()
    await flush()

    expect(radio.disabled).toBe(true)
    radio.click()
    expect(invokeMock.mock.calls.filter(([command]) => command === 'select_tts_provider_by_id')).toHaveLength(1)

    select.resolve()
    await flush()
    expect(activate).toHaveBeenCalledTimes(1)
    expect(providerRadio(host)!.disabled).toBe(false)
  })

  it('lists voices with duration, selection state and titled icon controls', async () => {
    statusResponses(() => zonosStatus({
      voices: [voice(), voice({ voice_id: VOICE_B, display_name: 'Backup', duration_seconds: 3.05 })],
      selected_voice_id: VOICE_B,
    }))
    const { host } = await mountCard()

    const radios = voiceRadios(host)
    expect(radios).toHaveLength(2)
    expect(radios[0].checked).toBe(false)
    expect(radios[1].checked).toBe(true)
    expect(host.textContent).toContain('6.2 s')
    expect(host.textContent).toContain('3.05 s')

    for (const className of [
      'zonos3-listen-button',
      'zonos3-stop-button',
      'zonos3-rename-button',
      'zonos3-delete-button',
    ]) {
      const button = host.querySelector(`.${className}`) as HTMLButtonElement
      expect(button, className).not.toBeNull()
      expect(button.getAttribute('title')).toBeTruthy()
      expect(button.getAttribute('aria-label')).toBeTruthy()
    }
    expect(host.querySelector<HTMLButtonElement>('.zonos3-stop-button')!.disabled).toBe(true)
  })

  it('selects a voice, serializes voice operations and confirms the choice', async () => {
    const select = deferred<Zonos3StatusDto>()
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') {
        return Promise.resolve(zonosStatus({
          voices: [voice(), voice({ voice_id: VOICE_B, display_name: 'Backup' })],
          selected_voice_id: VOICE_A,
        }))
      }
      if (command === 'select_zonos3_voice') return select.promise
      return Promise.resolve()
    })

    const { host } = await mountCard()
    expect(host.querySelector('.zonos3-voice-list')).not.toBeNull()

    voiceRadios(host)[1].click()
    await flush()

    expect(invokeMock).toHaveBeenCalledWith('select_zonos3_voice', { voiceId: VOICE_B })
    expect(voiceRadios(host)[0].disabled).toBe(true)
    expect((host.querySelector('.zonos3-import-button') as HTMLButtonElement).disabled).toBe(true)
    expect((host.querySelector('.zonos3-rename-button') as HTMLButtonElement).disabled).toBe(true)
    expect((host.querySelector('.zonos3-delete-button') as HTMLButtonElement).disabled).toBe(true)

    select.resolve(zonosStatus({
      voices: [voice(), voice({ voice_id: VOICE_B, display_name: 'Backup' })],
      selected_voice_id: VOICE_B,
    }))
    await flush()

    expect(voiceRadios(host)[1].checked).toBe(true)
    expect((host.querySelector('.zonos3-import-button') as HTMLButtonElement).disabled).toBe(false)
    const statusMessage = host.querySelector('[role="status"]')
    expect(statusMessage).not.toBeNull()
    expect(statusMessage?.textContent).toContain('Voice saved.')
  })

  it('keeps the previous voice when the WAV dialog is cancelled', async () => {
    statusResponses(() => zonosStatus({
      voices: [voice()],
      selected_voice_id: VOICE_A,
    }))
    const dialog = deferred<string | null>()
    openMock.mockReturnValue(dialog.promise)
    const { host } = await mountCard()

    ;(host.querySelector('.zonos3-import-button') as HTMLButtonElement).click()
    await flush()

    // While the dialog is open, other voice operations stay blocked.
    expect((host.querySelector('.zonos3-import-button') as HTMLButtonElement).disabled).toBe(true)
    expect((host.querySelector('.zonos3-rename-button') as HTMLButtonElement).disabled).toBe(true)

    dialog.resolve(null)
    await flush()

    expect(openMock).toHaveBeenCalledTimes(1)
    expect(openMock.mock.calls[0][0]).toMatchObject({
      multiple: false,
      filters: [{ extensions: ['wav'] }],
    })
    expect(invokeMock.mock.calls.some(([command]) => command === 'import_zonos3_voice')).toBe(false)
    expect(voiceRadios(host)[0].checked).toBe(true)
    expect((host.querySelector('.zonos3-import-button') as HTMLButtonElement).disabled).toBe(false)
    expect(host.querySelector('[role="alert"]')).toBeNull()
  })

  it('imports a WAV and shows the new voice', async () => {
    const before = zonosStatus()
    const after = zonosStatus({
      voices: [voice(), voice({ voice_id: VOICE_B, display_name: 'Imported', duration_seconds: 4 })],
      selected_voice_id: VOICE_B,
    })
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') return Promise.resolve(before)
      if (command === 'import_zonos3_voice') return Promise.resolve(after)
      return Promise.resolve()
    })
    openMock.mockResolvedValue('C:\\Voices\\me.wav')

    const { host } = await mountCard()
    ;(host.querySelector('.zonos3-import-button') as HTMLButtonElement).click()
    await flush()

    expect(invokeMock).toHaveBeenCalledWith('import_zonos3_voice', { sourcePath: 'C:\\Voices\\me.wav' })
    expect(voiceRadios(host)).toHaveLength(2)
    expect(voiceRadios(host)[1].checked).toBe(true)
    const statusMessage = host.querySelector('[role="status"]')
    expect(statusMessage?.textContent).toContain('Voice imported.')
  })

  it('reports an invalid WAV, keeps the list and succeeds on retry', async () => {
    const before = zonosStatus({ voices: [voice()], selected_voice_id: VOICE_A })
    const after = zonosStatus({
      voices: [voice(), voice({ voice_id: VOICE_B, display_name: 'Good', duration_seconds: 5 })],
      selected_voice_id: VOICE_B,
    })
    let imports = 0
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') return Promise.resolve(before)
      if (command === 'import_zonos3_voice') {
        imports += 1
        return imports === 1
          ? Promise.reject({ code: 'zonos3.voice_invalid_wav', message: 'bad wav', retryable: true })
          : Promise.resolve(after)
      }
      return Promise.resolve()
    })
    openMock
      .mockResolvedValueOnce('C:\\Voices\\bad.wav')
      .mockResolvedValueOnce('C:\\Voices\\good.wav')

    const { host } = await mountCard()
    ;(host.querySelector('.zonos3-import-button') as HTMLButtonElement).click()
    await flush()

    const alert = host.querySelector('[role="alert"]')
    expect(alert).not.toBeNull()
    expect(alert?.textContent).toContain('Could not import the WAV. Use mono 44.1 kHz or 16 kHz, 16-bit or float.')
    expect(voiceRadios(host)).toHaveLength(1)
    expect(voiceRadios(host)[0].checked).toBe(true)
    expect((host.querySelector('.zonos3-import-button') as HTMLButtonElement).disabled).toBe(false)

    ;(host.querySelector('.zonos3-import-button') as HTMLButtonElement).click()
    await flush()

    expect(imports).toBe(2)
    expect(voiceRadios(host)).toHaveLength(2)
    expect(host.querySelector('[role="alert"]')).toBeNull()
    expect(host.textContent).toContain('Voice imported.')
  })

  it('renames a voice inline and keeps the old name when cancelled', async () => {
    const renamed = zonosStatus({
      voices: [voice({ display_name: 'Новое имя' })],
      selected_voice_id: VOICE_A,
    })
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') return Promise.resolve(zonosStatus({ voices: [voice()], selected_voice_id: VOICE_A }))
      if (command === 'rename_zonos3_voice') return Promise.resolve(renamed)
      return Promise.resolve()
    })

    const { host } = await mountCard()
    ;(host.querySelector('.zonos3-rename-button') as HTMLButtonElement).click()
    await flush()

    const input = host.querySelector<HTMLInputElement>('.zonos3-rename-input')
    expect(input).not.toBeNull()
    expect(input!.value).toBe('Мой голос')

    // Empty names cannot be saved.
    input!.value = '   '
    input!.dispatchEvent(new Event('input'))
    await flush()
    const saveButton = host.querySelector('.zonos3-rename-save-button') as HTMLButtonElement
    expect(saveButton.disabled).toBe(true)

    input!.value = '  Новое имя  '
    input!.dispatchEvent(new Event('input'))
    await flush()
    expect(saveButton.disabled).toBe(false)
    saveButton.click()
    await flush()

    expect(invokeMock).toHaveBeenCalledWith('rename_zonos3_voice', { voiceId: VOICE_A, displayName: 'Новое имя' })
    expect(host.querySelector('.zonos3-rename-input')).toBeNull()
    expect(host.textContent).toContain('Новое имя')
    expect(host.textContent).toContain('Voice renamed.')

    // Cancel path: opening the editor and leaving it changes nothing.
    ;(host.querySelector('.zonos3-rename-button') as HTMLButtonElement).click()
    await flush()
    const reopened = host.querySelector<HTMLInputElement>('.zonos3-rename-input')!
    reopened.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await flush()
    expect(host.querySelector('.zonos3-rename-input')).toBeNull()
    expect(invokeMock.mock.calls.filter(([command]) => command === 'rename_zonos3_voice')).toHaveLength(1)
  })

  it('deletes a voice after confirmation and re-asks for a voice when it was selected', async () => {
    const remaining = zonosStatus({ voices: [], selected_voice_id: null })
    invokeMock.mockImplementation((command: string, args?: Record<string, unknown>) => {
      if (command === 'zonos3_status') {
        return Promise.resolve(zonosStatus({ voices: [voice()], selected_voice_id: VOICE_A }))
      }
      if (command === 'delete_zonos3_voice') {
        expect(args).toMatchObject({ voiceId: VOICE_A })
        return Promise.resolve(remaining)
      }
      return Promise.resolve()
    })
    confirmMock.mockResolvedValue(true)

    const { host } = await mountCard()
    expect(voiceRadios(host)).toHaveLength(1)
    expect(host.querySelector('.zonos3-needs-voice')).toBeNull()

    ;(host.querySelector('.zonos3-delete-button') as HTMLButtonElement).click()
    await flush()

    expect(confirmMock).toHaveBeenCalledTimes(1)
    expect(confirmMock.mock.calls[0][0]).toContain('Delete voice "Мой голос"?')
    expect(invokeMock).toHaveBeenCalledWith('delete_zonos3_voice', { voiceId: VOICE_A })
    expect(voiceRadios(host)).toHaveLength(0)
    expect(host.textContent).toContain('No voices yet.')
    expect(host.textContent).toContain('Select a voice to enable synthesis.')
    expect(host.textContent).toContain('Voice deleted.')
    expect(host.querySelector('[role="alert"]')).toBeNull()
  })

  it('keeps the voice when the deletion confirmation is dismissed', async () => {
    statusResponses(() => zonosStatus({ voices: [voice()], selected_voice_id: VOICE_A }))
    confirmMock.mockResolvedValue(false)
    const { host } = await mountCard()

    ;(host.querySelector('.zonos3-delete-button') as HTMLButtonElement).click()
    await flush()

    expect(confirmMock).toHaveBeenCalledTimes(1)
    expect(invokeMock.mock.calls.some(([command]) => command === 'delete_zonos3_voice')).toBe(false)
    expect(voiceRadios(host)).toHaveLength(1)
  })

  it('plays a preview, stops it and serializes previews across voices', async () => {
    const preview = deferred<void>()
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') {
        return Promise.resolve(zonosStatus({
          voices: [voice(), voice({ voice_id: VOICE_B, display_name: 'Backup' })],
          selected_voice_id: VOICE_A,
        }))
      }
      if (command === 'preview_zonos3_voice') return preview.promise
      return Promise.resolve()
    })

    const { host } = await mountCard()
    const playFirst = host.querySelectorAll<HTMLButtonElement>('.zonos3-listen-button')[0]
    const stopFirst = host.querySelectorAll<HTMLButtonElement>('.zonos3-stop-button')[0]
    expect(stopFirst.disabled).toBe(true)

    playFirst.click()
    await flush()

    expect(invokeMock).toHaveBeenCalledWith('preview_zonos3_voice', expect.objectContaining({
      voiceId: VOICE_A,
      speakerDevice: null,
      speakerVolume: 80,
      voiceTransformEnabled: false,
      dspSettings: null,
    }))
    expect(playFirst.disabled).toBe(true)
    expect(stopFirst.disabled).toBe(false)
    const playSecond = host.querySelectorAll<HTMLButtonElement>('.zonos3-listen-button')[1]
    expect(playSecond.disabled).toBe(true)

    stopFirst.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith('stop_preview')
    expect(stopFirst.disabled).toBe(true)

    preview.resolve()
    await flush()
    expect(playFirst.disabled).toBe(false)
  })

  it('reports a failed preview and re-reads the status so availability catches up', async () => {
    let statusCalls = 0
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') {
        statusCalls += 1
        return Promise.resolve(zonosStatus({ voices: [voice()], selected_voice_id: VOICE_A }))
      }
      if (command === 'preview_zonos3_voice') {
        return Promise.reject({ code: 'zonos3.voice_not_found', message: 'gone', retryable: false })
      }
      return Promise.resolve()
    })

    const { host } = await mountCard()
    expect(statusCalls).toBe(1)
    ;(host.querySelector('.zonos3-listen-button') as HTMLButtonElement).click()
    await flush()

    const alert = host.querySelector('[role="alert"]')
    expect(alert).not.toBeNull()
    expect(alert?.textContent).toContain('Could not play the voice sample')
    await vi.waitFor(() => {
      if (statusCalls < 2) throw new Error('status was not re-read after the failed preview')
    })
    expect((host.querySelector('.zonos3-listen-button') as HTMLButtonElement).disabled).toBe(false)
  })

  it('stops an active preview when the card unmounts', async () => {
    const preview = deferred<void>()
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') return Promise.resolve(zonosStatus({ voices: [voice()], selected_voice_id: VOICE_A }))
      if (command === 'preview_zonos3_voice') return preview.promise
      return Promise.resolve()
    })

    const { host } = await mountCard()
    ;(host.querySelector('.zonos3-listen-button') as HTMLButtonElement).click()
    await flush()
    const current = mounted[mounted.length - 1]
    current.unmount()

    expect(invokeMock).toHaveBeenCalledWith('stop_preview')
    expect(host.isConnected).toBe(false)
  })

  it('shows a calm needs-voice hint without a red alert when no voice is selected', async () => {
    statusResponses(() => zonosStatus({
      voices: [voice()],
      selected_voice_id: null,
    }))
    const { host } = await mountCard()

    expect(host.textContent).toContain('Select a voice to enable synthesis.')
    expect(host.querySelector('[role="alert"]')).toBeNull()
  })

  it('marks an unavailable voice without a radio and keeps the import path open', async () => {
    statusResponses(() => zonosStatus({
      voices: [voice({ available: false })],
      selected_voice_id: VOICE_A,
    }))
    const { host } = await mountCard()

    expect(voiceRadios(host)).toHaveLength(0)
    expect(host.textContent).toContain('Voice file is unavailable')
    expect(host.textContent).toContain('The selected voice file is missing. Import the WAV again or choose another voice.')
    expect((host.querySelector('.zonos3-import-button') as HTMLButtonElement).disabled).toBe(false)
  })

  it('reloads the status when models change elsewhere', async () => {
    let installed = false
    statusResponses(() => zonosStatus({}, { install_state: installed ? 'installed' : 'missing' }))
    const { host } = await mountCard()
    expect(providerRadio(host)).toBeNull()

    installed = true
    eventHandler('zonos3-models-changed')()
    await flush()

    expect(providerRadio(host)).not.toBeNull()
  })

  it('merges valid voices-changed events and drops malformed payloads', async () => {
    let current = zonosStatus({ voices: [voice()], selected_voice_id: VOICE_A })
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') return Promise.resolve(current)
      if (command === 'select_zonos3_voice') {
        current = zonosStatus({ voices: [voice(), voice({ voice_id: VOICE_B, display_name: 'New' })], selected_voice_id: VOICE_B })
        return Promise.resolve(current)
      }
      return Promise.resolve()
    })

    const { host } = await mountCard()
    expect(voiceRadios(host)).toHaveLength(1)

    eventHandler('zonos3-voices-changed')({
      voices: [voice(), voice({ voice_id: VOICE_B, display_name: 'From another surface' })],
      selected_voice_id: VOICE_B,
    })
    await flush()
    expect(voiceRadios(host)).toHaveLength(2)
    expect(voiceRadios(host)[1].checked).toBe(true)

    eventHandler('zonos3-voices-changed')({ voices: 'nope' })
    await flush()
    expect(voiceRadios(host)).toHaveLength(2)
  })

  it('merges runtime-changed events for the matching provider and drops unknown states', async () => {
    statusResponses(() => zonosStatus({ voices: [voice()], selected_voice_id: VOICE_A }))
    const { host } = await mountCard()
    const line = () => host.querySelector('.zonos3-runtime-line')?.textContent ?? ''
    expect(line()).toContain('not loaded')

    eventHandler('zonos3-runtime-changed')({
      provider_id: PROVIDER_ID,
      load_state: 'loading',
      active_request_id: null,
      error_code: null,
    })
    await flush()
    expect(line()).toContain('loading…')

    eventHandler('zonos3-runtime-changed')({
      provider_id: 'local-pocket:shtorm',
      load_state: 'busy',
      active_request_id: 17,
      error_code: null,
    })
    await flush()
    expect(line()).toContain('loading…')

    eventHandler('zonos3-runtime-changed')({
      provider_id: PROVIDER_ID,
      load_state: 'flying',
      active_request_id: null,
      error_code: null,
    })
    await flush()
    expect(line()).toContain('loading…')
  })

  it('ignores a stale status response after a newer load started', async () => {
    const stale = deferred<Zonos3StatusDto>()
    let statusCalls = 0
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') {
        statusCalls += 1
        return statusCalls === 1
          ? stale.promise
          : Promise.resolve(zonosStatus({}, { install_state: 'missing' }))
      }
      return Promise.resolve()
    })

    const { host } = await mountCard()
    expect(host.textContent).toContain('Loading ZONOS3 status…')

    eventHandler('zonos3-models-changed')()
    await flush()
    expect(host.querySelector('.zonos3-install-missing')).not.toBeNull()

    stale.resolve(zonosStatus({ voices: [voice()], selected_voice_id: VOICE_A }))
    await flush()

    expect(host.querySelector('.zonos3-install-missing')).not.toBeNull()
    expect(voiceRadios(host)).toHaveLength(0)
  })

  it('keeps every visible label localized (no raw keys in the DOM)', async () => {
    statusResponses(() => zonosStatus(
      { voices: [voice({ available: false })], selected_voice_id: VOICE_A },
      { install_state: 'installed_outdated', outdated: true },
    ))
    const { host } = await mountCard()

    expect(host.textContent).not.toContain('tts.zonos3.')
    expect(host.textContent).toContain('Reinstall recommended')
  })

  it('warns when the kit is broken and offers the install transition', async () => {
    statusResponses(() => zonosStatus({}, { install_state: 'broken' }))
    const { host, openInstall } = await mountCard()

    expect(host.textContent).toContain('Damaged kit')
    expect(host.textContent).toContain('The kit is damaged. Reinstall the model in Settings.')
    expect(providerRadio(host)).not.toBeNull()
    expect(providerRadio(host)!.disabled).toBe(true)

    ;(host.querySelector('.zonos3-open-install-button') as HTMLButtonElement).click()
    await flush()
    expect(openInstall).toHaveBeenCalledTimes(1)
  })

  it('hides the main-model select while the kit is missing and shows it once installed', async () => {
    statusResponses(() => zonosStatus({}, { install_state: 'missing' }))
    const { host } = await mountCard()
    expect(host.querySelector('.zonos3-backbone-section')).toBeNull()

    statusResponses(() => zonosStatus())
    ;(host.querySelector('.zonos3-refresh-button') as HTMLButtonElement).click()
    await flush()

    expect(host.querySelector('.zonos3-backbone-section')).not.toBeNull()
  })

  it('lists the stock option first with kit files and preselects the persisted choice', async () => {
    statusResponses(() => zonosStatus({
      backbone: {
        options: [
          { value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 663150624 },
          { value: 'alt.gguf', display_name: 'alt', stock: false, size_bytes: 4 },
        ],
        selected_value: 'alt.gguf',
        available: true,
      },
    }))
    const { host } = await mountCard()

    const select = host.querySelector<HTMLSelectElement>('.zonos3-backbone-select')
    expect(select).not.toBeNull()
    expect(select!.value).toBe('alt.gguf')
    const options = [...select!.options].map(option => ({ value: option.value, text: option.textContent }))
    expect(options).toEqual([
      { value: '', text: 'Stock (backbone-ptq)' },
      { value: 'alt.gguf', text: 'alt' },
    ])
    expect(select!.getAttribute('aria-label')).toContain('Main model')
    expect(host.querySelector('.zonos3-backbone-unavailable')).toBeNull()
  })

  it('selects a kit main model, confirms the choice and applies the snapshot', async () => {
    const after = zonosStatus({
      backbone: {
        options: [
          { value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 663150624 },
          { value: 'alt.gguf', display_name: 'alt', stock: false, size_bytes: 4 },
        ],
        selected_value: 'alt.gguf',
        available: true,
      },
    })
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') return Promise.resolve(zonosStatus())
      if (command === 'select_zonos3_backbone') return Promise.resolve(after)
      return Promise.resolve()
    })

    const { host } = await mountCard()
    const select = host.querySelector<HTMLSelectElement>('.zonos3-backbone-select')!
    expect(select.value).toBe('')

    select.value = 'alt.gguf'
    select.dispatchEvent(new Event('change'))
    await flush()

    expect(invokeMock).toHaveBeenCalledWith('select_zonos3_backbone', { value: 'alt.gguf' })
    expect((host.querySelector<HTMLSelectElement>('.zonos3-backbone-select')!).value).toBe('alt.gguf')
    const statusMessage = host.querySelector('[role="status"]')
    expect(statusMessage?.textContent).toContain('Main model saved. The engine switches at the next synthesis.')
  })

  it('restores the persisted choice in the select when the command fails', async () => {
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') return Promise.resolve(zonosStatus())
      if (command === 'select_zonos3_backbone') {
        return Promise.reject({ code: 'zonos3.model_not_installed', message: 'gone', retryable: false })
      }
      return Promise.resolve()
    })

    const { host } = await mountCard()
    const select = host.querySelector<HTMLSelectElement>('.zonos3-backbone-select')!

    select.value = 'alt.gguf'
    select.dispatchEvent(new Event('change'))
    await flush()
    await flush()

    expect(select.value).toBe('')
    const alert = host.querySelector('[role="alert"]')
    expect(alert?.textContent).toContain('Could not select the main model')
  })

  it('picks an external GGUF via the dialog and selects it by absolute path', async () => {
    const external = 'D:\\Models\\zonos3\\big-l.gguf'
    const after = zonosStatus({
      backbone: {
        options: [
          { value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 663150624 },
          { value: external, display_name: 'big-l', stock: false, size_bytes: 1310720000 },
        ],
        selected_value: external,
        available: true,
      },
    })
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') return Promise.resolve(zonosStatus())
      if (command === 'select_zonos3_backbone') return Promise.resolve(after)
      return Promise.resolve()
    })
    openMock.mockResolvedValue(external)

    const { host } = await mountCard()
    ;(host.querySelector('.zonos3-backbone-file-button') as HTMLButtonElement).click()
    await flush()

    expect(openMock).toHaveBeenCalledTimes(1)
    expect(openMock.mock.calls[0][0]).toMatchObject({
      multiple: false,
      filters: [{ extensions: ['gguf'] }],
    })
    expect(invokeMock).toHaveBeenCalledWith('select_zonos3_backbone', { value: external })
    const select = host.querySelector<HTMLSelectElement>('.zonos3-backbone-select')!
    expect(select.value).toBe(external)
    expect(select.options[select.options.length - 1].textContent).toContain('big-l')
    expect(host.querySelector('[role="status"]')?.textContent).toContain('Main model saved.')
  })

  it('keeps the current model when the file dialog is cancelled', async () => {
    statusResponses(() => zonosStatus())
    openMock.mockResolvedValue(null)
    const { host } = await mountCard()

    ;(host.querySelector('.zonos3-backbone-file-button') as HTMLButtonElement).click()
    await flush()

    expect(openMock).toHaveBeenCalledTimes(1)
    expect(invokeMock.mock.calls.some(([command]) => command === 'select_zonos3_backbone')).toBe(false)
    expect((host.querySelector<HTMLSelectElement>('.zonos3-backbone-select')!).value).toBe('')
    expect(host.querySelector('[role="alert"]')).toBeNull()
  })

  it('shows the vanished model as a disabled option and lets the user reset to stock', async () => {
    const vanished = zonosStatus({
      backbone: {
        options: [{ value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 663150624 }],
        selected_value: 'gone.gguf',
        available: false,
      },
    })
    statusResponses(() => vanished)
    const { host } = await mountCard()

    const select = host.querySelector<HTMLSelectElement>('.zonos3-backbone-select')!
    // The missing selection holds its own disabled option, so the select is
    // NOT on stock: choosing the stock option is an explicit change again.
    const missing = select.querySelector<HTMLOptionElement>('option[disabled]')
    expect(missing).not.toBeNull()
    expect(missing!.value).toBe('gone.gguf')
    expect(missing!.selected).toBe(true)
    expect(missing!.textContent).toContain('gone.gguf')
    expect(missing!.textContent).toContain('File missing')
    expect(host.querySelector('.zonos3-backbone-unavailable')?.textContent)
      .toContain('The selected model file is missing.')
    expect(host.querySelector('[role="alert"]')).toBeNull()

    // An explicit stock selection resets the persisted path.
    const after = zonosStatus()
    invokeMock.mockImplementation((command: string) => {
      if (command === 'zonos3_status') return Promise.resolve(vanished)
      if (command === 'select_zonos3_backbone') return Promise.resolve(after)
      return Promise.resolve()
    })
    select.value = ''
    select.dispatchEvent(new Event('change'))
    await flush()

    expect(invokeMock).toHaveBeenCalledWith('select_zonos3_backbone', { value: '' })
    const reset = host.querySelector<HTMLSelectElement>('.zonos3-backbone-select')!
    expect(reset.value).toBe('')
    expect(reset.querySelector('option[disabled]')).toBeNull()
    expect(host.querySelector('.zonos3-backbone-unavailable')).toBeNull()
    expect(host.querySelector('[role="status"]')?.textContent).toContain('Main model saved.')
  })
})

describe('zonos3Card helpers', () => {
  it('validates the status snapshot structurally', () => {
    expect(convertZonos3Status(zonosStatus())).not.toBeNull()
    expect(convertZonos3Status(null)).toBeNull()
    expect(convertZonos3Status({})).toBeNull()
    expect(convertZonos3Status(zonosStatus({ voices: [{ voice_id: 'zv_a' }] as Zonos3StatusDto['voices'] }))).toBeNull()
    expect(
      convertZonos3Status(zonosStatus({ model: { ...zonosStatus().model, disk_bytes: Number.NaN } })),
    ).toBeNull()
    const converted = convertZonos3Status(zonosStatus({}, { install_state: 'gone' as never }))
    expect(converted?.model.install_state).toBe('gone')
  })

  it('validates the backbone section and tolerates older payloads without it', () => {
    // An older backend without the section: the card falls back to an empty
    // backbone state instead of dropping the whole snapshot.
    const legacy = zonosStatus()
    delete (legacy as Partial<Zonos3StatusDto>).backbone
    expect(convertZonos3Status(legacy)?.backbone).toEqual({
      options: [],
      selected_value: null,
      available: true,
    })

    // A present but malformed section rejects the whole payload.
    expect(
      convertZonos3Status(zonosStatus({ backbone: { options: 'nope' } as never })),
    ).toBeNull()
    expect(
      convertZonos3Status(zonosStatus({
        backbone: {
          options: [{ value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 1 }],
          selected_value: 5,
          available: true,
        } as never,
      })),
    ).toBeNull()
    expect(
      convertZonos3Status(zonosStatus({
        backbone: {
          options: [{ value: '', display_name: 'backbone-ptq', stock: true }],
          selected_value: null,
          available: true,
        } as never,
      })),
    ).toBeNull()

    const valid = convertZonos3Status(zonosStatus({
      backbone: {
        options: [{ value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 1 }],
        selected_value: 'alt.gguf',
        available: false,
      },
    }))
    expect(valid?.backbone).toEqual({
      options: [{ value: '', display_name: 'backbone-ptq', stock: true, size_bytes: 1 }],
      selected_value: 'alt.gguf',
      available: false,
    })
  })

  it('guards the voices-changed payload', () => {
    expect(convertZonos3VoicesChanged({ voices: [voice()], selected_voice_id: VOICE_A })).toEqual({
      voices: [voice()],
      selectedVoiceId: VOICE_A,
    })
    expect(convertZonos3VoicesChanged({ voices: [] })).toEqual({ voices: [], selectedVoiceId: null })
    expect(convertZonos3VoicesChanged({ voices: [voice()], selected_voice_id: 5 })).toBeNull()
    expect(convertZonos3VoicesChanged(null)).toBeNull()
  })

  it('guards the runtime-changed payload against unknown load states', () => {
    expect(convertZonos3RuntimeChanged({ provider_id: PROVIDER_ID, load_state: 'busy' })).toEqual({
      providerId: PROVIDER_ID,
      loadState: 'busy',
      activeRequestId: null,
      errorCode: null,
    })
    expect(convertZonos3RuntimeChanged({ provider_id: PROVIDER_ID, load_state: 'flying' })).toBeNull()
    expect(convertZonos3RuntimeChanged({ load_state: 'busy' })).toBeNull()
    expect(convertZonos3RuntimeChanged('busy')).toBeNull()
  })

  it('maps load states and activation eligibility', () => {
    expect(zonos3LoadStatusKind('unloaded')).toBe('loading')
    expect(zonos3LoadStatusKind('loading')).toBe('loading')
    expect(zonos3LoadStatusKind('busy')).toBe('ready')
    expect(zonos3LoadStatusKind('load_failed')).toBe('error')
    expect(zonos3ProviderActivatable('installed')).toBe(true)
    expect(zonos3ProviderActivatable('installed_outdated')).toBe(true)
    expect(zonos3ProviderActivatable('missing')).toBe(false)
    expect(zonos3ProviderActivatable('installing')).toBe(false)
    expect(zonos3ProviderActivatable('broken')).toBe(false)
  })

  it('builds the language badge', () => {
    expect(zonos3LanguageBadge('ru')).toEqual({ code: 'RU', labelKey: 'tts.zonos3.language.ru', raw: 'ru' })
    expect(zonos3LanguageBadge('ru-RU').code).toBe('RU')
    expect(zonos3LanguageBadge('en').labelKey).toBeNull()
    expect(zonos3LanguageBadge('').code).toBe('—')
  })
})

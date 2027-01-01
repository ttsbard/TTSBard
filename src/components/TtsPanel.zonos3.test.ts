// @vitest-environment jsdom
// ROADMAP-155 task 015: TtsPanel + the ZONOS3 card over mocked IPC. The card
// renders in every kit state (no ⋯ visibility entry), re-emits `open-install`
// to the app shell and follows the persisted active `local-zonos3:` provider.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, defineComponent, h, nextTick, ref, type Ref } from 'vue'

const { invokeMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(async (_event?: string, _handler?: (payload: unknown) => void) => () => {}),
}))

vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))
vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }))

import TtsPanel from './TtsPanel.vue'
import { APP_SETTINGS_KEY, type AppSettingsContext } from '../types/settings'
import { TELEGRAM_AUTH_KEY, type UseTelegramAuthReturn } from '../composables/useTelegramAuth'
import { fallbackStateFixture } from '../test-utils/ttsFallback'
import { ZONOS3_STATUS_COMMAND } from '../ipc/zonos3'

const ZONOS3_PROVIDER_ID = 'local-zonos3:zonos3-mini'

const mounted: Array<{ unmount(): void }> = []

async function flush() {
  await Promise.resolve()
  await nextTick()
  await new Promise(resolve => setTimeout(resolve, 0))
  await nextTick()
}

function stubTelegramAuth(): UseTelegramAuthReturn {
  const falseRef = ref(false)
  const nullRef = ref<string | null>(null)
  return {
    status: ref('disconnected'),
    isConnected: falseRef,
    errorMessage: nullRef,
    hasError: falseRef,
    signOut: vi.fn(async () => {}),
    currentVoice: ref(null),
    savedVoices: ref([]),
    voiceLoading: falseRef,
    voiceError: nullRef,
    addVoiceCode: vi.fn(async () => {}),
    removeVoiceCode: vi.fn(async () => {}),
    selectVoice: vi.fn(async () => {}),
    loadSavedVoices: vi.fn(async () => {}),
    autoRefreshVoice: vi.fn(async () => {}),
    limits: ref(null),
    limitsLoading: falseRef,
    limitsError: nullRef,
    refreshLimits: vi.fn(async () => {}),
  } as unknown as UseTelegramAuthReturn
}

function stubAppSettings(initial: Record<string, unknown> | null = null) {
  const settings = ref<Record<string, unknown> | null>(initial)
  return {
    settings,
    isLoading: ref(false),
    error: ref<string | null>(null),
    reload: vi.fn(async () => {}),
  }
}

function zonos3StatusPayload() {
  return {
    model: {
      package_id: 'zonos3-mini',
      provider_id: ZONOS3_PROVIDER_ID,
      display_name: 'ZONOS3-Mini',
      language: 'ru',
      install_state: 'installed',
      outdated: false,
      components: [
        { group: 'backbone', version: 'base-r1', present: true },
        { group: 'shared', version: 'base-r1', present: true },
        { group: 'heads', version: 'heads-r1', present: true },
      ],
      disk_bytes: 3_221_225_472,
      error_code: null,
    },
    runtime: { load_state: 'unloaded', active_request_id: null, error_code: null },
    voices: [
      { voice_id: 'zv_01JEXA7Q', display_name: 'Мой голос', duration_seconds: 6.2, available: true },
    ],
    selected_voice_id: 'zv_01JEXA7Q',
  }
}

async function mountPanel(options: { onOpenInstall?: () => void } = {}): Promise<{
  host: HTMLElement
  settings: Ref<Record<string, unknown> | null>
}> {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const appSettings = stubAppSettings()
  const hostComponent = defineComponent({
    setup() {
      return () => h(TtsPanel, { onOpenInstall: () => options.onOpenInstall?.() })
    },
  })
  const app = createApp(hostComponent)
  app.provide(APP_SETTINGS_KEY, appSettings as unknown as AppSettingsContext)
  app.provide(TELEGRAM_AUTH_KEY, stubTelegramAuth())
  app.mount(host)
  mounted.push({
    unmount() {
      app.unmount()
      host.remove()
    },
  })
  await flush()
  return { host, settings: appSettings.settings }
}

function mockIpc(statusPayload: unknown, fallbackState = fallbackStateFixture()) {
  invokeMock.mockImplementation((command: string) => {
    if (command === ZONOS3_STATUS_COMMAND) return Promise.resolve(statusPayload)
    if (command === 'get_tts_fallback_state') return Promise.resolve(fallbackState)
    if (command === 'list_pocket_models') return Promise.resolve([])
    return Promise.resolve(null)
  })
}

beforeEach(() => {
  invokeMock.mockReset()
  listenMock.mockReset()
  listenMock.mockImplementation(async () => () => {})
})

afterEach(() => {
  for (const item of mounted.splice(0)) item.unmount()
})

describe('TtsPanel ZONOS3 integration (mock backend)', () => {
  it('renders the ZONOS3 card without a visibility entry and reads its own status', async () => {
    mockIpc(zonos3StatusPayload())

    const { host } = await mountPanel()
    const slot = host.querySelector('.provider-slot:last-child') as HTMLElement
    expect(slot.querySelector('.zonos3-voice-list')).not.toBeNull()
    expect(slot.textContent).toContain('ZONOS3-Mini')

    // The card loads its own snapshot; no panel-level zonos3 invoke happened.
    expect(invokeMock).toHaveBeenCalledWith(ZONOS3_STATUS_COMMAND)

    // The ⋯ menu has no ZONOS3 entry: the card is always visible.
    const visibilityButton = host.querySelector('.visibility-button') as HTMLButtonElement
    visibilityButton.click()
    await flush()
    const labels = [...host.querySelectorAll('.visibility-popover label')].map(
      label => label.textContent ?? '',
    )
    expect(labels.some(label => label.includes('ZONOS3'))).toBe(false)
  })

  it('re-emits the card intent to open the installation page', async () => {
    // The card shows the «Открыть установку» path only without a kit.
    mockIpc({
      model: {
        package_id: 'zonos3-mini',
        provider_id: ZONOS3_PROVIDER_ID,
        display_name: 'ZONOS3-Mini',
        language: 'ru',
        install_state: 'missing',
        outdated: false,
        components: [],
        disk_bytes: 0,
        error_code: null,
      },
      runtime: { load_state: 'unloaded', active_request_id: null, error_code: null },
      voices: [],
      selected_voice_id: null,
    })

    let openInstallCalls = 0
    const { host } = await mountPanel({ onOpenInstall: () => { openInstallCalls += 1 } })

    const openButton = [...host.querySelectorAll<HTMLButtonElement>('.zonos3-open-install-button')][0]
    expect(openButton).not.toBeNull()
    openButton!.click()
    await flush()
    expect(openInstallCalls).toBe(1)
  })

  it('marks the card active after the persisted zonos3 provider is restored', async () => {
    mockIpc(zonos3StatusPayload())

    const { host, settings } = await mountPanel()
    settings.value = {
      tts: {
        provider: null,
        provider_id: ZONOS3_PROVIDER_ID,
        visible_provider_ids: ['silero'],
        providers: [
          { id: 'silero', display_name: 'Silero Bot', kind: 'silero', active: false },
          { id: ZONOS3_PROVIDER_ID, display_name: 'ZONOS3-Mini', kind: 'zonos3', active: true },
        ],
        telegram: { synthesis_response_timeout_ms: 60000 },
        openai: {},
        local: {},
        fish: {},
        elevenlabs: {},
      },
      audio: { speaker_device: null, speaker_volume: 100 },
    }
    await flush()

    const slot = host.querySelector('.provider-slot:last-child') as HTMLElement
    const radio = slot.querySelector<HTMLInputElement>('input[name="zonos3-provider"]')!
    expect(radio.checked).toBe(true)
  })

  it('carries the active fallback ring and badge for the zonos3 reserve', async () => {
    mockIpc(
      zonos3StatusPayload(),
      fallbackStateFixture({
        settings: {
          enabled: true,
          provider_id: ZONOS3_PROVIDER_ID,
          timeout_secs: 20,
          phrase_count: 3,
        },
        phase: 'fallback',
        active_provider_id: ZONOS3_PROVIDER_ID,
        candidates: [
          { id: ZONOS3_PROVIDER_ID, kind: 'zonos3', label: 'ZONOS3-Mini', voice: 'zv_01JEXA7Q' },
        ],
      }),
    )

    const { host } = await mountPanel()
    const slot = host.querySelector('.provider-slot--fallback') as HTMLElement
    expect(slot).not.toBeNull()
    expect(slot.textContent).toContain('ZONOS3-Mini')
    expect(slot.querySelector('.fallback-badge')?.textContent).toBe('Reserve')
    // Exactly one active ring: the zonos3 card is the serving reserve.
    expect(host.querySelectorAll('.provider-slot--fallback')).toHaveLength(1)
  })
})

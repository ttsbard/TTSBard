// @vitest-environment jsdom
// ROADMAP-147 stage 4: TtsPanel + permanently docked compact fallback row
// over mocked IPC. The real stage 2 backend is not part of this run; every
// Tauri command and event is served by the in-test mock (documented
// difference vs native run).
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
import { TTS_FALLBACK_CHANGED_EVENT } from '../ipc/ttsFallback'

let eventHandlers: Array<(payload: unknown) => void> = []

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

async function mountPanel(): Promise<{ host: HTMLElement; settings: Ref<Record<string, unknown> | null> }> {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const appSettings = stubAppSettings()
  const app = createApp(defineComponent({ render: () => h(TtsPanel) }))
  // The stub keeps settings loosely typed so tests can mutate the snapshot.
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

function mockFallbackState(state: ReturnType<typeof fallbackStateFixture>) {
  invokeMock.mockImplementation((command: string) => {
    if (command === 'get_tts_fallback_state') return Promise.resolve(state)
    if (command === 'list_pocket_models') return Promise.resolve([])
    return Promise.resolve(null)
  })
}

beforeEach(() => {
  invokeMock.mockReset()
  listenMock.mockReset()
  listenMock.mockImplementation(async (_event?: string, handler?: (payload: unknown) => void) => {
    if (_event === TTS_FALLBACK_CHANGED_EVENT && handler) {
      eventHandlers.push(handler)
      return () => {
        eventHandlers = eventHandlers.filter(registered => registered !== handler)
      }
    }
    return () => {}
  })
})

afterEach(() => {
  for (const item of mounted.splice(0)) item.unmount()
  eventHandlers = []
})

describe('TtsPanel fallback integration (mock backend)', () => {
  it('keeps only the visibility menu on top and docks the collapsed row below the list', async () => {
    mockFallbackState(fallbackStateFixture())

    const { host } = await mountPanel()
    // The stage 3 toggle button is gone; the `⋯` visibility menu remains.
    expect(host.querySelector('.tts-fallback-toggle')).toBeNull()
    expect(host.querySelector('.visibility-button')).not.toBeNull()

    // The compact row is present in every switch state without any click.
    const row = host.querySelector('#tts-fallback-form') as HTMLElement
    expect(row).not.toBeNull()
    const rowSwitch = row.querySelector('input[name="tts-fallback-enabled"]') as HTMLInputElement
    expect(rowSwitch.checked).toBe(true)
    const disclosure = row.querySelector('.tts-fallback-disclosure') as HTMLButtonElement
    expect(disclosure.getAttribute('aria-expanded')).toBe('false')
    expect(disclosure.getAttribute('aria-controls')).toBe('tts-fallback-fields')
    expect(row.querySelector('#tts-fallback-fields')).toBeNull()
    // The ready reserve is named in the collapsed row.
    expect(row.querySelector('[role="status"]')?.textContent).toContain('Pocket TTS — Shtorm RU v2 Fast — Shtorm')

    const scroll = host.querySelector('.tts-panel-scroll')!
    // Document order: toolbar → scrollable list → pinned compact row.
    expect(scroll.compareDocumentPosition(row) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  })

  it('expands the settings from the row and keeps the mode state across collapsing', async () => {
    mockFallbackState(fallbackStateFixture())

    const { host } = await mountPanel()
    const row = host.querySelector('#tts-fallback-form') as HTMLElement
    const disclosure = row.querySelector('.tts-fallback-disclosure') as HTMLButtonElement
    disclosure.click()
    await flush()
    expect(disclosure.getAttribute('aria-expanded')).toBe('true')
    expect(row.querySelector('#tts-fallback-fields')).not.toBeNull()

    const checkbox = row.querySelector('input[name="tts-fallback-enabled"]') as HTMLInputElement
    expect(checkbox.checked).toBe(true)
    checkbox.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith('set_tts_fallback_settings', {
      settings: expect.objectContaining({ enabled: false }),
    })

    // Collapse and reopen: the mode (enabled=false) is still shown.
    disclosure.click()
    await flush()
    disclosure.click()
    await flush()
    const checkboxAfter = row.querySelector('input[name="tts-fallback-enabled"]') as HTMLInputElement
    expect(checkboxAfter.checked).toBe(false)
  })

  it('auto-expands the settings when enabling the mode without a chosen reserve', async () => {
    mockFallbackState(fallbackStateFixture({
      settings: { enabled: false, provider_id: null, timeout_secs: 20, phrase_count: 3 },
      phase: 'disabled',
    }))

    const { host } = await mountPanel()
    const row = host.querySelector('#tts-fallback-form') as HTMLElement
    expect(row.querySelector('#tts-fallback-fields')).toBeNull()
    const checkbox = row.querySelector('input[name="tts-fallback-enabled"]') as HTMLInputElement
    checkbox.click()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith('set_tts_fallback_settings', {
      settings: expect.objectContaining({ enabled: true, provider_id: null }),
    })
    expect(row.querySelector('#tts-fallback-fields')).not.toBeNull()
  })

  it('highlights the actually serving fallback card with a label distinct from the primary radio', async () => {
    invokeMock.mockImplementation((command: string) => {
      if (command === 'get_tts_fallback_state') {
        return Promise.resolve(fallbackStateFixture({
          primary_id: 'silero',
          phase: 'fallback',
          remaining: 3,
          active_provider_id: 'local-pocket:shtorm',
        }))
      }
      if (command === 'list_pocket_models') return Promise.resolve([])
      return Promise.resolve(null)
    })

    const { host } = await mountPanel()
    const slot = host.querySelector('.provider-slot--fallback') as HTMLElement
    expect(slot).not.toBeNull()
    // Pocket card lives in the highlighted slot, Silero keeps only its primary radio.
    expect(slot.querySelector('.pocket-empty')).not.toBeNull()
    // The strong accent badge replaces the calm one while the reserve serves.
    expect(slot.querySelector('.fallback-badge')?.textContent).toBe('Reserve')
    expect(slot.querySelector('.fallback-badge--idle')).toBeNull()
    // Exactly one highlight.
    expect(host.querySelectorAll('.provider-slot--fallback')).toHaveLength(1)
  })

  it('keeps the highlight during probing and marks the concrete piper model row', async () => {
    invokeMock.mockImplementation((command: string) => {
      if (command === 'get_tts_fallback_state') {
        return Promise.resolve(fallbackStateFixture({
          primary_id: 'silero',
          phase: 'probing',
          remaining: 0,
          // The serving fallback is the configured one (backend invariant).
          settings: { enabled: true, provider_id: 'local-piper:ru-irina-medium', timeout_secs: 20, phrase_count: 3 },
          active_provider_id: 'local-piper:ru-irina-medium',
          candidates: [
            { id: 'openai', kind: 'openai', label: 'OpenAI TTS', voice: 'alloy' },
            {
              id: 'local-piper:ru-irina-medium',
              kind: 'piper',
              label: 'ru_RU-irina-medium-quality-model-name',
              voice: 'local-piper:ru-irina-medium:Irina Medium',
            },
          ],
        }))
      }
      if (command === 'list_pocket_models') return Promise.resolve([])
      return Promise.resolve(null)
    })

    const { host, settings } = await mountPanel()
    settings.value = {
      tts: {
        provider: 'silero',
        provider_id: 'silero',
        visible_provider_ids: ['silero', 'openai', 'fish', 'elevenlabs', 'local-http', 'pocket', 'piper'],
        providers: [
          { id: 'silero', display_name: 'Silero Bot', kind: 'silero', active: true },
          { id: 'local-piper:ru-irina-medium', display_name: 'ru_RU-irina-medium', kind: 'piper', active: false },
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

    // Highlight survives in probing while fallback audio is still playing.
    expect(host.querySelectorAll('.provider-slot--fallback')).toHaveLength(1)
    const piperRow = host.querySelector('.local-model-row--fallback') as HTMLElement
    expect(piperRow).not.toBeNull()
    expect(piperRow.textContent).toContain('ru_RU-irina-medium')
    // The serving model carries the strong (non-idle) tag.
    expect(piperRow.querySelector('.local-model-fallback-tag')?.textContent).toBe('Reserve')
    expect(piperRow.querySelector('.local-model-fallback-tag')?.classList.contains('local-model-fallback-tag--idle')).toBe(false)

    // The compact row reports the running check.
    const row = host.querySelector('#tts-fallback-form') as HTMLElement
    expect(row.querySelector('[role="status"]')?.textContent).toContain('Checking the primary')
  })

  it('marks the active model row precisely when a job snapshot serves another model of the same engine', async () => {
    // An old job keeps its snapshot pair: the assigned reserve is model A,
    // while active_provider_id points at model B of the same Piper engine.
    const modelA = 'local-piper:ru-model-a'
    const modelB = 'local-piper:ru-model-b'
    invokeMock.mockImplementation((command: string) => {
      if (command === 'get_tts_fallback_state') {
        return Promise.resolve(fallbackStateFixture({
          primary_id: 'silero',
          phase: 'fallback',
          remaining: 2,
          reason: 'primary_timeout',
          settings: { enabled: true, provider_id: modelA, timeout_secs: 20, phrase_count: 3 },
          active_provider_id: modelB,
          candidates: [
            { id: modelA, kind: 'piper', label: 'ru-model-a', voice: `${modelA}:Voice A` },
            { id: modelB, kind: 'piper', label: 'ru-model-b', voice: `${modelB}:Voice B` },
          ],
        }))
      }
      if (command === 'list_pocket_models') return Promise.resolve([])
      return Promise.resolve(null)
    })

    const { host, settings } = await mountPanel()
    settings.value = {
      tts: {
        provider: 'silero',
        provider_id: 'silero',
        visible_provider_ids: ['silero', 'piper'],
        providers: [
          { id: 'silero', display_name: 'Silero Bot', kind: 'silero', active: true },
          { id: modelA, display_name: 'ru-model-a', kind: 'piper', active: false },
          { id: modelB, display_name: 'ru-model-b', kind: 'piper', active: false },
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

    // The card highlight follows the active ID (already the case).
    const slot = host.querySelector('.provider-slot--fallback') as HTMLElement
    expect(slot).not.toBeNull()
    expect(slot.textContent).toContain('ru-model-b')

    // The serving row is marked strongly, the assigned row calmly, and the
    // radios keep their own primary state.
    const rows = [...host.querySelectorAll<HTMLElement>('.local-model-row')]
    const rowA = rows.find(row => row.textContent?.includes('ru-model-a'))!
    const rowB = rows.find(row => row.textContent?.includes('ru-model-b'))!
    expect(rowB.classList.contains('local-model-row--fallback')).toBe(true)
    expect(rowA.classList.contains('local-model-row--fallback')).toBe(false)
    const tagB = rowB.querySelector('.local-model-fallback-tag')!
    expect(tagB.classList.contains('local-model-fallback-tag--idle')).toBe(false)
    const tagA = rowA.querySelector('.local-model-fallback-tag')!
    expect(tagA.classList.contains('local-model-fallback-tag--idle')).toBe(true)
    const radios = rows.map(row => row.querySelector('input[type="radio"]') as HTMLInputElement)
    expect(radios.every(radio => !radio.checked)).toBe(true)
  })

  it('reloads the fallback state when the primary or catalog signature changes', async () => {
    mockFallbackState(fallbackStateFixture())

    const { settings } = await mountPanel()
    const loadsAfterMount = invokeMock.mock.calls.filter(
      ([command]) => command === 'get_tts_fallback_state',
    ).length
    expect(loadsAfterMount).toBeGreaterThan(0)

    settings.value = {
      tts: {
        provider: 'openai',
        provider_id: 'openai',
        providers: [
          { id: 'openai', display_name: 'OpenAI TTS', kind: 'openai', active: true },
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

    const loadsAfterChange = invokeMock.mock.calls.filter(
      ([command]) => command === 'get_tts_fallback_state',
    ).length
    expect(loadsAfterChange).toBeGreaterThan(loadsAfterMount)
  })

  it('drops the strong highlight on reset and leaves the calm configured mark', async () => {
    mockFallbackState(fallbackStateFixture({
      phase: 'fallback',
      active_provider_id: 'local-pocket:shtorm',
    }))

    const { host } = await mountPanel()
    expect(host.querySelectorAll('.provider-slot--fallback')).toHaveLength(1)

    const listener = eventHandlers[eventHandlers.length - 1]
    listener?.({
      event: TTS_FALLBACK_CHANGED_EVENT,
      id: 1,
      payload: fallbackStateFixture({ phase: 'ready', active_provider_id: null }),
    })
    await flush()
    expect(host.querySelectorAll('.provider-slot--fallback')).toHaveLength(0)
    // The configured reserve stays calmly marked while it remains enabled.
    expect(host.querySelector('.provider-slot--fallback-idle .fallback-badge--idle')).not.toBeNull()
  })

  it('keeps a hidden configured reserve visible with the calm mark and re-applies visibility on disable', async () => {
    const candidates = [
      { id: 'openai', kind: 'openai', label: 'OpenAI TTS', voice: 'alloy' },
      { id: 'local-http', kind: 'local', label: 'Local server', voice: '' },
    ]
    const enabledState = fallbackStateFixture({
      primary_id: 'silero',
      phase: 'ready',
      active_provider_id: null,
      settings: { enabled: true, provider_id: 'local-http', timeout_secs: 20, phrase_count: 3 },
      candidates,
    })
    mockFallbackState(enabledState)

    const { host, settings } = await mountPanel()
    // Local HTTP is hidden through the ⋯ menu (persisted visibility).
    settings.value = {
      tts: {
        provider: 'silero',
        provider_id: 'silero',
        visible_provider_ids: ['silero', 'openai'],
        providers: [
          { id: 'silero', display_name: 'Silero Bot', kind: 'silero', active: true },
          { id: 'local-http', display_name: 'Local server', kind: 'local', active: false },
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

    const renderedSlots = () => [...host.querySelectorAll<HTMLElement>('.provider-slot')]
      .filter(slot => slot.style.display !== 'none')
    // Stage 4: the valid enabled reserve stays visible even though the ⋯
    // menu hides its card, with the calm mark instead of the active ring.
    // The always-present ZONOS3 card (ROADMAP-155) adds one slot on top of
    // the visibility-driven ones.
    expect(renderedSlots()).toHaveLength(4)
    expect(host.querySelector('.provider-slot--fallback')).toBeNull()
    const idleSlot = host.querySelector('.provider-slot--fallback-idle') as HTMLElement
    expect(idleSlot).not.toBeNull()
    expect(idleSlot.textContent).toContain('Local server')
    expect(idleSlot.querySelector('.fallback-badge--idle')?.textContent).toBe('Reserve')

    const findMenuCheckbox = (label: string) =>
      [...host.querySelectorAll<HTMLInputElement>('.visibility-popover input')]
        .find(input => input.closest('label')?.textContent?.includes(label))
    const visibilityCalls = () => invokeMock.mock.calls.filter(
      ([command]) => command === 'set_visible_tts_provider_ids',
    )

    // The assigned reserve pins its hidden entry: shown checked and disabled
    // with the Reserve caption, while the persisted list stays untouched.
    const visibilityButton = host.querySelector('.visibility-button') as HTMLButtonElement
    visibilityButton.click()
    await flush()
    const localCheckbox = findMenuCheckbox('Local server')
    expect(localCheckbox?.checked).toBe(true)
    expect(localCheckbox?.disabled).toBe(true)
    expect(localCheckbox?.closest('label')?.querySelector('.visibility-active')?.textContent).toBe('Reserve')

    // The handler guard mirrors the disabled state: a dispatched change on
    // the pinned entry writes nothing (a plain click is blocked for disabled
    // inputs, so the event is sent explicitly).
    localCheckbox?.dispatchEvent(new Event('change'))
    await flush()
    expect(visibilityCalls()).toHaveLength(0)
    expect(localCheckbox?.checked).toBe(true)

    // Toggling another entry keeps the pinned reserve out of the saved list.
    const openaiCheckbox = findMenuCheckbox('OpenAI TTS')
    openaiCheckbox?.click()
    await flush()
    expect(visibilityCalls()).toHaveLength(1)
    expect(visibilityCalls()[0]?.[1]?.providerIds).toEqual(['silero'])
    expect(findMenuCheckbox('Local server')?.checked).toBe(true)
    expect(findMenuCheckbox('Local server')?.disabled).toBe(true)
    // Restore the entry so the later slot count matches the persisted list.
    findMenuCheckbox('OpenAI TTS')?.click()
    await flush()
    expect(visibilityCalls()).toHaveLength(2)
    expect(visibilityCalls()[1]?.[1]?.providerIds).toEqual(['silero', 'openai'])

    const listener = eventHandlers[eventHandlers.length - 1]

    // Ready → unavailable: the assignment still pins the entry and keeps the
    // card visible, while the phase-gated calm mark drops.
    listener?.({
      event: TTS_FALLBACK_CHANGED_EVENT,
      id: 2,
      payload: fallbackStateFixture({
        primary_id: 'silero',
        phase: 'unavailable',
        active_provider_id: null,
        settings: { enabled: true, provider_id: 'local-http', timeout_secs: 20, phrase_count: 3 },
        candidates,
      }),
    })
    await flush()
    // The always-present ZONOS3 card adds one slot to the visibility-driven
    // three (see the first count in this test).
    expect(renderedSlots()).toHaveLength(4)
    expect(host.querySelector('.provider-slot--fallback-idle')).toBeNull()
    expect(host.textContent).toContain('Local server')
    const pinnedUnavailable = findMenuCheckbox('Local server')
    expect(pinnedUnavailable?.checked).toBe(true)
    expect(pinnedUnavailable?.disabled).toBe(true)
    expect(pinnedUnavailable?.closest('label')?.querySelector('.visibility-active')?.textContent).toBe('Reserve')
    expect(visibilityCalls()).toHaveLength(2)

    // Close the popover again.
    visibilityButton.click()
    await flush()

    // Disabling the reserve re-applies the persisted visibility: the card
    // hides again and the menu checkbox returns to its original unchecked
    // preference without any visibility change.
    listener?.({
      event: TTS_FALLBACK_CHANGED_EVENT,
      id: 3,
      payload: fallbackStateFixture({
        primary_id: 'silero',
        phase: 'disabled',
        active_provider_id: null,
        settings: { enabled: false, provider_id: 'local-http', timeout_secs: 20, phrase_count: 3 },
        candidates,
      }),
    })
    await flush()
    expect(host.querySelector('.provider-slot--fallback-idle')).toBeNull()
    expect(renderedSlots()).toHaveLength(3)
    expect(host.textContent).not.toContain('Local server')
    expect(visibilityCalls()).toHaveLength(2)

    visibilityButton.click()
    await flush()
    const checkboxAfterDisable = findMenuCheckbox('Local server')
    expect(checkboxAfterDisable?.checked).toBe(false)
    expect(checkboxAfterDisable?.disabled).toBe(false)
    expect(checkboxAfterDisable?.closest('label')?.querySelector('.visibility-active')).toBeNull()

    // Re-assigning the reserve moves the pin to the new entry; the previous
    // one keeps its normal checkbox behavior.
    listener?.({
      event: TTS_FALLBACK_CHANGED_EVENT,
      id: 4,
      payload: fallbackStateFixture({
        primary_id: 'silero',
        phase: 'ready',
        active_provider_id: null,
        settings: { enabled: true, provider_id: 'openai', timeout_secs: 20, phrase_count: 3 },
        candidates,
      }),
    })
    await flush()
    const openaiAfterReassign = findMenuCheckbox('OpenAI TTS')
    expect(openaiAfterReassign?.checked).toBe(true)
    expect(openaiAfterReassign?.disabled).toBe(true)
    expect(openaiAfterReassign?.closest('label')?.querySelector('.visibility-active')?.textContent).toBe('Reserve')
    expect(findMenuCheckbox('Local server')?.disabled).toBe(false)
    expect(findMenuCheckbox('Local server')?.checked).toBe(false)
  })

  it.each([
    { label: 'Piper', providerId: 'local-piper:ru-irina-medium' },
    { label: 'Pocket TTS', providerId: 'local-pocket:shtorm' },
    { label: 'OpenAI TTS', providerId: 'openai' },
  ])('pins the $label entry for an assigned reserve', async ({ label, providerId }) => {
    // Piper and Pocket resolve from the model-ID prefix alone (no candidate
    // carries the assigned model); builtin IDs resolve directly. The entry is
    // hidden in the persisted list, so the forced check is observable.
    mockFallbackState(fallbackStateFixture({
      primary_id: 'silero',
      phase: 'ready',
      settings: { enabled: true, provider_id: providerId, timeout_secs: 20, phrase_count: 3 },
      candidates: [{ id: 'openai', kind: 'openai', label: 'OpenAI TTS', voice: 'alloy' }],
    }))

    const { host, settings } = await mountPanel()
    settings.value = {
      tts: {
        provider: 'silero',
        provider_id: 'silero',
        visible_provider_ids: ['silero'],
        providers: [
          { id: 'silero', display_name: 'Silero Bot', kind: 'silero', active: true },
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

    const visibilityButton = host.querySelector('.visibility-button') as HTMLButtonElement
    visibilityButton.click()
    await flush()
    const checkbox = [...host.querySelectorAll<HTMLInputElement>('.visibility-popover input')]
      .find(input => input.closest('label')?.textContent?.includes(label))
    expect(checkbox?.checked).toBe(true)
    expect(checkbox?.disabled).toBe(true)
    expect(checkbox?.closest('label')?.querySelector('.visibility-active')?.textContent).toBe('Reserve')
    // The pin touches exactly one entry: only the active primary and the
    // assigned reserve are disabled.
    expect(
      [...host.querySelectorAll<HTMLInputElement>('.visibility-popover input')].filter(input => input.disabled),
    ).toHaveLength(2)
  })

  it('prefers the active caption when the primary shares the reserve entry', async () => {
    // Primary is a Pocket model and the reserve another Pocket model: both
    // map to the single pocket entry, so the Active caption wins.
    mockFallbackState(fallbackStateFixture({
      primary_id: 'local-pocket:model-a',
      phase: 'ready',
      settings: { enabled: true, provider_id: 'local-pocket:model-b', timeout_secs: 20, phrase_count: 3 },
      candidates: [{ id: 'local-pocket:model-b', kind: 'pocket', label: 'Model B', voice: '' }],
    }))

    const { host, settings } = await mountPanel()
    settings.value = {
      tts: {
        provider: 'silero',
        provider_id: 'silero',
        visible_provider_ids: ['silero', 'openai'],
        providers: [
          { id: 'silero', display_name: 'Silero Bot', kind: 'silero', active: false },
          { id: 'local-pocket:model-a', display_name: 'Model A', kind: 'pocket', active: true },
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

    const visibilityButton = host.querySelector('.visibility-button') as HTMLButtonElement
    visibilityButton.click()
    await flush()
    const pocketCheckbox = [...host.querySelectorAll<HTMLInputElement>('.visibility-popover input')]
      .find(input => input.closest('label')?.textContent?.includes('Pocket TTS'))
    expect(pocketCheckbox?.checked).toBe(true)
    expect(pocketCheckbox?.disabled).toBe(true)
    const caption = pocketCheckbox?.closest('label')?.querySelector('.visibility-active')?.textContent
    expect(caption).toBe('active')
    expect(caption).not.toBe('Reserve')
  })

  it('shows the form error with retry when the backend does not answer', async () => {
    invokeMock.mockImplementation((command: string) => {
      if (command === 'get_tts_fallback_state') return Promise.reject('command not found')
      if (command === 'list_pocket_models') return Promise.resolve([])
      return Promise.resolve(null)
    })

    const { host } = await mountPanel()
    // The docked row is always present; no toggle click is needed.
    const form = host.querySelector('#tts-fallback-form')!
    expect(form.querySelector('[role="status"]')?.textContent).toContain('The fallback state is unavailable.')
    expect(form.querySelector('[role="alert"]')?.textContent).toContain('Could not load the fallback state')

    invokeMock.mockImplementation((command: string) => {
      if (command === 'get_tts_fallback_state') return Promise.resolve(fallbackStateFixture())
      return Promise.resolve(null)
    })
    const retry = form.querySelector('[role="alert"] button') as HTMLButtonElement
    retry.click()
    await flush()
    expect(form.querySelector('[role="alert"]')).toBeNull()
    expect(form.querySelector('.tts-fallback-disclosure')).not.toBeNull()
  })

  // Fish/ElevenLabs readiness follows the saved voice identity, so the panel
  // must refresh the candidates when the settings snapshot carries a new
  // fish.reference_id / elevenlabs.voice_id — without a remount and without
  // any manual refresh (the settings-changed path only replaces the snapshot).
  function voiceSettingsSnapshot(voices: { fish?: string; elevenlabs?: string } = {}) {
    return {
      tts: {
        provider: 'silero',
        provider_id: 'silero',
        visible_provider_ids: ['silero', 'openai', 'fish', 'elevenlabs'],
        providers: [
          { id: 'silero', display_name: 'Silero Bot', kind: 'silero', active: true },
        ],
        telegram: { synthesis_response_timeout_ms: 60000 },
        openai: {},
        local: {},
        fish: { reference_id: voices.fish ?? '' },
        elevenlabs: { voice_id: voices.elevenlabs ?? '' },
      },
      audio: { speaker_device: null, speaker_volume: 100 },
    }
  }

  // The saved voice is the backend readiness signal, so each provider case
  // must fail if its own field drops out of the catalog signature.
  it.each([
    {
      provider: 'Fish',
      candidateId: 'fish',
      candidateLabel: 'Fish Audio',
      voice: 'My Voice',
      voiceKey: 'fish' as const,
      savedVoice: 'ref-voice-1',
    },
    {
      provider: 'ElevenLabs',
      candidateId: 'elevenlabs',
      candidateLabel: 'ElevenLabs',
      // Real ElevenLabs voice ID shape (Rachel), not a placeholder.
      voice: 'Rachel',
      savedVoice: '21m00Tcm4TlvDq8ikWAM',
      voiceKey: 'elevenlabs' as const,
    },
  ])('adds the $provider candidate as soon as the first voice is saved', async (c) => {
    // Before the voice exists the backend does not offer the provider at all.
    mockFallbackState(fallbackStateFixture({
      candidates: [{ id: 'openai', kind: 'openai', label: 'OpenAI TTS', voice: 'alloy' }],
    }))

    const { host, settings } = await mountPanel()
    settings.value = voiceSettingsSnapshot()
    await flush()

    const disclosure = host.querySelector('.tts-fallback-disclosure') as HTMLButtonElement
    disclosure.click()
    await flush()
    const select = host.querySelector('#tts-fallback-provider') as HTMLSelectElement
    expect([...select.options].some(option => option.value === c.candidateId)).toBe(false)

    // Backend saves the first voice: the canonical fallback DTO gains the
    // provider candidate and the settings snapshot carries the voice id.
    mockFallbackState(fallbackStateFixture({
      candidates: [
        { id: 'openai', kind: 'openai', label: 'OpenAI TTS', voice: 'alloy' },
        { id: c.candidateId, kind: c.candidateId, label: c.candidateLabel, voice: c.voice },
      ],
    }))
    settings.value = voiceSettingsSnapshot({ [c.voiceKey]: c.savedVoice })
    await flush()

    const candidateOption = [...select.options].find(option => option.value === c.candidateId)
    expect(candidateOption).toBeDefined()
    expect(candidateOption!.textContent).toContain(c.candidateLabel)
    expect(candidateOption!.textContent).toContain(c.voice)
    expect(candidateOption!.disabled).toBe(false)
  })

  it('marks the saved Fish reserve missing when the voice is cleared', async () => {
    mockFallbackState(fallbackStateFixture({
      settings: { enabled: true, provider_id: 'fish', timeout_secs: 20, phrase_count: 3 },
      candidates: [
        { id: 'openai', kind: 'openai', label: 'OpenAI TTS', voice: 'alloy' },
        { id: 'fish', kind: 'fish', label: 'Fish Audio', voice: 'My Voice' },
      ],
    }))

    const { host, settings } = await mountPanel()
    settings.value = voiceSettingsSnapshot({ fish: 'ref-voice-1' })
    await flush()

    const disclosure = host.querySelector('.tts-fallback-disclosure') as HTMLButtonElement
    disclosure.click()
    await flush()
    const select = host.querySelector('#tts-fallback-provider') as HTMLSelectElement
    let fishOption = [...select.options].find(option => option.value === 'fish')
    expect(fishOption).toBeDefined()
    expect(fishOption!.disabled).toBe(false)

    // The voice is reset: the backend drops Fish from the candidates while
    // the saved choice stays assigned and is shown as missing.
    mockFallbackState(fallbackStateFixture({
      phase: 'unavailable',
      settings: { enabled: true, provider_id: 'fish', timeout_secs: 20, phrase_count: 3 },
      candidates: [{ id: 'openai', kind: 'openai', label: 'OpenAI TTS', voice: 'alloy' }],
    }))
    settings.value = voiceSettingsSnapshot()
    await flush()

    fishOption = [...select.options].find(option => option.value === 'fish')
    expect(fishOption).toBeDefined()
    expect(fishOption!.disabled).toBe(true)
    expect(fishOption!.textContent).toContain('fish')
  })
})

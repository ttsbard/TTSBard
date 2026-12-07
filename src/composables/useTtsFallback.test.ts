// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { fallbackStateFixture } from '../test-utils/ttsFallback'

const { invokeMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(async (_event?: string, _handler?: (event: unknown) => void) => () => {}),
}))

vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))
vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }))

import { createTtsFallbackController } from './useTtsFallback'
import {
  GET_TTS_FALLBACK_STATE_COMMAND,
  SET_TTS_FALLBACK_SETTINGS_COMMAND,
  TTS_FALLBACK_CHANGED_EVENT,
} from '../ipc/ttsFallback'
import { t } from '../i18n'

// The real listen() hands the handler a Tauri Event object, not the payload.
interface EventWrapper {
  event: string
  id: number
  payload: unknown
}

let eventHandlers: Array<(event: EventWrapper) => void> = []
let eventId = 0

function emitFallbackEvent(payload: unknown): void {
  eventId += 1
  const wrapper: EventWrapper = { event: TTS_FALLBACK_CHANGED_EVENT, id: eventId, payload }
  for (const handler of eventHandlers) handler(wrapper)
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

async function flushPromises(): Promise<void> {
  for (let tick = 0; tick < 4; tick += 1) {
    await Promise.resolve()
  }
}

beforeEach(() => {
  invokeMock.mockReset()
  listenMock.mockReset()
  listenMock.mockImplementation(async (_event?: string, handler?: (event: EventWrapper) => void) => {
    eventHandlers.push(handler!)
    return () => {
      eventHandlers = eventHandlers.filter(registered => registered !== handler)
    }
  })
})

afterEach(() => {
  eventHandlers = []
})

describe('createTtsFallbackController', () => {
  it('loads state and marks the backend available', async () => {
    invokeMock.mockResolvedValue(fallbackStateFixture())
    const controller = createTtsFallbackController()

    await controller.load()
    expect(invokeMock).toHaveBeenCalledWith(GET_TTS_FALLBACK_STATE_COMMAND)
    expect(controller.available.value).toBe(true)
    expect(controller.state.value?.settings.provider_id).toBe('local-pocket:shtorm')
    expect(controller.error.value).toBeNull()
    controller.stop()
  })

  it('degrades gracefully when the command is missing (backend not integrated)', async () => {
    invokeMock.mockRejectedValue('Command get_tts_fallback_state not found')
    const controller = createTtsFallbackController()

    await controller.load()
    expect(controller.available.value).toBe(false)
    expect(controller.state.value).toBeNull()
    expect(controller.loading.value).toBe(false)
    expect(controller.error.value).toBe(t('tts.fallback.error.load'))
    controller.stop()
  })

  it('applies tts-fallback-changed events', async () => {
    invokeMock.mockResolvedValue(fallbackStateFixture())
    const controller = createTtsFallbackController()
    await controller.load()

    emitFallbackEvent(fallbackStateFixture({ phase: 'fallback', remaining: 2, active_provider_id: 'local-pocket:shtorm' }))
    expect(controller.state.value?.phase).toBe('fallback')
    expect(controller.state.value?.remaining).toBe(2)
    expect(controller.error.value).toBeNull()
    controller.stop()
  })

  it('drops a stale command response that resolves after an event', async () => {
    const pending = deferred<unknown>()
    invokeMock.mockReturnValue(pending.promise)
    const controller = createTtsFallbackController()
    const loadPromise = controller.load()

    // The event wins over the still in-flight load.
    emitFallbackEvent(fallbackStateFixture({ phase: 'probing', remaining: 1 }))
    pending.resolve(fallbackStateFixture({ phase: 'ready', remaining: 0 }))
    await loadPromise

    expect(controller.state.value?.phase).toBe('probing')
    controller.stop()
  })

  it('uses the release defaults when saving before a snapshot arrives', async () => {
    invokeMock.mockResolvedValue(fallbackStateFixture())
    const controller = createTtsFallbackController()
    controller.save({ enabled: true })

    await vi.waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(SET_TTS_FALLBACK_SETTINGS_COMMAND, {
        settings: { enabled: true, provider_id: null, timeout_secs: 90, phrase_count: 5 },
      })
    })
    controller.stop()
  })

  it('saves a merged settings patch and applies the returned persisted DTO', async () => {
    invokeMock
      .mockResolvedValueOnce(fallbackStateFixture())
      .mockImplementationOnce((_cmd: string, args: { settings: Record<string, unknown> }) => {
        return Promise.resolve(fallbackStateFixture({ settings: args.settings as never, phase: 'ready' }))
      })

    const controller = createTtsFallbackController()
    await controller.load()
    controller.save({ timeout_secs: 45 })

    await vi.waitFor(() => {
      expect(controller.saving.value).toBe(false)
    })
    expect(invokeMock).toHaveBeenLastCalledWith(SET_TTS_FALLBACK_SETTINGS_COMMAND, {
      settings: expect.objectContaining({ enabled: true, timeout_secs: 45, phrase_count: 3 }),
    })
    expect(controller.state.value?.settings.timeout_secs).toBe(45)
    controller.stop()
  })

  it('merges two fast edits into one trailing write (no lost field)', async () => {
    invokeMock
      .mockResolvedValueOnce(fallbackStateFixture())
      .mockImplementation((_cmd: string, args: { settings: Record<string, unknown> }) => {
        return Promise.resolve(fallbackStateFixture({ settings: args.settings as never, phase: 'ready' }))
      })

    const controller = createTtsFallbackController()
    await controller.load()

    // Second edit lands while the first write is still in flight.
    let resolveFirst!: () => void
    invokeMock.mockImplementationOnce((_cmd: string, args: { settings: Record<string, unknown> }) => {
      return new Promise<unknown>(resolve => {
        // The backend echoes the persisted settings back.
        resolveFirst = () => resolve(fallbackStateFixture({ settings: args.settings as never, phase: 'ready' }))
      })
    })
    controller.save({ timeout_secs: 45 })
    controller.save({ phrase_count: 5 })

    await vi.waitFor(() => {
      expect(invokeMock).toHaveBeenCalledTimes(2)
      expect(invokeMock.mock.calls[1]?.[0]).toBe(SET_TTS_FALLBACK_SETTINGS_COMMAND)
    })
    // First write carries only the first edit…
    const firstSettings = (invokeMock.mock.calls[1]?.[1] as { settings: Record<string, unknown> }).settings
    expect(firstSettings).toEqual({ enabled: true, provider_id: 'local-pocket:shtorm', timeout_secs: 45, phrase_count: 3 })
    resolveFirst()
    await vi.waitFor(() => {
      expect(controller.saving.value).toBe(false)
    })
    // …the trailing write carries both edits over the fresh state.
    const secondSettings = (invokeMock.mock.calls[2]?.[1] as { settings: Record<string, unknown> }).settings
    expect(secondSettings).toEqual({ enabled: true, provider_id: 'local-pocket:shtorm', timeout_secs: 45, phrase_count: 5 })
    expect(controller.state.value?.settings.phrase_count).toBe(5)
    controller.stop()
  })

  it('keeps the previous state and reports an error when save fails; retry re-sends merged edits', async () => {
    invokeMock
      .mockResolvedValueOnce(fallbackStateFixture())
      .mockRejectedValueOnce('queue rejected')
      .mockImplementation((_cmd: string, args: { settings: Record<string, unknown> }) => {
        return Promise.resolve(fallbackStateFixture({ settings: args.settings as never, phase: 'ready' }))
      })

    const controller = createTtsFallbackController()
    await controller.load()
    controller.save({ timeout_secs: 45 })

    await vi.waitFor(() => {
      expect(controller.error.value).toBe(t('tts.fallback.error.save'))
    })
    expect(controller.saving.value).toBe(false)
    expect(controller.state.value?.settings.timeout_secs).toBe(20)

    await controller.retry()
    await vi.waitFor(() => {
      expect(controller.error.value).toBeNull()
    })
    const retrySettings = (invokeMock.mock.calls[2]?.[1] as { settings: Record<string, unknown> }).settings
    expect(retrySettings).toEqual({ enabled: true, provider_id: 'local-pocket:shtorm', timeout_secs: 45, phrase_count: 3 })
    expect(controller.state.value?.settings.timeout_secs).toBe(45)
    controller.stop()
  })

  it('an event during an in-flight save clears busy and confirms the write (echoed settings)', async () => {
    let resolveWrite!: () => void
    invokeMock
      .mockResolvedValueOnce(fallbackStateFixture())
      .mockImplementationOnce((_cmd: string, args: { settings: Record<string, unknown> }) => {
        return new Promise<unknown>(resolve => {
          resolveWrite = () => resolve(fallbackStateFixture({ settings: args.settings as never, phase: 'ready' }))
        })
      })

    const controller = createTtsFallbackController()
    await controller.load()
    controller.save({ timeout_secs: 45 })
    await vi.waitFor(() => {
      expect(controller.saving.value).toBe(true)
    })

    // The backend emits the canonical snapshot (persist → emit → return):
    // the event carries the written settings and wins over the response.
    emitFallbackEvent(fallbackStateFixture({
      settings: { enabled: true, provider_id: 'local-pocket:shtorm', timeout_secs: 45, phrase_count: 3 },
      phase: 'ready',
    }))

    resolveWrite()
    await vi.waitFor(() => {
      expect(controller.saving.value).toBe(false)
    })
    // The written settings are confirmed (echoed by the response).
    expect(controller.state.value?.settings.enabled).toBe(true)
    expect(controller.state.value?.settings.timeout_secs).toBe(45)
    // The write is confirmed: no error and no pending retry.
    expect(controller.error.value).toBeNull()
    await controller.retry()
    expect(invokeMock).toHaveBeenCalledTimes(2)
    controller.stop()
  })

  it('keeps the confirmed settings of a superseded write: old-settings event between send and resolve, then a trailing edit → 45/4', async () => {
    let resolveWriteA!: () => void
    let resolveWriteB!: () => void
    invokeMock
      .mockResolvedValueOnce(fallbackStateFixture()) // load → 20/3
      .mockImplementationOnce((_cmd: string, args: { settings: Record<string, unknown> }) => {
        return new Promise<unknown>(resolve => {
          resolveWriteA = () => resolve(fallbackStateFixture({ settings: args.settings as never, phase: 'ready' }))
        })
      })
      .mockImplementationOnce((_cmd: string, args: { settings: Record<string, unknown> }) => {
        return new Promise<unknown>(resolve => {
          resolveWriteB = () => resolve(fallbackStateFixture({ settings: args.settings as never, phase: 'ready' }))
        })
      })

    const controller = createTtsFallbackController()
    await controller.load()

    // Write A: timeout 20→45, in flight.
    controller.save({ timeout_secs: 45 })
    await vi.waitFor(() => {
      expect(controller.saving.value).toBe(true)
    })

    // A real Tauri event object with the OLD settings (20/3) overtakes the
    // write between send and resolve.
    emitFallbackEvent(fallbackStateFixture())
    await flushPromises()
    expect(controller.state.value?.settings.timeout_secs).toBe(20)

    // A resolves: persisted 45/3 (the response's runtime fields are stale).
    resolveWriteA()
    // Trailing edit B: phrases 3→4, issued right after A's resolution.
    controller.save({ phrase_count: 4 })
    await vi.waitFor(() => {
      expect(invokeMock.mock.calls.length).toBe(3)
    })
    // The confirmed persisted settings are adopted over the stale event ones.
    expect(controller.state.value?.settings.timeout_secs).toBe(45)
    expect(controller.state.value?.settings.phrase_count).toBe(3)

    // Trailing edit B: phrases 3→4 must base on the confirmed 45/3.
    const writeB = (invokeMock.mock.calls[2]?.[1] as { settings: Record<string, unknown> }).settings
    expect(writeB).toEqual({
      enabled: true,
      provider_id: 'local-pocket:shtorm',
      timeout_secs: 45,
      phrase_count: 4,
    })

    resolveWriteB()
    await vi.waitFor(() => {
      expect(controller.saving.value).toBe(false)
    })
    // Final canonical view: 45/4.
    expect(controller.state.value?.settings.timeout_secs).toBe(45)
    expect(controller.state.value?.settings.phrase_count).toBe(4)
    expect(controller.error.value).toBeNull()
    controller.stop()
  })

  it('a plain runtime event keeps the save error and retry while edits stay queued', async () => {
    invokeMock
      .mockResolvedValueOnce(fallbackStateFixture()) // load
      .mockRejectedValueOnce('queue rejected') // write A fails
      .mockImplementation((_cmd: string, args: { settings: Record<string, unknown> }) => {
        return Promise.resolve(fallbackStateFixture({ settings: args.settings as never, phase: 'ready' }))
      })

    const controller = createTtsFallbackController()
    await controller.load()
    controller.save({ timeout_secs: 45 })
    await vi.waitFor(() => {
      expect(controller.error.value).toBe(t('tts.fallback.error.save'))
    })

    // An unrelated runtime event arrives: it must not dismiss the failed
    // write whose edits are queued for retry.
    emitFallbackEvent(fallbackStateFixture())
    await flushPromises()
    expect(controller.error.value).toBe(t('tts.fallback.error.save'))

    await controller.retry()
    const retrySettings = (invokeMock.mock.calls[2]?.[1] as { settings: Record<string, unknown> }).settings
    expect(retrySettings.timeout_secs).toBe(45)
    await vi.waitFor(() => {
      expect(controller.error.value).toBeNull()
    })
    expect(controller.state.value?.settings.timeout_secs).toBe(45)
    controller.stop()
  })

  it('an event during an in-flight load still clears loading', async () => {
    let resolveLoad!: (value: unknown) => void
    invokeMock.mockImplementation(() => new Promise<unknown>(resolve => {
      resolveLoad = resolve
    }))
    const controller = createTtsFallbackController()
    const loadPromise = controller.load()
    await vi.waitFor(() => {
      expect(controller.loading.value).toBe(true)
    })

    emitFallbackEvent(fallbackStateFixture())
    resolveLoad(fallbackStateFixture())
    await loadPromise
    expect(controller.loading.value).toBe(false)
    expect(controller.available.value).toBe(true)
    controller.stop()
  })

  it('reports a probe error and clears it on the next event', async () => {
    invokeMock
      .mockResolvedValueOnce(fallbackStateFixture())
      .mockRejectedValueOnce('probe refused')

    const controller = createTtsFallbackController()
    await controller.load()
    await controller.probe()
    expect(controller.error.value).toBe(t('tts.fallback.error.probe'))
    expect(controller.probing.value).toBe(false)

    emitFallbackEvent(fallbackStateFixture({ phase: 'probing', remaining: 3 }))
    expect(controller.error.value).toBeNull()
    expect(controller.state.value?.phase).toBe('probing')
    controller.stop()
  })

  it('reloads the canonical snapshot when an event payload is malformed', async () => {
    invokeMock
      .mockResolvedValueOnce(fallbackStateFixture())
      .mockResolvedValueOnce(fallbackStateFixture({ phase: 'ready' }))

    const controller = createTtsFallbackController()
    await controller.load()

    emitFallbackEvent({ broken: true })
    await vi.waitFor(() => {
      expect(invokeMock).toHaveBeenCalledTimes(2)
    })
    expect(controller.state.value?.phase).toBe('ready')
    controller.stop()
  })

  it('unsubscribes from the event on stop', async () => {
    invokeMock.mockResolvedValue(fallbackStateFixture())
    const controller = createTtsFallbackController()
    await vi.waitFor(() => {
      expect(eventHandlers).toHaveLength(1)
    })
    controller.stop()
    expect(eventHandlers).toHaveLength(0)
  })
})

import { describe, it, expect, vi, beforeEach, afterEach, beforeAll } from 'vitest'

vi.stubGlobal('window', globalThis)

const mocks = vi.hoisted(() => ({
  mockInvoke: vi.fn(),
  mockListen: vi.fn(),
  listenCallbacks: new Map<string, (event: { payload: unknown }) => void>(),
  unlistenFns: new Map<string, () => void>(),
  mockDebugError: vi.fn(),
}))

let capturedOnMountedCb: (() => Promise<void>) | null = null
let capturedOnUnmountedCb: (() => void) | null = null

vi.mock('vue', async () => {
  const actual = await vi.importActual<typeof import('vue')>('vue')
  return {
    ...actual,
    onMounted: (cb: () => Promise<void>) => { capturedOnMountedCb = cb },
    onUnmounted: (cb: () => void) => { capturedOnUnmountedCb = cb },
  }
})

vi.mock('@tauri-apps/api/core', () => ({
  invoke: mocks.mockInvoke,
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: mocks.mockListen,
}))

vi.mock('../utils/debug', () => ({
  debugLog: vi.fn(),
  debugInfo: vi.fn(),
  debugWarn: vi.fn(),
  debugError: mocks.mockDebugError,
}))

import { useTtsFallbackNotifications, ttsFallbackToastMessage } from './useTtsFallbackNotifications'
import { useErrorHandler, ErrorLevel } from './useErrorHandler'
import { i18n } from '../i18n'
import ruCatalog from '../../locales/ru.json'

const TRANSITION_EVENT = 'tts-fallback-transition'
const ENGAGED_WITH_LABEL = { kind: 'engaged', provider_label: 'Piper' }
const RECOVERED_WITH_LABEL = { kind: 'recovered', provider_label: 'Silero Bot' }

beforeAll(() => {
  i18n.global.setLocaleMessage('ru', (ruCatalog as { messages: Record<string, string> }).messages)
  ;(i18n.global.locale as unknown as { value: string }).value = 'ru'
})

function installDefaultListen(): void {
  mocks.mockListen.mockImplementation(
    (event: string, callback: (event: { payload: unknown }) => void) => {
      mocks.listenCallbacks.set(event, callback)
      const unlisten = vi.fn(() => { mocks.listenCallbacks.delete(event) })
      mocks.unlistenFns.set(event, unlisten)
      return Promise.resolve(unlisten)
    },
  )
}

function emit(event: string, payload: unknown): void {
  mocks.listenCallbacks.get(event)?.({ payload })
}

async function mount(): Promise<void> {
  useTtsFallbackNotifications()
  await capturedOnMountedCb?.()
}

describe('useTtsFallbackNotifications', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.listenCallbacks.clear()
    mocks.unlistenFns.clear()
    capturedOnMountedCb = null
    capturedOnUnmountedCb = null
    installDefaultListen()
    useErrorHandler().clearAllErrors()
    vi.useFakeTimers()
  })

  afterEach(() => {
    useErrorHandler().clearAllErrors()
    vi.useRealTimers()
  })

  it('exports the fixed safe Russian toast texts, with and without the provider label', () => {
    expect(ttsFallbackToastMessage({ kind: 'engaged', provider_label: 'Piper' }))
      .toBe('Синтез переключился на резерв · Piper')
    expect(ttsFallbackToastMessage({ kind: 'recovered', provider_label: 'Silero Bot' }))
      .toBe('Основной синтез восстановлен · Silero Bot')
    expect(ttsFallbackToastMessage({ kind: 'engaged', provider_label: null }))
      .toBe('Синтез переключился на резерв')
    expect(ttsFallbackToastMessage({ kind: 'recovered', provider_label: null }))
      .toBe('Основной синтез восстановлен')
  })

  it('subscribes to the transition stream on mount', async () => {
    await mount()

    expect(mocks.mockListen).toHaveBeenCalledTimes(1)
    expect(mocks.mockListen.mock.calls[0][0]).toBe(TRANSITION_EVENT)
    expect(mocks.listenCallbacks.has(TRANSITION_EVENT)).toBe(true)
  })

  it('shows an info toast when synthesis switches to the reserve', async () => {
    await mount()

    emit(TRANSITION_EVENT, ENGAGED_WITH_LABEL)
    const { errors } = useErrorHandler()
    expect(errors.value).toHaveLength(1)
    expect(errors.value[0].level).toBe(ErrorLevel.INFO)
    expect(errors.value[0].message).toBe('Синтез переключился на резерв · Piper')
  })

  it('shows a success toast when the primary recovery is confirmed', async () => {
    await mount()

    emit(TRANSITION_EVENT, RECOVERED_WITH_LABEL)
    const { errors } = useErrorHandler()
    expect(errors.value).toHaveLength(1)
    expect(errors.value[0].level).toBe(ErrorLevel.SUCCESS)
    expect(errors.value[0].message).toBe('Основной синтез восстановлен · Silero Bot')
  })

  it('keeps both transitions of one cycle in the stack in delivery order', async () => {
    await mount()

    emit(TRANSITION_EVENT, ENGAGED_WITH_LABEL)
    emit(TRANSITION_EVENT, RECOVERED_WITH_LABEL)
    const { errors } = useErrorHandler()
    expect(errors.value).toHaveLength(2)
    expect(errors.value[0].level).toBe(ErrorLevel.INFO)
    expect(errors.value[0].message).toBe('Синтез переключился на резерв · Piper')
    expect(errors.value[1].level).toBe(ErrorLevel.SUCCESS)
    expect(errors.value[1].message).toBe('Основной синтез восстановлен · Silero Bot')
  })

  it('keeps the plain text when the label is null', async () => {
    await mount()

    emit(TRANSITION_EVENT, { kind: 'engaged', provider_label: null })
    emit(TRANSITION_EVENT, { kind: 'recovered', provider_label: null })
    const { errors } = useErrorHandler()
    expect(errors.value).toHaveLength(2)
    expect(errors.value[0].message).toBe('Синтез переключился на резерв')
    expect(errors.value[1].message).toBe('Основной синтез восстановлен')
  })

  it('ignores malformed payloads without toasting', async () => {
    await mount()

    emit(TRANSITION_EVENT, null)
    emit(TRANSITION_EVENT, 'engaged')
    emit(TRANSITION_EVENT, 42)
    emit(TRANSITION_EVENT, {})
    emit(TRANSITION_EVENT, { kind: 'engaged' })
    emit(TRANSITION_EVENT, { kind: 'flying', provider_label: 'Piper' })
    emit(TRANSITION_EVENT, { kind: 42, provider_label: 'Piper' })
    emit(TRANSITION_EVENT, { kind: 'recovered', provider_label: 7 })

    expect(useErrorHandler().errors.value).toHaveLength(0)
  })

  it('never toasts from the ordinary snapshot stream — it is not subscribed', async () => {
    await mount()

    emit('tts-fallback-changed', { phase: 'fallback', remaining: 2 })

    expect(useErrorHandler().errors.value).toHaveLength(0)
  })

  it('unmount unlistens the stream and a late transition stays silent', async () => {
    await mount()
    capturedOnUnmountedCb?.()

    emit(TRANSITION_EVENT, ENGAGED_WITH_LABEL)

    expect(useErrorHandler().errors.value).toHaveLength(0)
    expect(mocks.unlistenFns.get(TRANSITION_EVENT)).toHaveBeenCalledTimes(1)
  })

  it('logs a subscription failure without throwing', async () => {
    mocks.mockListen.mockRejectedValueOnce(new Error('subscribe boom'))
    await mount()

    expect(mocks.mockDebugError).toHaveBeenCalled()
    expect(useErrorHandler().errors.value).toHaveLength(0)
  })

  it('ignores a transition delivered after unmount and unlistens once', async () => {
    await mount()
    capturedOnUnmountedCb?.()

    emit(TRANSITION_EVENT, RECOVERED_WITH_LABEL)

    expect(useErrorHandler().errors.value).toHaveLength(0)
    expect(mocks.unlistenFns.get(TRANSITION_EVENT)).toHaveBeenCalledTimes(1)
  })
})

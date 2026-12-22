import { describe, it, expect, vi, beforeEach } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import {
  createNativeRecorderController,
  HOTKEY_RECORDER_EVENT,
  modifierSetToArray,
  type RecorderEventDto,
} from './useNativeHotkeyRecorder'

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(),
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

describe('useNativeHotkeyRecorder', () => {
  const mockedInvoke = vi.mocked(invoke)
  const mockedListen = vi.mocked(listen)
  let emitRecorderEvent: (payload: RecorderEventDto) => void
  let unlistenMock: () => void

  beforeEach(() => {
    vi.clearAllMocks()
    unlistenMock = vi.fn()
    mockedListen.mockImplementation(async (eventName, cb) => {
      expect(eventName).toBe(HOTKEY_RECORDER_EVENT)
      emitRecorderEvent = (payload: RecorderEventDto) => {
        cb({ event: eventName, id: 1, payload } as never)
      }
      return unlistenMock
    })
  })

  it('converts ModifierSetDto into HotkeyDto modifier array', () => {
    expect(modifierSetToArray({ ctrl: true, alt: true, shift: true, win: true })).toEqual([
      'ctrl',
      'shift',
      'alt',
      'super',
    ])
    expect(modifierSetToArray({ ctrl: false, alt: false, shift: false, win: false })).toEqual([])
  })

  it('buffers pre-start events and replays only matching session id in order', async () => {
    const startGate = deferred<{ id: number | null; hook_available: boolean }>()
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'start_hotkey_recording') return startGate.promise
      return undefined
    })

    const events: string[] = []
    const controller = createNativeRecorderController({
      onPreview: (combo) => events.push(`preview:${combo.key?.name ?? ''}`),
      onCompleted: (combo) => events.push(`completed:${combo.key?.name ?? ''}`),
      onCancelled: () => events.push('cancelled'),
    })

    await controller.prepare()
    const startPromise = controller.start({ mode: 'chord' }, () => events.push('started'))

    // Foreign session and matching session events arrive before start resolves
    emitRecorderEvent({
      kind: 'preview',
      session: 99,
      combo: { modifiers: { ctrl: false, alt: false, shift: false, win: false }, key: { name: 'X', vk: 88, extended: false } },
    })
    emitRecorderEvent({
      kind: 'preview',
      session: 7,
      combo: { modifiers: { ctrl: true, alt: false, shift: false, win: false }, key: { name: 'NUMPAD5', vk: 101, extended: false } },
    })
    emitRecorderEvent({
      kind: 'completed',
      session: 7,
      combo: { modifiers: { ctrl: true, alt: false, shift: false, win: false }, key: { name: 'NUMPAD5', vk: 101, extended: false } },
    })

    expect(events).toEqual([])
    startGate.resolve({ id: 7, hook_available: true })
    const outcome = await startPromise

    expect(outcome).toBe('native')
    expect(events).toEqual(['started', 'preview:NUMPAD5', 'completed:NUMPAD5'])
    expect(controller.isActive()).toBe(false)
    controller.dispose()
    expect(unlistenMock).toHaveBeenCalledTimes(1)
  })

  it('cancels a session if cancelled while start_hotkey_recording is still in flight', async () => {
    const startGate = deferred<{ id: number | null; hook_available: boolean }>()
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'start_hotkey_recording') return startGate.promise
      return undefined
    })

    const controller = createNativeRecorderController({
      onCompleted: vi.fn(),
      onCancelled: vi.fn(),
    })

    await controller.prepare()
    const startPromise = controller.start({ mode: 'chord' })
    await Promise.resolve()
    controller.cancel()

    startGate.resolve({ id: 12, hook_available: true })
    const outcome = await startPromise

    expect(outcome).toBe('cancelled')
    expect(mockedInvoke).toHaveBeenCalledWith('cancel_hotkey_recording', { sessionId: 12 })
    expect(controller.isActive()).toBe(false)
  })

  it('returns fallback when hook_available is false', async () => {
    mockedInvoke.mockResolvedValue({ id: null, hook_available: false })
    const controller = createNativeRecorderController({
      onCompleted: vi.fn(),
      onCancelled: vi.fn(),
    })

    const outcome = await controller.start({ mode: 'intercept', allow_any_key: false })
    expect(outcome).toBe('fallback')
    expect(controller.isActive()).toBe(false)
  })

  it('returns fallback before starting IPC when listen fails at start', async () => {
    mockedListen.mockRejectedValueOnce(new Error('listen failed'))
    mockedInvoke.mockResolvedValue({ id: 5, hook_available: true })
    const onNativeStarted = vi.fn()
    const controller = createNativeRecorderController({
      onCompleted: vi.fn(),
      onCancelled: vi.fn(),
    })

    const outcome = await controller.start({ mode: 'chord' }, onNativeStarted)

    expect(outcome).toBe('fallback')
    expect(mockedInvoke).not.toHaveBeenCalled()
    expect(onNativeStarted).not.toHaveBeenCalled()
    expect(controller.isActive()).toBe(false)
    controller.dispose()
  })

  it('returns fallback without throwing on prepare when listen keeps failing', async () => {
    mockedListen.mockRejectedValue(new Error('listen failed'))
    mockedInvoke.mockResolvedValue({ id: 5, hook_available: true })
    const onNativeStarted = vi.fn()
    const controller = createNativeRecorderController({
      onCompleted: vi.fn(),
      onCancelled: vi.fn(),
    })

    await expect(controller.prepare()).resolves.toBeUndefined()

    const outcome = await controller.start({ mode: 'chord' }, onNativeStarted)

    expect(outcome).toBe('fallback')
    expect(mockedInvoke).not.toHaveBeenCalled()
    expect(onNativeStarted).not.toHaveBeenCalled()
    expect(controller.isActive()).toBe(false)
    controller.dispose()
    expect(unlistenMock).not.toHaveBeenCalled()
  })

  it('repeats recording successfully once the subscription succeeds after a failure', async () => {
    mockedListen
      .mockRejectedValueOnce(new Error('listen failed on prepare'))
      .mockRejectedValueOnce(new Error('listen failed on start'))
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'start_hotkey_recording') return { id: 7, hook_available: true }
      return undefined
    })

    const events: string[] = []
    const controller = createNativeRecorderController({
      onCompleted: (combo) => events.push(`completed:${combo.key?.name ?? ''}`),
      onCancelled: () => events.push('cancelled'),
    })

    await controller.prepare()
    expect(await controller.start({ mode: 'chord' })).toBe('fallback')
    expect(mockedInvoke).not.toHaveBeenCalled()

    const outcome = await controller.start({ mode: 'chord' }, () => events.push('started'))
    expect(outcome).toBe('native')
    expect(mockedInvoke).toHaveBeenCalledWith('start_hotkey_recording', {
      mode: { mode: 'chord' },
    })

    emitRecorderEvent({
      kind: 'completed',
      session: 7,
      combo: { modifiers: { ctrl: true, alt: false, shift: false, win: false }, key: { name: 'NUMPAD5', vk: 101, extended: false } },
    })
    expect(events).toEqual(['started', 'completed:NUMPAD5'])
    expect(controller.isActive()).toBe(false)
    controller.dispose()
    expect(unlistenMock).toHaveBeenCalledTimes(1)
  })
})

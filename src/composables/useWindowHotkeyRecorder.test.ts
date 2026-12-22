// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  createWindowHotkeyRecorder,
  forceRestoredSessionId,
  getSharedWindowHotkeyRecorder,
  HOTKEY_RECORDING_FORCE_RESTORED_EVENT,
  presentHotkeyFailure,
  splitHotkeyCommandFailure,
  type WindowHotkeyCapture,
  type WindowHotkeyRecorder,
  type WindowHotkeySession,
} from './useWindowHotkeyRecorder'

type KeyInit = Partial<KeyboardEventInit> & { code: string; key: string }

function deferred<T = void>() {
  let resolve!: (value: T | PromiseLike<T>) => void
  const promise = new Promise<T>((res) => { resolve = res })
  return { promise, resolve }
}

function press(type: 'keydown' | 'keyup', init: KeyInit) {
  const event = new KeyboardEvent(type, { bubbles: true, cancelable: true, ...init })
  document.dispatchEvent(event)
  return event
}
const keydown = (init: KeyInit) => press('keydown', init)
const keyup = (init: KeyInit) => press('keyup', init)

const CTRL = { code: 'ControlLeft', key: 'Control' }
const KEY_K = { code: 'KeyK', key: 'k' }
const KEY_A = { code: 'KeyA', key: 'a' }
const KEY_D = { code: 'KeyD', key: 'd' }
const ESCAPE = { code: 'Escape', key: 'Escape' }
const windowBlur = () => window.dispatchEvent(new Event('blur'))

// Drains the recorder's microtask settlement chains (restore/save ordering).
const flush = async () => { for (let n = 0; n < 12; n++) await Promise.resolve() }

// Panel A captured Ctrl+K while its restore hangs on a gate: any next start
// is stuck inside doStart's settle window until the gate opens.
async function captureWithDeferredRestore(recorder: WindowHotkeyRecorder) {
  const restoreGate = deferred()
  const first = makeSession({
    restore: async () => { first.events.push('restore:panel-a'); await restoreGate.promise },
  })
  expect(await recorder.start(first.session)).toBe('recording')
  keydown({ ...CTRL, ctrlKey: true })
  keydown({ ...KEY_K, ctrlKey: true })
  await flush()
  expect(first.events).toContain('captured:KeyK:ctrl')
  expect(first.events).toContain('restore:panel-a')
  return { restoreGate, first }
}

function makeSession(overrides: {
  owner?: string
  prepare?: () => Promise<void>
  restore?: () => Promise<void>
  toCandidate?: (capture: WindowHotkeyCapture) => WindowHotkeyCapture | null
  save?: (owner: string, candidate: WindowHotkeyCapture) => Promise<void>
} = {}) {
  const events: string[] = []
  const owner = overrides.owner ?? 'panel-a'
  const session: WindowHotkeySession<string, WindowHotkeyCapture> = {
    owner,
    prepare: overrides.prepare ?? (async () => { events.push(`prepare:${owner}`) }),
    restore: overrides.restore ?? (async () => { events.push(`restore:${owner}`) }),
    toCandidate: overrides.toCandidate ?? ((capture) => {
      events.push(`candidate:${owner}:${capture.code}`)
      return { code: capture.code, modifiers: capture.modifiers }
    }),
    save: overrides.save ?? (async (_owner, candidate) => { events.push(`save:${owner}:${candidate.code}`) }),
    onPreview: (modifiers) => { events.push(`preview:${modifiers.join('+') || 'none'}`) },
    onCaptured: (candidate) => { events.push(`captured:${candidate.code}:${candidate.modifiers.join('+')}`) },
    onCancelled: (reason) => { events.push(`cancelled:${reason}`) },
    onPrepareError: (error) => { events.push(`prepareError:${(error as Error).message}`) },
    onRestoreError: (error) => { events.push(`restoreError:${(error as Error).message}`) },
  }
  return { session, events }
}

describe('useWindowHotkeyRecorder', () => {
  const recorders: WindowHotkeyRecorder[] = []
  const passed: string[] = []
  const spy = (e: Event): void => { passed.push(`${e.type}:${(e as KeyboardEvent).code}`) }

  const newRecorder = () => {
    const recorder = createWindowHotkeyRecorder()
    recorders.push(recorder)
    return recorder
  }

  beforeEach(() => {
    passed.length = 0
    // Registered before any recorder start(): the recorder's capture listeners
    // swallow first; anything this bubble listener sees leaked the session.
    document.addEventListener('keydown', spy)
    document.addEventListener('keyup', spy)
  })

  afterEach(() => {
    for (const recorder of recorders) recorder.dispose()
    recorders.length = 0
    document.removeEventListener('keydown', spy)
    document.removeEventListener('keyup', spy)
    vi.useRealTimers()
  })

  it('does not capture input until prepare readiness resolves, then captures', async () => {
    const recorder = newRecorder()
    const gate = deferred()
    const { session, events } = makeSession({
      prepare: async () => { events.push('prepare:panel-a'); await gate.promise },
    })
    const startPromise = recorder.start(session)
    await flush()

    keydown(KEY_K)
    await flush()
    expect(events).toEqual(['prepare:panel-a'])
    expect(recorder.isActive()).toBe(true)
    expect(passed).toEqual([])

    gate.resolve()
    expect(await startPromise).toBe('recording')
    keydown(KEY_K)
    await flush()
    expect(events).toEqual([
      'prepare:panel-a',
      'candidate:panel-a:KeyK',
      'captured:KeyK:',
      'restore:panel-a',
      'save:panel-a:KeyK',
    ])
    expect(recorder.isActive()).toBe(false)
  })

  it('captures modifiers held before the field was activated', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession()
    keydown({ ...CTRL, ctrlKey: true }) // held before start()
    expect(await recorder.start(session)).toBe('recording')
    keydown({ ...KEY_K, ctrlKey: true })
    await flush()
    expect(events).toContain('captured:KeyK:ctrl')
    expect(events).toContain('save:panel-a:KeyK')
  })

  it('previews modifier presses and never saves modifiers alone', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession()
    expect(await recorder.start(session)).toBe('recording')
    keydown({ ...CTRL, ctrlKey: true })
    keydown({ code: 'AltRight', key: 'Alt', ctrlKey: true, altKey: true })
    keyup({ code: 'AltRight', key: 'Alt', ctrlKey: true, altKey: false })
    keyup({ ...CTRL, ctrlKey: false })
    expect(events).toEqual([
      'prepare:panel-a',
      'preview:ctrl',
      'preview:ctrl+alt',
      'preview:ctrl',
      'preview:none',
    ])
    expect(recorder.isActive('panel-a')).toBe(true)
  })

  it('fixes the combination on the first main keydown; repeats, keyup and late keys do not re-save', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession()
    await recorder.start(session)
    keydown({ ...CTRL, ctrlKey: true })
    keydown({ ...KEY_K, ctrlKey: true })
    keydown({ ...KEY_K, repeat: true })
    keydown({ ...KEY_K, repeat: true })
    keyup(KEY_K)
    await flush()
    expect(events.filter((e) => e.startsWith('save:'))).toEqual(['save:panel-a:KeyK'])
    expect(events.filter((e) => e.startsWith('captured:'))).toEqual(['captured:KeyK:ctrl'])
    // §3.4: a fresh press with Ctrl still held works normally again…
    keydown({ ...KEY_A, ctrlKey: true })
    keyup(KEY_A)
    // …while the keys held at capture drain: Ctrl's release stays swallowed
    // and ends the drain; after that new presses pass through untouched.
    keyup(CTRL)
    keydown({ code: 'KeyD', key: 'd', ctrlKey: true })
    expect(passed).toEqual(['keydown:KeyA', 'keyup:KeyA', 'keydown:KeyD'])
  })

  it('cancels on Escape before capture and drains the repeats and the release', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession()
    await recorder.start(session)
    keydown(ESCAPE)
    expect(events).toEqual(['prepare:panel-a', 'cancelled:escape'])
    keydown({ ...ESCAPE, repeat: true })
    keyup(ESCAPE)
    await flush()
    expect(events).toEqual(['prepare:panel-a', 'cancelled:escape', 'restore:panel-a'])
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyA'])
    expect(events.filter((e) => e.startsWith('save:'))).toEqual([])
    expect(recorder.isActive()).toBe(false)
  })

  it('cancels on window blur before capture but not after capture', async () => {
    const recorder = newRecorder()
    const before = makeSession()
    await recorder.start(before.session)
    windowBlur()
    await flush()
    expect(before.events).toEqual(['prepare:panel-a', 'cancelled:blur', 'restore:panel-a'])
    keydown(KEY_K)
    expect(passed).toEqual(['keydown:KeyK'])
    expect(recorder.isActive()).toBe(false)

    const after = makeSession({ owner: 'panel-b' })
    await recorder.start(after.session)
    keydown(CTRL)
    keydown(KEY_K)
    windowBlur()
    await flush()
    expect(after.events.filter((e) => e.startsWith('cancelled:'))).toEqual([])
    expect(after.events).toContain('save:panel-b:KeyK')
  })

  it('rejects input on prepare failure: restores, reports and detaches', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession({
      prepare: async () => { throw new Error('ipc down') },
    })
    expect(await recorder.start(session)).toBe('failed')
    await flush()
    expect(events).toEqual(['prepareError:ipc down', 'restore:panel-a'])
    keydown(KEY_K)
    expect(passed).toEqual(['keydown:KeyK'])
    expect(recorder.isActive()).toBe(false)
  })

  it('ignores NumPad navigation events and keeps recording until a digit arrives', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession()
    await recorder.start(session)
    keydown({ code: 'Numpad1', key: 'End' })
    keydown({ code: 'Numpad5', key: 'Clear', ctrlKey: true })
    await flush()
    expect(events).toEqual(['prepare:panel-a'])
    expect(recorder.isActive()).toBe(true)
    keydown({ code: 'Numpad1', key: '1' })
    await flush()
    expect(events).toContain('captured:Numpad1:')
    expect(events).toContain('save:panel-a:Numpad1')
  })

  it('keeps recording on an unsuitable main key and shows the modifiers', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession({
      toCandidate: (capture) => (capture.code === 'KeyK'
        ? { code: capture.code, modifiers: capture.modifiers }
        : null),
    })
    await recorder.start(session)
    keydown({ code: 'F13', key: 'F13' })
    expect(events).toEqual(['prepare:panel-a', 'preview:none'])
    expect(recorder.isActive()).toBe(true)
    keydown(KEY_K)
    await flush()
    expect(events).toContain('captured:KeyK:')
    expect(events).toContain('save:panel-a:KeyK')
  })

  it('supersedes the previous owner and runs restore before the new prepare', async () => {
    const recorder = newRecorder()
    const first = makeSession()
    expect(await recorder.start(first.session)).toBe('recording')

    const second = makeSession({ owner: 'panel-b' })
    expect(await recorder.start(second.session)).toBe('recording')
    expect(first.events).toEqual([
      'prepare:panel-a',
      'cancelled:superseded',
      'restore:panel-a',
    ])
    expect(second.events).toEqual(['prepare:panel-b'])
    expect(recorder.activeOwner()).toBe('panel-b')

    keydown(KEY_K)
    await flush()
    expect(second.events).toContain('save:panel-b:KeyK')
    expect(first.events.filter((e) => e.startsWith('save:'))).toEqual([])
  })

  it('serializes a start behind a session that is still preparing, then supersedes it', async () => {
    const recorder = newRecorder()
    const gateA = deferred()
    const first = makeSession({
      prepare: async () => { first.events.push('prepare:panel-a'); await gateA.promise },
    })
    const startA = recorder.start(first.session)
    await flush()

    const second = makeSession({ owner: 'panel-b' })
    const startB = recorder.start(second.session)
    await flush()
    // Starts queue up: while A's readiness gate is open, B has not begun.
    expect(second.events).toEqual([])
    expect(recorder.activeOwner()).toBe('panel-a')

    gateA.resolve()
    expect(await startA).toBe('recording')
    expect(await startB).toBe('recording')
    expect(first.events).toEqual([
      'prepare:panel-a',
      'cancelled:superseded',
      'restore:panel-a',
    ])
    expect(second.events).toEqual(['prepare:panel-b'])
    expect(recorder.activeOwner()).toBe('panel-b')
  })

  it('cancel(owner) leaves a foreign owner session alone', async () => {
    const recorder = newRecorder()
    const active = makeSession({ owner: 'panel-a' })
    await recorder.start(active.session)
    recorder.cancel('panel-b')
    expect(recorder.isActive('panel-a')).toBe(true)
    recorder.cancel('panel-a')
    expect(active.events).toEqual(['prepare:panel-a', 'cancelled:cancelled'])
    expect(recorder.isActive()).toBe(false)
    await flush()
    expect(active.events).toContain('restore:panel-a')
  })

  it('reports a restore failure once and still runs the save', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession({
      restore: async () => { events.push('restore:panel-a'); throw new Error('restore boom') },
    })
    await recorder.start(session)
    keydown(KEY_K)
    await flush()
    expect(events).toEqual([
      'prepare:panel-a',
      'candidate:panel-a:KeyK',
      'captured:KeyK:',
      'restore:panel-a',
      'restoreError:restore boom',
      'save:panel-a:KeyK',
    ])
  })

  it('survives a save rejection and keeps the next session working', async () => {
    const recorder = newRecorder()
    const first = makeSession({
      save: async (_owner, candidate) => {
        first.events.push(`save:panel-a:${candidate.code}`)
        throw new Error('save boom')
      },
    })
    await recorder.start(first.session)
    keydown(KEY_K)
    await flush()
    expect(first.events).toContain('save:panel-a:KeyK')

    const second = makeSession({ owner: 'panel-b' })
    expect(await recorder.start(second.session)).toBe('recording')
    keydown({ code: 'KeyJ', key: 'j' })
    await flush()
    expect(second.events).toContain('save:panel-b:KeyJ')
  })

  it('ends the release drain when held keys are released, or via the emergency timer', async () => {
    vi.useFakeTimers()
    const recorder = newRecorder()
    const { session } = makeSession()
    await recorder.start(session)
    keydown(CTRL)
    keydown(KEY_K)
    expect(recorder.isActive()).toBe(false)
    keyup(KEY_K)
    keyup(CTRL)
    // The drain finished on the releases: new keys reach the app untouched.
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyA'])

    const second = makeSession({ owner: 'panel-b' })
    await recorder.start(second.session)
    keydown(CTRL)
    keydown({ code: 'KeyX', key: 'x' })
    keyup({ code: 'KeyX', key: 'x' })
    // Ctrl's keyup is lost: the emergency timer ends the abandoned drain.
    vi.advanceTimersByTime(10_000)
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyA', 'keydown:KeyA'])
  })

  it('dispose cancels the live session and rejects new starts', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession()
    await recorder.start(session)
    recorder.dispose()
    expect(events).toEqual(['prepare:panel-a', 'cancelled:disposed'])
    await flush()
    expect(events).toContain('restore:panel-a')

    const second = makeSession({ owner: 'panel-b' })
    expect(await recorder.start(second.session)).toBe('cancelled')
    expect(second.events).toEqual([])
    keydown(KEY_K)
    expect(passed).toEqual(['keydown:KeyK'])
  })

  it('shares one recorder instance across the window', () => {
    expect(getSharedWindowHotkeyRecorder()).toBe(getSharedWindowHotkeyRecorder())
    expect(getSharedWindowHotkeyRecorder()).not.toBe(createWindowHotkeyRecorder())
  })

  it('outraces a document capture consumer registered before the recorder', async () => {
    const seenByDocumentCapture: string[] = []
    const docCapture = (e: Event) => { seenByDocumentCapture.push((e as KeyboardEvent).code) }
    document.addEventListener('keydown', docCapture, true)
    const recorder = newRecorder()
    const el = document.createElement('div')
    document.body.appendChild(el)
    try {
      const { session, events } = makeSession()
      await recorder.start(session)
      // An element target: the window capture (the recorder) precedes the
      // document capture in the propagation path whatever the order the
      // listeners were registered in.
      const ev = new KeyboardEvent('keydown', { code: 'KeyK', key: 'k', bubbles: true, cancelable: true })
      el.dispatchEvent(ev)
      expect(seenByDocumentCapture).toEqual([])
      expect(ev.defaultPrevented).toBe(true)
      expect(events).toContain('captured:KeyK:')
    } finally {
      document.removeEventListener('keydown', docCapture, true)
      el.remove()
    }
  })

  it('passes NumPad navigation through unsuppressed — keydown, repeats, keyup — and keeps recording', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession()
    await recorder.start(session)

    const down = keydown({ code: 'Numpad1', key: 'End' })
    const repeat = keydown({ code: 'Numpad1', key: 'End', repeat: true })
    const up = keyup({ code: 'Numpad1', key: 'End' })
    await flush()
    // Navigation keeps its usual action and reaches the app's own handlers.
    expect(down.defaultPrevented).toBe(false)
    expect(repeat.defaultPrevented).toBe(false)
    expect(up.defaultPrevented).toBe(false)
    expect(passed).toEqual(['keydown:Numpad1', 'keydown:Numpad1', 'keyup:Numpad1'])
    expect(events).toEqual(['prepare:panel-a'])
    expect(recorder.isActive()).toBe(true)

    // The digit (Num Lock on) still fixes the combination.
    keydown({ code: 'Numpad1', key: '1' })
    await flush()
    expect(events).toContain('captured:Numpad1:')
    expect(events).toContain('save:panel-a:Numpad1')
  })

  it('never hold-tracks navigation keys: their release passes after an Escape cancel', async () => {
    const recorder = newRecorder()
    const { session } = makeSession()
    await recorder.start(session)
    keydown({ code: 'Numpad1', key: 'End' }) // passes through, never held
    keydown(ESCAPE) // cancels; the drain holds only Escape itself
    expect(recorder.isActive()).toBe(false)
    keyup({ code: 'Numpad1', key: 'End' })
    expect(passed).toEqual(['keydown:Numpad1', 'keyup:Numpad1'])
    keyup(ESCAPE) // the cancel key's release stays swallowed
    expect(passed).toEqual(['keydown:Numpad1', 'keyup:Numpad1'])
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:Numpad1', 'keyup:Numpad1', 'keydown:KeyA'])
  })

  it('carries the DOM key text and keyCode in the capture payload', async () => {
    const recorder = newRecorder()
    let seen: WindowHotkeyCapture | null = null
    const { session } = makeSession({
      toCandidate: (capture) => {
        seen = { ...capture }
        return capture
      },
    })
    await recorder.start(session)
    keydown({ ...KEY_K, keyCode: 75 })
    await flush()
    expect(seen).toEqual({ code: 'KeyK', modifiers: [], key: 'k', keyCode: 75 })
  })

  it('hands Escape to toCandidate when escapeCancels is false', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession({
      toCandidate: (capture) => {
        events.push(`candidate:${capture.code}:${capture.key}:${capture.keyCode}`)
        return capture.code === 'Escape' ? capture : null
      },
    })
    await recorder.start({ ...session, escapeCancels: false })
    keydown({ ...ESCAPE, keyCode: 27 })
    await flush()
    expect(events).toContain('candidate:Escape:Escape:27')
    expect(events.filter((e) => e.startsWith('cancelled:'))).toEqual([])
    expect(events).toContain('save:panel-a:Escape')
  })

  it('cancel() during a gated prepare finishes the session cancelled once ready', async () => {
    const recorder = newRecorder()
    const gate = deferred()
    const { session, events } = makeSession({
      prepare: async () => { await gate.promise },
    })
    const startPromise = recorder.start(session)
    await flush()
    recorder.cancel()
    // The swallow lifts at once: a fresh key reaches the window untouched…
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyA'])
    // …and the session still finishes cancelled, with the restore, when the
    // backend readiness settles.
    gate.resolve()
    expect(await startPromise).toBe('cancelled')
    await flush()
    expect(events).toEqual(['cancelled:cancelled', 'restore:panel-a'])
    expect(recorder.isActive()).toBe(false)
  })

  it('cancels a start still queued behind a gated prepare without touching the live session', async () => {
    const recorder = newRecorder()
    const gateA = deferred()
    const first = makeSession({
      owner: 'panel-a',
      prepare: async () => { await gateA.promise },
    })
    const startA = recorder.start(first.session)
    await flush()

    const second = makeSession({ owner: 'panel-b' })
    const startB = recorder.start(second.session)
    await flush()
    recorder.cancel('panel-b')
    expect(second.events).toEqual([])

    gateA.resolve()
    expect(await startA).toBe('recording')
    expect(await startB).toBe('cancelled')
    expect(second.events).toEqual(['cancelled:cancelled'])
    expect(recorder.activeOwner()).toBe('panel-a')
    expect(first.events).toEqual([])

    // A's live recording still works; B never prepared nor superseded it.
    keydown(KEY_K)
    await flush()
    expect(first.events).toContain('save:panel-a:KeyK')
    expect(second.events).toEqual(['cancelled:cancelled'])
  })

  it('window blur during a deferred restore cancels the start waiting in the settle window', async () => {
    const recorder = newRecorder()
    const { restoreGate, first } = await captureWithDeferredRestore(recorder)

    const second = makeSession({ owner: 'panel-b' })
    const startB = recorder.start(second.session)
    await flush()
    // Inside the settle window: B has not begun and is not active…
    expect(second.events).toEqual([])
    expect(recorder.isActive('panel-b')).toBe(false)
    // …and the keyboard stays isolated until the previous session settles.
    keydown(KEY_D)
    expect(passed).toEqual([])

    windowBlur()
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyA'])

    restoreGate.resolve()
    expect(await startB).toBe('cancelled')
    await flush()
    expect(second.events).toEqual(['cancelled:blur'])
    expect(first.events).toContain('save:panel-a:KeyK')
    keydown(KEY_K)
    expect(passed).toEqual(['keydown:KeyA', 'keydown:KeyK'])
  })

  it('cancel(owner) during the settle window aborts the start before it prepares', async () => {
    const recorder = newRecorder()
    const { restoreGate } = await captureWithDeferredRestore(recorder)

    const second = makeSession({ owner: 'panel-b' })
    const startB = recorder.start(second.session)
    await flush()
    keydown(KEY_D)
    expect(passed).toEqual([])

    recorder.cancel('panel-b')
    restoreGate.resolve()
    expect(await startB).toBe('cancelled')
    await flush()
    expect(second.events).toEqual(['cancelled:cancelled'])
    keydown(KEY_K)
    expect(passed).toEqual(['keydown:KeyK'])
    expect(recorder.isActive()).toBe(false)
  })

  it('a field switch queued during the settle window is cancelled by the blur together with the first start', async () => {
    const recorder = newRecorder()
    const { restoreGate } = await captureWithDeferredRestore(recorder)

    const second = makeSession({ owner: 'panel-b' })
    const startB = recorder.start(second.session)
    await flush()
    const third = makeSession({ owner: 'panel-c' })
    const startC = recorder.start(third.session)
    await flush()
    expect(third.events).toEqual([])

    windowBlur()
    restoreGate.resolve()
    expect(await startB).toBe('cancelled')
    expect(await startC).toBe('cancelled')
    await flush()
    expect(second.events).toEqual(['cancelled:blur'])
    expect(third.events).toEqual(['cancelled:blur'])
    expect(recorder.isActive()).toBe(false)
    keydown(KEY_K)
    expect(passed).toEqual(['keydown:KeyK'])
  })

  it('dispose during the settle window stops the start from ever recording', async () => {
    const recorder = newRecorder()
    const { restoreGate } = await captureWithDeferredRestore(recorder)

    const second = makeSession({ owner: 'panel-b' })
    const startB = recorder.start(second.session)
    await flush()
    recorder.dispose()
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyA'])

    restoreGate.resolve()
    expect(await startB).toBe('cancelled')
    await flush()
    // Under dispose the callback stays silent, as for queued starts.
    expect(second.events).toEqual([])
    keydown(KEY_K)
    expect(passed).toEqual(['keydown:KeyA', 'keydown:KeyK'])
  })

  it('Escape during the settle window cancels the queued start; its release stays swallowed', async () => {
    const recorder = newRecorder()
    const { restoreGate } = await captureWithDeferredRestore(recorder)

    const second = makeSession({ owner: 'panel-b' })
    const startB = recorder.start(second.session)
    await flush()
    keydown(ESCAPE)
    restoreGate.resolve()
    expect(await startB).toBe('cancelled')
    expect(second.events).toEqual(['cancelled:escape'])
    keyup(ESCAPE)
    expect(passed).toEqual([])
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyA'])
  })

  it('owns the keyboard from the start() call itself, before the chain runs', () => {
    const recorder = newRecorder()
    const { session } = makeSession()
    void recorder.start(session)
    // No microtask drain: the swallow is installed synchronously (§3.1).
    keydown(KEY_K)
    expect(passed).toEqual([])
  })

  it('blur cancels a start queued behind a cancelled session — listeners return with start()', async () => {
    const recorder = newRecorder()
    const gateA = deferred()
    const first = makeSession({
      owner: 'panel-a',
      prepare: async () => { await gateA.promise },
    })
    const startA = recorder.start(first.session)
    await flush()
    // A preparing: the cancel lifts the swallow entirely (nothing held).
    recorder.cancel('panel-a')
    expect(first.events).toEqual(['cancelled:cancelled'])
    keydown(KEY_D)
    expect(passed).toEqual(['keydown:KeyD'])

    // B queues behind A's settlement; the keyboard is owned again — from
    // the start() call itself, while A's prepare is still in flight…
    const second = makeSession({ owner: 'panel-b' })
    const startB = recorder.start(second.session)
    keydown(KEY_K)
    expect(passed).toEqual(['keydown:KeyD'])
    // …so the blur reaches the queued B and releases the window at once.
    windowBlur()
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyD', 'keydown:KeyA'])
    expect(recorder.isActive('panel-b')).toBe(false)

    gateA.resolve()
    expect(await startA).toBe('cancelled')
    expect(await startB).toBe('cancelled')
    expect(second.events).toEqual(['cancelled:blur'])
    await flush()
    expect(first.events).toEqual(['cancelled:cancelled', 'restore:panel-a'])
  })

  it('Escape cancels a start queued behind a cancelled session and frees the keyboard on release', async () => {
    const recorder = newRecorder()
    const gateA = deferred()
    const first = makeSession({
      owner: 'panel-a',
      prepare: async () => { await gateA.promise },
    })
    const startA = recorder.start(first.session)
    await flush()
    recorder.cancel('panel-a')

    const second = makeSession({ owner: 'panel-b' })
    const startB = recorder.start(second.session)
    keydown(ESCAPE) // reaches the queued B: marked at once, drain holds Escape
    expect(second.events).toEqual([])
    keydown({ ...ESCAPE, repeat: true })
    keyup(ESCAPE) // the drain ends: new keys reach the window untouched
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyA'])

    gateA.resolve()
    expect(await startA).toBe('cancelled')
    expect(await startB).toBe('cancelled')
    expect(second.events).toEqual(['cancelled:escape'])
    await flush()
    expect(first.events).toEqual(['cancelled:cancelled', 'restore:panel-a'])
  })

  it('cancel(owner) of a queued start releases the keyboard without waiting for the chain', async () => {
    const recorder = newRecorder()
    const gateA = deferred()
    const first = makeSession({
      owner: 'panel-a',
      prepare: async () => { await gateA.promise },
    })
    const startA = recorder.start(first.session)
    await flush()
    recorder.cancel('panel-a') // A ended; the swallow lifts (nothing held)
    keydown(KEY_D)
    expect(passed).toEqual(['keydown:KeyD'])

    const second = makeSession({ owner: 'panel-b' })
    const startB = recorder.start(second.session)
    keydown(KEY_K) // swallowed while the queued B owns the keyboard
    expect(passed).toEqual(['keydown:KeyD'])

    recorder.cancel('panel-b')
    // Nothing is live anymore: the swallow lifts at once, before A's
    // deferred prepare settles — no waiting for the start chain.
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyD', 'keydown:KeyA'])

    gateA.resolve()
    expect(await startA).toBe('cancelled')
    expect(await startB).toBe('cancelled')
    expect(second.events).toEqual(['cancelled:cancelled'])
    await flush()
    expect(first.events).toEqual(['cancelled:cancelled', 'restore:panel-a'])
  })

  it('Escape behind a live gated prepare cancels the queued start together with it', async () => {
    const recorder = newRecorder()
    const gateA = deferred()
    const first = makeSession({
      owner: 'panel-a',
      prepare: async () => { await gateA.promise },
    })
    const startA = recorder.start(first.session)
    await flush()
    const second = makeSession({ owner: 'panel-b' })
    const startB = recorder.start(second.session)
    await flush()

    keydown(ESCAPE) // the live A consumes it; the queued B dies with it
    expect(first.events).toEqual(['cancelled:escape'])
    expect(second.events).toEqual([])
    keyup(ESCAPE)
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyA'])

    gateA.resolve()
    expect(await startA).toBe('cancelled')
    expect(await startB).toBe('cancelled')
    expect(second.events).toEqual(['cancelled:escape'])
    await flush()
    expect(first.events).toEqual(['cancelled:escape', 'restore:panel-a'])
  })

  it('marks a gated session cancelled at once — a late key is never captured by it', async () => {
    const recorder = newRecorder()
    const gate = deferred()
    const { session, events } = makeSession({
      prepare: async () => { await gate.promise },
    })
    const startPromise = recorder.start(session)
    await flush()
    keydown({ ...CTRL, ctrlKey: true })
    expect(events).toEqual(['preview:ctrl'])

    recorder.cancel()
    expect(events).toEqual(['preview:ctrl', 'cancelled:cancelled'])
    expect(recorder.isActive()).toBe(false)
    keydown(KEY_K)
    expect(passed).toEqual(['keydown:KeyK'])
    keyup(CTRL)
    expect(passed).toEqual(['keydown:KeyK'])

    gate.resolve()
    expect(await startPromise).toBe('cancelled')
    await flush()
    expect(events).toEqual(['preview:ctrl', 'cancelled:cancelled', 'restore:panel-a'])
  })

  it('Escape during a gated prepare cancels at once; its repeats and release stay swallowed', async () => {
    const recorder = newRecorder()
    const gate = deferred()
    const { session, events } = makeSession({
      prepare: async () => { await gate.promise },
    })
    const startPromise = recorder.start(session)
    await flush()
    keydown(ESCAPE)
    expect(events).toEqual(['cancelled:escape'])
    keydown({ ...ESCAPE, repeat: true })
    keyup(ESCAPE)
    expect(passed).toEqual([])
    keydown(KEY_A)
    expect(passed).toEqual(['keydown:KeyA'])

    gate.resolve()
    expect(await startPromise).toBe('cancelled')
    await flush()
    expect(events).toEqual(['cancelled:escape', 'restore:panel-a'])
    expect(recorder.isActive()).toBe(false)
  })

  it('a fresh Ctrl+D works while Ctrl is still held after the recorded Ctrl+K is released', async () => {
    const recorder = newRecorder()
    const { session, events } = makeSession()
    await recorder.start(session)
    keydown({ ...CTRL, ctrlKey: true })
    keydown({ ...KEY_K, ctrlKey: true })
    await flush()
    expect(events).toContain('save:panel-a:KeyK')

    keyup(KEY_K)
    expect(passed).toEqual([])
    keydown({ code: 'KeyD', key: 'd', ctrlKey: true })
    expect(passed).toEqual(['keydown:KeyD'])
    keyup({ code: 'KeyD', key: 'd', ctrlKey: true })
    expect(passed).toEqual(['keydown:KeyD', 'keyup:KeyD'])
    keyup(CTRL)
    expect(passed).toEqual(['keydown:KeyD', 'keyup:KeyD'])
  })
})

describe('hotkey command failure presentation (review 16)', () => {
  it('exposes the Rust force-restored event name', () => {
    expect(HOTKEY_RECORDING_FORCE_RESTORED_EVENT).toBe('hotkey-recording://force-restored')
  })

  it('parses the force-restored payload shapes', () => {
    expect(forceRestoredSessionId({ session_id: 7 })).toBe(7)
    expect(forceRestoredSessionId(7)).toBe(7)
    expect(forceRestoredSessionId(null)).toBeNull()
    expect(forceRestoredSessionId(undefined)).toBeNull()
    expect(forceRestoredSessionId({})).toBeNull()
    expect(forceRestoredSessionId({ session_id: '7' })).toBeNull()
    expect(forceRestoredSessionId({ session_id: Number.NaN })).toBeNull()
  })

  it('splits the coded wire failures', () => {
    expect(splitHotkeyCommandFailure('hotkey_reject_numlock|Num Lock запрещена')).toEqual({
      code: 'hotkey_reject_numlock',
      detail: 'Num Lock запрещена',
    })
    expect(splitHotkeyCommandFailure(new Error('hotkey_conflict_ptt|занято'))).toEqual({
      code: 'hotkey_conflict_ptt',
      detail: 'занято',
    })
    // Bare codes and `code: detail` of the recording lifecycle.
    expect(splitHotkeyCommandFailure('virtual_ptt_held')).toEqual({ code: 'virtual_ptt_held', detail: '' })
    expect(splitHotkeyCommandFailure('no_focus_capture_active')).toEqual({
      code: 'no_focus_capture_active',
      detail: '',
    })
    expect(splitHotkeyCommandFailure('hotkey_recording_suspend_failed: registration refused')).toEqual({
      code: 'hotkey_recording_suspend_failed',
      detail: 'registration refused',
    })
  })

  it('leaves plain IPC text uncoded', () => {
    expect(splitHotkeyCommandFailure('restore failed')).toBeNull()
    expect(splitHotkeyCommandFailure('Invalid hotkey name: main_window')).toBeNull()
    expect(splitHotkeyCommandFailure(new Error('Этот хоткей уже используется'))).toBeNull()
    expect(splitHotkeyCommandFailure(undefined)).toBeNull()
    expect(splitHotkeyCommandFailure('')).toBeNull()
  })

  it('maps every coded refusal to a localized message without leaking codes', () => {
    const coded = [
      'hotkey_reject_unknown_key|Invalid key: FOO',
      'hotkey_reject_numlock|Num Lock запрещена',
      'hotkey_reject_bare_f12|Для F12 добавьте модификатор',
      'hotkey_reject_typing_needs_modifier|нужен Ctrl',
      'hotkey_reject_bare_function_key|нужен модификатор',
      'hotkey_conflict_global|Этот хоткей уже используется',
      'hotkey_conflict_editor|уже используется для действия редактора',
      'hotkey_conflict_intercept|уже назначена в разделе',
      'hotkey_conflict_ptt|занято выходной клавишей',
      'virtual_ptt_held',
      'no_focus_capture_active',
      'hotkey_recording_unavailable',
    ]
    for (const error of coded) {
      const view = presentHotkeyFailure(error)
      expect(view.message, error).toBeTruthy()
      expect(view.benign, error).toBe(false)
      expect(view.message, error).not.toMatch(/hotkey_|virtual_ptt|no_focus/)
      expect(view.message, error).not.toContain('|')
    }
  })

  it('recognizes the stale-session answer as benign silence', () => {
    const view = presentHotkeyFailure('hotkey_recording_session_stale')
    expect(view.benign).toBe(true)
    expect(view.message).toBeNull()
    expect(view.code).toBe('hotkey_recording_session_stale')
  })

  it('keeps unknown codes on the caller fallback without a message', () => {
    expect(presentHotkeyFailure('mystery_code|детали')).toEqual({
      message: null,
      code: 'mystery_code',
      benign: false,
    })
  })
})

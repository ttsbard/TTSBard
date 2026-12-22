// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, h, nextTick, type App } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { useNoFocusCapture, toggleNoFocusCapture, dismissCaptureError, captureStatus, captureSessionId, captureErrorKey } from './useNoFocusCapture'
import { isNoFocusCaptureActive } from './noFocusCaptureState'
import type { CaptureKeyPayload } from '../types/capture'
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }))
const handlers = new Map<string, (event: { payload: unknown }) => void>()
let app: App | null = null
const editor = { beginCapture: vi.fn(), endCapture: vi.fn(), applyCapture: vi.fn() }
const flush = async () => { for (let n = 0; n < 12; n++) { await Promise.resolve(); await nextTick() } }
function emit(name: string, payload: unknown) { handlers.get(`no-focus-capture-${name}`)?.({ payload }) }
function request(id: number) { emit('request', { session_id: id, target_hwnd: 7, layout_id: 1033, layout_name: 'en' }) }
function key(id: number, seq: number, text = 'x') { emit('key', { session_id: id, seq, kind: 'text', text, repeat: false, shift: false, ctrl: false, alt: false, layout_id: 1033, layout_name: 'en' }) }
function end(id: number, reason = 'cancelled') { emit('ended', { session_id: id, reason, recoverable: false }) }
function deferred() {
  let resolve!: () => void
  const promise = new Promise<void>(r => { resolve = r })
  return { promise, resolve }
}
async function mount(onSubmit = vi.fn(async (_intent: 'quick' | 'continue', release: Promise<void>, _current: () => boolean) => { await release })) {
  const host = document.createElement('div'); document.body.appendChild(host)
  app = createApp({ setup() {
    useNoFocusCapture({ getEditor: () => editor, prepareEditor: async () => {}, canCapture: () => true, onSubmit })
    return () => h('div')
  } })
  app.mount(host); await flush()
}
beforeEach(() => {
  handlers.clear(); vi.clearAllMocks()
  editor.applyCapture.mockReturnValue({ action: 'none' })
  vi.mocked(listen).mockImplementation(async (name, handler) => {
    handlers.set(String(name), handler as (event: { payload: unknown }) => void)
    return () => { handlers.delete(String(name)) }
  })
  vi.mocked(invoke).mockImplementation(async command => {
    if (command === 'get_no_focus_capture_state') return { active: false, phase: null, session_id: null }
    return undefined
  })
})
afterEach(async () => { app?.unmount(); app = null; await flush(); document.body.replaceChildren() })

describe('capture session controller', () => {
  it('replies to native heartbeat probes without JS timers and bounds pending replies', async () => {
    await mount(); request(1); await flush()
    const pending = deferred()
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'heartbeat_no_focus_capture') await pending.promise
    })
    emit('ping', 9); emit('ping', 1); emit('ping', 1)
    expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === 'heartbeat_no_focus_capture')).toHaveLength(1)
    pending.resolve(); await flush(); emit('ping', 1); await flush()
    expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === 'heartbeat_no_focus_capture')).toHaveLength(2)
    expect(captureStatus.value).toBe('active')
  })
  it('does not let a failed heartbeat from an old session stop a new one', async () => {
    await mount(); request(1); await flush()
    let reject!: (error: Error) => void
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'heartbeat_no_focus_capture') await new Promise((_, no) => { reject = no })
    })
    emit('ping', 1); request(2); await flush()
    reject(new Error('old reply')); await flush()
    expect(captureStatus.value).toBe('active')
    expect(captureSessionId.value).toBe(2)
  })
  it('deduplicates input, rejects a sequence gap and ignores old sessions', async () => {
    await mount(); request(1); await flush()
    expect(captureStatus.value).toBe('active')
    key(1, 1); key(1, 1)
    expect(editor.applyCapture).toHaveBeenCalledTimes(1)
    key(1, 3)
    expect(editor.applyCapture).toHaveBeenCalledTimes(1)
    expect(captureStatus.value).toBe('stopping')
    end(1, 'queue_overflow'); await flush()
    expect(captureStatus.value).toBe('error')
    request(2); await flush(); request(1); key(1, 2); key(2, 1)
    expect(captureSessionId.value).toBe(2)
    expect(editor.applyCapture).toHaveBeenCalledTimes(2)
  })
  it('does not let a late stop response overwrite the next active session', async () => {
    await mount(); request(1); await flush()
    toggleNoFocusCapture()
    expect(captureStatus.value).toBe('stopping')
    request(2); await flush(); end(1); await flush()
    expect(captureStatus.value).toBe('active')
    expect(captureSessionId.value).toBe(2)
    expect(isNoFocusCaptureActive()).toBe(true)
  })
  it('acks a session once and keeps a stale duplicate request silent', async () => {
    await mount(); request(1); await flush()
    expect(captureStatus.value).toBe('active')
    const ackCalls = () => vi.mocked(invoke).mock.calls.filter(([name]) => name === 'ack_no_focus_capture').length
    expect(ackCalls()).toBe(1)
    // A late repeat of the same request event (old session) must not re-ACK:
    // the ready signal stays one-per-session.
    request(1); await flush()
    expect(ackCalls()).toBe(1)
    expect(captureStatus.value).toBe('active')
    expect(captureSessionId.value).toBe(1)
  })
  it('snapshots a submission before release and prevents late acceptance from clearing a new draft', async () => {
    let document = 'old phrase'
    const sent: string[] = []
    const network = deferred()
    const submit = vi.fn(async (_intent: 'quick' | 'continue', release: Promise<void>, current: () => boolean) => {
      const snapshot = document
      await release; await network.promise
      sent.push(snapshot)
      if (current()) document = ''
    })
    await mount(submit); request(1); await flush()
    editor.applyCapture.mockReturnValueOnce({ action: 'submit' })
    key(1, 1)
    expect(submit).toHaveBeenCalledTimes(1)
    expect(sent).toEqual([])
    document = 'next draft'; end(1, 'submitted'); await flush()
    request(2); await flush(); network.resolve(); await flush()
    expect(sent).toEqual(['old phrase'])
    expect(document).toBe('next draft')
    expect(captureStatus.value).toBe('active')
  })
  it('cleans up the frontend flag and listeners on unmount', async () => {
    await mount(); request(1); await flush()
    app?.unmount(); app = null; await flush()
    expect(isNoFocusCaptureActive()).toBe(false)
    expect(captureStatus.value).toBe('off')
    expect(handlers.size).toBe(0)
    expect(vi.mocked(invoke)).toHaveBeenCalledWith('stop_no_focus_capture', { sessionId: 1, reason: 'cancelled' })
  })
  it('stops if applying an editor command fails instead of keeping a blind capture', async () => {
    await mount(); request(1); await flush()
    editor.applyCapture.mockImplementationOnce((_payload: CaptureKeyPayload) => { throw new Error('editor gone') })
    key(1, 1)
    expect(captureStatus.value).toBe('stopping')
    expect(isNoFocusCaptureActive()).toBe(false)
    end(1, 'editor_not_ready'); await flush()
    expect(captureSessionId.value).toBe(null)
  })
})

describe('arming recovery when the request is lost', () => {
  function armOnce(id: number) {
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'arm_no_focus_capture') return id
      if (command === 'get_no_focus_capture_state') return { active: false, phase: null, session_id: null }
      return undefined
    })
  }
  it('settles arming when the arm succeeds but the request is lost and the session ends with ack_timeout, then allows a retry', async () => {
    await mount(); armOnce(5)
    toggleNoFocusCapture(); await flush()
    expect(captureStatus.value).toBe('arming')
    // Rust gave up on the ACK: the ended must leave arming even though captureSessionId is null.
    end(5, 'ack_timeout'); await flush()
    expect(captureStatus.value).toBe('error')
    expect(captureErrorKey.value).toBe('capture.error.ack_timeout')
    expect(captureSessionId.value).toBe(null)
    const calls = vi.mocked(invoke).mock.calls.length
    dismissCaptureError()
    expect(captureStatus.value).toBe('off')
    expect(captureErrorKey.value).toBeNull()
    expect(invoke).toHaveBeenCalledTimes(calls)
    armOnce(6)
    toggleNoFocusCapture(); await flush()
    expect(captureStatus.value).toBe('arming')
    request(6); await flush()
    expect(captureStatus.value).toBe('active')
    expect(captureSessionId.value).toBe(6)
    expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === 'ack_no_focus_capture')).toHaveLength(1)
  })
  it('ignores late events of a session that ended unseen', async () => {
    await mount()
    const armIds = [5, 6]
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'arm_no_focus_capture') return armIds.shift()
      if (command === 'get_no_focus_capture_state') return { active: false, phase: null, session_id: null }
      return undefined
    })
    toggleNoFocusCapture(); await flush()
    end(5, 'ack_timeout'); await flush()
    expect(captureStatus.value).toBe('error')
    toggleNoFocusCapture(); await flush()
    request(6); await flush()
    expect(captureStatus.value).toBe('active')
    expect(captureSessionId.value).toBe(6)
    // A late replay of the dead session must not disturb the live one.
    request(5); await flush()
    key(5, 1); end(5, 'ack_timeout'); await flush()
    expect(captureStatus.value).toBe('active')
    expect(captureSessionId.value).toBe(6)
    expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === 'ack_no_focus_capture')).toHaveLength(1)
  })
  it('settles arming when the ended event arrives before the arm reply', async () => {
    await mount()
    let resolveArm!: (id: number) => void
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'arm_no_focus_capture') return new Promise<number>(r => { resolveArm = r })
      if (command === 'get_no_focus_capture_state') return { active: false, phase: null, session_id: null }
      return undefined
    })
    toggleNoFocusCapture(); await flush()
    expect(captureStatus.value).toBe('arming')
    // Rust already terminated the session while the reply was still in flight.
    end(5, 'ack_timeout'); await flush()
    expect(captureStatus.value).toBe('arming')
    resolveArm(5); await flush()
    expect(captureStatus.value).toBe('error')
    expect(captureErrorKey.value).toBe('capture.error.ack_timeout')
    expect(captureSessionId.value).toBe(null)
  })
  it('does not let a stale ended of an old session settle a new arm', async () => {
    await mount(); request(1); await flush()
    expect(captureStatus.value).toBe('active')
    armOnce(2)
    toggleNoFocusCapture()
    end(1, 'cancelled'); await flush()
    expect(captureStatus.value).toBe('off')
    toggleNoFocusCapture(); await flush()
    expect(captureStatus.value).toBe('arming')
    // A duplicate ended of the old session is not a reason to settle the new arm.
    end(1, 'heartbeat_expired'); await flush()
    expect(captureStatus.value).toBe('arming')
    request(2); await flush()
    expect(captureStatus.value).toBe('active')
    expect(captureSessionId.value).toBe(2)
  })
  it('cancels an armed session directly when the request is lost', async () => {
    await mount(); armOnce(7)
    toggleNoFocusCapture(); await flush()
    expect(captureStatus.value).toBe('arming')
    toggleNoFocusCapture(); await flush()
    expect(captureStatus.value).toBe('off')
    expect(vi.mocked(invoke)).toHaveBeenCalledWith('stop_no_focus_capture', { sessionId: 7, reason: 'cancelled' })
    // The late request of the cancelled session must not resurrect the capture.
    request(7); await flush()
    expect(captureStatus.value).toBe('off')
    expect(captureSessionId.value).toBe(null)
    expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === 'ack_no_focus_capture')).toHaveLength(0)
  })
  it('acks a fresh external request with a larger id right after cancelling a lost-request arm', async () => {
    await mount(); armOnce(7)
    toggleNoFocusCapture(); await flush()
    expect(captureStatus.value).toBe('arming')
    toggleNoFocusCapture(); await flush()
    expect(captureStatus.value).toBe('off')
    // A global-hotkey arm without start(): the fresh request must be ACKed, not rejected
    // by a leftover rejectPendingStart from the cancellation above.
    request(8); await flush()
    expect(vi.mocked(invoke)).toHaveBeenCalledWith('ack_no_focus_capture', { sessionId: 8 })
    expect(captureStatus.value).toBe('active')
    expect(captureSessionId.value).toBe(8)
  })
  it('stops the armed session when cancellation precedes the arm reply', async () => {
    await mount()
    let resolveArm!: (id: number) => void
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'arm_no_focus_capture') return new Promise<number>(r => { resolveArm = r })
      if (command === 'get_no_focus_capture_state') return { active: false, phase: null, session_id: null }
      return undefined
    })
    toggleNoFocusCapture()
    expect(captureStatus.value).toBe('arming')
    toggleNoFocusCapture(); await flush()
    expect(captureStatus.value).toBe('off')
    resolveArm(8); await flush()
    expect(vi.mocked(invoke)).toHaveBeenCalledWith('stop_no_focus_capture', { sessionId: 8, reason: 'cancelled' })
    request(8); await flush()
    expect(captureStatus.value).toBe('off')
    expect(captureSessionId.value).toBe(null)
  })
  function deferredValue<T>() {
    let resolve!: (value: T) => void
    const promise = new Promise<T>(r => { resolve = r })
    return { promise, resolve }
  }
  it('releases the orphaned arm reply when a newer start superseded it', async () => {
    await mount()
    const arms = [deferredValue<number>(), deferredValue<number>()]
    let call = 0
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'arm_no_focus_capture') return arms[call++].promise
      if (command === 'get_no_focus_capture_state') return { active: false, phase: null, session_id: null }
      return undefined
    })
    toggleNoFocusCapture()
    toggleNoFocusCapture(); await flush()
    expect(captureStatus.value).toBe('off')
    toggleNoFocusCapture()
    expect(captureStatus.value).toBe('arming')
    // The first reply lands after the second start began: orphan out, second arm tracked.
    arms[0].resolve(10); await flush()
    expect(vi.mocked(invoke)).toHaveBeenCalledWith('stop_no_focus_capture', { sessionId: 10, reason: 'cancelled' })
    arms[1].resolve(11); await flush()
    request(11); await flush()
    expect(captureStatus.value).toBe('active')
    expect(captureSessionId.value).toBe(11)
    expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === 'ack_no_focus_capture')).toHaveLength(1)
  })
  it('releases an armed session on unmount even without a request', async () => {
    await mount(); armOnce(9)
    toggleNoFocusCapture(); await flush()
    expect(captureStatus.value).toBe('arming')
    app?.unmount(); app = null; await flush()
    expect(captureStatus.value).toBe('off')
    expect(isNoFocusCaptureActive()).toBe(false)
    expect(vi.mocked(invoke)).toHaveBeenCalledWith('stop_no_focus_capture', { sessionId: 9, reason: 'cancelled' })
  })
})

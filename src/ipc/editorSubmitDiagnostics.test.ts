import { beforeEach, describe, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import {
  createEditorSubmitDiagnostics,
  MAX_ELAPSED_MS,
  type EditorSubmitDiagnostic,
  type PhaseMetadata,
} from './editorSubmitDiagnostics'

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}))

const invokeMock = vi.mocked(invoke)

/** Stage the gate invoke; call flushGate() after client creation to resolve it. */
function stageGate(result: Promise<boolean> | (() => never)): void {
  invokeMock.mockImplementationOnce(() => {
    if (typeof result === 'function') {
      throw new Error('gate sync failure')
    }
    return result
  })
}

async function flushGate(): Promise<void> {
  await Promise.resolve()
  await Promise.resolve()
}

function recordedEvents(): EditorSubmitDiagnostic[] {
  return invokeMock.mock.calls
    .filter(([command]) => command === 'record_editor_submit_diagnostic')
    .map(([, args]) => (args as { event: EditorSubmitDiagnostic }).event)
}

beforeEach(() => {
  invokeMock.mockReset()
})

describe('createEditorSubmitDiagnostics gate', () => {
  it('begin returns null while the gate is unresolved', async () => {
    invokeMock.mockImplementationOnce(() => new Promise<boolean>(() => {}))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    // No flush: the gate promise is still pending.
    expect(client.begin()).toBeNull()
    expect(invokeMock).toHaveBeenCalledTimes(1)
    expect(invokeMock.mock.calls[0][0]).toBe('get_editor_submit_diagnostics_enabled')
    client.dispose()
  })

  it('begin returns null when the gate resolves disabled', async () => {
    stageGate(Promise.resolve(false))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    expect(client.begin()).toBeNull()
    client.dispose()
    expect(recordedEvents()).toHaveLength(0)
  })

  it('begin returns null when the gate query rejects', async () => {
    stageGate(Promise.reject(new Error('gate rejected')))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    expect(client.begin()).toBeNull()
    client.dispose()
    expect(recordedEvents()).toHaveLength(0)
  })

  it('begin returns null when the gate invoke throws synchronously', async () => {
    stageGate(() => {
      throw new Error('gate sync failure')
    })
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    // Creation must not have broken; client behaves as disabled.
    expect(client.begin()).toBeNull()
    client.dispose()
    expect(recordedEvents()).toHaveLength(0)
  })
})

describe('enabled runs', () => {
  it('begin returns a run after enabled gate; id is stable across stages', async () => {
    stageGate(Promise.resolve(true))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    const run = client.begin()
    expect(run).not.toBeNull()
    expect(run!.submissionId).toBeGreaterThan(0)
    expect(Number.isSafeInteger(run!.submissionId)).toBe(true)

    const metadata: PhaseMetadata = {
      intent: 'quick',
      quick_mode: 'disabled',
      input_source: 'enter',
      outcome: 'ok',
      sender_exists: true,
    }
    run!.emit('start', metadata)
    run!.emit('finish', { outcome: 'cleared' })

    const events = recordedEvents()
    expect(events).toHaveLength(2)
    expect(events[0]).toEqual({
      submission_id: run!.submissionId,
      phase: 'start',
      intent: 'quick',
      quick_mode: 'disabled',
      input_source: 'enter',
      outcome: 'ok',
      sender_exists: true,
      elapsed_ms: expect.any(Number),
    })
    expect(events[1].submission_id).toBe(run!.submissionId)
    expect(events[1].phase).toBe('finish')
    expect(events[1].outcome).toBe('cleared')
    client.dispose()
  })

  it('separate runs get distinct positive safe ids', async () => {
    stageGate(Promise.resolve(true))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    const a = client.begin()
    const b = client.begin()
    expect(a).not.toBeNull()
    expect(b).not.toBeNull()
    expect(b!.submissionId).not.toBe(a!.submissionId)
    expect(b!.submissionId).toBe(a!.submissionId + 1)
    client.dispose()
  })
})

describe('record fire-and-forget', () => {
  it('swallows a rejected record call', async () => {
    stageGate(Promise.resolve(true))
    invokeMock.mockImplementationOnce(() => Promise.reject(new Error('record rejected')))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    const run = client.begin()
    expect(() => run!.emit('start')).not.toThrow()
    await Promise.resolve()
    expect(recordedEvents()).toHaveLength(1)
    client.dispose()
  })

  it('swallows a synchronously throwing record call', async () => {
    stageGate(Promise.resolve(true))
    invokeMock.mockImplementationOnce(() => {
      throw new Error('record sync throw')
    })
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    const run = client.begin()
    expect(() => run!.emit('start')).not.toThrow()
    client.dispose()
  })

  it('never awaits a hanging record call', async () => {
    stageGate(Promise.resolve(true))
    invokeMock.mockImplementationOnce(() => new Promise<never>(() => {}))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    const run = client.begin()
    run!.emit('start')
    // Control flow is back here already; emit did not block.
    client.dispose()
    expect(recordedEvents()).toHaveLength(1)
  })
})

describe('dispose', () => {
  it('ignores a late enabled activation', async () => {
    let resolveGate: (value: boolean) => void = () => {}
    invokeMock.mockImplementationOnce(() => new Promise<boolean>((r) => (resolveGate = r)))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    expect(client.begin()).toBeNull()
    client.dispose()
    resolveGate(true)
    await Promise.resolve()
    await Promise.resolve()
    expect(client.begin()).toBeNull()
  })

  it('blocks emit of an already open run', async () => {
    stageGate(Promise.resolve(true))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    const run = client.begin()
    expect(run).not.toBeNull()
    client.dispose()
    run!.emit('start', { outcome: 'ok' })
    expect(recordedEvents()).toHaveLength(0)
  })
})

describe('schema bool fields', () => {
  it('serializes keep_text_setting and editor_locked as booleans in the wire event', async () => {
    stageGate(Promise.resolve(true))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    const run = client.begin()
    expect(run).not.toBeNull()
    run!.emit('clear_result', { outcome: 'cleared', keep_text_setting: true, editor_locked: false })
    const events = recordedEvents()
    expect(events).toHaveLength(1)
    expect(events[0]).toEqual({
      submission_id: run!.submissionId,
      phase: 'clear_result',
      outcome: 'cleared',
      keep_text_setting: true,
      editor_locked: false,
      elapsed_ms: expect.any(Number),
    })
    expect(typeof events[0].keep_text_setting).toBe('boolean')
    expect(typeof events[0].editor_locked).toBe('boolean')
    client.dispose()
  })
})

describe('elapsed bounds', () => {
  it('clamps a per-phase elapsed override', async () => {
    stageGate(Promise.resolve(true))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    const run = client.begin()
    run!.emit('sync_result', { elapsed_ms: MAX_ELAPSED_MS + 5000, outcome: 'changed' })
    run!.emit('finish', { elapsed_ms: 12.9 })
    const events = recordedEvents()
    expect(events[0].elapsed_ms).toBe(MAX_ELAPSED_MS)
    expect(events[1].elapsed_ms).toBe(12)
    client.dispose()
  })

  it('clamps the clock-derived elapsed to the bound', async () => {
    stageGate(Promise.resolve(true))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    const run = client.begin()
    // Directly exercise the clamp through a huge override is covered above;
    // here assert the clock value exists and is within bounds.
    run!.emit('start')
    const events = recordedEvents()
    expect(events[0].elapsed_ms).toBeGreaterThanOrEqual(0)
    expect(events[0].elapsed_ms!).toBeLessThanOrEqual(MAX_ELAPSED_MS)
    client.dispose()
  })

  it('maps a non-finite or negative override to zero', async () => {
    stageGate(Promise.resolve(true))
    const client = createEditorSubmitDiagnostics()
    await flushGate()
    const run = client.begin()
    run!.emit('start', { elapsed_ms: Number.NaN })
    run!.emit('finish', { elapsed_ms: -100 })
    const events = recordedEvents()
    expect(events[0].elapsed_ms).toBe(0)
    expect(events[1].elapsed_ms).toBe(0)
    client.dispose()
  })
})

import { afterEach, describe, expect, it, vi, type Mock } from 'vitest'
import type { Completion, CompletionSource } from '@codemirror/autocomplete'
import type { EditorView } from '@codemirror/view'
import type { Suggestion } from '../../composables/useInputHistory'
import type { PhraseSuggestion } from '../../composables/useTextCompletion'
import { createCompletionSources, type CompletionSourcesDeps } from './completionSources'

const AI_COMPLETION_DEBOUNCE_MS = 700

function fakeContext(text: string, pos: number) {
  return {
    pos,
    explicit: false,
    state: { doc: { toString: () => text } },
    matchBefore: (re: RegExp) => {
      const before = text.slice(0, pos)
      const m = re.exec(before)
      return m ? { from: m.index, to: pos, text: m[0] } : null
    },
  } as unknown as Parameters<CompletionSource>[0]
}

function makeDeps(overrides: Partial<CompletionSourcesDeps> = {}): CompletionSourcesDeps {
  return {
    invoke: (() => Promise.resolve([])) as unknown as CompletionSourcesDeps['invoke'],
    isAutocompleteEnabled: () => true,
    isAiCompletionEnabled: () => false,
    getReplacements: () => ({}),
    getUsernames: () => ({}),
    ...overrides,
  }
}

// vi.fn с concrete-сигнатурой; к дженерик-сигнатуре deps приводим один раз на границе.
function createInvokeMock(
  impl: (cmd: string, args?: Record<string, unknown>) => unknown
): Mock<(cmd: string, args?: Record<string, unknown>) => unknown> {
  return vi.fn(impl)
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0))

afterEach(() => {
  vi.useRealTimers()
})

describe('completionSources gate', () => {
  it('returns null and never invokes when autocomplete is disabled (hybridSource)', async () => {
    const invoke = createInvokeMock(() => [])
    const { hybridSource } = createCompletionSources(makeDeps({
      invoke: invoke as unknown as CompletionSourcesDeps['invoke'],
      isAutocompleteEnabled: () => false,
    }))

    const result = await hybridSource(fakeContext('привет', 6))

    expect(result).toBeNull()
    expect(invoke).not.toHaveBeenCalled()
  })

  it('returns null and never invokes when autocomplete is disabled (presetSource)', async () => {
    const invoke = createInvokeMock(() => [])
    const { presetSource } = createCompletionSources(makeDeps({
      invoke: invoke as unknown as CompletionSourcesDeps['invoke'],
      isAutocompleteEnabled: () => false,
      getReplacements: () => ({ key: 'значение' }),
    }))

    const result = await presetSource(fakeContext('\\key', 4))

    expect(result).toBeNull()
    expect(invoke).not.toHaveBeenCalled()
  })
})

describe('hybridSource enabled flow', () => {
  it('calls history and phrase layers, keeps mock order, omits detail, dedupes by label', async () => {
    const invoke = createInvokeMock((cmd) => {
      if (cmd === 'get_history_suggestions') {
        return [
          { word: 'привет', count: 3, last_used: 1 },
          { word: 'мир', count: 1, last_used: 2 },
        ] satisfies Suggestion[]
      }
      if (cmd === 'get_phrase_completion') {
        // «привет» дублирует history-опцию — должна быть отброшена
        return [{ text: 'привет', count: 2 }, { text: 'фраза привет', count: 1 }] satisfies PhraseSuggestion[]
      }
      return []
    })
    const { hybridSource } = createCompletionSources(makeDeps({
      invoke: invoke as unknown as CompletionSourcesDeps['invoke'],
    }))

    const result = await hybridSource(fakeContext('привет', 6))

    expect(result).not.toBeNull()
    expect(invoke).toHaveBeenCalledWith('get_history_suggestions', { query: 'привет', limit: 5 })
    expect(invoke).toHaveBeenCalledWith('get_phrase_completion', { context: 'привет', limit: 3 })

    const options = (result ?? { options: [] }).options
    expect(options.map((o) => o.label)).toEqual(['привет', 'мир', 'фраза привет'])
    for (const option of options) {
      expect(option).not.toHaveProperty('detail')
    }
    expect(options[0]).toMatchObject({ label: 'привет', type: 'keyword' })
    expect(options[2]).toMatchObject({ label: 'фраза привет', type: 'text' })
  })

  it('returns null for a late phrase result when the flag was switched off mid-flight', async () => {
    let enabled = true
    let resolvePhrases!: (value: PhraseSuggestion[]) => void
    const phrasesPromise = new Promise<PhraseSuggestion[]>((resolve) => {
      resolvePhrases = resolve
    })
    const invoke = createInvokeMock((cmd) => {
      if (cmd === 'get_history_suggestions') {
        return [{ word: 'слово', count: 1, last_used: 1 }] satisfies Suggestion[]
      }
      if (cmd === 'get_phrase_completion') return phrasesPromise
      return []
    })
    const { hybridSource } = createCompletionSources(makeDeps({
      invoke: invoke as unknown as CompletionSourcesDeps['invoke'],
      isAutocompleteEnabled: () => enabled,
    }))

    const pending = hybridSource(fakeContext('слово', 5))
    await tick()
    enabled = false
    resolvePhrases([{ text: 'поздняя фраза', count: 1 }])

    const result = await pending

    expect(result).toBeNull()
  })

  it('stops before the phrase and AI layers when a rejected history request settles after the flag is off', async () => {
    let enabled = true
    let rejectHistory!: (reason?: unknown) => void
    const historyPromise = new Promise<Suggestion[]>((_resolve, reject) => {
      rejectHistory = reject
    })
    const invoke = createInvokeMock((cmd) => {
      if (cmd === 'get_history_suggestions') return historyPromise
      if (cmd === 'get_phrase_completion') return []
      if (cmd === 'get_ai_completion') return 'поздний результат'
      return []
    })
    const { hybridSource } = createCompletionSources(makeDeps({
      invoke: invoke as unknown as CompletionSourcesDeps['invoke'],
      isAutocompleteEnabled: () => enabled,
      isAiCompletionEnabled: () => true,
    }))

    const pending = hybridSource(fakeContext('привет мир как дела', 20))
    await tick()
    enabled = false
    rejectHistory(new Error('history failed'))

    const result = await pending

    expect(result).toBeNull()
    expect(invoke).not.toHaveBeenCalledWith('get_phrase_completion', expect.anything())
    expect(invoke).not.toHaveBeenCalledWith('get_ai_completion', expect.anything())
  })
})

describe('hybridSource AI layer', () => {
  it('does not call get_ai_completion when ai_completion is on but autocomplete is off', async () => {
    const invoke = createInvokeMock(() => [])
    const { hybridSource } = createCompletionSources(makeDeps({
      invoke: invoke as unknown as CompletionSourcesDeps['invoke'],
      isAutocompleteEnabled: () => false,
      isAiCompletionEnabled: () => true,
    }))

    const result = await hybridSource(fakeContext('привет мир как', 14))

    expect(result).toBeNull()
    expect(invoke).not.toHaveBeenCalled()
  })

  it('appends an AI option with detail "AI" when both flags are on and the context is long enough', async () => {
    vi.useFakeTimers()
    const invoke = createInvokeMock((cmd) => {
      if (cmd === 'get_ai_completion') return 'отличный результат сегодня'
      return []
    })
    const { hybridSource } = createCompletionSources(makeDeps({
      invoke: invoke as unknown as CompletionSourcesDeps['invoke'],
      isAutocompleteEnabled: () => true,
      isAiCompletionEnabled: () => true,
    }))

    const pending = hybridSource(fakeContext('привет мир как дела', 20))
    await vi.advanceTimersByTimeAsync(AI_COMPLETION_DEBOUNCE_MS)
    const result = await pending

    expect(result).not.toBeNull()
    expect(invoke).toHaveBeenCalledWith('get_ai_completion', { context: 'привет мир как дела' })
    const options = (result ?? { options: [] }).options
    expect(options).toHaveLength(1)
    expect(options[0]).toMatchObject({
      label: '✨ отличный результат сегодня',
      type: 'class',
      detail: 'AI',
    })
  })
})

describe('presetSource', () => {
  it('offers replacement options with detail "→ value" for a \\-prefixed key', async () => {
    const { presetSource } = createCompletionSources(makeDeps({
      getReplacements: () => ({ key: 'значение' }),
    }))

    const result = await presetSource(fakeContext('\\key', 4))

    expect(result).not.toBeNull()
    const options = (result ?? { options: [] }).options
    expect(options).toHaveLength(1)
    expect(options[0]).toMatchObject({ label: '\\key', detail: '→ значение' })
  })
})

// ROADMAP-145: applying a completion is a programmatic dispatch, which the
// input lock (readOnly + editable=false) does not stop — the apply callbacks
// must refuse it themselves. The check reads the real CM state at apply time,
// not a captured flag, so the tests drive a view whose readOnly they control.
function fakeApplyView(readOnly: boolean, head = 0, docText = 'прив') {
  // ROADMAP-145: enough CM state for insertCompletionText's changeByRange
  // path (single main range), which the history keyword apply now uses.
  const range = { anchor: head, head, from: head, to: head }
  return {
    state: {
      readOnly,
      selection: { main: range, ranges: [range], mainIndex: 0, rangeCount: 1 },
      sliceDoc: (f: number, t: number) => docText.slice(f, t),
      toText: (s: string) => ({ length: s.length, toString: () => s }),
      changeByRange: (f: (r: typeof range) => { changes: unknown; range: { anchor: number } }) => {
        const applied = f(range)
        return {
          changes: applied.changes,
          selection: { anchor: applied.range.anchor },
        }
      },
    },
    dispatch: vi.fn(),
  } as unknown as EditorView
}

function applyOf(option: Completion): (view: EditorView, completion: Completion, from: number, to: number) => void {
  const apply = option.apply
  if (typeof apply !== 'function') throw new Error('completion option has no apply function')
  return apply
}

describe('completion apply lock guard (ROADMAP-145)', () => {
  it('history keyword option inserts the word when unlocked and refuses while locked', async () => {
    const invoke = createInvokeMock((cmd) => {
      if (cmd === 'get_history_suggestions') {
        return [{ word: 'привет', count: 1, last_used: 1 }] satisfies Suggestion[]
      }
      return []
    })
    const { hybridSource } = createCompletionSources(makeDeps({
      invoke: invoke as unknown as CompletionSourcesDeps['invoke'],
    }))

    const result = await hybridSource(fakeContext('прив', 4))
    const option = (result ?? { options: [] }).options[0]

    const locked = fakeApplyView(true)
    applyOf(option)(locked, {} as Completion, 0, 4)
    expect(locked.dispatch).not.toHaveBeenCalled()

    const unlocked = fakeApplyView(false)
    const completion = { label: 'привет', type: 'keyword' } as Completion
    applyOf(option)(unlocked, completion, 0, 4)
    expect(unlocked.dispatch).toHaveBeenCalledTimes(1)
    const spec = (unlocked.dispatch as ReturnType<typeof vi.fn>).mock.calls[0][0]
    // insertCompletionText semantics: change over the picked range, cursor
    // after the insertion, plus the pickedCompletion/input.complete markers.
    expect(String(spec.changes.insert)).toBe('привет')
    expect(spec.changes).toMatchObject({ from: 0, to: 4 })
    expect(spec.selection).toMatchObject({ anchor: 6 })
    expect(spec.annotations).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ value: completion }),
        expect.objectContaining({ value: 'input.complete' }),
      ])
    )
  })

  it('phrase option applies at the cursor when unlocked and refuses while locked', async () => {
    const invoke = createInvokeMock((cmd) => {
      if (cmd === 'get_phrase_completion') {
        return [{ text: 'продолжение фразы', count: 1 }] satisfies PhraseSuggestion[]
      }
      return []
    })
    const { hybridSource } = createCompletionSources(makeDeps({
      invoke: invoke as unknown as CompletionSourcesDeps['invoke'],
    }))

    const result = await hybridSource(fakeContext('начало фр', 9))
    const option = (result ?? { options: [] }).options.find((o) => o.type === 'text')!

    const locked = fakeApplyView(true, 9)
    applyOf(option)(locked, {} as Completion, 0, 0)
    expect(locked.dispatch).not.toHaveBeenCalled()

    const unlocked = fakeApplyView(false, 9)
    applyOf(option)(unlocked, {} as Completion, 0, 0)
    expect(unlocked.dispatch).toHaveBeenCalledWith({
      changes: { from: 9, insert: 'продолжение фразы ' },
      selection: { anchor: 27 },
    })
  })

  it('AI option refuses while locked', async () => {
    vi.useFakeTimers()
    const invoke = createInvokeMock((cmd) => {
      if (cmd === 'get_ai_completion') return 'дополнение мысли'
      return []
    })
    const { hybridSource } = createCompletionSources(makeDeps({
      invoke: invoke as unknown as CompletionSourcesDeps['invoke'],
      isAiCompletionEnabled: () => true,
    }))

    const pending = hybridSource(fakeContext('привет мир как дела', 20))
    await vi.advanceTimersByTimeAsync(AI_COMPLETION_DEBOUNCE_MS)
    const result = await pending
    const option = (result ?? { options: [] }).options[0]

    const locked = fakeApplyView(true, 20)
    applyOf(option)(locked, {} as Completion, 0, 0)
    expect(locked.dispatch).not.toHaveBeenCalled()

    const unlocked = fakeApplyView(false, 20)
    applyOf(option)(unlocked, {} as Completion, 0, 0)
    expect(unlocked.dispatch).toHaveBeenCalledWith({
      changes: { from: 20, insert: 'дополнение мысли ' },
      selection: { anchor: 37 },
    })
  })

  it('preset replacement option refuses while locked and inserts when unlocked', async () => {
    const { presetSource } = createCompletionSources(makeDeps({
      getReplacements: () => ({ key: 'значение' }),
    }))

    const result = await presetSource(fakeContext('\\key', 4))
    const option = (result ?? { options: [] }).options[0]

    const locked = fakeApplyView(true)
    applyOf(option)(locked, {} as Completion, 0, 4)
    expect(locked.dispatch).not.toHaveBeenCalled()

    const unlocked = fakeApplyView(false)
    applyOf(option)(unlocked, {} as Completion, 0, 4)
    expect(unlocked.dispatch).toHaveBeenCalledWith({
      changes: { from: 0, to: 4, insert: 'значение ' },
      selection: { anchor: 9 },
    })
  })
})

// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { EditorState } from '@codemirror/state'
import { EditorView } from '@codemirror/view'
import { history } from '@codemirror/commands'
import { autocompletion, completeFromList, completionStatus } from '@codemirror/autocomplete'
import { applyCaptureKey } from './captureEditor'
import type { CaptureKeyPayload } from '../../types/capture'

let view: EditorView
let sink: HTMLInputElement
let sequence = 0
function key(command: string, extra: Partial<CaptureKeyPayload> = {}): CaptureKeyPayload {
  return { session_id: 1, seq: ++sequence, kind: 'command', command, repeat: false,
    shift: false, ctrl: false, alt: false, layout_id: 1033, layout_name: 'en', ...extra }
}
function apply(command: string, extra: Partial<CaptureKeyPayload> = {}) {
  return applyCaptureKey(view, key(command, extra), { hi: 'Привет' }, {})
}
function text(value: string) { return apply('', { kind: 'text', text: value }) }
function setup(doc = '', position = doc.length) {
  view = new EditorView({ parent: document.body, state: EditorState.create({ doc,
    selection: { anchor: position }, extensions: [history(), autocompletion({
      override: [completeFromList(['hello'])], interactionDelay: 0, selectOnOpen: false,
    })],
  }) })
  sink = document.createElement('input')
  document.body.appendChild(sink)
  sink.focus()
  vi.spyOn(view, 'focus')
}
beforeEach(() => {
  Object.defineProperty(Range.prototype, 'getClientRects', { configurable: true, value: () => [] })
  Object.defineProperty(Range.prototype, 'getBoundingClientRect', { configurable: true, value: () => new DOMRect(0, 0, 8, 18) })
})
afterEach(() => { view?.destroy(); document.body.replaceChildren(); vi.restoreAllMocks() })

describe('capture editor using real CodeMirror state and commands', () => {
  it('inserts in the middle, moves, deletes and replaces a selection without focus', () => {
    setup('abcd', 2)
    text('X')
    expect(view.state.doc.toString()).toBe('abXcd')
    apply('left'); apply('delete')
    expect(view.state.doc.toString()).toBe('abcd')
    apply('right', { shift: true }); text('💬')
    expect(view.state.doc.toString()).toBe('ab💬d')
    apply('backspace')
    expect(view.state.doc.toString()).toBe('abd')
    expect(document.activeElement).toBe(sink)
    expect(view.focus).not.toHaveBeenCalled()
  })
  it('retains normal undo and redo history for captured edits', () => {
    setup(); text('hello'); apply('undo')
    expect(view.state.doc.toString()).toBe('')
    apply('redo')
    expect(view.state.doc.toString()).toBe('hello')
    expect(document.activeElement).toBe(sink)
  })
  it('expands the existing space replacement and inserts explicit newlines', () => {
    setup('\\hi'); text(' ')
    expect(view.state.doc.toString()).toBe('Привет ')
    apply('newline'); text('мир')
    expect(view.state.doc.toString()).toBe('Привет \nмир')
  })
  it.each(['tab', 'enter'])('accepts a selected completion with %s before submission', async command => {
    setup(); text('he')
    await vi.waitFor(() => expect(completionStatus(view.state)).toBe('active'))
    apply('down')
    expect(apply(command).action).toBe('none')
    expect(view.state.doc.toString()).toBe('hello')
    expect(apply('enter').action).toBe('submit')
    expect(apply('enter', { repeat: true }).action).toBe('none')
    expect(view.focus).not.toHaveBeenCalled()
  })
  it('closes completion before cancelling, while repeated escape is ignored', async () => {
    setup(); text('he')
    await vi.waitFor(() => expect(completionStatus(view.state)).toBe('active'))
    expect(apply('escape').action).toBe('none')
    expect(completionStatus(view.state)).toBe(null)
    expect(apply('escape', { repeat: true }).action).toBe('none')
    expect(apply('escape').action).toBe('cancel')
    expect(apply('cancel_capture').action).toBe('cancel')
  })
})

// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { EditorView } from '@codemirror/view'
import { scheduleCaptureCaret } from './captureCaret'

let view: EditorView | undefined
afterEach(() => { view?.destroy(); document.body.replaceChildren(); vi.restoreAllMocks() })

describe('capture caret layout scheduling', () => {
  it('coalesces a burst without synchronous layout reads or focus', async () => {
    const root = document.body.appendChild(document.createElement('div'))
    const caret = root.appendChild(document.createElement('div'))
    view = new EditorView({ parent: root, doc: 'hello' })
    const coords = vi.spyOn(view, 'coordsAtPos').mockReturnValue({ left: 12, right: 12, top: 20, bottom: 40 })
    const bounds = vi.spyOn(root, 'getBoundingClientRect').mockReturnValue(new DOMRect(2, 4, 100, 100))
    const focus = vi.spyOn(view, 'focus')
    for (let n = 0; n < 30; n++) scheduleCaptureCaret(view, root, caret)
    expect(coords).not.toHaveBeenCalled()
    expect(bounds).not.toHaveBeenCalled()
    await vi.waitFor(() => expect(caret.style.left).toBe('10px'))
    expect(coords).toHaveBeenCalledTimes(1)
    expect(bounds).toHaveBeenCalledTimes(1)
    expect(caret.style.top).toBe('16px')
    expect(caret.style.height).toBe('20px')
    expect(focus).not.toHaveBeenCalled()
  })
  it('does not measure or redraw a caret removed before the queued read', async () => {
    const root = document.body.appendChild(document.createElement('div'))
    const caret = root.appendChild(document.createElement('div'))
    view = new EditorView({ parent: root })
    const coords = vi.spyOn(view, 'coordsAtPos')
    scheduleCaptureCaret(view, root, caret)
    caret.remove()
    let flushed = false
    view.requestMeasure({ read: () => { flushed = true } })
    await vi.waitFor(() => expect(flushed).toBe(true))
    expect(coords).not.toHaveBeenCalled()
    expect(caret.style.display).toBe('')
  })
})

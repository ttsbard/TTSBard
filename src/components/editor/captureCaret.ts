import type { EditorView } from '@codemirror/view'

/** Coalesce reads with CodeMirror's layout phase; never force layout per key. */
export function scheduleCaptureCaret(view: EditorView, root: HTMLElement, caret: HTMLElement): void {
  view.requestMeasure({
    key: caret,
    read: current => {
      if (!caret.isConnected) return null
      const head = current.state.selection.main.head
      const coords = current.coordsAtPos(head)
      if (!coords) return null
      const bounds = root.getBoundingClientRect()
      return { left: coords.left - bounds.left, top: coords.top - bounds.top,
        height: Math.max(12, coords.bottom - coords.top) }
    },
    write: position => {
      if (!caret.isConnected) return
      caret.style.display = position ? 'block' : 'none'
      if (!position) return
      caret.style.left = `${position.left}px`
      caret.style.top = `${position.top}px`
      caret.style.height = `${position.height}px`
    },
  })
}

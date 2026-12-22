import type { Command, EditorView } from '@codemirror/view'
import {
  acceptCompletion,
  closeCompletion,
  completionStatus,
  moveCompletionSelection,
  selectedCompletionIndex,
  setSelectedCompletion,
} from '@codemirror/autocomplete'
import {
  cursorCharLeft,
  cursorCharRight,
  cursorGroupLeft,
  cursorGroupRight,
  cursorDocEnd,
  cursorDocStart,
  cursorLineDown,
  cursorLineEnd,
  cursorLineStart,
  cursorLineUp,
  cursorPageDown,
  cursorPageUp,
  deleteCharBackward,
  deleteCharForward,
  deleteGroupBackward,
  deleteGroupForward,
  insertNewline,
  insertTab,
  redo,
  selectAll,
  selectCharLeft,
  selectCharRight,
  selectGroupLeft,
  selectGroupRight,
  selectDocEnd,
  selectDocStart,
  selectLineDown,
  selectLineEnd,
  selectLineStart,
  selectLineUp,
  selectPageDown,
  selectPageUp,
  undo,
} from '@codemirror/commands'
import { shouldEnterSubmit, shouldEscapeSubmit } from './keymapArbitration'
import type { CaptureEditorResult, CaptureKeyPayload } from '../../types/capture'

function run(view: EditorView, command: Command): boolean {
  return command(view)
}

function replacementFor(
  doc: string,
  pos: number,
  replacements: Record<string, string>,
  usernames: Record<string, string>,
): { pattern: string; value: string } | null {
  const beforeCursor = doc.slice(0, pos)
  const replacementMatch = beforeCursor.match(/\\([^\s]+)$/)
  if (replacementMatch) {
    const value = replacements[replacementMatch[1]]
    if (value) return { pattern: `\\${replacementMatch[1]}`, value }
  }
  const usernameMatch = beforeCursor.match(/%([^\s]+)$/)
  if (usernameMatch) {
    const value = usernames[usernameMatch[1]]
    if (value) return { pattern: `%${usernameMatch[1]}`, value }
  }
  return null
}

/**
 * Insert captured text through CodeMirror transactions. Space-triggered
 * replacements and username shortcuts reuse the same rules as the normal
 * editor keymap. Returns false only when the text was empty.
 */
export function insertCapturedText(
  view: EditorView,
  text: string,
  replacements: Record<string, string>,
  usernames: Record<string, string>,
): boolean {
  if (!text) return false
  const range = view.state.selection.main
  if (text === ' ' && range.empty) {
    const replacement = replacementFor(
      view.state.doc.toString(),
      range.head,
      replacements,
      usernames,
    )
    if (replacement) {
      const from = range.head - replacement.pattern.length
      const insert = `${replacement.value} `
      view.dispatch({
        changes: { from, to: range.head, insert },
        selection: { anchor: from + insert.length },
        userEvent: 'input.type',
        scrollIntoView: true,
      })
      return true
    }
  }

  view.dispatch({
    changes: { from: range.from, to: range.to, insert: text },
    selection: { anchor: range.from + text.length },
    userEvent: 'input.type',
    scrollIntoView: true,
  })

  // input.type already activates CodeMirror's normal debounced completion.
  // Explicitly restarting it on every character duplicates transactions and
  // invalidates pending history/phrase queries during rapid captured input.
  return true
}

function moveCommand(command: string, shift: boolean): Command | null {
  switch (command) {
    case 'wordleft': return shift ? selectGroupLeft : cursorGroupLeft
    case 'wordright': return shift ? selectGroupRight : cursorGroupRight
    case 'left':
      return shift ? selectCharLeft : cursorCharLeft
    case 'right':
      return shift ? selectCharRight : cursorCharRight
    case 'up':
      return shift ? selectLineUp : cursorLineUp
    case 'down':
      return shift ? selectLineDown : cursorLineDown
    case 'home':
      return shift ? selectLineStart : cursorLineStart
    case 'end':
      return shift ? selectLineEnd : cursorLineEnd
    case 'docstart':
      return shift ? selectDocStart : cursorDocStart
    case 'docend':
      return shift ? selectDocEnd : cursorDocEnd
    case 'pageup':
      return shift ? selectPageUp : cursorPageUp
    case 'pagedown':
      return shift ? selectPageDown : cursorPageDown
    default:
      return null
  }
}

function handleCompletionArrow(view: EditorView, command: string): boolean {
  if (completionStatus(view.state) !== 'active') return false
  if (command === 'up') return moveCompletionSelection(false)(view)
  if (command === 'down') return moveCompletionSelection(true)(view)
  return false
}

/**
 * Apply a typed capture key to the editor without focusing it. The editor
 * keeps normal CodeMirror history, selection and completion state.
 */
export function applyCaptureKey(
  view: EditorView,
  payload: CaptureKeyPayload,
  replacements: Record<string, string>,
  usernames: Record<string, string>,
): CaptureEditorResult {
  if (payload.kind === 'text') {
    insertCapturedText(view, payload.text ?? '', replacements, usernames)
    return { action: 'none' }
  }
  if (payload.kind === 'layout') {
    return { action: 'none' }
  }

  const command = payload.command ?? ''
  if (command === 'cancel_capture') return { action: 'cancel' }
  const completion = completionStatus(view.state)
  const selected = selectedCompletionIndex(view.state)

  if (command === 'enter' || command === 'submit_continue') {
    if (payload.repeat) return { action: 'none' }
    if (shouldEnterSubmit(completion, selected)) {
      return { action: command === 'enter' ? 'submit' : 'submit_continue' }
    }
    acceptCompletion(view)
    return { action: 'none' }
  }

  if (command === 'escape') {
    if (payload.repeat) return { action: 'none' }
    if (completion !== null) {
      closeCompletion(view)
      return { action: 'none' }
    }
    if (shouldEscapeSubmit(completion, selected)) {
      return { action: 'cancel' }
    }
    return { action: 'none' }
  }

  if (handleCompletionArrow(view, command)) {
    return { action: 'none' }
  }

  const move = moveCommand(command, payload.shift)
  if (move) {
    run(view, move)
    closeCompletion(view)
    return { action: 'none' }
  }

  switch (command) {
    case 'backspace':
      run(view, deleteCharBackward)
      closeCompletion(view)
      break
    case 'delete':
      run(view, deleteCharForward)
      closeCompletion(view)
      break
    case 'tab':
      if (completion === 'active') {
        if (selected === null) view.dispatch({ effects: setSelectedCompletion(0) })
        acceptCompletion(view)
      } else { run(view, insertTab) }
      break
    case 'newline':
      run(view, insertNewline)
      break
    case 'delete_word_back':
      run(view, deleteGroupBackward)
      break
    case 'delete_word_forward':
      run(view, deleteGroupForward)
      break
    case 'select_all':
      run(view, selectAll)
      break
    case 'undo':
      run(view, undo)
      break
    case 'redo':
      run(view, redo)
      break
    default:
      break
  }
  return { action: 'none' }
}

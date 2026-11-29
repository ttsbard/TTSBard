// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { createApp, defineComponent, h, nextTick, ref } from 'vue'
import { EditorView } from '@codemirror/view'
import TtsEditor from './TtsEditor.vue'
import type { EditorStateCache } from './tabEditorSync'

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async () => undefined),
}))

vi.mock('../../composables/useAppSettings', () => ({
  useEditorSettings: () => ref({}),
  useHotkeysSettings: () => ref(undefined),
}))

vi.mock('../../composables/useSpellcheck', () => ({
  useSpellcheck: () => ({
    checkWords: async () => [],
    enabled: ref(false),
    available: ref(true),
  }),
}))

const apps: ReturnType<typeof createApp>[] = []

interface Harness {
  host: HTMLElement
  model: ReturnType<typeof ref<string>>
  key: ReturnType<typeof ref<string>>
  locked: ReturnType<typeof ref<boolean>>
  emitted: string[]
  view: () => EditorView
  app: ReturnType<typeof createApp>
}

function mountEditor(
  initialDoc: string,
  replacements: Record<string, string> = {},
  usernames: Record<string, string> = {},
): Harness {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const model = ref(initialDoc)
  const key = ref('tab-a')
  const locked = ref(false)
  const emitted: string[] = []
  const cache: EditorStateCache = new Map()

  const Harness = defineComponent({
    setup() {
      return () =>
        h(TtsEditor, {
          modelValue: model.value,
          'onUpdate:modelValue': (value: string) => {
            emitted.push(value)
            model.value = value
          },
          editorKey: key.value,
          stateCache: cache,
          replacements,
          usernames,
          locked: locked.value,
        })
    },
  })

  const app = createApp(Harness)
  app.config.warnHandler = () => {}
  app.mount(host)
  apps.push(app)

  const view = () => {
    const content = host.querySelector('.cm-content')
    if (!(content instanceof HTMLElement)) throw new Error('CodeMirror content DOM not mounted')
    const found = EditorView.findFromDOM(content)
    if (!found) throw new Error('EditorView not found from its content DOM')
    return found
  }

  return { host, model, key, locked, emitted, view, app }
}

afterEach(() => {
  for (const app of apps.splice(0)) app.unmount()
  document.body.innerHTML = ''
  vi.clearAllMocks()
})

function contentEditableOf(host: HTMLElement): string | null {
  return host.querySelector('.cm-content')?.getAttribute('contenteditable') ?? null
}

function isEditable(view: EditorView): boolean {
  return view.state.facet(EditorView.editable)
}

function dispatchSpaceKeydown(view: EditorView): void {
  view.contentDOM.dispatchEvent(
    new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true })
  )
}

function placeCursorAtEnd(view: EditorView): void {
  view.dispatch({ selection: { anchor: view.state.doc.length } })
}

describe('TtsEditor input lock (ROADMAP-145)', () => {
  it('is editable by default', () => {
    const harness = mountEditor('привет')
    expect(harness.view().state.readOnly).toBe(false)
    expect(isEditable(harness.view())).toBe(true)
    expect(contentEditableOf(harness.host)).not.toBe('false')
  })

  it('locks typing on `locked` without touching the document or selection', async () => {
    const harness = mountEditor('привет')
    harness.view().dispatch({ selection: { anchor: 3 } })

    harness.locked.value = true
    await nextTick()

    const view = harness.view()
    expect(view.state.readOnly).toBe(true)
    expect(isEditable(view)).toBe(false)
    expect(contentEditableOf(harness.host)).toBe('false')
    expect(view.state.doc.toString()).toBe('привет')
    expect(view.state.selection.main.anchor).toBe(3)
    // A reconfigure is not a document change.
    expect(harness.emitted).toEqual([])
  })

  it('unlocks back to an editable session with the same document', async () => {
    const harness = mountEditor('привет')
    harness.locked.value = true
    await nextTick()
    harness.locked.value = false
    await nextTick()

    expect(harness.view().state.readOnly).toBe(false)
    expect(isEditable(harness.view())).toBe(true)
    expect(harness.view().state.doc.toString()).toBe('привет')
  })

  it('accepts DOM focus again after the lock is released', async () => {
    const harness = mountEditor('привет')
    const view = harness.view()
    // The mounted editor takes focus; the parent's unlock restore relies on it.
    expect(document.activeElement).toBe(view.contentDOM)

    harness.locked.value = true
    await nextTick()
    // A real browser drops focus when contenteditable turns false; jsdom keeps
    // it, so model the drop and verify the unlocked content DOM takes focus.
    view.contentDOM.blur()
    expect(document.activeElement).not.toBe(view.contentDOM)

    harness.locked.value = false
    await nextTick()
    expect(isEditable(view)).toBe(true)
    view.focus()
    expect(document.activeElement).toBe(view.contentDOM)
  })

  it('still applies an external replacement while locked (the submit clear)', async () => {
    const harness = mountEditor('привет')
    harness.locked.value = true
    await nextTick()

    harness.model.value = ''
    await nextTick()

    const view = harness.view()
    expect(view.state.doc.toString()).toBe('')
    expect(view.state.readOnly).toBe(true)
    // The external clear must not echo back as a user edit.
    expect(harness.emitted).toEqual([])
  })

  it('keeps the lock across a tab switch and a restore from the session cache', async () => {
    const harness = mountEditor('привет')
    harness.locked.value = true
    await nextTick()

    // Switch to a tab with no cached session: the fresh state must be locked.
    harness.key.value = 'tab-b'
    harness.model.value = 'вторая'
    await nextTick()
    expect(harness.view().state.doc.toString()).toBe('вторая')
    expect(harness.view().state.readOnly).toBe(true)
    expect(contentEditableOf(harness.host)).toBe('false')

    // Switch back: the cached session is restored and then brought up to date
    // by an external replacement — still locked, because the prop did not
    // change and the watcher alone would not have re-applied it.
    harness.key.value = 'tab-a'
    harness.model.value = ''
    await nextTick()
    expect(harness.view().state.doc.toString()).toBe('')
    expect(harness.view().state.readOnly).toBe(true)
    expect(contentEditableOf(harness.host)).toBe('false')

    harness.locked.value = false
    await nextTick()
    expect(harness.view().state.readOnly).toBe(false)
    expect(contentEditableOf(harness.host)).not.toBe('false')
  })
})

// ROADMAP-145: the space bindings replace text through a direct dispatch,
// which the input lock does not stop — they must check the lock themselves.
describe('TtsEditor locked space replacements (ROADMAP-145)', () => {
  it('expands a replacement on space while unlocked', () => {
    const harness = mountEditor('\\имя', { 'имя': 'Вася' })
    const view = harness.view()
    placeCursorAtEnd(view)

    dispatchSpaceKeydown(view)

    expect(view.state.doc.toString()).toBe('Вася ')
    expect(harness.emitted).toEqual(['Вася '])
  })

  it('refuses a replacement on space while locked and emits nothing', async () => {
    const harness = mountEditor('\\имя', { 'имя': 'Вася' })
    harness.locked.value = true
    await nextTick()
    const view = harness.view()
    placeCursorAtEnd(view)
    harness.emitted.length = 0

    dispatchSpaceKeydown(view)

    expect(view.state.doc.toString()).toBe('\\имя')
    expect(harness.emitted).toEqual([])
  })

  it('expands a username on space while unlocked and refuses while locked', async () => {
    const harness = mountEditor('%ник', {}, { 'ник': 'username' })
    const view = harness.view()
    placeCursorAtEnd(view)

    dispatchSpaceKeydown(view)
    expect(view.state.doc.toString()).toBe('username ')

    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: '%ник' } })
    view.dispatch({ selection: { anchor: view.state.doc.length } })
    harness.locked.value = true
    await nextTick()
    harness.emitted.length = 0

    dispatchSpaceKeydown(view)
    expect(view.state.doc.toString()).toBe('%ник')
    expect(harness.emitted).toEqual([])
  })
})

// ROADMAP-145 004b: the parent compares the live editor against the expected
// sender model after the Vue flush. The exposed summary must stay narrow —
// booleans only, never the document text.
describe('TtsEditor diagnostic summary (ROADMAP-145)', () => {
  type Summary = { editor_is_sender: boolean; editor_matches: boolean } | null
  function summaryFnOf(harness: Harness) {
    // The parent reaches the function through the component's exposed bindings.
    // The app root is the harness wrapper; walk down to the TtsEditor vnode.
    const root = harness.app._instance
    const vnode = root?.subTree
    const child = vnode && 'component' in vnode ? vnode.component : null
    if (!child || !child.exposed) throw new Error('TtsEditor instance without exposed bindings')
    const fn = (child.exposed as Record<string, unknown>).diagnosticSummary
    if (typeof fn !== 'function') throw new Error('diagnosticSummary not exposed')
    return (senderKey: string, expectedText: string): Summary =>
      (fn as (a: string, b: string) => Summary)(senderKey, expectedText)
  }

  it('reports sender + match when the live document equals the expected text', () => {
    const harness = mountEditor('ожидаемый текст')
    const fn = summaryFnOf(harness)
    expect(fn('tab-a', 'ожидаемый текст')).toEqual({ editor_is_sender: true, editor_matches: true })
  })

  it('reports a mismatch when the live document differs', () => {
    const harness = mountEditor('ожидаемый текст')
    const fn = summaryFnOf(harness)
    expect(fn('tab-a', 'другой текст')).toEqual({ editor_is_sender: true, editor_matches: false })
  })

  it('does not report a sender mismatch for a different tab key', () => {
    const harness = mountEditor('ожидаемый текст')
    const fn = summaryFnOf(harness)
    // A different tab key means this editor is not the sender at all — the
    // document comparison must not surface as a sender mismatch.
    expect(fn('tab-b', 'ожидаемый текст')).toEqual({ editor_is_sender: false, editor_matches: true })
    expect(fn('tab-b', 'другой текст')).toEqual({ editor_is_sender: false, editor_matches: false })
  })

  it('returns null when there is no live view', () => {
    const harness = mountEditor('текст')
    const fn = summaryFnOf(harness)
    // After unmount the live view is dropped; the summary must not crash.
    harness.app.unmount()
    expect(fn('tab-a', 'текст')).toBeNull()
  })
})

// Release review follow-up: the parent's post-unlock restore asks whether the
// editor's text surface owns DOM focus. Embedded controls CodeMirror renders
// inside the editor element (search panel input/buttons) must not be treated as
// the text surface, or the restore would steal their focus.
describe('TtsEditor DOM focus ownership (release review follow-up)', () => {
  function ownsDomFocusOf(harness: Harness): () => boolean {
    const root = harness.app._instance
    const vnode = root?.subTree
    const child = vnode && 'component' in vnode ? vnode.component : null
    if (!child || !child.exposed) throw new Error('TtsEditor instance without exposed bindings')
    const fn = (child.exposed as Record<string, unknown>).ownsDomFocus
    if (typeof fn !== 'function') throw new Error('ownsDomFocus not exposed')
    return () => (fn as () => boolean)()
  }

  /** Mirrors CodeMirror's search panel placement: .cm-panels is a sibling of
   * the scroller inside .cm-editor, not inside the text surface. */
  function appendSearchPanel(view: EditorView, control: 'input' | 'button'): HTMLElement {
    const panels = document.createElement('div')
    panels.className = 'cm-panels cm-panels-top'
    const search = document.createElement('div')
    search.className = 'cm-search'
    const element = document.createElement(control)
    search.appendChild(element)
    panels.appendChild(search)
    view.dom.prepend(panels)
    element.focus()
    return element
  }

  it('recognizes the content DOM and the scroller as the text surface', () => {
    const harness = mountEditor('привет')
    const view = harness.view()
    const owns = ownsDomFocusOf(harness)
    expect(owns()).toBe(true)
    view.scrollDOM.focus()
    expect(document.activeElement).toBe(view.scrollDOM)
    expect(owns()).toBe(true)
  })

  it.each(['input', 'button'] as const)(
    'does not claim a focused search-panel %s',
    (control) => {
      const harness = mountEditor('привет')
      const view = harness.view()
      const owns = ownsDomFocusOf(harness)
      const element = appendSearchPanel(view, control)
      expect(document.activeElement).toBe(element)
      expect(owns()).toBe(false)
    },
  )
})

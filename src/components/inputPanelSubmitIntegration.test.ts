// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, computed, h, nextTick, ref, type Ref } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { EditorView } from '@codemirror/view'
import InputPanel from './InputPanel.vue'
import { disposeMainWindowOutputControls, resetOutputControlsPlacement } from '../composables/useMainWindowOutputControls'
import { MAIN_WINDOW_MODE_KEY, type MainWindowModeController } from '../composables/mainWindowMode'
import { APP_SETTINGS_KEY, type AppSettingsContext, type AppSettingsDto } from '../types/settings'
import type { QuickEditorMode } from '../types/settings'
import type { EditorSubmitDiagnostic } from '../ipc/editorSubmitDiagnostics'

// ROADMAP-145 task 005: the real InputPanel with the real TtsEditor (real
// CodeMirror keymap, lock compartment, external-replacement clear) must
// confirm the submit → clear → handoff → history outcomes. Only leaf chrome
// (tab strip, menus, history list) is stubbed; the editor is not mocked.
//
// jsdom has no real window focus, so EditorView.prototype.hasFocus is pinned
// to `true` for the editor hotkey path (Ctrl+Enter); nothing here asserts
// real Windows focus behavior. The release-review D1 tests below stub
// `document.hasFocus` and force the body as `activeElement` to model the
// browser's focus drop; they assert the component's policy and the real
// CodeMirror focus call, not WebView2 behavior.

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async () => () => {}),
}))

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: vi.fn(),
}))

vi.mock('@tauri-apps/plugin-dialog', () => ({
  save: vi.fn(async () => null),
}))

vi.mock('../composables/useSpellcheck', () => ({
  useSpellcheck: () => ({
    checkWords: async () => [],
    enabled: ref(false),
    available: ref(true),
  }),
}))

vi.mock('./editor/EditorTabs.vue', async () => {
  const { defineComponent, h } = await import('vue')
  return { default: defineComponent({ name: 'StubEditorTabs', render: () => h('div') }) }
})

vi.mock('./editor/IncomingTextsTab.vue', async () => {
  const { defineComponent } = await import('vue')
  return { default: defineComponent({ name: 'StubIncomingTextsTab', render: () => null }) }
})

vi.mock('./editor/EditorMenu.vue', async () => {
  const { defineComponent, h } = await import('vue')
  return { default: defineComponent({ name: 'StubEditorMenu', render: () => h('div') }) }
})

vi.mock('./editor/RouteSelector.vue', async () => {
  const { defineComponent, h } = await import('vue')
  return { default: defineComponent({ name: 'StubRouteSelector', render: () => h('div') }) }
})

vi.mock('./PhraseHistoryList.vue', async () => {
  const { defineComponent, h } = await import('vue')
  return { default: defineComponent({ name: 'StubPhraseHistoryList', render: () => h('div') }) }
})

const empty = { modifiers: [], key: '' } as never

function makeSettingsDto(quick: QuickEditorMode, keepTextAfterSend = false): AppSettingsDto {
  return {
    tts: {},
    ai: {},
    editor: {
      quick,
      default_route: 'everywhere',
      keep_text_after_send: keepTextAfterSend,
      ai: false,
      ai_completion: false,
      autocomplete_enabled: false,
      number_conversion_enabled: false,
      spellcheck_enabled: false,
      spellcheck_source: 'offline',
      editor_height: 340,
      typing_idle_timeout_ms: 800,
      typing_enabled: false,
      font_family: 'jetbrains_mono',
      font_size_px: 14,
      homograph_accentor: { enabled: false, accentor_pack_id: null, runtime_status: 'not_installed' },
    },
    ocr: { enabled: false },
    vrchat: { enabled: false },
    preprocessor: {},
    hotkeys: {
      editor: {
        submit_keep_focus: { modifiers: ['ctrl', 'alt'], key: 'Enter' } as never,
        submit_keep_text: { modifiers: ['alt'], key: 'Enter' } as never,
        submit_continue: { modifiers: ['ctrl'], key: 'Enter' } as never,
        edit_word: empty,
        next_spelling_error: empty,
        previous_spelling_error: empty,
        next_tab: empty,
        previous_tab: empty,
        approve_next_incoming: empty,
        edit_next_incoming: empty,
        accent_homographs: empty,
        cycle_route: empty,
        toggle_typing: empty,
        cycle_quick_mode: empty,
        toggle_history: empty,
        toggle_virtual_mic: empty,
        toggle_vban: empty,
      },
      return_previous_window: empty,
      toggle_minimal_mode: empty,
    },
  } as unknown as AppSettingsDto
}

interface ModeRefs {
  isMinimalMode: Ref<boolean>
  isMono: Ref<boolean>
}

function makeModeController(refs: ModeRefs): MainWindowModeController {
  const { isMinimalMode, isMono } = refs
  return {
    mode: computed(() => (isMono.value ? 'mono' : isMinimalMode.value ? 'compact' : 'ordinary')),
    rememberedView: computed(() => 'compact'),
    isMinimalMode: computed(() => isMinimalMode.value),
    isMono: computed(() => isMono.value),
    isCompact: computed(() => isMinimalMode.value && !isMono.value),
    busy: computed(() => false),
    suppressed: computed(() => false),
    confirmedCompactDimensions: computed(() => ({ width: 450, height: 400 })),
    toggleMinimalMode: async () => true,
    setCompactView: async () => true,
    setResizeFlush: () => () => {},
    acquireSuppressionLease: () => () => {},
    captureSnapshotRevision: () => 0,
    applySettingsSnapshot: () => false,
    invalidateCompactDimensions: () => {},
    confirmCompactDimensions: () => {},
    dispose: () => {},
  }
}

function defaultInvoke(cmd: string): Promise<unknown> {
  switch (cmd) {
    case 'get_tabs':
      return Promise.resolve({ active_id: 't1', tabs: [{ id: 't1', title: 'Tab 1', text: 'привет' }] })
    case 'list_incoming_texts':
      return Promise.resolve([])
    case 'get_speech_queue_state':
      return Promise.resolve({})
    case 'get_incoming_settings':
      return Promise.resolve({})
    case 'load_preprocessor_data':
      return Promise.resolve({ replacements: {}, usernames: {} })
    default:
      return Promise.resolve(undefined)
  }
}

const apps: ReturnType<typeof createApp>[] = []

function mountInputPanel(quick: QuickEditorMode, keepTextAfterSend = false): HTMLElement {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const app = createApp({ render: () => h(InputPanel) })
  app.config.warnHandler = () => {}
  app.provide(
    MAIN_WINDOW_MODE_KEY,
    makeModeController({ isMinimalMode: ref(false), isMono: ref(false) }),
  )
  app.provide(APP_SETTINGS_KEY, {
    settings: ref(makeSettingsDto(quick, keepTextAfterSend)),
    isLoading: ref(false),
    error: ref(null),
    reload: vi.fn(async () => {}),
  } satisfies AppSettingsContext)
  apps.push(app)
  app.mount(host)
  return host
}

async function flushAsync(): Promise<void> {
  for (let i = 0; i < 8; i += 1) {
    await Promise.resolve()
    await nextTick()
  }
}

/** IPC order with a marker of whether the editor was locked at that moment. */
const order: string[] = []
let settleSubmit: (() => void) | null = null
let failSubmit: ((reason: unknown) => void) | null = null
let settleHistory: (() => void) | null = null
let settleHandoff: (() => void) | null = null
let deferHandoff = false

/** Diagnostics gate + captured diagnostic events (005-final). */
let diagGate = false
const diagEvents: EditorSubmitDiagnostic[] = []

function editorLockedNow(): boolean {
  const content = document.querySelector('.cm-content')
  return content?.getAttribute('contenteditable') === 'false'
}

function installSubmitInvoke(opts: { diagnostics?: boolean } = {}): void {
  order.length = 0
  settleSubmit = null
  failSubmit = null
  settleHistory = null
  settleHandoff = null
  deferHandoff = false
  diagGate = opts.diagnostics === true
  diagEvents.length = 0
  vi.mocked(invoke).mockImplementation((cmd: string, ...rest: unknown[]) => {
    switch (cmd) {
      case 'submit_speech':
        order.push(`submit_speech locked=${editorLockedNow()}`)
        return new Promise((resolve, reject) => {
          settleSubmit = () => resolve({ job_id: 'job-1' })
          failSubmit = reject
        })
      case 'record_history':
        order.push(`record_history locked=${editorLockedNow()}`)
        return new Promise((resolve) => { settleHistory = () => resolve(undefined) })
      case 'return_to_previous_window':
        order.push(`return_to_previous_window locked=${editorLockedNow()}`)
        if (!deferHandoff) return Promise.resolve(undefined)
        return new Promise<undefined>((resolve) => {
          settleHandoff = () => resolve(undefined)
        })
      case 'hide_main_window':
        order.push(`hide_main_window locked=${editorLockedNow()}`)
        if (!deferHandoff) return Promise.resolve(undefined)
        return new Promise<undefined>((resolve) => {
          settleHandoff = () => resolve(undefined)
        })
      case 'get_editor_submit_diagnostics_enabled':
        return Promise.resolve(diagGate)
      case 'record_editor_submit_diagnostic': {
        // Narrow only here: the record command carries `{ event }`.
        const args = rest[0] as { event?: EditorSubmitDiagnostic } | undefined
        if (args?.event) diagEvents.push(args.event)
        return Promise.resolve(undefined)
      }
      default:
        return defaultInvoke(cmd)
    }
  })
}

function cmView(): EditorView {
  const content = document.querySelector('.cm-content')
  if (!(content instanceof HTMLElement)) throw new Error('CodeMirror content not mounted')
  const found = EditorView.findFromDOM(content)
  if (!found) throw new Error('EditorView not found')
  return found
}

function docText(): string {
  return cmView().state.doc.toString()
}

function submitting(): boolean {
  return document.querySelector('.speak-btn')?.getAttribute('aria-busy') === 'true'
}

function dispatchKey(init: KeyboardEventInit): void {
  cmView().contentDOM.dispatchEvent(
    new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }),
  )
}

async function pressEnter(): Promise<void> {
  dispatchKey({ key: 'Enter', code: 'Enter' })
  await flushAsync()
}

/**
 * jsdom models a focused document only while an element is active and returns
 * `false` from `hasFocus()` as soon as focus falls to the body, so the D1
 * policy is driven by an explicit `document.hasFocus` answer. This does not
 * reproduce WebView2 activation semantics.
 */
function stubDocumentFocus(focused: boolean): void {
  vi.spyOn(document, 'hasFocus').mockReturnValue(focused)
}

const originalHasFocus =
  Object.getOwnPropertyDescriptor(EditorView.prototype, 'hasFocus') ?? null

beforeEach(() => {
  installSubmitInvoke()
  vi.mocked(getCurrentWindow).mockReturnValue({
    innerSize: async () => ({ width: 800, height: 630 }),
    scaleFactor: async () => 1,
    onResized: async () => () => {},
    onCloseRequested: async () => () => {},
    minimize: async () => {},
    onFocusChanged: async () => () => {},
  } as never)
  // jsdom never really focuses the contenteditable, so the editor-scope
  // hotkey guard (`view.hasFocus`) would silently drop Ctrl+Enter. Pin it
  // for the duration of each test; no test asserts real focus behavior.
  Object.defineProperty(EditorView.prototype, 'hasFocus', {
    get() { return true },
    configurable: true,
  })
})

afterEach(async () => {
  for (const app of apps.splice(0)) app.unmount()
  disposeMainWindowOutputControls()
  document.body.innerHTML = ''
  resetOutputControlsPlacement()
  // Restore the original getter rather than deleting the property: the
  // descriptor belongs to the CodeMirror build under test.
  if (originalHasFocus) {
    Object.defineProperty(EditorView.prototype, 'hasFocus', originalHasFocus)
  }
  vi.restoreAllMocks()
  vi.clearAllMocks()
})

describe('InputPanel + TtsEditor submit/clear integration (ROADMAP-145)', () => {
  it('return_focus: text preserved while in flight, cm doc cleared on accept, history last', async () => {
    mountInputPanel('return_focus')
    await flushAsync()
    expect(docText()).toBe('привет')

    await pressEnter()
    // In flight: the real editor is locked and nothing has moved yet.
    expect(order).toEqual(['submit_speech locked=true'])
    expect(docText()).toBe('привет')
    expect(editorLockedNow()).toBe(true)
    expect(submitting()).toBe(true)

    settleSubmit!()
    await flushAsync()

    expect(order).toEqual([
      'submit_speech locked=true',
      'return_to_previous_window locked=true',
      'record_history locked=false',
    ])
    // The real CodeMirror document is empty — both in the EditorState and in
    // what is actually rendered — and the editor is unlocked again.
    expect(docText()).toBe('')
    expect(document.querySelector('.cm-content')?.textContent).toBe('')
    expect(editorLockedNow()).toBe(false)
    expect(submitting()).toBe(true)
    settleHistory!()
    await flushAsync()
    expect(submitting()).toBe(false)
  })

  it('collapse: handoff is hide_main_window, clear still lands in the cm doc', async () => {
    mountInputPanel('collapse')
    await flushAsync()

    await pressEnter()
    expect(order).toEqual(['submit_speech locked=true'])

    settleSubmit!()
    await flushAsync()

    expect(order).toEqual([
      'submit_speech locked=true',
      'hide_main_window locked=true',
      'record_history locked=false',
    ])
    expect(docText()).toBe('')
    expect(editorLockedNow()).toBe(false)
  })

  it('disabled mode: no lock, plain clear, handoff skipped', async () => {
    mountInputPanel('disabled')
    await flushAsync()

    await pressEnter()
    expect(order).toEqual(['submit_speech locked=false'])

    settleSubmit!()
    await flushAsync()

    expect(order).toEqual(['submit_speech locked=false', 'record_history locked=false'])
    expect(docText()).toBe('')
    expect(editorLockedNow()).toBe(false)
  })

  it('keep_text_after_send=false + Alt+Enter: quick policy applied but the text stays', async () => {
    mountInputPanel('return_focus')
    await flushAsync()

    dispatchKey({ key: 'Enter', code: 'Enter', altKey: true })
    await flushAsync()
    expect(order).toEqual(['submit_speech locked=true'])

    settleSubmit!()
    await flushAsync()

    expect(order).toEqual([
      'submit_speech locked=true',
      'return_to_previous_window locked=true',
      'record_history locked=false',
    ])
    expect(docText()).toBe('привет')
    expect(editorLockedNow()).toBe(false)
  })

  it('keep_text_after_send=true: plain Enter keeps the text', async () => {
    mountInputPanel('return_focus', true)
    await flushAsync()

    await pressEnter()
    settleSubmit!()
    await flushAsync()

    expect(order).toEqual([
      'submit_speech locked=true',
      'return_to_previous_window locked=true',
      'record_history locked=false',
    ])
    expect(docText()).toBe('привет')
    expect(editorLockedNow()).toBe(false)
  })

  it('a delayed history write does not hold the old phrase or the lock', async () => {
    mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter()
    settleSubmit!()
    // Advance just past the clear + handoff; record_history is pending.
    await flushAsync()
    expect(order).toEqual([
      'submit_speech locked=true',
      'return_to_previous_window locked=true',
      'record_history locked=false',
    ])
    expect(docText()).toBe('')
    expect(editorLockedNow()).toBe(false)
    // The submit is still counted in flight until history settles.
    expect(submitting()).toBe(true)

    settleHistory!()
    await flushAsync()
    expect(submitting()).toBe(false)
    expect(docText()).toBe('')
  })

  it.each([
    ['return_focus', 'return_to_previous_window'],
    ['collapse', 'hide_main_window'],
  ] as const)(
    '%s: the editor stays locked for the whole pending handoff and unlocks before history',
    async (mode, command) => {
      mountInputPanel(mode)
      await flushAsync()

      await pressEnter()
      // Hold the window command open after the submit resolves: the clear has
      // already landed, but the handoff has not settled.
      deferHandoff = true
      settleSubmit!()
      await flushAsync()

      expect(order).toEqual([
        'submit_speech locked=true',
        `${command} locked=true`,
      ])
      expect(docText()).toBe('')
      expect(editorLockedNow()).toBe(true)
      expect(submitting()).toBe(true)

      settleHandoff!()
      await flushAsync()

      expect(order).toEqual([
        'submit_speech locked=true',
        `${command} locked=true`,
        'record_history locked=false',
      ])
      expect(editorLockedNow()).toBe(false)
      // The submit still counts as in flight while history is written, but the
      // lock is already released.
      expect(submitting()).toBe(true)

      settleHistory!()
      await flushAsync()
      expect(submitting()).toBe(false)
    },
  )

  it('return_to_previous_window failing must not block the clear', async () => {
    mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter()
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === 'return_to_previous_window') return Promise.reject(new Error('no previous hwnd'))
      if (cmd === 'record_history') {
        order.push(`record_history locked=${editorLockedNow()}`)
        return Promise.resolve(undefined)
      }
      return Promise.resolve(undefined)
    })
    settleSubmit!()
    await flushAsync()

    expect(order).toEqual(['submit_speech locked=true', 'record_history locked=false'])
    expect(docText()).toBe('')
    expect(editorLockedNow()).toBe(false)
    expect(submitting()).toBe(false)
  })

  it('a rejected submit keeps the text in the cm doc and unlocks', async () => {
    mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter()
    expect(order).toEqual(['submit_speech locked=true'])

    failSubmit!(new Error('queue rejected'))
    await flushAsync()

    expect(order).toEqual(['submit_speech locked=true'])
    expect(docText()).toBe('привет')
    expect(editorLockedNow()).toBe(false)
    expect(submitting()).toBe(false)
    // Nothing was recorded and no handoff happened.
    expect(order.join(',')).not.toContain('record_history')
  })

  it('a second Enter while in flight does not start a second submit', async () => {
    mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter()
    await pressEnter()
    expect(order).toEqual(['submit_speech locked=true'])

    settleSubmit!()
    await flushAsync()
    expect(order.filter((entry) => entry.startsWith('submit_speech'))).toHaveLength(1)
    expect(docText()).toBe('')
    expect(editorLockedNow()).toBe(false)
  })

  it('while locked, editor keymap actions (Enter/space) neither change the document nor re-submit', async () => {
    // Note: a synthetic keydown does not synthesize browser text input in
    // jsdom, so this exercises keymap actions and re-submit suppression, not
    // ordinary character insertion (that is covered by the readOnly/editable
    // facets in the TtsEditor unit tests).
    mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter()
    expect(editorLockedNow()).toBe(true)

    dispatchKey({ key: 'x', code: 'KeyX' })
    dispatchKey({ key: 'Enter', code: 'Enter' })
    dispatchKey({ key: ' ', code: 'Space' })
    await flushAsync()

    expect(docText()).toBe('привет')
    expect(order.filter((entry) => entry.startsWith('submit_speech'))).toHaveLength(1)

    settleSubmit!()
    await flushAsync()
    expect(docText()).toBe('')
  })

  it('stale-guard: text edited in the real cm view during the flight survives the accept', async () => {
    // disabled mode: no lock, so the user can legitimately keep typing while
    // the submit is in flight — the acceptClear stale-guard must refuse to
    // clear the changed document and record nothing of the old phrase.
    mountInputPanel('disabled')
    await flushAsync()

    await pressEnter()
    expect(order).toEqual(['submit_speech locked=false'])

    // The user edits the real CodeMirror document; the update listener must
    // carry the change into the Vue tab model before the submit resolves.
    const view = cmView()
    view.dispatch({
      changes: { from: view.state.doc.length, to: view.state.doc.length, insert: ' и добавка' },
      selection: { anchor: view.state.doc.length },
    })
    await flushAsync()
    expect(docText()).toBe('привет и добавка')

    settleSubmit!()
    await flushAsync()

    // The submitted text no longer matches the tab: no clear, and the edit
    // survives in both the EditorState and the rendered content.
    expect(docText()).toBe('привет и добавка')
    expect(document.querySelector('.cm-content')?.textContent).toContain('добавка')
    expect(editorLockedNow()).toBe(false)
    expect(order).toEqual(['submit_speech locked=false', 'record_history locked=false'])
  })

  it('Ctrl+Enter (continue) never locks, no handoff, doc cleared', async () => {
    mountInputPanel('return_focus')
    await flushAsync()

    dispatchKey({ key: 'Enter', code: 'Enter', ctrlKey: true })
    await flushAsync()
    expect(order).toEqual(['submit_speech locked=false'])

    settleSubmit!()
    await flushAsync()

    expect(order).toEqual(['submit_speech locked=false', 'record_history locked=false'])
    expect(docText()).toBe('')
    expect(editorLockedNow()).toBe(false)
  })

  it('Ctrl+Alt+Enter (keep_focus) keeps the text without lock or handoff', async () => {
    mountInputPanel('return_focus')
    await flushAsync()

    dispatchKey({ key: 'Enter', code: 'Enter', ctrlKey: true, altKey: true })
    await flushAsync()
    expect(order).toEqual(['submit_speech locked=false'])

    settleSubmit!()
    await flushAsync()

    expect(order).toEqual(['submit_speech locked=false', 'record_history locked=false'])
    expect(docText()).toBe('привет')
    expect(editorLockedNow()).toBe(false)
  })

  it('enabled diagnostics: an accepted Enter on the real editor reports a clean sync', async () => {
    // The gate is answered enabled BEFORE mount, so the panel's one-shot gate
    // query resolves true and the run emits real event IPC. All other tests
    // keep the gate disabled (default invoke fallback → no events).
    installSubmitInvoke({ diagnostics: true })
    mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter()
    settleSubmit!()
    await flushAsync()
    settleHistory!()
    await flushAsync()

    // The real outcome the diagnostics must reflect: the actual CodeMirror
    // document and rendered content are empty.
    expect(docText()).toBe('')
    expect(document.querySelector('.cm-content')?.textContent).toBe('')

    expect(diagEvents.map((e) => e.phase)).toEqual([
      'start',
      'submit_result',
      'clear_result',
      'handoff_result',
      'sync_result',
      'history_result',
      'finish',
    ])

    const start = diagEvents[0]
    expect(start).toMatchObject({
      intent: 'quick',
      input_source: 'enter',
      quick_mode: 'return_focus',
      keep_text: false,
    })
    expect(diagEvents.find((e) => e.phase === 'submit_result')).toMatchObject({ outcome: 'ok' })
    expect(diagEvents.find((e) => e.phase === 'clear_result')).toMatchObject({
      outcome: 'cleared',
      sender_exists: true,
      text_unchanged: true,
    })
    expect(diagEvents.find((e) => e.phase === 'handoff_result')).toMatchObject({ outcome: 'ok' })
    expect(diagEvents.find((e) => e.phase === 'history_result')).toMatchObject({ outcome: 'ok' })
    expect(diagEvents.find((e) => e.phase === 'finish')).toMatchObject({
      outcome: 'ok',
      editor_locked: false,
    })

    // The sync snapshot confirms the composed end-to-end result against the
    // real editor: the sender model is empty, the live editor is the sender
    // and matches it — this is the check that would catch a false old-text
    // comparison (editor_matches would be false against the stale phrase).
    const sync = diagEvents.find((e) => e.phase === 'sync_result')
    expect(sync).toMatchObject({
      model_empty: true,
      editor_is_sender: true,
      editor_matches: true,
    })

    // Metadata only: no user text anywhere in the emitted events.
    expect(JSON.stringify(diagEvents)).not.toContain('привет')
  })
})

// Release review 2026-11-29 D1: the temporary `contenteditable=false` submit
// lock drops DOM focus to the body, and the unlock has to restore it only when
// the window still owns input and no other control deliberately holds focus.
// These tests assert the component policy plus the real CodeMirror `focus()`
// call. jsdom cannot prove native window activation, so this is not WebView2
// evidence.
describe('InputPanel submit focus restore after the temporary lock (release review D1)', () => {
  it('restores focus to the real editor when the lock dropped it and the window still owns input', async () => {
    mountInputPanel('return_focus')
    await flushAsync()
    const view = cmView()
    const focusSpy = vi.spyOn(view, 'focus')
    stubDocumentFocus(true)

    await pressEnter()
    // `contenteditable=false` drops DOM focus to the body in a real browser;
    // jsdom does not blur on its own, so apply the same end state explicitly.
    view.contentDOM.blur()
    expect(document.activeElement).toBe(document.body)
    expect(editorLockedNow()).toBe(true)

    settleSubmit!()
    await flushAsync()

    expect(focusSpy).toHaveBeenCalledTimes(1)
    expect(document.activeElement).toBe(view.contentDOM)
    expect(editorLockedNow()).toBe(false)
  })

  it('restores content focus when focus sits inside the locked editor area', async () => {
    mountInputPanel('return_focus')
    await flushAsync()
    const view = cmView()
    const focusSpy = vi.spyOn(view, 'focus')
    stubDocumentFocus(true)

    await pressEnter()
    // A click on the locked editor can focus its focusable scroller instead of
    // the body; that is still the editor's own surface, not another control.
    view.scrollDOM.focus()
    expect(document.activeElement).toBe(view.scrollDOM)
    expect(editorLockedNow()).toBe(true)

    settleSubmit!()
    await flushAsync()

    expect(focusSpy).toHaveBeenCalledTimes(1)
    expect(document.activeElement).toBe(view.contentDOM)
    expect(editorLockedNow()).toBe(false)
  })

  it.each(['input', 'button'] as const)(
    'does not steal focus from a focused search-panel %s inside the locked editor DOM',
    async (control) => {
      mountInputPanel('return_focus')
      await flushAsync()
      const view = cmView()
      const focusSpy = vi.spyOn(view, 'focus')
      stubDocumentFocus(true)

      await pressEnter()
      // Same DOM placement as CodeMirror's search panel: .cm-panels is a
      // sibling of the scroller inside .cm-editor, outside the text surface.
      const panels = document.createElement('div')
      panels.className = 'cm-panels cm-panels-top'
      const search = document.createElement('div')
      search.className = 'cm-search'
      const element = document.createElement(control)
      search.appendChild(element)
      panels.appendChild(search)
      view.dom.prepend(panels)
      element.focus()
      expect(document.activeElement).toBe(element)

      settleSubmit!()
      await flushAsync()

      expect(focusSpy).not.toHaveBeenCalled()
      expect(document.activeElement).toBe(element)
      expect(editorLockedNow()).toBe(false)
      panels.remove()
    },
  )

  it.each(['return_focus', 'collapse'] as const)(
    '%s: does not restore focus when the handoff took the document focus away',
    async (mode) => {
      mountInputPanel(mode)
      await flushAsync()
      const view = cmView()
      const focusSpy = vi.spyOn(view, 'focus')
      // A successful return_focus/hide makes document.hasFocus() false: the
      // editor must not be focused in a background/hidden window.
      stubDocumentFocus(false)

      await pressEnter()
      view.contentDOM.blur()
      settleSubmit!()
      await flushAsync()

      expect(focusSpy).not.toHaveBeenCalled()
      expect(editorLockedNow()).toBe(false)
    },
  )

  it('does not steal focus from a control the user focused during the pending submit', async () => {
    const host = mountInputPanel('return_focus')
    await flushAsync()
    const view = cmView()
    const focusSpy = vi.spyOn(view, 'focus')
    stubDocumentFocus(true)

    await pressEnter()
    const userControl = document.createElement('input')
    host.appendChild(userControl)
    userControl.focus()
    expect(document.activeElement).toBe(userControl)

    settleSubmit!()
    await flushAsync()

    expect(focusSpy).not.toHaveBeenCalled()
    expect(document.activeElement).toBe(userControl)
    expect(editorLockedNow()).toBe(false)
  })

  it('a rejected submit restores focus so the editor can be used for a retry', async () => {
    mountInputPanel('return_focus')
    await flushAsync()
    const view = cmView()
    const focusSpy = vi.spyOn(view, 'focus')
    stubDocumentFocus(true)

    await pressEnter()
    view.contentDOM.blur()
    failSubmit!(new Error('queue rejected'))
    await flushAsync()

    expect(focusSpy).toHaveBeenCalledTimes(1)
    expect(document.activeElement).toBe(view.contentDOM)
    expect(editorLockedNow()).toBe(false)
    expect(docText()).toBe('привет')

    // Retry from the now-usable editor reaches the IPC again.
    await pressEnter()
    expect(order.filter((entry) => entry.startsWith('submit_speech'))).toHaveLength(2)
    settleSubmit!()
    await flushAsync()
  })

  it('does not try to restore focus after the panel unmounted during the pending submit', async () => {
    mountInputPanel('return_focus')
    await flushAsync()
    const view = cmView()
    const focusSpy = vi.spyOn(view, 'focus')
    stubDocumentFocus(true)

    await pressEnter()
    const app = apps[apps.length - 1]
    app.unmount()
    apps.pop()
    await flushAsync()

    settleSubmit!()
    await flushAsync()

    expect(focusSpy).not.toHaveBeenCalled()
  })
})

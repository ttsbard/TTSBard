// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, computed, h, nextTick, ref, type Ref } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import InputPanel from './InputPanel.vue'
import { disposeMainWindowOutputControls, resetOutputControlsPlacement } from '../composables/useMainWindowOutputControls'
import { MAIN_WINDOW_MODE_KEY, type MainWindowModeController } from '../composables/mainWindowMode'
import { APP_SETTINGS_KEY, type AppSettingsContext, type AppSettingsDto } from '../types/settings'
import type { QuickEditorMode } from '../types/settings'

// The editor leaf is stubbed; the stub mirrors the `locked` prop it receives
// and lets the test press Enter. Everything else — the real InputPanel submit
// path, settings, hotkey capture — stays under test.
const { lockLog, focusCalls, incomingFocusCalls, diagControl, diagEvents } = vi.hoisted(() => ({
  lockLog: [] as boolean[],
  // Counts parent-driven `focus()` calls so the unlock policy can be asserted.
  focusCalls: [] as string[],
  // Same for the incoming surface, which the restore must not target after a
  // surface switch.
  incomingFocusCalls: [] as string[],
  // Per-test knobs for the real diagnostics client: the Tauri gate answer,
  // the record IPC behavior, the stub summary mode and the stub edit hook.
  diagControl: {
    gate: 'disabled' as 'enabled' | 'disabled' | 'unresolved' | 'failed',
    record: 'ok' as 'ok' | 'hang' | 'reject',
    summary: 'normal' as 'normal' | 'throw' | 'switched' | 'missing',
    history: 'ok' as 'ok' | 'reject',
    handoff: 'ok' as 'ok' | 'reject',
    editValue: null as string | null,
  },
  diagEvents: [] as Array<Record<string, unknown>>,
}))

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

vi.mock('./editor/TtsEditor.vue', async () => {
  const { defineComponent, h, watch } = await import('vue')
  return {
    default: defineComponent({
      name: 'StubTtsEditor',
      props: { modelValue: String, locked: Boolean },
      emits: ['update:modelValue', 'user-edit', 'enter', 'submit-continue', 'esc'],
      setup(props, { emit, expose }) {
        const exposed: Record<string, unknown> = {
          focus: () => { focusCalls.push('focus') },
        }
        // Mirrors the real diagnosticSummary contract: the expectedText is the
        // CURRENT sender model text, so editor_matches compares it against the
        // editor's own model — never the submitted phrase.
        if (diagControl.summary !== 'missing') {
          exposed.diagnosticSummary = (_senderKey: string, expectedText: string) => {
            if (diagControl.summary === 'throw') throw new Error('summary exploded')
            if (diagControl.summary === 'switched') {
              return { editor_is_sender: false, editor_matches: true }
            }
            return { editor_is_sender: true, editor_matches: props.modelValue === expectedText }
          }
        }
        expose(exposed)
        watch(() => props.locked, (value) => { lockLog.push(value) }, { flush: 'sync' })
        return () =>
          h(
            'button',
            {
              class: 'stub-editor',
              'data-locked': String(props.locked),
              // Test hook: simulate the user typing into the editor while a
              // submit is in flight.
              onDblclick: () => {
                if (diagControl.editValue !== null) emit('update:modelValue', diagControl.editValue)
              },
              onClick: () => emit('enter'),
              // Ctrl+Enter is arbitrated inside the real editor (submit-continue),
              // not by the InputPanel capture handler.
              onKeydown: (event: KeyboardEvent) => {
                if (event.ctrlKey && !event.altKey && event.code === 'Enter') {
                  event.preventDefault()
                  event.stopPropagation()
                  emit('submit-continue')
                }
              },
            },
            props.modelValue,
          )
      },
    }),
  }
})

vi.mock('./editor/EditorTabs.vue', async () => {
  const { defineComponent, h } = await import('vue')
  // Real focusable tab controls so the tests can model the user moving focus
  // to the tab strip or selecting another tab while a submit is pending.
  return {
    default: defineComponent({
      name: 'StubEditorTabs',
      emits: ['select', 'select-pinned'],
      setup(_, { emit }) {
        return () => h('div', [
          h('button', {
            class: 'stub-tab',
            'data-tab': 't1',
            onClick: () => emit('select', 't1'),
          }, 'Tab 1'),
          h('button', {
            class: 'stub-tab',
            'data-tab': 't2',
            onClick: () => emit('select', 't2'),
          }, 'Tab 2'),
          h('button', {
            class: 'stub-pinned-tab',
            onClick: () => emit('select-pinned'),
          }, 'Incoming'),
        ])
      },
    }),
  }
})

vi.mock('./editor/IncomingTextsTab.vue', async () => {
  const { defineComponent } = await import('vue')
  return {
    default: defineComponent({
      name: 'StubIncomingTextsTab',
      setup(_, { expose }) {
        // Mirrors the real surface's exposed focus() so a stale restore into
        // the incoming tab is observable.
        expose({ focus: () => { incomingFocusCalls.push('focus') } })
        return () => null
      },
    }),
  }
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

function makeSettingsDto(quick: QuickEditorMode): AppSettingsDto {
  return {
    tts: {},
    ai: {},
    editor: { quick, default_route: 'everywhere' },
    ocr: { enabled: false },
    vrchat: { enabled: false },
    preprocessor: {},
    hotkeys: {
      editor: {
        submit_keep_focus: { modifiers: ['ctrl', 'alt'], key: 'Enter' } as never,
        submit_keep_text: { modifiers: ['alt'], key: 'Enter' } as never,
        submit_continue: { modifiers: ['ctrl'], key: 'Enter' } as never,
        next_tab: empty,
        previous_tab: empty,
        approve_next_incoming: empty,
        edit_next_incoming: empty,
        accent_homographs: empty,
        cycle_route: empty,
        toggle_typing: empty,
        cycle_quick_mode: empty,
        toggle_history: empty,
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

/** Test-only: hydrate a second tab so a real tab selection can be exercised. */
let twoTabsFixture = false

function defaultInvoke(cmd: string): Promise<unknown> {
  switch (cmd) {
    case 'get_tabs':
      return Promise.resolve({
        active_id: 't1',
        tabs: twoTabsFixture
          ? [
              { id: 't1', title: 'Tab 1', text: 'привет' },
              { id: 't2', title: 'Tab 2', text: 'вторая' },
            ]
          : [{ id: 't1', title: 'Tab 1', text: 'привет' }],
      })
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

function mountInputPanel(quick: QuickEditorMode): HTMLElement {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const app = createApp({ render: () => h(InputPanel) })
  app.config.warnHandler = () => {}
  app.provide(
    MAIN_WINDOW_MODE_KEY,
    makeModeController({ isMinimalMode: ref(false), isMono: ref(false) }),
  )
  app.provide(APP_SETTINGS_KEY, {
    settings: ref(makeSettingsDto(quick)),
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

/** IPC order with the editor lock state observed at the moment of each call. */
const order: string[] = []
let settleSubmit: (() => void) | null = null
let failSubmit: ((reason: unknown) => void) | null = null

function installSubmitInvoke(): void {
  order.length = 0
  settleSubmit = null
  failSubmit = null
  vi.mocked(invoke).mockImplementation((cmd: string, ...rest: unknown[]) => {
    switch (cmd) {
      case 'submit_speech':
        order.push(`submit_speech locked=${lockLog.length > 0 ? lockLog[lockLog.length - 1] : false}`)
        return new Promise((resolve, reject) => {
          settleSubmit = () => resolve({ job_id: 'job-1' })
          failSubmit = reject
        })
      case 'record_history':
        order.push('record_history')
        if (diagControl.history === 'reject') return Promise.reject(new Error('history write failed'))
        return Promise.resolve(undefined)
      case 'get_editor_submit_diagnostics_enabled':
        switch (diagControl.gate) {
          case 'enabled': return Promise.resolve(true)
          case 'disabled': return Promise.resolve(false)
          case 'failed': return Promise.reject(new Error('gate failed'))
          case 'unresolved': return new Promise<boolean>(() => {})
        }
      case 'record_editor_submit_diagnostic':
        diagEvents.push((rest[0] as { event?: Record<string, unknown> } | undefined)?.event ?? {})
        if (diagControl.record === 'hang') return new Promise(() => {})
        if (diagControl.record === 'reject') return Promise.reject(new Error('diag record failed'))
        return Promise.resolve(undefined)
      case 'return_to_previous_window':
        order.push('return_to_previous_window')
        if (diagControl.handoff === 'reject') return Promise.reject(new Error('no previous hwnd'))
        return Promise.resolve(undefined)
      case 'hide_main_window':
        order.push('hide_main_window')
        if (diagControl.handoff === 'reject') return Promise.reject(new Error('hide window failed'))
        return Promise.resolve(undefined)
      default:
        return defaultInvoke(cmd)
    }
  })
}

function editorText(host: HTMLElement): string {
  return host.querySelector('.stub-editor')?.textContent ?? ''
}

/** `aria-busy` mirrors the in-flight submit state regardless of the text left in the field. */
function submitting(host: HTMLElement): boolean {
  return host.querySelector('.speak-btn')?.getAttribute('aria-busy') === 'true'
}

async function pressEnter(host: HTMLElement): Promise<void> {
  ;(host.querySelector('.stub-editor') as HTMLButtonElement).click()
  await flushAsync()
}

async function pressEditorHotkey(host: HTMLElement, init: KeyboardEventInit): Promise<void> {
  const target = host.querySelector('.stub-editor') as HTMLButtonElement
  const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init })
  target.dispatchEvent(event)
  await flushAsync()
}

/**
 * jsdom's `document.hasFocus()` is tied to the active element and is `false`
 * when focus falls to the body, unlike a real browser. The D1 policy is a
 * decision over that browser fact, so the answer is stubbed explicitly. It
 * does not prove WebView2 activation behavior.
 */
function stubDocumentFocus(focused: boolean): void {
  vi.spyOn(document, 'hasFocus').mockReturnValue(focused)
}

beforeEach(() => {
  lockLog.length = 0
  focusCalls.length = 0
  incomingFocusCalls.length = 0
  twoTabsFixture = false
  diagEvents.length = 0
  diagControl.gate = 'disabled'
  diagControl.record = 'ok'
  diagControl.summary = 'normal'
  diagControl.history = 'ok'
  diagControl.handoff = 'ok'
  diagControl.editValue = null
  installSubmitInvoke()
  vi.mocked(getCurrentWindow).mockReturnValue({
    innerSize: async () => ({ width: 800, height: 630 }),
    scaleFactor: async () => 1,
    onResized: async () => () => {},
    onCloseRequested: async () => () => {},
    minimize: async () => {},
    onFocusChanged: async () => () => {},
  } as never)
})

afterEach(async () => {
  for (const app of apps.splice(0)) app.unmount()
  disposeMainWindowOutputControls()
  document.body.innerHTML = ''
  resetOutputControlsPlacement()
  vi.restoreAllMocks()
  vi.clearAllMocks()
})

describe('InputPanel submit: editor lock and handoff order (ROADMAP-145)', () => {
  it('return_focus: locks before the first IPC, clears, hands off, unlocks, then records history', async () => {
    const host = mountInputPanel('return_focus')
    await flushAsync()
    expect(editorText(host)).toBe('привет')

    await pressEnter(host)
    // The submit is still pending: the lock is already applied and nothing
    // has been cleared, handed off or recorded yet.
    expect(order).toEqual(['submit_speech locked=true'])
    expect(editorText(host)).toBe('привет')
    expect(submitting(host)).toBe(true)

    settleSubmit!()
    await flushAsync()

    expect(order).toEqual([
      'submit_speech locked=true',
      'return_to_previous_window',
      'record_history',
    ])
    expect(editorText(host)).toBe('')
    expect(lockLog).toEqual([true, false])
    expect(submitting(host)).toBe(false)
  })

  it('collapse: the same order with hide_main_window as the handoff', async () => {
    const host = mountInputPanel('collapse')
    await flushAsync()

    await pressEnter(host)
    expect(order).toEqual(['submit_speech locked=true'])

    settleSubmit!()
    await flushAsync()

    expect(order).toEqual(['submit_speech locked=true', 'hide_main_window', 'record_history'])
    expect(editorText(host)).toBe('')
    expect(lockLog).toEqual([true, false])
  })

  it('a rejected submit keeps the text, unlocks and records nothing', async () => {
    const host = mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter(host)
    failSubmit!(new Error('queue rejected'))
    await flushAsync()

    expect(order).toEqual(['submit_speech locked=true'])
    expect(editorText(host)).toBe('привет')
    expect(lockLog).toEqual([true, false])
    expect(submitting(host)).toBe(false)
  })

  it('a second Enter while in flight does not start a second submit', async () => {
    const host = mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter(host)
    await pressEnter(host)
    expect(order).toEqual(['submit_speech locked=true'])

    settleSubmit!()
    await flushAsync()
    expect(order.filter((entry) => entry.startsWith('submit_speech'))).toHaveLength(1)
    expect(lockLog).toEqual([true, false])
  })

  it('Alt+Enter (keep text) locks and hands off but keeps the text', async () => {
    const host = mountInputPanel('return_focus')
    await flushAsync()

    await pressEditorHotkey(host, { code: 'Enter', altKey: true })
    expect(order).toEqual(['submit_speech locked=true'])

    settleSubmit!()
    await flushAsync()

    expect(order).toEqual([
      'submit_speech locked=true',
      'return_to_previous_window',
      'record_history',
    ])
    expect(editorText(host)).toBe('привет')
    expect(lockLog).toEqual([true, false])
  })

  it('disabled mode never locks: the user keeps typing the next phrase', async () => {
    const host = mountInputPanel('disabled')
    await flushAsync()

    await pressEnter(host)
    expect(order).toEqual(['submit_speech locked=false'])

    settleSubmit!()
    await flushAsync()

    expect(order).toEqual(['submit_speech locked=false', 'record_history'])
    expect(editorText(host)).toBe('')
    expect(lockLog).toEqual([])
  })

  it('Ctrl+Enter (continue) never locks and does not hand off', async () => {
    const host = mountInputPanel('return_focus')
    await flushAsync()

    await pressEditorHotkey(host, { code: 'Enter', ctrlKey: true })
    expect(order).toEqual(['submit_speech locked=false'])

    settleSubmit!()
    await flushAsync()

    expect(order).toEqual(['submit_speech locked=false', 'record_history'])
    expect(editorText(host)).toBe('')
    expect(lockLog).toEqual([])
  })
})

// --- 004c2: submission diagnostics lifecycle (real client, mocked Tauri) ---

function diagPhases(): string[] {
  return diagEvents.map((event) => String(event.phase))
}

function byPhase(phase: string): Record<string, unknown> {
  const event = diagEvents.find((candidate) => candidate.phase === phase)
  expect(event, `phase ${phase} must be emitted exactly once`).toBeDefined()
  return event as Record<string, unknown>
}

function expectUniquePhases(expected: string[]): void {
  expect(diagPhases()).toEqual(expected)
}

async function pressSpeakButton(host: HTMLElement): Promise<void> {
  ;(host.querySelector('.speak-btn') as HTMLButtonElement).click()
  await flushAsync()
}

async function editStubModel(host: HTMLElement, value: string): Promise<void> {
  diagControl.editValue = value
  ;(host.querySelector('.stub-editor') as HTMLButtonElement).dispatchEvent(new Event('dblclick'))
  diagControl.editValue = null
  await flushAsync()
}

describe('InputPanel submit diagnostics (ROADMAP-145 004c2)', () => {
  it.each(['disabled', 'unresolved', 'failed'] as const)(
    'a %s gate records nothing and leaves the submit behavior unchanged',
    async (gate) => {
      diagControl.gate = gate
      const host = mountInputPanel('disabled')
      await flushAsync()

      await pressEnter(host)
      expect(order).toEqual(['submit_speech locked=false'])

      settleSubmit!()
      await flushAsync()

      expect(diagEvents).toEqual([])
      expect(vi.mocked(invoke)).not.toHaveBeenCalledWith(
        'record_editor_submit_diagnostic',
        expect.anything(),
      )
      expect(order).toEqual(['submit_speech locked=false', 'record_history'])
      expect(editorText(host)).toBe('')
      expect(lockLog).toEqual([])
    },
  )

  it('enabled success: one correlation id and the full phase chain with correct metadata', async () => {
    diagControl.gate = 'enabled'
    const host = mountInputPanel('return_focus')
    await flushAsync()
    expect(editorText(host)).toBe('привет')

    await pressEnter(host)
    // Nothing is recorded before the submit IPC resolves.
    expect(diagPhases()).toEqual(['start'])
    expect(order).toEqual(['submit_speech locked=true'])

    settleSubmit!()
    await flushAsync()

    expectUniquePhases([
      'start',
      'submit_result',
      'clear_result',
      'handoff_result',
      'sync_result',
      'history_result',
      'finish',
    ])
    const ids = new Set(diagEvents.map((event) => event.submission_id))
    expect(ids.size).toBe(1)

    expect(byPhase('start')).toMatchObject({
      intent: 'quick',
      input_source: 'enter',
      quick_mode: 'return_focus',
      keep_text: false,
      keep_text_setting: false,
    })
    expect(byPhase('submit_result')).toMatchObject({ outcome: 'ok' })
    // cleared + unchanged: the guard saw the pristine sender text.
    expect(byPhase('clear_result')).toMatchObject({
      outcome: 'cleared',
      sender_exists: true,
      text_unchanged: true,
    })
    expect(byPhase('handoff_result')).toMatchObject({ outcome: 'ok' })
    // sync compares against the CURRENT (empty) model, not the submitted text.
    expect(byPhase('sync_result')).toMatchObject({
      sender_exists: true,
      model_empty: true,
      editor_is_sender: true,
      editor_matches: true,
    })
    expect(byPhase('history_result')).toMatchObject({ outcome: 'ok' })
    expect(byPhase('finish')).toMatchObject({ outcome: 'ok', editor_locked: false })
    expect(editorText(host)).toBe('')
    expect(lockLog).toEqual([true, false])
  })

  it('button submit reports input_source button with the same clear outcome', async () => {
    diagControl.gate = 'enabled'
    const host = mountInputPanel('return_focus')
    await flushAsync()

    await pressSpeakButton(host)
    settleSubmit!()
    await flushAsync()

    expect(byPhase('start')).toMatchObject({ intent: 'quick', input_source: 'button' })
    expect(byPhase('clear_result')).toMatchObject({
      outcome: 'cleared',
      sender_exists: true,
      text_unchanged: true,
    })
    expect(byPhase('finish')).toMatchObject({ outcome: 'ok' })
    expect(editorText(host)).toBe('')
  })

  it('Enter reports input_source enter', async () => {
    diagControl.gate = 'enabled'
    const host = mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter(host)
    settleSubmit!()
    await flushAsync()

    expect(byPhase('start')).toMatchObject({ intent: 'quick', input_source: 'enter' })
  })

  it('Alt+Enter reports keep_text intent, hotkey source and a kept clear outcome', async () => {
    diagControl.gate = 'enabled'
    const host = mountInputPanel('return_focus')
    await flushAsync()

    await pressEditorHotkey(host, { code: 'Enter', altKey: true })
    expect(diagPhases()).toEqual(['start'])
    expect(order).toEqual(['submit_speech locked=true'])

    settleSubmit!()
    await flushAsync()

    expect(byPhase('start')).toMatchObject({
      intent: 'keep_text',
      input_source: 'hotkey',
      keep_text: true,
      keep_text_setting: false,
    })
    expect(byPhase('clear_result')).toMatchObject({
      outcome: 'kept',
      sender_exists: true,
      text_unchanged: true,
    })
    expect(byPhase('finish')).toMatchObject({ outcome: 'ok' })
    expect(editorText(host)).toBe('привет')
    expect(lockLog).toEqual([true, false])
  })

  it('a rejected submit emits exactly one rejected submit_result, no history, and unlocks', async () => {
    diagControl.gate = 'enabled'
    const host = mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter(host)
    failSubmit!(new Error('queue rejected'))
    await flushAsync()

    expectUniquePhases(['start', 'submit_result', 'finish'])
    expect(byPhase('submit_result')).toMatchObject({ outcome: 'rejected' })
    expect(byPhase('finish')).toMatchObject({ outcome: 'rejected', editor_locked: false })
    expect(order).toEqual(['submit_speech locked=true'])
    expect(editorText(host)).toBe('привет')
    expect(lockLog).toEqual([true, false])
  })

  it.each(['hang', 'reject'] as const)(
    'a %s-ing diagnostic record IPC delays neither clear, handoff, history nor unlock',
    async (record) => {
      diagControl.gate = 'enabled'
      diagControl.record = record
      const host = mountInputPanel('return_focus')
      await flushAsync()

      await pressEnter(host)
      settleSubmit!()
      await flushAsync()

      expect(order).toEqual([
        'submit_speech locked=true',
        'return_to_previous_window',
        'record_history',
      ])
      expect(byPhase('clear_result')).toMatchObject({ outcome: 'cleared' })
      expect(byPhase('handoff_result')).toMatchObject({ outcome: 'ok' })
      expect(byPhase('history_result')).toMatchObject({ outcome: 'ok' })
      expect(byPhase('finish')).toMatchObject({ outcome: 'ok', editor_locked: false })
      expect(editorText(host)).toBe('')
      expect(lockLog).toEqual([true, false])
    },
  )

  it('disabled mode: an edit during a pending submission yields changed, not cleared (nonempty text remains)', async () => {
    diagControl.gate = 'enabled'
    const host = mountInputPanel('disabled')
    await flushAsync()

    await pressEnter(host)
    expect(order).toEqual(['submit_speech locked=false'])
    await editStubModel(host, 'пользователь набирает')

    settleSubmit!()
    await flushAsync()

    expect(byPhase('clear_result')).toMatchObject({
      outcome: 'changed',
      sender_exists: true,
      text_unchanged: false,
    })
    expect(byPhase('sync_result')).toMatchObject({
      sender_exists: true,
      model_empty: false,
      editor_is_sender: true,
      editor_matches: true,
    })
    expect(byPhase('handoff_result')).toMatchObject({ outcome: 'skipped' })
    expect(byPhase('finish')).toMatchObject({ outcome: 'ok' })
    expect(editorText(host)).toBe('пользователь набирает')
    expect(lockLog).toEqual([])
  })

  it('disabled mode: an empty-string edit during a pending submission is changed, never a false cleared', async () => {
    diagControl.gate = 'enabled'
    const host = mountInputPanel('disabled')
    await flushAsync()

    await pressEnter(host)
    await editStubModel(host, '')

    settleSubmit!()
    await flushAsync()

    expect(byPhase('clear_result')).toMatchObject({
      outcome: 'changed',
      sender_exists: true,
      text_unchanged: false,
    })
    expect(byPhase('sync_result')).toMatchObject({
      sender_exists: true,
      model_empty: true,
      editor_is_sender: true,
      editor_matches: true,
    })
    expect(editorText(host)).toBe('')
    expect(byPhase('finish')).toMatchObject({ outcome: 'ok' })
  })

  it('a throwing summary neither fails the submit nor duplicates rejected', async () => {
    diagControl.gate = 'enabled'
    diagControl.summary = 'throw'
    const host = mountInputPanel('disabled')
    await flushAsync()

    await pressEnter(host)
    settleSubmit!()
    await flushAsync()

    expectUniquePhases(['start', 'submit_result', 'clear_result', 'handoff_result', 'sync_result', 'history_result', 'finish'])
    expect(diagEvents.filter((event) => event.outcome === 'rejected')).toEqual([])
    expect(byPhase('submit_result')).toMatchObject({ outcome: 'ok' })
    expect(byPhase('sync_result')).toMatchObject({ sender_exists: true, model_empty: true })
    expect(byPhase('sync_result')).not.toHaveProperty('editor_is_sender')
    expect(byPhase('sync_result')).not.toHaveProperty('editor_matches')
    expect(byPhase('finish')).toMatchObject({ outcome: 'ok' })
    expect(editorText(host)).toBe('')
  })

  it('a switched summary reports editor_is_sender false and omits editor_matches', async () => {
    diagControl.gate = 'enabled'
    diagControl.summary = 'switched'
    const host = mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter(host)
    settleSubmit!()
    await flushAsync()

    const sync = byPhase('sync_result')
    expect(sync).toMatchObject({ sender_exists: true, model_empty: true, editor_is_sender: false })
    expect(sync).not.toHaveProperty('editor_matches')
  })

  it('a missing summary is tolerated: sync carries only sender flags', async () => {
    diagControl.gate = 'enabled'
    diagControl.summary = 'missing'
    const host = mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter(host)
    settleSubmit!()
    await flushAsync()

    const sync = byPhase('sync_result')
    expect(sync).toMatchObject({ sender_exists: true, model_empty: true })
    expect(sync).not.toHaveProperty('editor_is_sender')
    expect(sync).not.toHaveProperty('editor_matches')
    expect(byPhase('finish')).toMatchObject({ outcome: 'ok' })
    expect(editorText(host)).toBe('')
  })

  it('a rejected history write is logged as history_result error but the clear still completes', async () => {
    diagControl.gate = 'enabled'
    diagControl.history = 'reject'
    const host = mountInputPanel('return_focus')
    await flushAsync()

    await pressEnter(host)
    settleSubmit!()
    await flushAsync()

    expect(order).toEqual([
      'submit_speech locked=true',
      'return_to_previous_window',
      'record_history',
    ])
    expect(byPhase('history_result')).toMatchObject({ outcome: 'error' })
    expect(byPhase('clear_result')).toMatchObject({ outcome: 'cleared', text_unchanged: true })
    expect(byPhase('submit_result')).toMatchObject({ outcome: 'ok' })
    expect(byPhase('finish')).toMatchObject({ outcome: 'ok', editor_locked: false })
    expect(editorText(host)).toBe('')
    expect(lockLog).toEqual([true, false])
  })
})

// Release review 2026-11-29 D1: restore the editor's DOM focus after the
// temporary lock only when the window still owns input and focus was dropped
// (the body), never over a control the user moved to. jsdom focus/hasFocus are
// stubs here: this asserts the component's decision policy and its focus()
// call, not WebView2 behavior.
describe('InputPanel submit focus restore after the temporary lock (release review D1)', () => {
  it('restores editor focus when the lock dropped focus and the document still owns input', async () => {
    const host = mountInputPanel('return_focus')
    await flushAsync()
    stubDocumentFocus(true)

    await pressEnter(host)
    expect(order).toEqual(['submit_speech locked=true'])
    // The stub never takes focus, so the body holds it: same end state as the
    // real contenteditable=false blur.
    expect(document.activeElement).toBe(document.body)

    settleSubmit!()
    await flushAsync()

    expect(focusCalls).toEqual(['focus'])
    expect(lockLog).toEqual([true, false])
    expect(editorText(host)).toBe('')
  })

  it.each(['return_focus', 'collapse'] as const)(
    '%s: does not restore focus when the document lost input to another window',
    async (mode) => {
      const host = mountInputPanel(mode)
      await flushAsync()
      stubDocumentFocus(false)

      await pressEnter(host)
      settleSubmit!()
      await flushAsync()

      expect(focusCalls).toEqual([])
      expect(lockLog).toEqual([true, false])
      expect(editorText(host)).toBe('')
    },
  )

  it('does not steal focus from a control the user focused during the submit', async () => {
    const host = mountInputPanel('return_focus')
    await flushAsync()
    stubDocumentFocus(true)

    await pressEnter(host)
    const userControl = document.createElement('input')
    host.appendChild(userControl)
    userControl.focus()
    expect(document.activeElement).toBe(userControl)

    settleSubmit!()
    await flushAsync()

    expect(focusCalls).toEqual([])
    expect(document.activeElement).toBe(userControl)
    expect(editorText(host)).toBe('')
  })

  it('does not restore focus over the tab strip when the user moved focus there', async () => {
    const host = mountInputPanel('return_focus')
    await flushAsync()
    stubDocumentFocus(true)

    await pressEnter(host)
    const tab = host.querySelector('.stub-tab') as HTMLButtonElement
    tab.focus()
    expect(document.activeElement).toBe(tab)

    settleSubmit!()
    await flushAsync()

    expect(focusCalls).toEqual([])
    expect(document.activeElement).toBe(tab)
    expect(editorText(host)).toBe('')
    expect(lockLog).toEqual([true, false])
  })

  it('does not restore focus after the panel unmounted during the submit', async () => {
    const host = mountInputPanel('return_focus')
    await flushAsync()
    stubDocumentFocus(true)

    await pressEnter(host)
    const app = apps.pop()!
    app.unmount()
    await flushAsync()

    settleSubmit!()
    await flushAsync()

    expect(focusCalls).toEqual([])
  })

  it('does not restore focus into another tab selected during the pending submit', async () => {
    twoTabsFixture = true
    const host = mountInputPanel('return_focus')
    await flushAsync()
    stubDocumentFocus(true)

    await pressEnter(host)
    // A real selection through the panel's tab handler while the submit is
    // pending: the sender was tab 1, the active tab is now tab 2.
    const tab2 = host.querySelector('.stub-tab[data-tab="t2"]') as HTMLButtonElement
    tab2.click()
    await flushAsync()
    // The tab switch focuses the editor once, by design.
    expect(focusCalls).toEqual(['focus'])
    expect(editorText(host)).toBe('вторая')

    settleSubmit!()
    await flushAsync()

    // No stale restore into the now-active tab.
    expect(focusCalls).toEqual(['focus'])
    expect(editorText(host)).toBe('вторая')
    expect(lockLog).toEqual([true, false])
  })

  it('does not restore focus after the incoming surface replaced the editor during the submit', async () => {
    const host = mountInputPanel('return_focus')
    await flushAsync()
    stubDocumentFocus(true)

    await pressEnter(host)
    const pinned = host.querySelector('.stub-pinned-tab') as HTMLButtonElement
    pinned.click()
    await flushAsync()

    // The sender editor is gone and the incoming surface holds the panel.
    expect(host.querySelector('.stub-editor')).toBeNull()
    // Opening the incoming surface focuses it once, by design.
    expect(incomingFocusCalls).toEqual(['focus'])

    settleSubmit!()
    await flushAsync()

    // The unlock must not add a second, stale focus into the incoming surface.
    expect(incomingFocusCalls).toEqual(['focus'])
    expect(focusCalls).toEqual([])
    expect(lockLog).toEqual([true])
  })
})

// Release review 2026-11-29 D3: a rejected window command must be reported as
// handoff_result error, must not fail the already-accepted clear/history, and
// must leave an unlocked, usable editor for a retry.
describe('InputPanel failed handoff: diagnostics and retry (release review D3)', () => {
  it.each([
    ['return_focus', 'return_to_previous_window'],
    ['collapse', 'hide_main_window'],
  ] as const)(
    '%s: a rejected %s reports handoff_result error and leaves a retryable editor',
    async (mode, command) => {
      diagControl.gate = 'enabled'
      diagControl.handoff = 'reject'
      stubDocumentFocus(true)
      const host = mountInputPanel(mode)
      await flushAsync()

      await pressEnter(host)
      settleSubmit!()
      await flushAsync()

      expect(order).toContain(command)
      expect(byPhase('submit_result')).toMatchObject({ outcome: 'ok' })
      expect(byPhase('clear_result')).toMatchObject({
        outcome: 'cleared',
        sender_exists: true,
        text_unchanged: true,
      })
      expect(byPhase('handoff_result')).toMatchObject({ outcome: 'error' })
      expect(byPhase('history_result')).toMatchObject({ outcome: 'ok' })
      expect(byPhase('finish')).toMatchObject({ outcome: 'ok', editor_locked: false })
      expect(editorText(host)).toBe('')
      expect(lockLog).toEqual([true, false])
      expect(submitting(host)).toBe(false)
      // The failed handoff kept the window in front, so focus was restored.
      expect(focusCalls).toEqual(['focus'])

      // The panel is still fully usable: type a new phrase and submit again.
      await editStubModel(host, 'вторая попытка')
      await pressEnter(host)
      expect(order.filter((entry) => entry.startsWith('submit_speech'))).toHaveLength(2)
      settleSubmit!()
      await flushAsync()
      expect(lockLog).toEqual([true, false, true, false])
      // Diagnostics stay metadata-only: no user text is emitted.
      expect(JSON.stringify(diagEvents)).not.toContain('вторая попытка')
    },
  )
})

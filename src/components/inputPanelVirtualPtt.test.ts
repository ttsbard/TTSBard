// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, computed, h, nextTick, ref } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import InputPanel from './InputPanel.vue'
import {
  disposeMainWindowOutputControls,
  resetOutputControlsPlacement,
} from '../composables/useMainWindowOutputControls'
import { MAIN_WINDOW_MODE_KEY, type MainWindowModeController } from '../composables/mainWindowMode'
import { APP_SETTINGS_KEY, type AppSettingsContext, type AppSettingsDto } from '../types/settings'
import { SAVE_LAB_SETTINGS_COMMAND, SET_LAB_VIRTUAL_PTT_ENABLED_COMMAND } from '../ipc/lab'

// Ревью-110 №1: локальный хоткей главного окна переключает виртуальный PTT
// узкой командой `set_lab_virtual_ptt_enabled` — полный payload Lab с
// устаревшим снимком фронтенда больше не пересылается и не может откатить
// параллельные сохранения громкости и выделений звуков. Реальный InputPanel с
// реальным редактором; лёгкий chrome заглушен, как в submit-интеграции.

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

function makeSettingsDto(pttEnabled: boolean): AppSettingsDto {
  return {
    tts: {},
    ai: {},
    editor: {
      quick: false,
      default_route: 'everywhere',
      keep_text_after_send: false,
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
    lab: {
      background_input: {
        ready: { enabled: false, path: null, display_name: null },
        done: { enabled: false, path: null, display_name: null },
        volume_percent: 50,
      },
      turn_taking: { enabled: false, path: null, display_name: null },
      virtual_ptt: {
        enabled: pttEnabled,
        hotkey: { modifiers: [], key: 'F13', enabled: true },
        release_delay_ms: 200,
      },
    },
    hotkeys: {
      editor: {
        submit_keep_focus: empty,
        submit_keep_text: empty,
        submit_continue: empty,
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
        // Локальный хоткей PTT: Ctrl+Alt+P в области редактора.
        toggle_virtual_ptt: { modifiers: ['ctrl', 'alt'], key: 'P', enabled: true } as never,
      },
      main_window: empty,
      sound_panel: empty,
      playback_pause: empty,
      playback_stop: empty,
      playback_repeat: empty,
      playback_control_window: empty,
      return_previous_window: empty,
      toggle_minimal_mode: empty,
      ocr_capture: empty,
      no_focus_capture: empty,
      turn_taking: empty,
      turn_taking_local: empty,
    },
  } as unknown as AppSettingsDto
}

function makeModeController(): MainWindowModeController {
  return {
    mode: computed(() => 'ordinary'),
    rememberedView: computed(() => 'compact'),
    isMinimalMode: computed(() => false),
    isMono: computed(() => false),
    isCompact: computed(() => false),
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
const settingsRef = ref<AppSettingsDto>(makeSettingsDto(false))

function mountInputPanel(pttEnabled: boolean): HTMLElement {
  const host = document.createElement('div')
  document.body.appendChild(host)
  settingsRef.value = makeSettingsDto(pttEnabled)
  const app = createApp({ render: () => h(InputPanel) })
  app.config.warnHandler = () => {}
  app.provide(MAIN_WINDOW_MODE_KEY, makeModeController())
  app.provide(APP_SETTINGS_KEY, {
    settings: settingsRef,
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

function dispatchPttKey(): void {
  const content = document.querySelector('.cm-content')
  if (!(content instanceof HTMLElement)) throw new Error('CodeMirror content not mounted')
  content.dispatchEvent(
    new KeyboardEvent('keydown', {
      key: 'p',
      code: 'KeyP',
      ctrlKey: true,
      altKey: true,
      bubbles: true,
      cancelable: true,
    }),
  )
}

function pttCalls(): Array<[string, Record<string, unknown>]> {
  return vi
    .mocked(invoke)
    .mock.calls.filter(([cmd]) => cmd === SET_LAB_VIRTUAL_PTT_ENABLED_COMMAND) as Array<
    [string, Record<string, unknown>]
  >
}

beforeEach(() => {
  vi.mocked(invoke).mockImplementation((cmd: string) => defaultInvoke(cmd))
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

describe('InputPanel virtual PTT toggle (ревью-110 №1)', () => {
  it('sends the narrow enabled flag, not the whole Lab payload', async () => {
    mountInputPanel(false)
    await flushAsync()

    dispatchPttKey()
    await flushAsync()

    const calls = pttCalls()
    expect(calls).toHaveLength(1)
    expect(calls[0]).toEqual([SET_LAB_VIRTUAL_PTT_ENABLED_COMMAND, { enabled: true }])
    expect(
      vi.mocked(invoke).mock.calls.some(([cmd]) => cmd === SAVE_LAB_SETTINGS_COMMAND),
    ).toBe(false)
  })

  it('ignores a repeated press while the save is in flight', async () => {
    mountInputPanel(false)
    await flushAsync()

    let release!: () => void
    vi.mocked(invoke).mockImplementation(
      (cmd: string) =>
        new Promise<undefined>((resolve) => {
          if (cmd === SET_LAB_VIRTUAL_PTT_ENABLED_COMMAND) {
            release = () => resolve(undefined)
          }
          return defaultInvoke(cmd)
        }),
    )

    dispatchPttKey()
    await flushAsync()
    dispatchPttKey()
    await flushAsync()
    expect(pttCalls()).toHaveLength(1)

    release()
    await flushAsync()
    dispatchPttKey()
    await flushAsync()
    // После release контекст ещё не видел settings-changed: локальное значение
    // осталось false, поэтому следующий сигнал снова включает PTT.
    expect(pttCalls()).toHaveLength(2)
    expect(pttCalls()[1][1]).toEqual({ enabled: true })
  })

  it('survives a failing save and allows a retry afterwards', async () => {
    mountInputPanel(false)
    await flushAsync()

    vi.mocked(invoke).mockImplementation((cmd: string) =>
      cmd === SET_LAB_VIRTUAL_PTT_ENABLED_COMMAND
        ? Promise.reject('save failed')
        : defaultInvoke(cmd),
    )
    dispatchPttKey()
    await flushAsync()
    expect(pttCalls()).toHaveLength(1)

    // Флаг in-flight снят в finally: повторная попытка уходит снова.
    vi.mocked(invoke).mockImplementation((cmd: string) => defaultInvoke(cmd))
    dispatchPttKey()
    await flushAsync()
    expect(pttCalls()).toHaveLength(2)
  })
})

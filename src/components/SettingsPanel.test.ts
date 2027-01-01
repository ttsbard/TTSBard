// @vitest-environment jsdom
// Task-015 addendum (ROADMAP-155): regression for the cross-surface navigation
// chain «Открыть установку» — TtsPanel emits `open-install`, App.vue calls
// `SettingsPanel.openZonos3()`, and the models tab focuses the standalone
// ZONOS3 section through `SettingsModels.focusZonos3`. The heavy tab children
// are stubbed; only the panel's own wiring is under test.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, defineComponent, h, ref } from 'vue'
import SettingsPanel from './SettingsPanel.vue'

const { modelsApi, generalApi } = vi.hoisted(() => ({
  modelsApi: { focusCategory: vi.fn(), focusZonos3: vi.fn() },
  generalApi: { revealUpdates: vi.fn(async () => {}) },
}))

vi.mock('./settings/SettingsGeneral.vue', () => ({
  default: {
    setup(_: Record<string, unknown>, { expose }: { expose: (api: unknown) => void }) {
      expose(generalApi)
      return () => h('div', { class: 'stub-general' })
    },
  },
}))
vi.mock('./settings/SettingsInterface.vue', () => ({
  default: { setup: () => () => h('div', { class: 'stub-interface' }) },
}))
vi.mock('./settings/SettingsEditor.vue', () => ({
  default: { setup: () => () => h('div', { class: 'stub-editor' }) },
}))
vi.mock('./settings/SettingsNetwork.vue', () => ({
  default: { setup: () => () => h('div', { class: 'stub-network' }) },
}))
vi.mock('./settings/SettingsModels.vue', () => ({
  default: {
    setup(_: Record<string, unknown>, { expose }: { expose: (api: unknown) => void }) {
      expose(modelsApi)
      return () => h('div', { class: 'stub-models' })
    },
  },
}))
vi.mock('./SettingsAiPanel.vue', () => ({
  default: { setup: () => () => h('div', { class: 'stub-ai' }) },
}))

function flush(): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, 0))
}

type PanelApi = {
  openModels: (category: string) => Promise<void>
  openZonos3: () => Promise<void>
  openGeneralUpdates: () => Promise<void>
}

describe('SettingsPanel cross-tab navigation (task-015 addendum)', () => {
  let host: HTMLDivElement | null = null
  let app: ReturnType<typeof createApp> | null = null
  let panel: PanelApi | null = null

  beforeEach(() => {
    modelsApi.focusCategory.mockClear()
    modelsApi.focusZonos3.mockClear()
    generalApi.revealUpdates.mockClear()
  })

  afterEach(() => {
    app?.unmount()
    app = null
    panel = null
    host?.remove()
    host = null
  })

  function mountPanel(): void {
    const panelRef = ref<PanelApi | null>(null)
    host = document.createElement('div')
    document.body.appendChild(host)
    app = createApp(defineComponent({
      setup() {
        return () => h(SettingsPanel, { ref: panelRef, active: true })
      },
    }))
    app.mount(host)
    panel = panelRef.value
  }

  function activeTabLabel(): string {
    const selected = host!.querySelector<HTMLButtonElement>('.ui-tab[aria-selected="true"]')
    return selected?.textContent?.trim() ?? ''
  }

  it('openZonos3 activates the models tab and focuses the ZONOS3 anchor', async () => {
    mountPanel()

    await panel!.openZonos3()
    await flush()

    expect(activeTabLabel()).toBe('Models')
    expect(modelsApi.focusZonos3).toHaveBeenCalledTimes(1)
    expect(modelsApi.focusCategory).not.toHaveBeenCalled()
  })

  it('openZonos3 focuses the same single section on repeated calls', async () => {
    mountPanel()

    await panel!.openZonos3()
    await flush()
    await panel!.openZonos3()
    await flush()

    expect(modelsApi.focusZonos3).toHaveBeenCalledTimes(2)
    expect(activeTabLabel()).toBe('Models')
    // The section is rendered once — no duplicate ZONOS3 surfaces.
    expect(host!.querySelectorAll('.stub-models')).toHaveLength(1)
  })

  it('keeps the OCR route on focusCategory and general updates untouched', async () => {
    mountPanel()

    await panel!.openModels('ocr')
    await flush()
    expect(modelsApi.focusCategory).toHaveBeenCalledWith('ocr')
    expect(modelsApi.focusZonos3).not.toHaveBeenCalled()

    await panel!.openGeneralUpdates()
    await flush()
    expect(generalApi.revealUpdates).toHaveBeenCalledTimes(1)
    expect(activeTabLabel()).toBe('General')
  })
})

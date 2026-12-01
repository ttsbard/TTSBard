// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, h, nextTick, reactive } from 'vue'
import type { PiperModelSettingsDto, TtsProviderInfoDto } from '../../types/settings'

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }))

vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))

import TtsPiperCard from './TtsPiperCard.vue'

const mounted: Array<{ unmount(): void }> = []

function piper(
  id: string,
  displayName: string,
  overrides: Partial<TtsProviderInfoDto> = {},
): TtsProviderInfoDto {
  return {
    id: `local-piper:${id}`,
    display_name: displayName,
    kind: 'piper',
    active: false,
    runtime_status: 'ready',
    ...overrides,
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise
    reject = rejectPromise
  })
  return { promise, resolve, reject }
}

async function flush() {
  await Promise.resolve()
  await nextTick()
  await new Promise(resolve => setTimeout(resolve, 0))
  await nextTick()
}

interface CardProps {
  providers: TtsProviderInfoDto[]
  activeId?: string | null
  loading?: Record<string, boolean>
  errors?: Record<string, string | null>
  modelSettings?: Record<string, PiperModelSettingsDto>
}

async function mountCard(props: CardProps) {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const select = vi.fn()
  const refreshed = vi.fn()
  // Reactive holder so tests can emulate parent prop updates (model switch,
  // settings-changed reload) on a mounted card.
  const holder = reactive({ ...props })
  const app = createApp({
    render: () => h(TtsPiperCard, {
      onSelect: select,
      onRefreshed: refreshed,
      ...holder,
    }),
  })
  app.mount(host)
  mounted.push({
    unmount() {
      app.unmount()
      host.remove()
    },
  })
  await flush()
  return {
    host,
    select,
    refreshed,
    setProps(next: Partial<CardProps>) {
      Object.assign(holder, next)
    },
  }
}

function refreshButton(host: HTMLElement) {
  return host.querySelector<HTMLButtonElement>('.piper-refresh-button')!
}

describe('TtsPiperCard', () => {
  beforeEach(() => {
    invokeMock.mockReset()
  })

  afterEach(() => {
    for (const item of mounted.splice(0)) item.unmount()
  })

  it('renders every Piper model inside an always-expanded, non-selectable card with a Cpu icon', async () => {
    const first = piper('amy', 'Amy')
    const second = piper('giga', 'Giga')
    const { host } = await mountCard({ providers: [first, second] })

    expect(host.querySelector('.provider-card')).not.toBeNull()
    expect(host.querySelector('.card-content')).not.toBeNull()
    expect(host.querySelector('.expand-icon')).toBeNull()
    expect(host.querySelector('.card-header input[type="radio"]')).toBeNull()
    expect(host.querySelector('.provider-icon.lucide-cpu')).not.toBeNull()
    expect(host.querySelectorAll('.local-model-row')).toHaveLength(2)
    expect(host.textContent).toContain('Amy')
    expect(host.textContent).toContain('Giga')
    expect(host.textContent).toContain('Ready')
  })

  it('highlights the active card and the active model row', async () => {
    const first = piper('amy', 'Amy')
    const second = piper('giga', 'Giga')
    const { host } = await mountCard({ providers: [first, second], activeId: second.id })

    const card = host.querySelector('.provider-card')
    expect(card?.classList.contains('active')).toBe(true)
    const rows = [...host.querySelectorAll('.local-model-row')]
    expect(rows[0].classList.contains('local-model-row--active')).toBe(false)
    expect(rows[1].classList.contains('local-model-row--active')).toBe(true)
    const radios = host.querySelectorAll<HTMLInputElement>('input[name="piper-provider"]')
    expect(radios[1].checked).toBe(true)
  })

  it('emits the model id when its radio changes', async () => {
    const first = piper('amy', 'Amy')
    const second = piper('giga', 'Giga')
    const { host, select } = await mountCard({ providers: [first, second] })

    host.querySelectorAll<HTMLInputElement>('input[name="piper-provider"]')[1].click()
    await flush()

    expect(select).toHaveBeenCalledTimes(1)
    expect(select).toHaveBeenCalledWith(second.id)
  })

  it('shows loading, ready and per-model error states inline', async () => {
    const ready = piper('amy', 'Amy')
    const loading = piper('giga', 'Giga')
    const failed = piper('irina', 'Irina')
    const errorText = 'Failed to select the Piper model'
    const { host } = await mountCard({
      providers: [ready, loading, failed],
      loading: { [loading.id]: true },
      errors: { [failed.id]: errorText },
    })

    const rows = [...host.querySelectorAll('.local-model-row')]
    expect(rows[0].textContent).toContain('Ready')
    expect(rows[0].querySelector('.local-model-status--ready')).not.toBeNull()
    expect(rows[1].textContent).toContain('Loading…')
    expect(rows[1].querySelector('.local-model-status--loading')).not.toBeNull()
    expect(rows[1].querySelector('.ui-spin')).not.toBeNull()
    expect(rows[2].textContent).toContain('Loading error')
    expect(rows[2].querySelector('.local-model-status--error')).not.toBeNull()

    const message = host.querySelector('.local-model-message--error')
    expect(message).not.toBeNull()
    expect(message?.getAttribute('role')).toBe('alert')
    expect(message?.textContent).toContain(errorText)
  })

  it('does not add an empty indent where the header radio would be', async () => {
    const { host } = await mountCard({ providers: [piper('amy', 'Amy')] })

    const header = host.querySelector('.card-header')!
    expect(header.querySelector('input')).toBeNull()
    expect(header.firstElementChild?.classList.contains('provider-icon')).toBe(true)
  })

  it('renders an explicit empty state and an accessible header refresh control', async () => {
    const { host } = await mountCard({ providers: [] })

    expect(host.querySelector('.piper-empty')).not.toBeNull()
    expect(host.textContent).toContain('No Piper models found.')
    expect(host.textContent).toContain('Add a model to the models/piper folder and refresh the list.')
    expect(host.querySelector('.local-model-list')).toBeNull()
    expect(host.querySelectorAll('.local-model-row')).toHaveLength(0)

    const refresh = refreshButton(host)
    expect(host.querySelector('.header-actions .piper-refresh-button')).not.toBeNull()
    expect(refresh.getAttribute('title')).toBeTruthy()
    expect(refresh.getAttribute('aria-label')).toBeTruthy()
    expect(refresh.disabled).toBe(false)
  })

  it('disables and spins the refresh control while rescanning, then hands back the snapshot', async () => {
    const pending = deferred<TtsProviderInfoDto[]>()
    invokeMock.mockReturnValue(pending.promise)
    const { host, refreshed } = await mountCard({ providers: [] })

    refreshButton(host).click()
    await flush()

    expect(invokeMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).toHaveBeenCalledWith('refresh_piper_models')
    expect(refreshButton(host).disabled).toBe(true)
    expect(refreshButton(host).querySelector('.ui-spin')).not.toBeNull()
    // An empty list keeps the loading hint while the scan runs.
    expect(host.textContent).toContain('Loading Piper models…')
    expect(host.querySelector('.piper-empty')).toBeNull()

    const discovered = piper('amy', 'Amy')
    pending.resolve([discovered])
    await flush()

    expect(refreshed).toHaveBeenCalledTimes(1)
    expect(refreshed).toHaveBeenCalledWith([discovered])
    expect(refreshButton(host).disabled).toBe(false)
    expect(refreshButton(host).querySelector('.ui-spin')).toBeNull()
  })

  it('reports a failed rescan and retries from the error message', async () => {
    invokeMock.mockRejectedValueOnce(new Error('scan failed'))
    const { host, refreshed } = await mountCard({ providers: [piper('amy', 'Amy')] })

    refreshButton(host).click()
    await flush()

    const alert = host.querySelector('.local-model-message--error[role="alert"]')
    expect(alert).not.toBeNull()
    expect(alert?.textContent).toContain('Could not load or refresh Piper models')
    // A failed rescan must not hide the models that are already known.
    expect(host.querySelectorAll('.local-model-row')).toHaveLength(1)
    expect(refreshed).not.toHaveBeenCalled()
    expect(refreshButton(host).disabled).toBe(false)

    const discovered = piper('giga', 'Giga')
    invokeMock.mockResolvedValueOnce([discovered])
    alert!.querySelector<HTMLButtonElement>('button')!.click()
    await flush()

    expect(invokeMock).toHaveBeenCalledTimes(2)
    expect(refreshed).toHaveBeenCalledWith([discovered])
    expect(host.querySelector('.local-model-message--error')).toBeNull()
  })

  it('ignores a repeated click while a rescan is already running', async () => {
    const pending = deferred<TtsProviderInfoDto[]>()
    invokeMock.mockReturnValue(pending.promise)
    const { host } = await mountCard({ providers: [] })

    refreshButton(host).click()
    await flush()
    refreshButton(host).click()
    pending.resolve([])
    await flush()

    expect(invokeMock).toHaveBeenCalledTimes(1)
  })

  // ── ROADMAP-146: per-model synthesis settings block ──

  function settingsBlock(host: HTMLElement) {
    return host.querySelector<HTMLElement>('.piper-model-settings')
  }

  function splitCheckbox(host: HTMLElement) {
    return host.querySelector<HTMLInputElement>('input[name="piper-sentence-split"]')!
  }

  function pauseInput(host: HTMLElement) {
    return host.querySelector<HTMLInputElement>('#piper-pause-input')!
  }

  async function fireChange(input: HTMLInputElement) {
    input.dispatchEvent(new Event('change'))
    await flush()
  }

  it('shows one compact settings block for the selected model with its stored values', async () => {
    const amy = piper('amy', 'Amy')
    const giga = piper('giga', 'Giga')
    const { host, setProps } = await mountCard({
      providers: [amy, giga],
      activeId: amy.id,
      modelSettings: {
        [amy.id]: { sentence_split: false, pause_ms: 250 },
        [giga.id]: { sentence_split: true, pause_ms: 700 },
      },
    })

    const block = settingsBlock(host)
    expect(block).not.toBeNull()
    expect(block?.textContent).toContain('Synthesis settings')
    expect(block?.textContent).toContain('Amy')
    expect(splitCheckbox(host).checked).toBe(false)
    expect(pauseInput(host).value).toBe('250')
    expect(pauseInput(host).disabled).toBe(true)
    expect(splitCheckbox(host).disabled).toBe(false)

    // Switching models shows that model's own stored values.
    setProps({ activeId: giga.id })
    await flush()
    expect(settingsBlock(host)?.textContent).toContain('Giga')
    expect(splitCheckbox(host).checked).toBe(true)
    expect(pauseInput(host).value).toBe('700')
    expect(pauseInput(host).disabled).toBe(false)
  })

  it('hides the block without a selection and when the selected model is missing from the list', async () => {
    const amy = piper('amy', 'Amy')
    const { host, setProps } = await mountCard({
      providers: [amy],
      activeId: amy.id,
      modelSettings: { [amy.id]: { sentence_split: true, pause_ms: 10 } },
    })
    expect(settingsBlock(host)).not.toBeNull()

    setProps({ activeId: null })
    await flush()
    expect(settingsBlock(host)).toBeNull()

    setProps({ activeId: 'local-piper:vanished' })
    await flush()
    expect(settingsBlock(host)).toBeNull()
  })

  it('falls back to the agreed defaults when the model has no stored record', async () => {
    const amy = piper('amy', 'Amy')
    const { host } = await mountCard({ providers: [amy], activeId: amy.id })
    expect(splitCheckbox(host).checked).toBe(true)
    expect(pauseInput(host).value).toBe('0')
    expect(pauseInput(host).disabled).toBe(false)
  })

  it('saves the split toggle with the provider id and keeps the pause value', async () => {
    const amy = piper('amy', 'Amy')
    const { host } = await mountCard({
      providers: [amy],
      activeId: amy.id,
      modelSettings: { [amy.id]: { sentence_split: false, pause_ms: 250 } },
    })

    invokeMock.mockResolvedValueOnce(undefined)
    splitCheckbox(host).click()
    await flush()

    expect(invokeMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).toHaveBeenCalledWith('set_piper_model_synthesis_settings', {
      providerId: amy.id,
      sentenceSplit: true,
      pauseMs: 250,
    })
    expect(splitCheckbox(host).checked).toBe(true)
    expect(pauseInput(host).disabled).toBe(false)
    expect(pauseInput(host).value).toBe('250')
  })

  it('keeps the pause value editable-only-when-split and clamps manual entry before saving', async () => {
    const amy = piper('amy', 'Amy')
    const { host } = await mountCard({ providers: [amy], activeId: amy.id })

    pauseInput(host).value = '1500'
    await fireChange(pauseInput(host))
    expect(invokeMock).toHaveBeenCalledWith('set_piper_model_synthesis_settings', {
      providerId: amy.id,
      sentenceSplit: true,
      pauseMs: 1000,
    })
    expect(pauseInput(host).value).toBe('1000')
  })

  it('reports a failed settings save with a retry that re-sends the same values', async () => {
    const amy = piper('amy', 'Amy')
    const { host } = await mountCard({ providers: [amy], activeId: amy.id })

    invokeMock.mockRejectedValueOnce(new Error('disk full'))
    splitCheckbox(host).click()
    await flush()

    expect(invokeMock).toHaveBeenCalledTimes(1)
    const alert = host.querySelector<HTMLElement>('.piper-settings-error[role="alert"]')
    expect(alert).not.toBeNull()
    expect(alert?.textContent).toContain('Could not save Piper model settings')
    // Attempted values stay visible while the error is shown.
    expect(splitCheckbox(host).checked).toBe(false)

    invokeMock.mockResolvedValueOnce(undefined)
    alert!.querySelector<HTMLButtonElement>('button')!.click()
    await flush()

    expect(invokeMock).toHaveBeenCalledTimes(2)
    expect(invokeMock).toHaveBeenLastCalledWith('set_piper_model_synthesis_settings', {
      providerId: amy.id,
      sentenceSplit: false,
      pauseMs: 0,
    })
    expect(host.querySelector('.piper-settings-error')).toBeNull()
  })

  it('does not roll back an in-flight edit when an older settings snapshot arrives', async () => {
    const amy = piper('amy', 'Amy')
    const saved: PiperModelSettingsDto = { sentence_split: true, pause_ms: 0 }
    const { host, setProps } = await mountCard({
      providers: [amy],
      activeId: amy.id,
      modelSettings: { [amy.id]: { ...saved } },
    })

    const pending = deferred<void>()
    invokeMock.mockReturnValue(pending.promise)
    splitCheckbox(host).click()
    await flush()
    expect(splitCheckbox(host).checked).toBe(false)

    // The parent reload still carries the older snapshot while the save is
    // in flight; it must not flip the locally edited control back.
    setProps({ modelSettings: { [amy.id]: { ...saved } } })
    await flush()
    expect(splitCheckbox(host).checked).toBe(false)

    pending.resolve()
    await flush()
    expect(invokeMock).toHaveBeenCalledWith('set_piper_model_synthesis_settings', {
      providerId: amy.id,
      sentenceSplit: false,
      pauseMs: 0,
    })
  })

  it('adopts the canonical snapshot once it catches up, then follows external changes', async () => {
    const amy = piper('amy', 'Amy')
    const { host, setProps } = await mountCard({
      providers: [amy],
      activeId: amy.id,
      modelSettings: { [amy.id]: { sentence_split: true, pause_ms: 0 } },
    })

    invokeMock.mockResolvedValue(undefined)
    splitCheckbox(host).click()
    await flush()
    expect(splitCheckbox(host).checked).toBe(false)

    // The post-save reload arrives with exactly the saved values: adopt and
    // drop the local command marker.
    setProps({ modelSettings: { [amy.id]: { sentence_split: false, pause_ms: 0 } } })
    await flush()
    expect(splitCheckbox(host).checked).toBe(false)

    // A later external change (e.g. another window) is adopted again.
    setProps({ modelSettings: { [amy.id]: { sentence_split: true, pause_ms: 500 } } })
    await flush()
    expect(splitCheckbox(host).checked).toBe(true)
    expect(pauseInput(host).value).toBe('500')
  })

  it('buffers an edit made while a save is in flight and sends only the newest value', async () => {
    const amy = piper('amy', 'Amy')
    const { host } = await mountCard({
      providers: [amy],
      activeId: amy.id,
      modelSettings: { [amy.id]: { sentence_split: true, pause_ms: 0 } },
    })

    const pending = deferred<void>()
    invokeMock.mockReturnValueOnce(pending.promise)
    splitCheckbox(host).click()
    await flush()
    expect(invokeMock).toHaveBeenCalledTimes(1)

    // Second edit while the first request is still running: no parallel save.
    pauseInput(host).value = '300'
    await fireChange(pauseInput(host))
    expect(invokeMock).toHaveBeenCalledTimes(1)
    expect(pauseInput(host).value).toBe('300')

    pending.resolve()
    await flush()
    expect(invokeMock).toHaveBeenCalledTimes(2)
    expect(invokeMock).toHaveBeenLastCalledWith('set_piper_model_synthesis_settings', {
      providerId: amy.id,
      sentenceSplit: false,
      pauseMs: 300,
    })
  })
})

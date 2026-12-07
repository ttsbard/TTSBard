// @vitest-environment jsdom
// ROADMAP-147 stage 4: the form is a permanently docked compact row (collapsed
// by default) with an expandable settings block. These tests pin the public
// behavior: statuses, probe rules, auto-expand and save semantics.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, defineComponent, h, nextTick, shallowRef } from 'vue'

const { invokeMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(async () => () => {}),
}))

vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))
vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }))

import TtsFallbackForm from './TtsFallbackForm.vue'
import { fallbackStateFixture } from '../../test-utils/ttsFallback'
import { i18n, t } from '../../i18n'
import { withLocale } from '../../test-utils/i18n'
import type { TtsFallbackStateDto } from '../../ipc/ttsFallback'

const mounted: Array<{ unmount(): void }> = []

async function flush() {
  await Promise.resolve()
  await nextTick()
  await new Promise(resolve => setTimeout(resolve, 0))
  await nextTick()
}

interface Harness {
  host: HTMLElement
  saveSpy: ReturnType<typeof vi.fn>
  probeSpy: ReturnType<typeof vi.fn>
  retrySpy: ReturnType<typeof vi.fn>
}

async function mountForm(props: {
  state?: TtsFallbackStateDto | null
  primaryKind?: string | null
  loading?: boolean
  saving?: boolean
  probing?: boolean
  error?: string | null
}): Promise<Harness> {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const saveSpy = vi.fn()
  const probeSpy = vi.fn()
  const retrySpy = vi.fn()
  const app = createApp(defineComponent({
    render: () => h(TtsFallbackForm, {
      state: props.state ?? null,
      primaryKind: props.primaryKind ?? null,
      loading: props.loading ?? false,
      saving: props.saving ?? false,
      probing: props.probing ?? false,
      error: props.error ?? null,
      onSave: saveSpy,
      onProbe: probeSpy,
      onRetry: retrySpy,
    }),
  }))
  // i18n is imported for its side effect; mount directly.
  app.mount(host)
  mounted.push({
    unmount() {
      app.unmount()
      host.remove()
    },
  })
  await flush()
  return { host, saveSpy, probeSpy, retrySpy }
}

function providerSelect(host: HTMLElement): HTMLSelectElement {
  // Class selector: jsdom's id-indexed query misbehaves when several forms
  // are mounted at once (this file keeps previous cases attached).
  return host.querySelector('.tts-fallback-provider-select') as HTMLSelectElement
}

function enabledCheckbox(host: HTMLElement): HTMLInputElement {
  return host.querySelector('input[name="tts-fallback-enabled"]') as HTMLInputElement
}

function disclosure(host: HTMLElement): HTMLButtonElement {
  return host.querySelector('.tts-fallback-disclosure') as HTMLButtonElement
}

async function expand(host: HTMLElement): Promise<void> {
  disclosure(host).click()
  await flush()
}

function fields(host: HTMLElement): HTMLElement | null {
  // Class selector: jsdom's id-indexed query misbehaves when several forms
  // are mounted at once (this file keeps previous cases attached).
  return host.querySelector('.tts-fallback-fields')
}

function rowStatus(host: HTMLElement): HTMLElement | null {
  return host.querySelector('[role="status"]')
}

function setStatus(host: HTMLElement, text: string): HTMLElement | null {
  const statuses = [...host.querySelectorAll<HTMLElement>('[role="status"]')]
  return statuses.find(node => node.textContent?.includes(text)) ?? null
}

function changeValue(element: HTMLInputElement | HTMLSelectElement, value: string): void {
  element.value = value
  element.dispatchEvent(new Event('change'))
}

beforeEach(() => {
  invokeMock.mockReset()
  listenMock.mockReset().mockResolvedValue(() => {})
})

afterEach(() => {
  for (const item of mounted.splice(0)) item.unmount()
})

describe('TtsFallbackForm compact row (stage 4)', () => {
  it('shows the loading hint in the row before the first state arrives', async () => {
    const { host } = await mountForm({ state: null, loading: true })
    expect(rowStatus(host)?.textContent).toContain('Loading the fallback state…')
    expect(providerSelect(host)).toBeNull()
    // No backend snapshot: nothing to switch or expand yet.
    expect(enabledCheckbox(host)).toBeNull()
    expect(disclosure(host)).toBeNull()
  })

  it('shows the unavailable hint without backend state', async () => {
    const { host } = await mountForm({ state: null })
    expect(rowStatus(host)?.textContent).toContain('The fallback state is unavailable.')
  })

  it('renders the collapsed row with accessible controls and no fields', async () => {
    const { host } = await mountForm({ state: fallbackStateFixture() })
    const toggle = enabledCheckbox(host)
    expect(toggle.getAttribute('role')).toBe('switch')
    expect(toggle.getAttribute('aria-label')).toBe(t('tts.fallback.enabled'))
    expect(toggle.checked).toBe(true)
    const expander = disclosure(host)
    expect(expander.getAttribute('aria-expanded')).toBe('false')
    expect(expander.getAttribute('aria-controls')).toBe('tts-fallback-fields')
    expect(expander.getAttribute('aria-label')).toBe(t('tts.fallback.disclosure'))
    expect(expander.hasAttribute('title')).toBe(false)
    expect(toggle.compareDocumentPosition(expander) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(expander.textContent).toContain('▶')
    // Collapsed by default: settings fields are not rendered.
    expect(fields(host)).toBeNull()
    expect(providerSelect(host)).toBeNull()
    // The ready reserve is named in the row (engine-labelled); the steady
    // state summarizes in one line with the full value in the title.
    const status = rowStatus(host)
    expect(status?.textContent).toContain('Pocket TTS — Shtorm RU v2 Fast — Shtorm')
    expect(status?.classList.contains('tts-fallback-row-status--steady')).toBe(true)
    expect(status?.getAttribute('title')).toBe('Pocket TTS — Shtorm RU v2 Fast — Shtorm')
    // No штатный статус paragraph and no probe in the armed-idle state.
    expect(host.querySelector('.tts-fallback-primary')).toBeNull()
    expect(host.querySelector('.tts-fallback-probe')).toBeNull()
  })

  it('expands the settings via the disclosure and collapses back without losing values', async () => {
    const { host } = await mountForm({ state: fallbackStateFixture() })
    await expand(host)
    expect(disclosure(host).getAttribute('aria-expanded')).toBe('true')
    expect(disclosure(host).textContent).toContain('▼')
    expect(fields(host)).not.toBeNull()
    expect(host.querySelector('label[for="tts-fallback-provider"]')).not.toBeNull()
    expect(host.querySelector('label[for="tts-fallback-timeout"]')).not.toBeNull()
    expect(host.querySelector('label[for="tts-fallback-phrases"]')).not.toBeNull()
    expect(host.querySelectorAll('.tts-fallback-number-row input')).toHaveLength(2)
    // Select options carry the engine label for Pocket models.
    const option = [...providerSelect(host).options].find(o => o.value === 'local-pocket:shtorm')!
    expect(option.textContent).toContain('Pocket TTS — Shtorm RU v2 Fast — Shtorm')

    disclosure(host).click()
    await flush()
    expect(fields(host)).toBeNull()

    // Values come from the state, so re-expanding shows the same settings.
    await expand(host)
    expect((host.querySelector('#tts-fallback-timeout') as HTMLInputElement).value).toBe('20')
  })

  it('toggles settings from the row without intercepting the switch', async () => {
    const { host, saveSpy } = await mountForm({ state: fallbackStateFixture() })
    host.querySelector<HTMLElement>('.tts-fallback-row .ui-group-title')!.click()
    await flush()
    expect(fields(host)).not.toBeNull()
    expect(saveSpy).not.toHaveBeenCalled()

    rowStatus(host)!.click()
    await flush()
    expect(fields(host)).toBeNull()

    host.querySelector<HTMLElement>('.tts-fallback-switch-track')!.click()
    await flush()
    expect(saveSpy).toHaveBeenCalledOnce()
    expect(fields(host)).toBeNull()
  })

  it('auto-expands the settings when enabling the mode without a chosen provider', async () => {
    const { host, saveSpy } = await mountForm({
      state: fallbackStateFixture({
        settings: { enabled: false, provider_id: null, timeout_secs: 20, phrase_count: 3 },
        phase: 'disabled',
      }),
    })
    expect(fields(host)).toBeNull()
    enabledCheckbox(host).click()
    await flush()
    expect(saveSpy).toHaveBeenLastCalledWith({ enabled: true })
    expect(fields(host)).not.toBeNull()
  })

  it('shows the reason in the collapsed row and opens settings from its header', async () => {
    const cases: Array<[TtsFallbackStateDto, string]> = [
      [
        fallbackStateFixture({
          settings: { enabled: true, provider_id: null, timeout_secs: 20, phrase_count: 3 },
          phase: 'unconfigured',
        }),
        'Choose a reserve provider',
      ],
      [
        fallbackStateFixture({
          settings: { enabled: true, provider_id: 'gone-provider', timeout_secs: 20, phrase_count: 3 },
          phase: 'unavailable',
        }),
        'no longer available',
      ],
      [
        fallbackStateFixture({
          primary_id: 'silero',
          candidates: [
            { id: 'openai', kind: 'silero', label: 'OpenAI', voice: 'alloy' },
            { id: 'local-pocket:shtorm', kind: 'pocket', label: 'Shtorm', voice: 'Shtorm' },
          ],
          settings: { enabled: true, provider_id: 'openai', timeout_secs: 20, phrase_count: 3 },
          phase: 'same_kind',
        }),
        'the mode is paused',
      ],
    ]
    for (const [state, fragment] of cases) {
      const { host } = await mountForm({ state, primaryKind: 'silero' })
      expect(setStatus(host, fragment), fragment).not.toBeNull()
      expect(fields(host), fragment).toBeNull()
      host.querySelector<HTMLElement>('.tts-fallback-row')!.click()
      await flush()
      expect(fields(host), fragment).not.toBeNull()
      disclosure(host).click()
      await flush()
      expect(fields(host), fragment).toBeNull()
    }
  })

  it('names the saved provider in the unavailable status', async () => {
    const state = fallbackStateFixture({
      settings: { enabled: true, provider_id: 'gone-provider', timeout_secs: 20, phrase_count: 3 },
      phase: 'unavailable',
    })
    const { host } = await mountForm({ state })
    expect(setStatus(host, '(gone-provider)')).not.toBeNull()
  })

  it('marks a pending edit as unsaved next to the error and allows retry', async () => {
    const { host, retrySpy } = await mountForm({
      state: fallbackStateFixture({ settings: { enabled: true, provider_id: 'local-pocket:shtorm', timeout_secs: 20, phrase_count: 3 } }),
      error: 'Could not save the fallback settings',
    })

    await expand(host)
    // No local edit yet: no unsaved marker.
    expect(host.querySelector('.tts-fallback-unsaved')).toBeNull()

    const timeout = host.querySelector('#tts-fallback-timeout') as HTMLInputElement
    changeValue(timeout, '45')
    await flush()
    expect(host.querySelector('.tts-fallback-unsaved')?.textContent).toContain('not saved yet')

    const retry = host.querySelector('[role="alert"] button') as HTMLButtonElement
    retry.click()
    expect(retrySpy).toHaveBeenCalledTimes(1)
  })

  it('lists hidden providers in the select and keeps the selected value', async () => {
    const state = fallbackStateFixture({
      candidates: [
        { id: 'silero', kind: 'silero', label: 'Silero Bot', voice: '' },
        { id: 'openai', kind: 'openai', label: 'OpenAI', voice: 'alloy' },
        { id: 'local-pocket:shtorm', kind: 'pocket', label: 'Shtorm RU v2 Fast', voice: 'Shtorm' },
      ],
    })
    const { host } = await mountForm({ state })
    await expand(host)
    const select = providerSelect(host)
    const values = [...select.options].map(option => option.value)
    expect(values).toContain('openai')
    expect(values).toContain('local-pocket:shtorm')
    expect(select.value).toBe('local-pocket:shtorm')
    expect(select.getAttribute('title')).toBe('Pocket TTS — Shtorm RU v2 Fast — Shtorm')
  })

  it('marks same-kind options and keeps a saved same-kind choice visible but unselectable', async () => {
    const state = fallbackStateFixture({
      primary_id: 'silero',
      candidates: [
        { id: 'openai', kind: 'silero', label: 'OpenAI', voice: 'alloy' },
        { id: 'local-pocket:shtorm', kind: 'pocket', label: 'Shtorm', voice: 'Shtorm' },
      ],
      settings: { enabled: true, provider_id: 'openai', timeout_secs: 20, phrase_count: 3 },
      phase: 'same_kind',
    })
    const { host } = await mountForm({ state, primaryKind: 'silero' })
    await expand(host)
    const select = providerSelect(host)
    const openaiOption = [...select.options].find(option => option.value === 'openai')!
    expect(openaiOption.disabled).toBe(true)
    expect(openaiOption.textContent).toContain('(same kind)')
    expect(select.value).toBe('openai')
    expect(setStatus(host, 'the mode is paused')).not.toBeNull()
  })

  it('keeps a disappeared saved choice visible as missing', async () => {
    const state = fallbackStateFixture({
      settings: { enabled: true, provider_id: 'gone-provider', timeout_secs: 20, phrase_count: 3 },
      phase: 'unavailable',
    })
    const { host } = await mountForm({ state })
    await expand(host)
    const select = providerSelect(host)
    const missing = [...select.options].find(option => option.value === 'gone-provider')!
    expect(missing.disabled).toBe(true)
    expect(missing.textContent).toContain('(unavailable)')
    expect(select.value).toBe('gone-provider')
    expect(setStatus(host, 'no longer available')).not.toBeNull()
  })

  it('saves toggling enabled, provider, timeout and phrase count', async () => {
    const { host, saveSpy } = await mountForm({ state: fallbackStateFixture() })
    await expand(host)

    enabledCheckbox(host).click()
    expect(saveSpy).toHaveBeenLastCalledWith({ enabled: false })

    changeValue(providerSelect(host), 'openai')
    expect(saveSpy).toHaveBeenLastCalledWith({ provider_id: 'openai' })

    const timeout = host.querySelector('#tts-fallback-timeout') as HTMLInputElement
    changeValue(timeout, '45')
    expect(saveSpy).toHaveBeenLastCalledWith({ timeout_secs: 45 })

    const phrases = host.querySelector('#tts-fallback-phrases') as HTMLInputElement
    changeValue(phrases, '7')
    expect(saveSpy).toHaveBeenLastCalledWith({ phrase_count: 7 })

    // Out-of-range values are clamped to the backend-validated bounds.
    changeValue(phrases, '99')
    expect(saveSpy).toHaveBeenLastCalledWith({ phrase_count: 10 })
    changeValue(phrases, '0')
    expect(saveSpy).toHaveBeenLastCalledWith({ phrase_count: 1 })
    changeValue(timeout, 'not-a-number')
    expect(saveSpy).toHaveBeenLastCalledWith({ timeout_secs: 5 })
    changeValue(timeout, '10000')
    expect(saveSpy).toHaveBeenLastCalledWith({ timeout_secs: 600 })
  })

  it('keeps local edits when a stale snapshot arrives and releases them when it catches up', async () => {
    const { host, setState } = await mountReactive(fallbackStateFixture())
    await expand(host)

    const timeout = host.querySelector('#tts-fallback-timeout') as HTMLInputElement
    changeValue(timeout, '45')
    await flush()

    // A stale snapshot with the old value must not roll the edit back.
    setState(fallbackStateFixture())
    await flush()
    expect((host.querySelector('#tts-fallback-timeout') as HTMLInputElement).value).toBe('45')

    // The backend confirming the commanded value releases the pending edit.
    setState(fallbackStateFixture({
      settings: { enabled: true, provider_id: 'local-pocket:shtorm', timeout_secs: 45, phrase_count: 3 },
    }))
    await flush()
    expect((host.querySelector('#tts-fallback-timeout') as HTMLInputElement).value).toBe('45')
    expect((host.querySelector('#tts-fallback-phrases') as HTMLInputElement).value).toBe('3')
  })

  it('shows fallback playback with reason and remaining phrases, plus the probe action', async () => {
    const state = fallbackStateFixture({
      phase: 'fallback',
      remaining: 2,
      reason: 'primary_timeout',
      active_provider_id: 'local-pocket:shtorm',
    })
    const { host, probeSpy } = await mountForm({ state })

    // The row status is a compact chip: state and counter on one line, the
    // full reason in the title only.
    const status = rowStatus(host)
    expect(status?.classList.contains('tts-fallback-chip')).toBe(true)
    expect(status?.textContent).toContain('Reserve active')
    expect(status?.textContent).toContain('2 phrases left')
    expect(status?.title).toBe('The primary attempt ran out of wait time.')
    expect(status?.classList.contains('tts-fallback-row-status--steady')).toBe(false)

    const probe = host.querySelector('.tts-fallback-probe') as HTMLButtonElement
    expect(probe.disabled).toBe(false)
    expect(probe.getAttribute('aria-label')).toBe('Try primary')
    expect(probe.title).toBe(
      'On the next synthesis we try the primary first. If it does not answer, the reserve takes over.',
    )
    probe.click()
    expect(probeSpy).toHaveBeenCalledTimes(1)

    // Expanding adds the fields only: the status is not duplicated.
    await expand(host)
    expect(host.querySelectorAll('[role="status"]')).toHaveLength(1)
    expect(host.querySelector('.tts-fallback-reason')).toBeNull()
    expect(host.querySelectorAll('.tts-fallback-status')).toHaveLength(0)
  })

  it('replaces the probe with the zero-remaining message', async () => {
    const state = fallbackStateFixture({
      phase: 'fallback',
      remaining: 0,
      reason: 'primary_failed',
      active_provider_id: 'local-pocket:shtorm',
    })
    const { host } = await mountForm({ state })
    expect(host.querySelector('.tts-fallback-probe')).toBeNull()
    // The counter is not shown; the message sits in the chip title.
    const status = rowStatus(host)
    expect(status?.title).toContain('The primary will be checked on the next synthesis.')
    expect(status?.textContent).not.toContain('phrases left')
  })

  it('shows the text-error reason without a counter or probe', async () => {
    const state = fallbackStateFixture({
      phase: 'fallback',
      remaining: 3,
      reason: 'text_error',
      active_provider_id: 'local-pocket:shtorm',
    })
    const { host } = await mountForm({ state })
    // Short chip, reason in the title, no counter: the countdown was not spent.
    const status = rowStatus(host)
    expect(status?.textContent).toContain('Phrase via reserve')
    expect(status?.title).toContain('rejected this text')
    expect(status?.textContent).not.toContain('phrases left')
    expect(status?.textContent).not.toContain('countdown')
    expect(host.querySelector('.tts-fallback-probe')).toBeNull()
    await expand(host)
    expect(host.querySelectorAll('[role="status"]')).toHaveLength(1)
  })

  it('surfaces an unknown machine reason verbatim', async () => {
    const state = fallbackStateFixture({
      phase: 'fallback',
      remaining: 1,
      reason: 'future_reason_key',
      active_provider_id: 'openai',
    })
    const { host } = await mountForm({ state })
    expect(rowStatus(host)?.title).toContain('future_reason_key')
  })

  it('reports probing without a probe button or counter', async () => {
    const state = fallbackStateFixture({ phase: 'probing', remaining: 3 })
    const { host, probeSpy } = await mountForm({ state })
    expect(setStatus(host, 'Checking the primary')).not.toBeNull()
    // «Проверяем основной» is shown without the remaining counter.
    expect(setStatus(host, 'phrases left')).toBeNull()
    expect(host.querySelector('.tts-fallback-probe')).toBeNull()
    // The probe stays out of reach while the backend check is in flight.
    expect(probeSpy).not.toHaveBeenCalled()
  })

  it('renders the error with retry and emits retry', async () => {
    const { host, retrySpy } = await mountForm({
      state: fallbackStateFixture(),
      error: 'Could not save the fallback settings',
    })
    const alert = host.querySelector('[role="alert"]')!
    expect(alert.textContent).toContain('Could not save the fallback settings')
    const retry = host.querySelector('[role="alert"] button') as HTMLButtonElement
    retry.click()
    expect(retrySpy).toHaveBeenCalledTimes(1)
  })

  it('shows the pluralized remaining count in Russian', async () => {
    const state = fallbackStateFixture({ phase: 'fallback', remaining: 2, active_provider_id: 'local-pocket:shtorm' })
    const { host } = await mountForm({ state })
    // The English catalog is active in tests; the RU forms are pinned below.
    expect(host.textContent).toContain('2 phrases left')
  })

  it('pluralizes the RU remaining message with the shared Slavic rule', () => {
    i18n.global.setLocaleMessage('ru', {
      'tts.fallback.remaining': 'осталась {n} фраза | осталось {n} фразы | осталось {n} фраз',
    })
    withLocale('ru', () => {
      expect(t('tts.fallback.remaining', 0)).toBe('осталось 0 фраз')
      expect(t('tts.fallback.remaining', 1)).toBe('осталась 1 фраза')
      expect(t('tts.fallback.remaining', 2)).toBe('осталось 2 фразы')
      expect(t('tts.fallback.remaining', 5)).toBe('осталось 5 фраз')
      expect(t('tts.fallback.remaining', 12)).toBe('осталось 12 фраз')
      expect(t('tts.fallback.remaining', 21)).toBe('осталась 21 фраза')
    })
  })
})

async function mountReactive(initial: TtsFallbackStateDto): Promise<{
  host: HTMLElement
  setState: (next: TtsFallbackStateDto) => Promise<void>
}> {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const saveSpy = vi.fn()
  const stateRef = shallowRef<TtsFallbackStateDto>(initial)
  const app = createApp(defineComponent({
    setup() {
      return () => h(TtsFallbackForm, {
        state: stateRef.value,
        onSave: saveSpy,
      })
    },
  }))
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
    setState: async (next: TtsFallbackStateDto) => {
      stateRef.value = next
      await flush()
    },
  }
}

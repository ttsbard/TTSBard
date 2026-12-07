// @vitest-environment jsdom
import { afterAll, beforeAll, afterEach, describe, expect, it, vi } from 'vitest'
import { createApp, defineComponent, h, nextTick, reactive } from 'vue'

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))

import TelegramAuthModal from './TelegramAuthModal.vue'
import { useTelegramAuth, TELEGRAM_AUTH_KEY } from '../composables/useTelegramAuth'

// jsdom reports `offsetParent === null`, which useModalFocus reads as
// "hidden from layout". Give the visibility check a truthy offsetParent so
// the focus trap judges focusability from real attributes instead.
const jsdomOffsetParent = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetParent')

beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'offsetParent', {
    configurable: true,
    get(this: HTMLElement) {
      return document.body
    },
  })
})

afterAll(() => {
  if (jsdomOffsetParent) {
    Object.defineProperty(HTMLElement.prototype, 'offsetParent', jsdomOffsetParent)
  } else {
    delete (HTMLElement.prototype as { offsetParent?: unknown }).offsetParent
  }
})

// jsdom never moves focus out of an element that turns disabled; real browsers
// do this immediately when the attribute lands.
function simulateDisabledFocusLoss(): void {
  const active = document.activeElement
  if (active instanceof HTMLInputElement || active instanceof HTMLButtonElement) {
    if (active.disabled) active.blur()
  }
}

// Native Enter both fires keypress and activates the focused button; jsdom
// does not synthesize the click, so emulate that default action explicitly.
function pressEnter(): void {
  const active = document.activeElement
  if (!(active instanceof HTMLElement)) throw new Error('nothing is focused')
  active.dispatchEvent(new KeyboardEvent('keypress', { key: 'Enter', bubbles: true }))
  if (active instanceof HTMLButtonElement) active.click()
}

function inputById(id: string): HTMLInputElement {
  const el = document.getElementById(id)
  if (!(el instanceof HTMLInputElement)) throw new Error(`missing input #${id}`)
  return el
}

function typeValue(input: HTMLInputElement, value: string): void {
  input.value = value
  input.dispatchEvent(new Event('input'))
}

async function flush() {
  await Promise.resolve()
  await nextTick()
  await new Promise(resolve => setTimeout(resolve, 0))
  await nextTick()
}

const mounted: Array<() => void> = []

function pendingSignIn() {
  let resolve!: (outcome: string) => void
  const promise = new Promise<string>(resolveOutcome => { resolve = resolveOutcome })
  return { promise, resolve }
}

// Mounts the modal with a real useTelegramAuth instance. telegram_sign_in is
// parked on a deferred promise so the in-flight focus behaviour is observable.
async function mountModal() {
  invokeMock.mockReset()
  const pending = pendingSignIn()
  invokeMock.mockImplementation((cmd: string) => {
    if (cmd === 'telegram_sign_in') return pending.promise
    if (cmd === 'telegram_disconnect') return Promise.resolve()
    return Promise.resolve(null)
  })

  const auth = useTelegramAuth()
  const host = document.createElement('div')
  document.body.appendChild(host)
  const modalProps = reactive({ modelValue: true })
  const emitted: boolean[] = []
  const app = createApp(defineComponent({
    render: () => h(TelegramAuthModal, {
      modelValue: modalProps.modelValue,
      'onUpdate:modelValue': (value: boolean) => {
        emitted.push(value)
        modalProps.modelValue = value
      },
    }),
  }))
  app.provide(TELEGRAM_AUTH_KEY, auth)
  app.mount(host)
  mounted.push(() => {
    app.unmount()
    host.remove()
  })
  await flush()
  return { auth, emitted, pending }
}

// Walks the composable to `code_required` after mount so the modal's
// `watch(state)` remembers the code step, then focuses the code field.
async function showCodeStep(auth: ReturnType<typeof useTelegramAuth>): Promise<HTMLInputElement> {
  auth.state.value = 'code_required'
  await flush()
  const codeInput = inputById('code')
  codeInput.focus()
  return codeInput
}

function signInCalls(): number {
  return invokeMock.mock.calls.filter(([cmd]) => cmd === 'telegram_sign_in').length
}

function disconnectCalls(): number {
  return invokeMock.mock.calls.filter(([cmd]) => cmd === 'telegram_disconnect').length
}

afterEach(() => {
  for (const unmount of mounted.splice(0)) unmount()
})

describe('TelegramAuthModal focus flow', () => {
  // Regression: while sign-in is in flight the code field must stay focused
  // (read-only, not disabled) so a repeated Enter cannot land on the close
  // button and cancel the whole connection.
  it.each(['enter' as const, 'button' as const])('keeps focus during a pending sign-in submitted via %s and moves to 2FA', async (via) => {
    const { auth, pending } = await mountModal()
    const code = await showCodeStep(auth)
    typeValue(code, '12345')

    if (via === 'enter') {
      code.focus()
      pressEnter()
    } else {
      const submit = document.querySelector<HTMLButtonElement>('.auth-actions .submit-button')
      if (!submit) throw new Error('missing submit button')
      submit.focus()
      pressEnter()
    }

    expect(signInCalls()).toBe(1)
    expect(auth.isLoading.value).toBe(true)

    await nextTick()
    simulateDisabledFocusLoss()
    await flush()

    expect(document.activeElement).toBe(code)
    expect(code.readOnly).toBe(true)

    pressEnter() // repeated Enter during the pending check must be a no-op
    expect(signInCalls()).toBe(1)
    expect(disconnectCalls()).toBe(0)
    expect(document.querySelector('.modal-container')?.isConnected).toBe(true)
    expect(document.activeElement).toBe(code)

    pending.resolve('PasswordRequired')
    await flush()
    expect(document.getElementById('code')).toBeNull()
    const password = inputById('tg-password')
    expect(document.activeElement).toBe(password)
    expect(password.readOnly).toBe(false)
  })

  it('closes the dialog explicitly during a pending request and drops the stale result', async () => {
    const { auth, emitted, pending } = await mountModal()
    const code = await showCodeStep(auth)
    typeValue(code, '99999')
    code.focus()
    pressEnter()
    expect(signInCalls()).toBe(1)

    await nextTick()
    simulateDisabledFocusLoss()
    await flush()

    const close = document.querySelector<HTMLButtonElement>('.close-button')
    if (!close) throw new Error('missing close button')
    expect(close.disabled).toBe(false)
    close.click()
    await flush()

    expect(disconnectCalls()).toBe(1)
    expect(emitted).toEqual([false])
    expect(document.querySelector('.modal-container')).toBeNull()

    pending.resolve('PasswordRequired') // stale late answer must change nothing
    await flush()
    expect(auth.state.value).toBe('idle')
    expect(emitted).toEqual([false])
    expect(document.querySelector('.modal-container')).toBeNull()
  })
})

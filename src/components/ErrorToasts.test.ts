// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { nextTick, createApp, h } from 'vue'
import ErrorToasts from './ErrorToasts.vue'
import { useErrorHandler } from '../composables/useErrorHandler'

class MockResizeObserver {
  static instances: MockResizeObserver[] = []
  callback: ResizeObserverCallback
  disconnected = false

  constructor(callback: ResizeObserverCallback) {
    this.callback = callback
    MockResizeObserver.instances.push(this)
  }

  observe(): void {}
  unobserve(): void {}
  disconnect(): void {
    this.disconnected = true
  }
}

// Fake client rect for (left..right) on a visual line at y = line * 20.
interface FakeRect {
  left: number
  right: number
  top: number
  bottom: number
}

function makeRect(left: number, right: number, line = 0): FakeRect {
  return { left, right, top: line * 20, bottom: line * 20 + 19 }
}

/** Mount helper: raw createApp (no @vue/test-utils) into a live document body. */
function mountToasts() {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const app = createApp({ render: () => h(ErrorToasts) })
  app.mount(host)
  return {
    container: () => document.body.querySelector('.error-toasts-container') as HTMLElement,
    realToasts: () => Array.from(
      document.body.querySelectorAll('.error-toast'),
    ).filter((el) => !el.closest('.error-toast-measure')) as HTMLElement[],
    unmount: () => {
      app.unmount()
      host.remove()
    },
  }
}

describe('ErrorToasts width fitting', () => {
  let createRangeSpy: ReturnType<typeof vi.spyOn> | null = null
  let getRectSpy: ReturnType<typeof vi.spyOn> | null = null

  beforeEach(() => {
    MockResizeObserver.instances = []
    vi.stubGlobal('ResizeObserver', MockResizeObserver)
    useErrorHandler().clearAllErrors()
  })

  afterEach(() => {
    createRangeSpy?.mockRestore()
    createRangeSpy = null
    getRectSpy?.mockRestore()
    getRectSpy = null
    vi.unstubAllGlobals()
    document.body.innerHTML = ''
  })

  function stubLayout(options: { containerWidth: number; lineRects: FakeRect[]; messageBoxWidth?: number }) {
    const { containerWidth, lineRects } = options
    const messageBoxWidth = options.messageBoxWidth ?? containerWidth - 76
    getRectSpy = vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
      if (this.classList.contains('error-toasts-container')) return { width: containerWidth } as DOMRect
      if (this.classList.contains('toast-message') && this.closest('.error-toast-measure')) {
        return { width: messageBoxWidth } as DOMRect
      }
      return { width: 0 } as DOMRect
    })
    createRangeSpy = vi.spyOn(document, 'createRange').mockImplementation(() => ({
      selectNodeContents: () => undefined,
      getClientRects: () => lineRects,
    } as unknown as Range))
  }

  it('applies the fitted max-width to a wrapped toast before it becomes visible', async () => {
    // 480px cap with a 404px message box (76px chrome): the first visual line
    // arrives as two fragmented client rects that must merge to 300 -> 376px.
    stubLayout({ containerWidth: 500, lineRects: [makeRect(0, 150, 0), makeRect(140, 300, 0), makeRect(0, 250, 1)], messageBoxWidth: 404 })
    const harness = mountToasts()

    const { showError } = useErrorHandler()
    showError('первая строка тоста довольно длинная, а вторая короче')
    await nextTick()

    const toasts = harness.realToasts()
    expect(toasts).toHaveLength(1)
    expect(toasts[0].style.maxWidth).toBe('376px')
    harness.unmount()
  })

  it('keeps the adaptive width when measurement is unavailable', async () => {
    createRangeSpy = vi.spyOn(document, 'createRange').mockImplementation(() => {
      throw new Error('no range support')
    })
    const harness = mountToasts()

    const { showError } = useErrorHandler()
    showError('любой текст')
    await nextTick()

    const toasts = harness.realToasts()
    expect(toasts).toHaveLength(1)
    expect(toasts[0].style.maxWidth).toBe('')
    harness.unmount()
  })

  it('renders a hidden clone measurer inside the container', () => {
    stubLayout({ containerWidth: 500, lineRects: [makeRect(0, 120, 0)] })
    const harness = mountToasts()

    const clone = document.body.querySelector('.error-toast-measure') as HTMLElement | null
    expect(clone).not.toBeNull()
    expect(clone?.getAttribute('aria-hidden')).toBe('true')
    // The clone is not a real toast and never carries the click-to-dismiss.
    expect(clone?.querySelectorAll('.ui-notice-close')).toHaveLength(1)
    expect(harness.realToasts()).toHaveLength(0)
    harness.unmount()
  })

  it('disconnects both observers on unmount', () => {
    stubLayout({ containerWidth: 500, lineRects: [] })
    const harness = mountToasts()
    expect(MockResizeObserver.instances).toHaveLength(2)
    harness.unmount()
    expect(MockResizeObserver.instances.every((instance) => instance.disconnected)).toBe(true)
  })

  it('keeps per-toast fits independent in a stack', async () => {
    stubLayout({ containerWidth: 500, lineRects: [makeRect(0, 300, 0), makeRect(0, 250, 1)], messageBoxWidth: 404 })
    const harness = mountToasts()

    const { showError } = useErrorHandler()
    showError('многострочное сообщение тоста, которое переносится на две строки')
    await nextTick()
    // Second toast: a short single line keeps the adaptive width. The clone's
    // span text tells the fake range which toast is measured, so the refit of
    // the first toast keeps its own lines.
    createRangeSpy?.mockImplementation(() => ({
      selectNodeContents: () => undefined,
      getClientRects: () => {
        const text = (document.querySelector('.error-toast-measure .toast-message') as HTMLElement | null)?.textContent ?? ''
        return text.includes('короткий') ? [makeRect(0, 120, 0)] : [makeRect(0, 300, 0), makeRect(0, 250, 1)]
      },
    } as unknown as Range))
    showError('короткий')
    await nextTick()

    const toasts = harness.realToasts()
    expect(toasts).toHaveLength(2)
    expect(toasts[0].style.maxWidth).toBe('376px')
    expect(toasts[1].style.maxWidth).toBe('')
    harness.unmount()
  })
})

<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { CircleAlert, CircleCheck, Info, TriangleAlert } from 'lucide-vue-next'
import { useErrorHandler, ErrorLevel, type ErrorMessage } from '../composables/useErrorHandler'
import { fitToastWidth, mergeLineRects, TOAST_MAX_WIDTH, type ToastLineMeasure } from './errorToastLayout'
import { t } from '../i18n'

const props = defineProps<{ compact?: boolean; mono?: boolean }>()

const { errors, removeError } = useErrorHandler()

function getErrorClass(level: ErrorLevel): string {
  // ErrorLevel values already match the shared ui-notice state modifiers.
  return `error-toast ui-notice ui-notice--${level}`
}

function getLevelIcon(level: ErrorLevel) {
  switch (level) {
    case ErrorLevel.ERROR:
      return CircleAlert
    case ErrorLevel.WARNING:
      return TriangleAlert
    case ErrorLevel.SUCCESS:
      return CircleCheck
    case ErrorLevel.INFO:
    default:
      return Info
  }
}

/* Width fitting: a wrapped toast otherwise stretches to the full available
   width even when its last line is short. The message is measured invisibly
   in a clone of the toast at the mode's full cap (same markup, shared
   classes and live theme/font styles), and the real toast is clamped to the
   widest line plus the measured chrome. All measurement state is local to
   this stack: one hidden clone inside the teleported container, observed
   together with the container, never the whole DOM. */
const containerEl = ref<HTMLElement | null>(null)
const measureHostEl = ref<HTMLElement | null>(null)
const measureToastEl = ref<HTMLElement | null>(null)
const measureSpanEl = ref<HTMLElement | null>(null)

/** error.id -> fitted max-width in px. Absent = keep the adaptive width. */
const fittedWidths = ref<Record<string, number>>({})

function toastInlineStyle(error: ErrorMessage): Record<string, string> | undefined {
  const width = fittedWidths.value[error.id]
  return width !== undefined ? { maxWidth: `${width}px` } : undefined
}

function containerContentWidth(): number {
  const el = containerEl.value
  if (!el) return 0
  return el.getBoundingClientRect().width
}

/** The mode's effective toast cap: compact goes field to field, otherwise
    the shared `.ui-notice` maximum wins. */
function maxToastWidth(): number {
  const width = containerContentWidth()
  if (!(width > 0)) return 0
  return props.compact ? width : Math.min(TOAST_MAX_WIDTH, width)
}

/** Line boxes of the clone message wrapped at the given toast width. */
function measureToastAt(width: number): ToastLineMeasure | null {
  const host = measureHostEl.value
  const toast = measureToastEl.value
  const span = measureSpanEl.value
  if (!host || !toast || !span) return null
  if (span.textContent === null || span.textContent === '') return null
  try {
    host.style.width = `${width}px`
    toast.style.width = `${width}px`
    const textNode = span.firstChild
    if (!textNode) return null
    const range = document.createRange()
    if (typeof range.selectNodeContents !== 'function' || typeof range.getClientRects !== 'function') return null
    range.selectNodeContents(span)
    // Several client rects may belong to one visual line: merge their side
    // boundaries before counting lines and widths.
    const lineWidths = mergeLineRects(
      Array.from(range.getClientRects()).map((rect) => ({
        left: rect.left,
        right: rect.right,
        top: rect.top,
        bottom: rect.bottom,
      })),
    )
    return {
      messageBoxWidth: span.getBoundingClientRect().width,
      lineWidths,
    }
  } catch {
    return null
  }
}

function fitError(error: ErrorMessage): number | null {
  const span = measureSpanEl.value
  if (!span) return null
  span.textContent = error.message
  return fitToastWidth(maxToastWidth(), measureToastAt)
}

/**
 * Re-fits every live toast from the ORIGINAL full width. Entries of toasts
 * currently playing their leave animation are kept so their width never
 * jumps mid-transition; they are dropped by the after-leave hook.
 */
function refitAll(): void {
  const next: Record<string, number> = { ...fittedWidths.value }
  for (const error of errors.value) {
    const fitted = fitError(error)
    if (fitted !== null) next[error.id] = fitted
    else delete next[error.id]
  }
  fittedWidths.value = next
  spanSettled = spanSignature()
}

function forgetFitted(id: string): void {
  if (fittedWidths.value[id] === undefined) return
  const next = { ...fittedWidths.value }
  delete next[id]
  fittedWidths.value = next
}

/** The leave hook only hands out the element; the id rides on a data attribute. */
function forgetFittedEl(el: Element): void {
  const id = el.getAttribute('data-error-id')
  if (id) forgetFitted(id)
}

/* Observers stay local to the stack: the container (window width and mode
   insets) and the hidden clone's message span (font loading and metric
   changes). Measuring mutates the clone, so span feedback is only honored
   when the settled clone state actually changed — our own passes are
   idempotent and never loop. The declared font-family string cannot detect
   a swap of the used webfont; the span geometry does. */
let spanSettled: { width: number; height: number; text: string } | null = null

function spanSignature() {
  const span = measureSpanEl.value
  if (!span) return null
  return { width: span.offsetWidth, height: span.offsetHeight, text: span.textContent ?? '' }
}

function onSpanResize(): void {
  const current = spanSignature()
  const settled = spanSettled
  if (!current || !settled) return
  if (
    current.width === settled.width &&
    current.height === settled.height &&
    current.text === settled.text
  ) return
  refitAll()
}

let disposed = false
let containerObserver: ResizeObserver | null = null
let spanObserver: ResizeObserver | null = null

onMounted(() => {
  if (typeof ResizeObserver === 'function') {
    containerObserver = new ResizeObserver(() => refitAll())
    if (containerEl.value) containerObserver.observe(containerEl.value)
    spanObserver = new ResizeObserver(() => onSpanResize())
    if (measureSpanEl.value) spanObserver.observe(measureSpanEl.value)
  }
  // A late webfont swap can leave the span geometry untouched while the
  // widest line moved; one re-fit after the fonts settle closes that gap.
  if (typeof document !== 'undefined' && document.fonts?.ready) {
    void document.fonts.ready.then(() => {
      if (!disposed) refitAll()
    }).catch(() => undefined)
  }
})

onBeforeUnmount(() => {
  disposed = true
  containerObserver?.disconnect()
  spanObserver?.disconnect()
  containerObserver = null
  spanObserver = null
  spanSettled = null
})

// New or removed toasts are fitted before the render, so a toast appears in
// its final size instead of flashing at the full width.
watch(errors, () => {
  refitAll()
}, { deep: true })

// Mode changes swap the container insets; re-fit after the classes applied.
watch(() => [props.compact, props.mono], () => {
  refitAll()
}, { flush: 'post' })
</script>

<template>
  <Teleport to="body">
    <div
      ref="containerEl"
      class="error-toasts-container"
      :class="{ 'error-toasts-container--compact': compact, 'error-toasts-container--mono': mono }"
    >
      <TransitionGroup name="toast" @after-leave="forgetFittedEl">
        <div
          v-for="error in errors"
          :key="error.id"
          :class="getErrorClass(error.level)"
          :style="toastInlineStyle(error)"
          :data-error-id="error.id"
          @click="removeError(error.id)"
        >
          <component :is="getLevelIcon(error.level)" class="toast-icon" :size="16" aria-hidden="true" />
          <span class="toast-message">{{ error.message }}</span>
          <button class="ui-notice-close" :title="t('toast.close')" :aria-label="t('toast.close')" @click.stop="removeError(error.id)">×</button>
        </div>
      </TransitionGroup>
      <!-- Invisible clone for width fitting: identical markup, shared classes
           and live inherited styles; width is set imperatively per measure. -->
      <div ref="measureHostEl" class="error-toast-measure" aria-hidden="true">
        <div ref="measureToastEl" class="error-toast ui-notice ui-notice--info">
          <Info class="toast-icon" :size="16" aria-hidden="true" />
          <span ref="measureSpanEl" class="toast-message"></span>
          <button class="ui-notice-close" type="button" tabindex="-1">×</button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
/* A definite width lets the shared max-width: min(480px, 100%) resolve
   against the viewport instead of a shrink-to-fit container, so a narrow
   window never clips the stack; the items stay anchored to the right edge. */
.error-toasts-container {
  position: fixed;
  /* Below the 36px titlebar, same line as panel notices; mono has no titlebar. */
  top: 36px;
  right: 12px;
  left: 20px;
  z-index: 9999;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 10px;
  pointer-events: none;
}

.error-toasts-container--compact {
  inset-inline: 8px;
}

.error-toasts-container--mono {
  top: 20px;
  right: 20px;
}

/* The stack keeps its top-right placement; surface, compact form and the
   four state color pairs come from the shared ui-notice classes. The shared
   ui-notice-in keyframes animate the same transform/opacity that the
   TransitionGroup enter/leave classes own, so the local animation is disabled:
   otherwise the enter would play the shared slide from the top instead of the
   stack's slide from the right. */
.error-toast {
  pointer-events: auto;
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  transition: all 0.2s ease;
  animation: none;
}

.error-toasts-container--compact .error-toast {
  max-width: 100%;
}

.error-toast:hover {
  transform: translateX(-4px);
}

.toast-icon {
  flex-shrink: 0;
}

.toast-message {
  flex: 1;
  min-width: 0;
}

/* Out of flow and invisible: the fitting clone never participates in the
   stack layout, and its width is owned by the measuring code. The shared
   toast transition is disabled on the clone so a width change settles in
   the same layout pass that measures it. */
.error-toast-measure {
  position: absolute;
  top: 0;
  left: 0;
  width: 0;
  visibility: hidden;
  pointer-events: none;
}

.error-toast-measure .error-toast {
  transition: none;
}

/* Animations */
.toast-enter-active,
.toast-leave-active {
  transition: all 0.3s ease;
}

.toast-enter-from {
  opacity: 0;
  transform: translateX(100%);
}

.toast-leave-to {
  opacity: 0;
  transform: translateX(100%) scale(0.8);
}

.toast-move {
  transition: transform 0.3s ease;
}
</style>

import { onMounted, onUnmounted } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { createAsyncCleanupScope } from '../utils/asyncCleanup'
import { debugError } from '../utils/debug'
import {
  isTtsFallbackTransitionDto,
  TTS_FALLBACK_TRANSITION_EVENT,
  type TtsFallbackTransitionDto,
} from '../ipc/ttsFallback'
import { useErrorHandler } from './useErrorHandler'
import { t } from '../i18n'

/**
 * Fixed locale texts per transition kind. The friendly provider name is
 * appended when the backend resolved it; the base text stays understandable
 * without it, and raw backend data (ids, errors, phrase text) never reaches
 * the toast.
 */
export function ttsFallbackToastMessage(transition: TtsFallbackTransitionDto): string {
  if (transition.kind === 'engaged') {
    return transition.provider_label
      ? t('tts.fallback.toast.engaged_with', { provider: transition.provider_label })
      : t('tts.fallback.toast.engaged')
  }
  return transition.provider_label
    ? t('tts.fallback.toast.recovered_with', { provider: transition.provider_label })
    : t('tts.fallback.toast.recovered')
}

/**
 * Global (App-level) TTS fallback transition toasts, independent of the TTS
 * panel ever being opened or the window having focus (ROADMAP-147
 * follow-up). Only the semantic `tts-fallback-transition` stream toasts —
 * two notifications per normal cycle: the reserve engaging (info) and the
 * probe-confirmed primary recovery (success). The ordinary
 * `tts-fallback-changed` snapshot stream (settings edits, counter moves,
 * probe starts, single text errors) never toasts here, and there is no boot
 * snapshot: a transition is a momentary event, and the current mode state
 * stays owned by the panel form.
 */
export function useTtsFallbackNotifications(): void {
  const { showInfo, showSuccess } = useErrorHandler()
  const listenerScope = createAsyncCleanupScope()
  let disposed = false

  function applyTransition(raw: unknown): void {
    if (disposed) return
    if (!isTtsFallbackTransitionDto(raw)) return
    const message = ttsFallbackToastMessage(raw)
    if (raw.kind === 'engaged') showInfo(message)
    else showSuccess(message)
  }

  onMounted(async () => {
    try {
      await listenerScope.track(
        listen<unknown>(TTS_FALLBACK_TRANSITION_EVENT, (event) => {
          applyTransition(event.payload)
        }),
      )
    } catch (e) {
      debugError('[useTtsFallbackNotifications] Failed to subscribe to fallback transitions:', e)
    }
  })

  onUnmounted(() => {
    disposed = true
    listenerScope.dispose()
  })
}

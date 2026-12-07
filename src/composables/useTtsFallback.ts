import { ref, type Ref } from 'vue'
import { listen, type Event } from '@tauri-apps/api/event'
import {
  TTS_FALLBACK_CHANGED_EVENT,
  getTtsFallbackState,
  isTtsFallbackStateDto,
  requestTtsFallbackProbe,
  setTtsFallbackSettings,
  type TtsFallbackSettingsDto,
  type TtsFallbackStateDto,
} from '../ipc/ttsFallback'
import { presentCommandError } from '../ipc/commandError'
import { t } from '../i18n'

export interface TtsFallbackController {
  /** Latest backend state; null until the first valid payload arrives. */
  state: Ref<TtsFallbackStateDto | null>
  /** True once the backend has answered with a valid payload at least once. */
  available: Ref<boolean>
  loading: Ref<boolean>
  saving: Ref<boolean>
  probing: Ref<boolean>
  /** Localized description of the last failed operation; cleared on success. */
  error: Ref<string | null>
  load(): Promise<void>
  /**
   * Merge a partial settings patch into the current settings and persist it.
   * Concurrent patches are merged and sent as one trailing write, so a fast
   * second edit cannot lose the first one.
   */
  save(patch: Partial<TtsFallbackSettingsDto>): void
  /** Re-run the last failed operation (load, save or probe). */
  retry(): Promise<void>
  /** Ask the backend to probe the primary provider ahead of schedule. */
  probe(): Promise<void>
  /** Drop the event subscription (tests and teardown). */
  stop(): void
}

function fallbackDefaults(): TtsFallbackSettingsDto {
  return { enabled: false, provider_id: null, timeout_secs: 90, phrase_count: 5 }
}

function mergePatches(
  base: Partial<TtsFallbackSettingsDto> | null,
  extra: Partial<TtsFallbackSettingsDto> | null,
): Partial<TtsFallbackSettingsDto> | null {
  if (!base) return extra
  if (!extra) return base
  return { ...base, ...extra }
}

/**
 * Stage 2 API owner for the universal TTS fallback (ROADMAP-147).
 *
 * Commands return the persisted DTO, so every successful call replaces the
 * state wholesale. A generation counter makes the newest applied source win:
 * a command response that resolves after a `tts-fallback-changed` event or a
 * newer command was issued is not applied, but it still confirms the outcome
 * of its own operation (busy flags and errors are owned per operation, not
 * by the generation), so a runtime event never leaves the form busy and never
 * turns a confirmed write into a failure.
 */
export function createTtsFallbackController(): TtsFallbackController {
  const state = ref<TtsFallbackStateDto | null>(null)
  const available = ref(false)
  const loading = ref(false)
  const saving = ref(false)
  const probing = ref(false)
  const error = ref<string | null>(null)

  let generation = 0
  let loadCount = 0
  let saveRunning = false
  let probeCount = 0
  let pendingPatch: Partial<TtsFallbackSettingsDto> | null = null
  let lastFailed: (() => Promise<void>) | null = null
  let stopped = false
  let unsubscribe: (() => void) | null = null

  function applyPayload(payload: unknown, options: { fromEvent?: boolean } = {}): boolean {
    if (!isTtsFallbackStateDto(payload)) return false
    state.value = payload
    available.value = true
    // A plain runtime event must not dismiss a failed write whose edits are
    // still queued for retry.
    if (!(options.fromEvent && pendingPatch)) {
      error.value = null
      lastFailed = null
    }
    return true
  }

  /**
   * A superseded write still persisted: its response carries the confirmed
   * settings. Adopt them over whatever a runtime event that overtook the
   * response applied, keeping the event's newer runtime fields — the next
   * trailing write and the form must not base on the stale settings.
   */
  function adoptPersistedSettings(payload: TtsFallbackStateDto): void {
    const current = state.value
    if (!current) {
      state.value = payload
      available.value = true
      return
    }
    state.value = { ...current, settings: payload.settings }
  }

  async function load(): Promise<void> {
    const gen = ++generation
    loadCount += 1
    loading.value = true
    try {
      const payload = await getTtsFallbackState()
      if (gen !== generation) return
      if (!applyPayload(payload)) throw new Error('malformed tts fallback state')
    } catch (cause) {
      if (gen !== generation) return
      lastFailed = load
      error.value = presentCommandError(cause, t('tts.fallback.error.load'))
    } finally {
      loadCount -= 1
      if (loadCount <= 0) {
        loadCount = 0
        loading.value = false
      }
    }
  }

  /**
   * Trailing-merge write loop: patches queued while a write is in flight are
   * merged over the freshest known settings and sent afterwards, so the last
   * request always carries every earlier edit of the burst.
   */
  async function runSaveLoop(): Promise<void> {
    if (saveRunning) return
    saveRunning = true
    saving.value = true
    try {
      for (;;) {
        const patch = pendingPatch
        pendingPatch = null
        if (!patch) break
        const base = state.value ? state.value.settings : fallbackDefaults()
        const settings: TtsFallbackSettingsDto = { ...base, ...patch }
        const gen = ++generation
        try {
          const payload = await setTtsFallbackSettings(settings)
          // The write persisted: the failure marker is gone even when a
          // runtime event already carried a newer snapshot past this response.
          error.value = null
          lastFailed = null
          if (gen === generation) {
            if (!applyPayload(payload)) throw new Error('malformed tts fallback state')
          } else if (isTtsFallbackStateDto(payload)) {
            adoptPersistedSettings(payload)
          }
        } catch (cause) {
          // Keep the unsent edits queued for an explicit retry.
          pendingPatch = mergePatches(patch, pendingPatch)
          lastFailed = runSaveLoop
          error.value = presentCommandError(cause, t('tts.fallback.error.save'))
          break
        }
      }
    } finally {
      saveRunning = false
      saving.value = false
    }
  }

  function save(patch: Partial<TtsFallbackSettingsDto>): void {
    pendingPatch = mergePatches(pendingPatch, patch)
    void runSaveLoop()
  }

  async function probe(): Promise<void> {
    const gen = ++generation
    probeCount += 1
    probing.value = true
    try {
      const payload = await requestTtsFallbackProbe()
      if (gen !== generation) return
      if (!applyPayload(payload)) throw new Error('malformed tts fallback state')
    } catch (cause) {
      if (gen !== generation) return
      lastFailed = probe
      error.value = presentCommandError(cause, t('tts.fallback.error.probe'))
    } finally {
      probeCount -= 1
      if (probeCount <= 0) {
        probeCount = 0
        probing.value = false
      }
    }
  }

  async function retry(): Promise<void> {
    if (!lastFailed) return
    await lastFailed()
  }

  void listen(TTS_FALLBACK_CHANGED_EVENT, (event: Event<unknown>) => {
    if (stopped) return
    // Events are newer than any in-flight command response.
    generation += 1
    if (!applyPayload(event?.payload, { fromEvent: true })) {
      // A malformed event payload must not wipe a good previous state; ask
      // the backend for the canonical snapshot instead.
      void load()
    }
  })
    .then((dispose) => {
      if (stopped) dispose()
      else unsubscribe = dispose
    })
    .catch(() => {
      // Event subscription is best-effort; commands still work.
    })

  return {
    state,
    available,
    loading,
    saving,
    probing,
    error,
    load,
    save,
    retry,
    probe,
    stop(): void {
      stopped = true
      unsubscribe?.()
    },
  }
}

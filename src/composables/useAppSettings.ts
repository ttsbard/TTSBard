/**
 * Composable for unified application settings management
 *
 * This composable provides access to all application settings
 * loaded via the get_all_app_settings command.
 */

import { ref, computed, provide, inject, getCurrentScope, onScopeDispose, type ComputedRef, type Ref } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import type { AppSettingsDto, AppSettingsContext, VrchatSettingsDto } from '../types/settings'
import { APP_SETTINGS_KEY, SETTINGS_CHANGED_EVENT } from '../types/settings'
import { debugLog, debugError, debugWarn } from '../utils/debug'
import { createAsyncCleanupScope } from '../utils/asyncCleanup'
import type { MainWindowModeSnapshot } from './mainWindowMode'

// Maximum number of retries for backend ready
const MAX_RETRIES = 50
const RETRY_INTERVAL_MS = 100

export interface CompactSnapshotHooks {
  captureSnapshotToken(): number
  applySnapshot(snapshot: MainWindowModeSnapshot, token: number): void
}

export interface CreateAppSettingsOptions {
  consumeStartupNotifications?: boolean
  compactSnapshotHooks?: CompactSnapshotHooks
}

/**
 * Create app settings context (for root component)
 */
export function createAppSettings(options: CreateAppSettingsOptions = {}): AppSettingsContext {
  const { consumeStartupNotifications = false, compactSnapshotHooks } = options

  const settings: Ref<AppSettingsDto | null> = ref<AppSettingsDto | null>(null)
  const isLoading: Ref<boolean> = ref(false)
  const error: Ref<string | null> = ref<string | null>(null)

  const listenerScope = createAsyncCleanupScope()
  let cleanupListeners: (() => void) | null = () => listenerScope.dispose()

  // Coalescing flag: if an event arrives during load, schedule exactly one follow-up reload
  let pendingReload = false

  /**
   * Wait for backend to be ready
   */
  async function waitForBackendReady(): Promise<boolean> {
    for (let i = 0; i < MAX_RETRIES; i++) {
      try {
        const ready = await invoke<boolean>('is_backend_ready')
        if (ready) {
          debugLog('[useAppSettings] Backend is ready')
          return true
        }
      } catch (e) {
        debugWarn(`[useAppSettings] Failed to check backend ready status: ${e}`)
      }
      await new Promise(resolve => setTimeout(resolve, RETRY_INTERVAL_MS))
    }

    debugWarn('[useAppSettings] Backend not ready after retries')
    return false
  }

  /**
   * Load all settings from backend
   */
  async function load(): Promise<void> {
    if (isLoading.value) {
      debugLog('[useAppSettings] Already loading, scheduling pending reload')
      pendingReload = true
      return
    }

    isLoading.value = true
    error.value = null

    // Capture the compact snapshot token before awaiting the backend so a
    // snapshot that resolves later cannot roll back a newer local choice.
    const hooks = compactSnapshotHooks
    const snapshotToken = hooks ? hooks.captureSnapshotToken() : null

    try {
      debugLog('[useAppSettings] 🔄 Loading all settings...')
      debugLog('[useAppSettings] Current error state:', error.value)

      // Wait for backend to be ready
      const ready = await waitForBackendReady()
      if (!ready) {
        throw new Error('Backend not ready after timeout')
      }

      const data = await invoke<AppSettingsDto>('get_all_app_settings', { consumeStartupNotifications })
      settings.value = data

      // Consume the compact snapshot through the owner hooks only when no local
      // switch/resize happened while this request was in flight. start_compact
      // never changes the live mode.
      if (hooks && snapshotToken !== null) {
        hooks.applySnapshot(
          {
            compactView: data.windows.main.compact_view,
            compactWidth: data.windows.main.compact_width,
            compactHeight: data.windows.main.compact_height,
            startCompact: data.general.start_compact,
          },
          snapshotToken,
        )
      }

      debugLog('[useAppSettings] ✅ Settings loaded successfully:', {
        tts_provider: data.tts.provider,
        webview_enabled: data.webview.enabled,
        hotkey_enabled: data.general.hotkey_enabled,
        audio_speaker_enabled: data.audio.speaker_enabled,
        theme: data.general.theme
      })
      debugLog('[useAppSettings] Error state after load:', error.value)
    } catch (e) {
      const errorMessage = e instanceof Error ? e.message : String(e)
      error.value = errorMessage
      debugError('[useAppSettings] ❌ Failed to load settings:', errorMessage)
      debugError('[useAppSettings] Error object:', e)
      debugError('[useAppSettings] Error stack:', (e as Error).stack)
    } finally {
      isLoading.value = false
      debugLog('[useAppSettings] Loading finished. isLoading:', isLoading.value, 'error:', error.value)

      if (pendingReload) {
        pendingReload = false
        debugLog('[useAppSettings] Pending reload detected, triggering follow-up reload')
        await load()
      }
    }
  }

  /**
   * Reload settings (e.g., after settings change)
   */
  async function reload(): Promise<void> {
    await load()
  }

  // Set up event listeners for settings updates
  async function setupEventListeners() {
    // Listen for backend-ready event
    await listenerScope.track(
      listen('backend-ready', () => {
        debugLog('[useAppSettings] Received backend-ready event')
        if (!settings.value) {
          load()
        }
      }),
    )

    // Listen for general settings changes
    await listenerScope.track(
      listen(SETTINGS_CHANGED_EVENT, () => {
        debugLog('[useAppSettings] Settings changed, reloading')
        reload()
      }),
    )

    // Listen for settings changes that require reload
    await listenerScope.track(
      listen('tts-provider-changed', () => {
        debugLog('[useAppSettings] TTS provider changed, reloading settings')
        reload()
      }),
    )

    // Listen for soundpanel bindings changes
    await listenerScope.track(
      listen('soundpanel-bindings-changed', () => {
        debugLog('[useAppSettings] SoundPanel bindings changed, reloading settings')
        reload()
      }),
    )

    // Note: twitch-status-changed is NOT handled here because it's a runtime state,
    // not a settings change. TwitchPanel handles this event separately.

    // Return cleanup function
    return () => listenerScope.dispose()
  }

  // Start loading and setup listeners
  load()

  // Setup event listeners with automatic cleanup on scope disposal
  setupEventListeners()
    .then(() => undefined)
    .catch((e) => {
      listenerScope.dispose()
      cleanupListeners = null
      debugError('[useAppSettings] Failed to setup event listeners:', e)
    })

  if (getCurrentScope()) {
    onScopeDispose(() => {
      debugLog('[useAppSettings] Disposing event listeners')
      cleanup()
    })
  }

  if (import.meta.env.DEV && import.meta.hot) {
    import.meta.hot.dispose(() => cleanup())
  }

  // Manual cleanup function for explicit cleanup if needed
  const cleanup = () => {
    if (cleanupListeners) {
      debugLog('[useAppSettings] Manual cleanup called')
      cleanupListeners()
      cleanupListeners = null
    }
  }

  return {
    settings,
    isLoading,
    error,
    reload,
    cleanup
  }
}

/**
 * Provide app settings to child components
 */
export function provideAppSettings(compactSnapshotHooks?: CompactSnapshotHooks): AppSettingsContext {
  const context = createAppSettings({ consumeStartupNotifications: true, compactSnapshotHooks })
  provide(APP_SETTINGS_KEY, context)
  return context
}

/**
 * Inject app settings in child components
 */
export function useAppSettings(): AppSettingsContext {
  const context = inject<AppSettingsContext>(APP_SETTINGS_KEY)

  if (!context) {
    throw new Error('useAppSettings must be used within a component that provides app settings')
  }

  return context
}

/**
 * Check if settings are loaded and ready
 */
export function useSettingsReady(): ComputedRef<boolean> {
  const { settings, isLoading } = useAppSettings()
  return computed(() => settings.value !== null && !isLoading.value)
}

/**
 * Get individual settings sections
 */
export function useTtsSettings(): ComputedRef<AppSettingsDto['tts'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.tts)
}

export function useWebViewSettings(): ComputedRef<AppSettingsDto['webview'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.webview)
}

export function useTwitchSettings(): ComputedRef<AppSettingsDto['twitch'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.twitch)
}

export function useAudioSettings(): ComputedRef<AppSettingsDto['audio'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.audio)
}

export function useWindowsSettings(): ComputedRef<AppSettingsDto['windows'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.windows)
}

export function useGeneralSettings(): ComputedRef<AppSettingsDto['general'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.general)
}

export function useLoggingSettings(): ComputedRef<AppSettingsDto['logging'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.logging)
}

export function usePreprocessorSettings(): ComputedRef<AppSettingsDto['preprocessor'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.preprocessor)
}

export function useAiSettings(): ComputedRef<AppSettingsDto['ai'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.ai)
}

export function useEditorSettings(): ComputedRef<AppSettingsDto['editor'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.editor)
}

export function useLabSettings(): ComputedRef<AppSettingsDto['lab'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.lab)
}

export function useHotkeysSettings(): ComputedRef<AppSettingsDto['hotkeys'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.hotkeys)
}

export function useAudioEffectsSettings(): ComputedRef<AppSettingsDto['audio_effects'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.audio_effects)
}

export function useDspSettings(): ComputedRef<AppSettingsDto['dsp'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.dsp)
}

export function useVTubeStudioSettings(): ComputedRef<AppSettingsDto['vtube_studio'] | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.vtube_studio)
}

export type { VrchatSettingsDto } from '../types/settings'

export function useVrchatSettings(): ComputedRef<VrchatSettingsDto | undefined> {
  const { settings } = useAppSettings()
  return computed(() => settings.value?.vrchat)
}

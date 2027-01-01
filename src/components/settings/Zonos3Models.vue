<script lang="ts">
/**
 * IPC surface of the isolated ZONOS3 install section (ROADMAP-155, task 007).
 *
 * `zonos3_status` is fixed by contract §6. Install and cancel intentionally
 * reuse the existing model_downloads machinery (contract §2.1: staging plus
 * the `model_downloads` transaction; §5.2: the existing
 * `model-downloads-progress` event), so no new download commands are
 * introduced here. The load/unload/delete commands do not exist yet — the
 * names below are the proposal that task 016 implements; until then the
 * commands fail and the section shows the localized error fallback. Event
 * names follow contract §5.2.
 */
export const ZONOS3_STATUS_COMMAND = 'zonos3_status'
export const ZONOS3_LOAD_COMMAND = 'zonos3_load_model'
export const ZONOS3_UNLOAD_COMMAND = 'zonos3_unload_model'
export const ZONOS3_DELETE_COMMAND = 'zonos3_delete_model'
export const ZONOS3_MODELS_CHANGED_EVENT = 'zonos3-models-changed'
export const ZONOS3_RUNTIME_CHANGED_EVENT = 'zonos3-runtime-changed'
</script>

<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { confirm } from '@tauri-apps/plugin-dialog'
import {
  AlertTriangle,
  Check,
  Download,
  Loader2,
  Play,
  RefreshCw,
  RotateCcw,
  X,
} from 'lucide-vue-next'
import { locale, t } from '../../i18n'
import { presentCommandError } from '../../ipc/commandError'
import { createAsyncCleanupScope } from '../../utils/asyncCleanup'
import { debugWarn } from '../../utils/debug'
import {
  MODEL_DOWNLOADS_CANCEL_COMMAND,
  useModelDownloads,
  type ModelDownloadProgressDto,
} from '../../composables/useModelDownloads'
import {
  zonos3InstallStatusLabelKey,
  zonos3LoadStatusLabelKey,
  type Zonos3ComponentDto,
  type Zonos3LoadState,
  type Zonos3StatusDto,
} from '../../ipc/zonos3Types'

type MessageSeverity = 'error' | 'success' | 'warning' | 'info'

interface Props {
  /** Refresh the status when the parent section becomes visible. */
  active?: boolean
}

const props = defineProps<Props>()

const emit = defineEmits<{
  (e: 'show-message', message: string, severity?: MessageSeverity): void
}>()

const listenerScope = createAsyncCleanupScope()

// Install/cancel/progress state comes from the shared model-downloads
// machinery so the section behaves exactly like the other package groups
// (single active install per window, cancel guard, late-progress guard).
const { progressByPackage, errorByPackage, pendingInstall, pendingCancel, installPackage, cancelPackage } =
  useModelDownloads()

const status = ref<Zonos3StatusDto | null>(null)
const statusLoaded = ref(false)
const statusLoading = ref(false)
const statusError = ref(false)
const loadPending = ref(false)
const deleteConfirmPending = ref(false)
const actionMessage = ref<{ kind: 'success' | 'info' | 'error'; text: string } | null>(null)

let disposed = false
let statusGeneration = 0

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string' && value.trim().length > 0
}

function isFiniteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value)
}

/**
 * Structural check of the contract §6 snapshot. Unknown enum values stay
 * tolerated here (the label helpers render the `…unknown` keys for them);
 * only the field shapes are enforced so a malformed payload never reaches
 * the template as a trusted object.
 */
function convertZonos3Status(raw: unknown): Zonos3StatusDto | null {
  if (!isRecord(raw) || !isRecord(raw.model) || !isRecord(raw.runtime)) return null
  const model = raw.model
  const runtime = raw.runtime
  if (
    !isNonEmptyString(model.package_id)
    || !isNonEmptyString(model.provider_id)
    || !isNonEmptyString(model.display_name)
    || !isNonEmptyString(model.language)
    || typeof model.install_state !== 'string'
    || typeof model.outdated !== 'boolean'
    || !isFiniteNumber(model.disk_bytes)
    || model.disk_bytes < 0
    || (model.error_code !== null && !isNonEmptyString(model.error_code))
    || !Array.isArray(model.components)
  ) {
    return null
  }
  const components: Zonos3ComponentDto[] = []
  for (const entry of model.components) {
    if (
      !isRecord(entry)
      || !isNonEmptyString(entry.group)
      || !isNonEmptyString(entry.version)
      || typeof entry.present !== 'boolean'
    ) {
      return null
    }
    components.push({ group: entry.group, version: entry.version, present: entry.present })
  }
  if (
    typeof runtime.load_state !== 'string'
    || runtime.active_request_id === undefined
    || (runtime.active_request_id !== null && !isFiniteNumber(runtime.active_request_id))
    || runtime.error_code === undefined
    || (runtime.error_code !== null && !isNonEmptyString(runtime.error_code))
    || !Array.isArray(raw.voices)
    || (raw.selected_voice_id !== null && !isNonEmptyString(raw.selected_voice_id))
  ) {
    return null
  }
  for (const voice of raw.voices) {
    if (
      !isRecord(voice)
      || !isNonEmptyString(voice.voice_id)
      || !isNonEmptyString(voice.display_name)
      || !isFiniteNumber(voice.duration_seconds)
      || typeof voice.available !== 'boolean'
    ) {
      return null
    }
  }

  // Main-model section (contract §6): shape-checked like the rest, even
  // though this settings section does not consume the options itself.
  const backbone = raw.backbone
  if (!isRecord(backbone) || !Array.isArray(backbone.options)) return null
  const backboneOptions: unknown[] = backbone.options
  if (
    (backbone.selected_value !== null && !isNonEmptyString(backbone.selected_value))
    || typeof backbone.available !== 'boolean'
  ) {
    return null
  }
  for (const option of backboneOptions) {
    if (
      !isRecord(option)
      || typeof option.value !== 'string'
      || !isNonEmptyString(option.display_name)
      || typeof option.stock !== 'boolean'
      || !isFiniteNumber(option.size_bytes)
      || option.size_bytes < 0
    ) {
      return null
    }
  }

  return {
    model: {
      package_id: model.package_id,
      provider_id: model.provider_id,
      display_name: model.display_name,
      language: model.language,
      install_state: model.install_state as Zonos3StatusDto['model']['install_state'],
      outdated: model.outdated,
      components,
      disk_bytes: model.disk_bytes,
      error_code: model.error_code,
    },
    runtime: {
      load_state: runtime.load_state as Zonos3StatusDto['runtime']['load_state'],
      active_request_id: runtime.active_request_id,
      error_code: runtime.error_code,
    },
    voices: raw.voices as Zonos3StatusDto['voices'],
    selected_voice_id: raw.selected_voice_id,
    backbone: {
      options: backboneOptions as Zonos3StatusDto['backbone']['options'],
      selected_value: backbone.selected_value as string | null,
      available: backbone.available,
    },
  }
}

const LOAD_STATE_VALUES: readonly string[] = [
  'unloaded',
  'loading',
  'loaded',
  'busy',
  'unloading',
  'load_failed',
]

interface Zonos3RuntimeChangedDto {
  provider_id: string
  load_state: Zonos3LoadState
  active_request_id?: number | null
  error_code?: string | null
}

function convertRuntimeChanged(raw: unknown): Zonos3RuntimeChangedDto | null {
  if (!isRecord(raw)) return null
  if (!isNonEmptyString(raw.provider_id) || typeof raw.load_state !== 'string') return null
  if (!LOAD_STATE_VALUES.includes(raw.load_state)) return null
  if (
    (raw.active_request_id !== undefined
      && raw.active_request_id !== null
      && !isFiniteNumber(raw.active_request_id))
    || (raw.error_code !== undefined
      && raw.error_code !== null
      && !isNonEmptyString(raw.error_code))
  ) {
    return null
  }
  const payload: Zonos3RuntimeChangedDto = {
    provider_id: raw.provider_id,
    load_state: raw.load_state as Zonos3LoadState,
  }
  if (raw.active_request_id !== undefined) {
    payload.active_request_id = raw.active_request_id as number | null
  }
  if (raw.error_code !== undefined) payload.error_code = raw.error_code as string | null
  return payload
}

async function refreshStatus(options: { silent?: boolean } = {}): Promise<boolean> {
  const generation = ++statusGeneration
  if (!options.silent) statusLoading.value = true
  try {
    const payload = await invoke<unknown>(ZONOS3_STATUS_COMMAND)
    if (disposed || generation !== statusGeneration) return false
    const converted = convertZonos3Status(payload)
    if (!converted) {
      debugWarn('[Zonos3Models] Ignoring malformed status response')
      statusError.value = true
      return false
    }
    status.value = converted
    statusLoaded.value = true
    statusError.value = false
    return true
  } catch (error) {
    if (disposed || generation !== statusGeneration) return false
    debugWarn('[Zonos3Models] Failed to load status:', error)
    statusError.value = true
    return false
  } finally {
    if (!disposed && generation === statusGeneration) statusLoading.value = false
  }
}

function handleRuntimeChanged(raw: unknown): void {
  const payload = convertRuntimeChanged(raw)
  const current = status.value
  if (!payload || !current || payload.provider_id !== current.model.provider_id) return
  // Apply immediately so the RAM row reacts without a round trip, then
  // re-read silently: the snapshot stays the authoritative full state and
  // the new read also supersedes any in-flight status request.
  status.value = {
    ...current,
    runtime: {
      load_state: payload.load_state,
      active_request_id: payload.active_request_id ?? null,
      error_code: payload.error_code ?? null,
    },
  }
  void refreshStatus({ silent: true })
}

watch(
  () => props.active === true,
  (isActive) => {
    if (isActive) void refreshStatus()
  },
)

onMounted(() => {
  void refreshStatus()
  void listenerScope
    .track(
      listen(ZONOS3_MODELS_CHANGED_EVENT, () => {
        if (!listenerScope.disposed) void refreshStatus({ silent: true })
      }),
    )
    .catch((error) => debugWarn('[Zonos3Models] Failed to subscribe to model changes:', error))
  void listenerScope
    .track(
      listen(ZONOS3_RUNTIME_CHANGED_EVENT, (event) => {
        if (!listenerScope.disposed) handleRuntimeChanged(event.payload)
      }),
    )
    .catch((error) => debugWarn('[Zonos3Models] Failed to subscribe to runtime changes:', error))
})

onBeforeUnmount(() => {
  disposed = true
  statusGeneration++
  listenerScope.dispose()
})

const model = computed(() => status.value?.model ?? null)
const ramState = computed<Zonos3LoadState>(() => status.value?.runtime.load_state ?? 'unloaded')

const installStateLabel = computed(() =>
  model.value ? t(zonos3InstallStatusLabelKey(model.value.install_state)) : '',
)

const installStateTone = computed(() => {
  switch (model.value?.install_state) {
    case 'installed':
      return 'zonos3-status--ready'
    case 'installing':
      return 'zonos3-status--loading'
    case 'installed_outdated':
      return 'zonos3-status--warning'
    case 'broken':
      return 'zonos3-status--error'
    default:
      // Not installed and unknown states stay neutral in the settings section:
      // a missing kit is the normal initial state, not an error.
      return ''
  }
})

const installedOnDisk = computed(() => {
  const state = model.value?.install_state
  return state === 'installed' || state === 'installed_outdated' || state === 'broken'
})

const diskSizeText = computed(() => {
  const bytes = model.value?.disk_bytes ?? 0
  return bytes > 0 ? formatBytes(bytes) : ''
})

const presentComponents = computed(() =>
  (model.value?.components ?? []).filter((component) => component.present),
)

const missingComponentGroups = computed(() =>
  (model.value?.components ?? []).filter((component) => !component.present).map((c) => c.group),
)

const componentsText = computed(() => {
  const total = model.value?.components.length ?? 0
  if (total === 0) return ''
  return t('tts.zonos3.settings.components', {
    present: presentComponents.value.length,
    total,
  })
})

const installLocked = computed(() => Object.keys(pendingInstall.value).length > 0)

const isDownloading = computed(() => {
  const id = model.value?.package_id
  if (id && pendingInstall.value[id]) return true
  return model.value?.install_state === 'installing'
})

const cancelPendingForModel = computed(() => {
  const id = model.value?.package_id
  return Boolean(id && pendingCancel.value[id])
})

const installError = computed(() => {
  const id = model.value?.package_id
  return id ? errorByPackage.value[id] ?? null : null
})

const progress = computed<ModelDownloadProgressDto | null>(() => {
  const id = model.value?.package_id
  return id ? progressByPackage.value[id] ?? null : null
})

const outdatedHintVisible = computed(
  () =>
    (model.value?.install_state === 'installed_outdated' || model.value?.outdated === true)
    && !isDownloading.value,
)

const ramRowVisible = computed(() => installedOnDisk.value)
const ramLabel = computed(() => t(zonos3LoadStatusLabelKey(ramState.value)))
const ramTone = computed(() => {
  switch (ramState.value) {
    case 'loaded':
    case 'busy':
      return 'zonos3-status--ready'
    case 'loading':
    case 'unloading':
      return 'zonos3-status--loading'
    case 'load_failed':
      return 'zonos3-status--error'
    default:
      return ''
  }
})

const canLoadMemory = computed(() => {
  if (loadPending.value) return false
  // Contract §4: the explicit load requires an `installed` kit; the engine
  // itself loads lazily on the first request, so this button only prewarms.
  if (model.value?.install_state !== 'installed') return false
  return ramState.value === 'unloaded' || ramState.value === 'load_failed'
})

const canUnloadMemory = computed(() => {
  if (loadPending.value) return false
  // Unloading during an active request waits for the call to return
  // (contract §7.3.5), so `busy` still offers the action.
  return ramState.value === 'loaded' || ramState.value === 'busy'
})

const canDeleteModel = computed(() => {
  if (loadPending.value || deleteConfirmPending.value) return false
  if (!installedOnDisk.value) return false
  // Contract §7.1: deletion is refused while the engine holds the files.
  return ramState.value !== 'loading' && ramState.value !== 'busy' && ramState.value !== 'unloading'
})

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return ''
  if (bytes < 1024) {
    return `${new Intl.NumberFormat(locale.value, { maximumFractionDigits: 0 }).format(bytes)} B`
  }
  const units = ['KB', 'MB', 'GB', 'TB']
  let value = bytes / 1024
  let unitIndex = 0
  while (value >= 1024 && unitIndex < units.length - 1) {
    value /= 1024
    unitIndex += 1
  }
  const digits = value >= 10 ? 0 : 1
  const formatted = new Intl.NumberFormat(locale.value, { maximumFractionDigits: digits }).format(value)
  return `${formatted} ${units[unitIndex]}`
}

function progressPercent(value: ModelDownloadProgressDto): number | null {
  if (value.total_bytes <= 0) return null
  return Math.min(100, Math.max(0, Math.floor((value.received_bytes / value.total_bytes) * 100)))
}

function progressText(value: ModelDownloadProgressDto): string {
  if (value.total_bytes <= 0) {
    return t('settings.models.progress.received', { received: formatBytes(value.received_bytes) })
  }
  return t('settings.models.progress.details', {
    received: formatBytes(value.received_bytes),
    total: formatBytes(value.total_bytes),
  })
}

const progressValueText = computed(() => {
  // No packet yet: the composable seeds a 0/0 entry before the backend
  // reports real progress, which must render as the preparing state
  // (ui-audit mock 4.2), not as "Received 0 B".
  if (!progress.value || (progress.value.total_bytes <= 0 && progress.value.received_bytes <= 0)) {
    return t('settings.models.progress.preparing')
  }
  const percent = progressPercent(progress.value)
  const details = progressText(progress.value)
  return percent === null ? details : `${percent}% · ${details}`
})

function clearActionMessage(): void {
  actionMessage.value = null
}

function reportActionError(text: string): void {
  actionMessage.value = { kind: 'error', text }
  emit('show-message', text, 'error')
}

async function handleRefresh(): Promise<void> {
  const refreshed = await refreshStatus()
  emit(
    'show-message',
    t(refreshed ? 'tts.zonos3.settings.message.refreshed' : 'tts.zonos3.settings.error.load'),
    refreshed ? 'success' : 'error',
  )
}

async function handleInstall(): Promise<void> {
  const id = model.value?.package_id
  if (!id || installLocked.value) return
  clearActionMessage()
  const outcome = await installPackage(id)
  if (disposed) return
  if (outcome === 'cancelled') {
    const text = t('settings.models.message.cancelled')
    actionMessage.value = { kind: 'info', text }
    emit('show-message', text, 'info')
    void refreshStatus({ silent: true })
    return
  }
  if (outcome === 'installed') {
    const text = t('settings.models.message.installed', { name: model.value?.display_name ?? id })
    emit('show-message', text, 'success')
    actionMessage.value = { kind: 'success', text }
    void refreshStatus({ silent: true })
    return
  }
  const error = errorByPackage.value[id]
  if (error) emit('show-message', error, 'error')
}

async function handleCancel(): Promise<void> {
  const id = model.value?.package_id
  if (!id) return
  clearActionMessage()
  if (pendingInstall.value[id]) {
    const cancelled = await cancelPackage(id)
    if (!cancelled && !disposed) {
      const error = errorByPackage.value[id]
      if (error) emit('show-message', error, 'error')
    }
    return
  }
  // The snapshot reports an install in progress but this component instance
  // did not start it (e.g. remount during an active download). The shared
  // composable refuses to cancel unknown pendings, so issue the cancel
  // directly with the same command.
  try {
    await invoke(MODEL_DOWNLOADS_CANCEL_COMMAND, { packageId: id })
    if (!disposed) void refreshStatus({ silent: true })
  } catch (error) {
    if (!disposed) {
      reportActionError(presentCommandError(error, t('settings.models.error.cancel')))
    }
  }
}

async function handleLoadMemory(): Promise<void> {
  const current = model.value
  if (!current || !canLoadMemory.value) return
  loadPending.value = true
  clearActionMessage()
  try {
    await invoke(ZONOS3_LOAD_COMMAND, { packageId: current.package_id })
    // The load result arrives through `zonos3-runtime-changed`; the silent
    // re-read keeps the snapshot in sync even if the event is missed.
    if (!disposed) void refreshStatus({ silent: true })
  } catch (error) {
    if (!disposed) {
      reportActionError(presentCommandError(error, t('tts.zonos3.settings.error.load_memory')))
    }
  } finally {
    if (!disposed) loadPending.value = false
  }
}

async function handleUnloadMemory(): Promise<void> {
  const current = model.value
  if (!current || !canUnloadMemory.value) return
  loadPending.value = true
  clearActionMessage()
  try {
    await invoke(ZONOS3_UNLOAD_COMMAND, { packageId: current.package_id })
    if (!disposed) void refreshStatus({ silent: true })
  } catch (error) {
    if (!disposed) {
      reportActionError(presentCommandError(error, t('tts.zonos3.settings.error.unload_memory')))
    }
  } finally {
    if (!disposed) loadPending.value = false
  }
}

async function handleDelete(): Promise<void> {
  const current = model.value
  if (!current || !canDeleteModel.value || deleteConfirmPending.value) return
  deleteConfirmPending.value = true
  let confirmed = false
  try {
    confirmed = await confirm(t('tts.zonos3.settings.delete_confirm', { name: current.display_name }), {
      title: t('tts.zonos3.settings.delete_title'),
      kind: 'warning',
    })
  } catch (error) {
    debugWarn('[Zonos3Models] Delete confirmation failed:', error)
  } finally {
    deleteConfirmPending.value = false
  }
  if (!confirmed || disposed) return

  loadPending.value = true
  clearActionMessage()
  try {
    await invoke(ZONOS3_DELETE_COMMAND, { packageId: current.package_id })
    if (!disposed) {
      const text = t('tts.zonos3.settings.message.deleted')
      actionMessage.value = { kind: 'info', text }
      emit('show-message', text, 'info')
      void refreshStatus({ silent: true })
    }
  } catch (error) {
    if (!disposed) {
      reportActionError(presentCommandError(error, t('tts.zonos3.settings.error.delete')))
    }
  } finally {
    if (!disposed) loadPending.value = false
  }
}

defineExpose({ refreshStatus })
</script>

<template>
  <section class="settings-section zonos3-section" aria-labelledby="zonos3-section-title">
    <div class="section-heading">
      <div class="section-heading-text">
        <h2 id="zonos3-section-title" class="ui-section-title">
          {{ t('tts.zonos3.settings.title') }}
        </h2>
        <p class="zonos3-desc ui-hint">{{ t('tts.zonos3.settings.desc') }}</p>
      </div>
      <div class="section-actions">
        <button
          type="button"
          class="ui-icon-button section-action"
          :disabled="statusLoading"
          :title="t('tts.zonos3.settings.refresh')"
          :aria-label="t('tts.zonos3.settings.refresh')"
          @click="handleRefresh"
        >
          <RefreshCw :size="18" :class="{ 'ui-spin': statusLoading }" aria-hidden="true" />
          <span class="section-action-hint" aria-hidden="true">
            {{ t('tts.zonos3.settings.refresh') }}
          </span>
        </button>
      </div>
    </div>

    <div v-if="statusError" class="callout callout--danger" role="alert">
      <AlertTriangle :size="16" class="callout-icon" aria-hidden="true" />
      <span class="callout-text">{{ t('tts.zonos3.settings.error.load') }}</span>
      <button
        type="button"
        class="ui-button ui-button--compact"
        :disabled="statusLoading"
        @click="handleRefresh"
      >
        {{ t('settings.models.action.retry') }}
      </button>
    </div>
    <div v-else-if="statusLoading && !statusLoaded" class="ui-status loading-line" role="status">
      <Loader2 :size="16" class="ui-spin" aria-hidden="true" />
      <span>{{ t('tts.zonos3.settings.loading') }}</span>
    </div>

    <article v-if="model" class="package-row" :data-package-id="model.package_id">
      <div class="package-main">
        <div class="package-summary">
          <div class="package-title-row">
            <h3 class="package-name">{{ model.display_name }}</h3>
            <span class="zonos3-language" :title="model.language">
              {{ model.language.toUpperCase() }}
            </span>
          </div>
          <div class="package-meta ui-metadata">
            <span class="package-status" :class="installStateTone" role="status">
              <Check
                v-if="model.install_state === 'installed' && !model.outdated"
                :size="14"
                aria-hidden="true"
              />
              <AlertTriangle
                v-else-if="model.install_state === 'installed_outdated' || model.install_state === 'broken'"
                :size="14"
                aria-hidden="true"
              />
              {{ installStateLabel }}
            </span>
            <template v-if="diskSizeText">
              <span class="meta-sep" aria-hidden="true">·</span>
              <span>{{ t('tts.zonos3.settings.disk_size', { size: diskSizeText }) }}</span>
            </template>
            <template v-if="componentsText">
              <span class="meta-sep" aria-hidden="true">·</span>
              <span>{{ componentsText }}</span>
            </template>
          </div>
          <p v-if="missingComponentGroups.length > 0" class="package-error" role="alert">
            <AlertTriangle :size="14" aria-hidden="true" />
            <span>
              {{ t('tts.zonos3.settings.components_missing', { groups: missingComponentGroups.join(', ') }) }}
            </span>
          </p>
        </div>

        <div class="package-controls">
          <div class="package-actions">
            <template v-if="isDownloading">
              <button
                type="button"
                class="ui-button ui-button--compact ui-button--leading-icon ui-action--stop"
                :disabled="cancelPendingForModel"
                @click="handleCancel"
              >
                <Loader2 v-if="cancelPendingForModel" :size="16" class="ui-spin" aria-hidden="true" />
                <X v-else :size="16" aria-hidden="true" />
                <span>{{ t('settings.models.action.cancel') }}</span>
              </button>
            </template>
            <template v-else>
              <button
                v-if="installError"
                type="button"
                class="ui-button ui-button--compact ui-button--leading-icon"
                :disabled="installLocked"
                @click="handleInstall"
              >
                <RotateCcw :size="16" aria-hidden="true" />
                <span>{{ t('settings.models.action.retry') }}</span>
              </button>
              <button
                v-else-if="model.install_state === 'missing'"
                type="button"
                class="ui-button ui-button--compact ui-button--leading-icon"
                :disabled="installLocked"
                @click="handleInstall"
              >
                <Download :size="16" aria-hidden="true" />
                <span>{{ t('settings.models.action.download') }}</span>
              </button>
              <button
                v-else-if="installedOnDisk"
                type="button"
                class="ui-button ui-button--compact ui-button--leading-icon"
                :disabled="installLocked"
                @click="handleInstall"
              >
                <RotateCcw :size="16" aria-hidden="true" />
                <span>{{ t('settings.models.action.reinstall') }}</span>
              </button>
              <button
                v-if="installedOnDisk"
                type="button"
                class="ui-button ui-button--compact ui-action--danger"
                :disabled="!canDeleteModel"
                @click="handleDelete"
              >
                <span>{{ t('tts.zonos3.settings.action.delete') }}</span>
              </button>
            </template>
          </div>
        </div>
      </div>

      <p v-if="installError" class="package-error" role="alert">
        <AlertTriangle :size="14" aria-hidden="true" />
        <span>{{ installError }}</span>
      </p>
      <p v-else-if="model.install_state === 'broken'" class="package-error" role="alert">
        <AlertTriangle :size="14" aria-hidden="true" />
        <span>{{ t('tts.zonos3.settings.broken_hint') }}</span>
      </p>
      <p v-else-if="outdatedHintVisible" class="package-warning" role="status">
        <AlertTriangle :size="14" aria-hidden="true" />
        <span>{{ t('settings.models.package.outdated_hint') }}</span>
      </p>

      <div v-if="isDownloading" class="download-progress">
        <div
          class="progress-track"
          role="progressbar"
          :aria-label="`${model.display_name}: ${t('settings.models.status.downloading')}`"
          aria-valuemin="0"
          :aria-valuemax="progress?.total_bytes || undefined"
          :aria-valuenow="progress?.received_bytes"
          :aria-valuetext="progressValueText"
        >
          <div
            v-if="progress"
            class="progress-fill"
            :style="{ width: `${progressPercent(progress) ?? 0}%` }"
          />
        </div>
        <span class="progress-text ui-metadata" role="status" aria-live="polite">
          <template v-if="cancelPendingForModel">
            {{ t('settings.models.message.cancelling') }}
          </template>
          <template v-else>{{ progressValueText }}</template>
        </span>
      </div>

      <div v-if="ramRowVisible" class="ram-row">
        <span class="ram-status" :class="ramTone" role="status" aria-live="polite">
          <span class="ram-status-prefix">{{ t('tts.zonos3.settings.load_prefix') }}</span>
          <span>{{ ramLabel }}</span>
        </span>
        <button
          v-if="ramState === 'unloaded' || ramState === 'load_failed'"
          type="button"
          class="ui-button ui-button--compact ui-button--leading-icon"
          :disabled="!canLoadMemory"
          @click="handleLoadMemory"
        >
          <Loader2 v-if="loadPending" :size="16" class="ui-spin" aria-hidden="true" />
          <Play v-else :size="16" aria-hidden="true" />
          <span>
            {{
              t(
                ramState === 'load_failed'
                  ? 'tts.zonos3.settings.action.retry_load_memory'
                  : 'tts.zonos3.settings.action.load_memory',
              )
            }}
          </span>
        </button>
        <button
          v-else-if="ramState === 'loaded' || ramState === 'busy'"
          type="button"
          class="ui-button ui-button--compact"
          :disabled="!canUnloadMemory"
          @click="handleUnloadMemory"
        >
          <span>{{ t('tts.zonos3.settings.action.unload_memory') }}</span>
        </button>
        <Loader2
          v-else-if="ramState === 'loading' || ramState === 'unloading'"
          :size="16"
          class="ui-spin ram-spinner"
          aria-hidden="true"
        />
      </div>

      <div
        v-if="actionMessage"
        class="zonos3-message"
        :class="`zonos3-message--${actionMessage.kind}`"
        :role="actionMessage.kind === 'error' ? 'alert' : 'status'"
      >
        <span class="zonos3-message-text">{{ actionMessage.text }}</span>
      </div>
    </article>
  </section>
</template>

<style scoped>
.settings-section {
  padding: var(--ui-section-padding-y) var(--ui-section-padding-x);
  background: var(--color-bg-field);
  border: 1px solid var(--color-border);
  border-radius: 12px;
  backdrop-filter: blur(8px);
}

.section-heading {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: var(--ui-row-label-gap-side);
  flex-wrap: wrap;
}

.section-heading-text {
  min-width: 0;
  flex: 1 1 10rem;
}

.section-heading h2 {
  margin: 0;
}

.zonos3-desc {
  margin: 2px 0 0;
}

.section-actions {
  position: relative;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--ui-field-group-gap);
  margin-left: auto;
}

/* Icon-only action carries its localized name in title + aria-label; the
   visible hint shows the same name on keyboard focus because browsers do not
   open native tooltips on focus (SettingsModels pattern). */
.section-action-hint {
  display: none;
  position: absolute;
  top: calc(100% + 6px);
  right: 0;
  z-index: 20;
  width: max-content;
  max-width: min(15rem, calc(100vw - 3rem));
  padding: 6px 10px;
  border: 1px solid var(--color-border-strong);
  border-radius: 6px;
  background: var(--color-bg-elevated);
  color: var(--color-text-primary);
  font-size: var(--ui-text-size-hint);
  font-weight: var(--ui-text-weight-hint);
  line-height: var(--ui-line-height-multiline);
  text-align: left;
  white-space: normal;
  overflow-wrap: anywhere;
  box-shadow: 0 6px 18px rgba(var(--rgb-black), 0.22);
  pointer-events: none;
}

.section-action:focus-visible .section-action-hint {
  display: block;
}

.callout {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--ui-field-group-gap);
  padding: 0.6rem 0.75rem;
  margin-top: var(--ui-section-gap);
  border-radius: 8px;
  font-size: var(--ui-text-size-hint);
  line-height: 1.4;
}

.callout--danger {
  background: var(--danger-bg-weak);
  border: 1px solid var(--danger-border);
  color: var(--danger-text-bright);
}

.callout-icon {
  flex-shrink: 0;
}

.callout-text {
  flex: 1 1 220px;
  min-width: 0;
  overflow-wrap: anywhere;
}

.loading-line {
  display: flex;
  align-items: center;
  gap: var(--ui-field-group-gap);
  margin-top: var(--ui-section-gap);
}

.package-row {
  display: flex;
  flex-direction: column;
  gap: var(--ui-hint-gap);
  padding: 8px 0 0;
}

.package-main {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 6px 12px;
}

.package-summary {
  flex: 1 1 13rem;
  min-width: 0;
}

.package-title-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px 8px;
}

.package-name {
  margin: 0;
  min-width: 0;
  overflow-wrap: anywhere;
  font-size: var(--ui-text-size-label);
  font-weight: var(--ui-text-weight-group-title);
  line-height: var(--ui-line-height-multiline);
  color: var(--color-text-primary);
}

.zonos3-language {
  flex: 0 0 auto;
  padding: 1px 6px;
  border: 1px solid var(--color-border-strong);
  border-radius: 6px;
  font-size: var(--ui-text-size-hint);
  font-weight: var(--ui-text-weight-label);
  line-height: var(--ui-line-height-control);
  color: var(--color-text-secondary);
}

.package-meta {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 2px 6px;
}

.meta-sep {
  opacity: 0.65;
  user-select: none;
}

.package-status {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.package-status.zonos3-status--ready {
  color: var(--success-text-bright);
}

.package-status.zonos3-status--loading,
.ram-status.zonos3-status--loading {
  color: var(--color-text-secondary);
}

.package-status.zonos3-status--warning {
  color: var(--warning-text-bright);
}

.package-status.zonos3-status--error,
.ram-status.zonos3-status--error {
  color: var(--danger-text-bright);
}

.package-controls {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 2px;
  margin-left: auto;
  flex-shrink: 0;
}

.package-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: var(--ui-field-group-gap);
}

.package-error {
  display: flex;
  align-items: flex-start;
  gap: 4px;
  margin: 0;
  color: var(--danger-text-bright);
  font-size: var(--ui-text-size-hint);
  line-height: var(--ui-line-height-multiline);
  overflow-wrap: anywhere;
}

.package-error svg {
  flex-shrink: 0;
  margin-top: 2px;
}

.package-warning {
  display: flex;
  align-items: flex-start;
  gap: 4px;
  margin: 0;
  color: var(--warning-text-bright);
  font-size: var(--ui-text-size-hint);
  line-height: var(--ui-line-height-multiline);
  overflow-wrap: anywhere;
}

.package-warning svg {
  flex-shrink: 0;
  margin-top: 2px;
}

.download-progress {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.progress-track {
  height: 6px;
  overflow: hidden;
  border-radius: 999px;
  background: var(--btn-neutral-bg);
}

.progress-fill {
  height: 100%;
  border-radius: inherit;
  background: var(--color-accent);
  transition: width 150ms ease;
}

.progress-text {
  overflow-wrap: anywhere;
}

.ram-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--ui-field-group-gap);
  margin-top: 4px;
  padding-top: 8px;
  border-top: 1px solid var(--color-border);
}

.ram-status {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  min-width: 0;
  font-size: var(--ui-text-size-hint);
  font-weight: var(--ui-text-weight-hint);
  line-height: var(--ui-line-height-multiline);
  overflow-wrap: anywhere;
}

.ram-status.zonos3-status--ready {
  color: var(--success-text-bright);
}

.ram-status-prefix {
  color: var(--color-text-secondary);
}

.ram-spinner {
  color: var(--color-text-secondary);
}

.zonos3-message {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 4px;
  padding: 8px 10px;
  border-radius: var(--ui-radius);
  border: 1px solid transparent;
  background: var(--color-bg-field);
  color: var(--color-text-primary);
  font-size: var(--ui-text-size-hint);
  font-weight: var(--ui-text-weight-hint);
  line-height: var(--ui-line-height-multiline);
}

.zonos3-message--error {
  background: var(--danger-bg-weak);
  border-color: var(--danger-border-strong);
}

.zonos3-message--success {
  background: var(--success-bg-weak);
  border-color: var(--success-border-weak);
}

.zonos3-message-text {
  flex: 1 1 180px;
  min-width: 0;
  overflow-wrap: anywhere;
}

@media (prefers-reduced-motion: reduce) {
  .progress-fill {
    transition: none;
  }
}
</style>

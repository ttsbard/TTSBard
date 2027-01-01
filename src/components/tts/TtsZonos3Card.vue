<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { listen, type Event as TauriEvent } from '@tauri-apps/api/event';
import { confirm, open } from '@tauri-apps/plugin-dialog';
import {
  Check, Cpu, FolderOpen, Loader2, Pencil, Play, RefreshCw, Square, Trash2, X,
} from 'lucide-vue-next';
import ProviderCard from '../shared/ProviderCard.vue';
import { locale, t } from '../../i18n';
import { presentCommandError } from '../../ipc/commandError';
import { createAsyncCleanupScope } from '../../utils/asyncCleanup';
import { debugWarn } from '../../utils/debug';
import './local-model-list.css';
import {
  zonos3InstallStatusLabelKey,
  zonos3InstallStatusKind,
  zonos3LoadStatusLabelKey,
  zonos3SelectedVoice,
  type Zonos3StatusDto,
  type Zonos3VoiceDto,
} from '../../ipc/zonos3Types';
import {
  convertZonos3RuntimeChanged,
  convertZonos3Status,
  convertZonos3VoicesChanged,
  zonos3LanguageBadge,
  zonos3LoadStatusKind,
  zonos3ProviderActivatable,
} from './zonos3Card';

interface Props {
  /** Provider id currently active in the panel; the card is `active` when it matches the snapshot. */
  activeProviderId?: string | null;
  speakerDevice?: string | null;
  speakerVolume?: number;
}

const props = withDefaults(defineProps<Props>(), {
  activeProviderId: null,
  speakerDevice: null,
  speakerVolume: 100,
});

interface Emits {
  (e: 'activate', providerId: string): void;
  (e: 'open-install'): void;
}

const emit = defineEmits<Emits>();

// Proposed working commands for task 016 (contract §4/§6); until 016 registers
// them `npm run check:ipc` reports this file — an accepted intermediate state.
const ZONOS3_STATUS_COMMAND = 'zonos3_status';
const IMPORT_ZONOS3_VOICE_COMMAND = 'import_zonos3_voice';
const RENAME_ZONOS3_VOICE_COMMAND = 'rename_zonos3_voice';
const DELETE_ZONOS3_VOICE_COMMAND = 'delete_zonos3_voice';
const SELECT_ZONOS3_VOICE_COMMAND = 'select_zonos3_voice';
const SELECT_ZONOS3_BACKBONE_COMMAND = 'select_zonos3_backbone';
const PREVIEW_ZONOS3_VOICE_COMMAND = 'preview_zonos3_voice';

interface Feedback {
  kind: 'success' | 'error';
  text: string;
}

const listenerScope = createAsyncCleanupScope();
const status = ref<Zonos3StatusDto | null>(null);
const loading = ref(false);
const listError = ref<string | null>(null);
const feedback = ref<Feedback | null>(null);
const activating = ref(false);
const voiceBusy = ref<string | null>(null);
const previewingVoiceId = ref<string | null>(null);
const renamingVoiceId = ref<string | null>(null);
const renameDraft = ref('');
const backboneBusy = ref(false);
// Radio visual state: the panel owns the truth, the card restores the DOM
// radio itself when an activation attempt fails (same as ProviderCard).
const selectedProviderId = ref<string | null>(props.activeProviderId);

let snapshotGeneration = 0;
let activationGeneration = 0;
let voiceOpGeneration = 0;
let previewGeneration = 0;

const model = computed(() => status.value?.model ?? null);
const runtime = computed(() => status.value?.runtime ?? null);
const voices = computed(() => status.value?.voices ?? []);
const selectedVoiceId = computed(() => status.value?.selected_voice_id ?? null);
const backbone = computed(() => status.value?.backbone ?? null);

/** Main-model options for the select (stock first, then kit files, then the external pick). */
const backboneOptions = computed(() => backbone.value?.options ?? []);

/**
 * Value the select shows: the persisted choice — a matched option, or the
 * disabled stand-in option when its file vanished — else the stock option.
 * Showing the missing value keeps it resettable: without it the select would
 * already sit on stock and no `change` could ever fire to clear the path.
 */
const backboneSelectValue = computed(() => status.value?.backbone.selected_value ?? '');

/**
 * Disabled option standing in for a persisted selection whose file
 * disappeared (the backend reports it as `available: false` with no matching
 * option). The stock option below stays selectable and resets the choice.
 */
const backboneMissingOption = computed(() => {
  const current = backbone.value;
  const selected = current?.selected_value;
  if (!current || !selected || current.available) return null;
  return { value: selected };
});

const backboneUnavailable = computed(() => {
  const current = backbone.value;
  return !!current && current.selected_value !== null && !current.available;
});

/** The select exists as soon as a kit directory is present on disk. */
const showBackboneSection = computed(() => {
  const state = model.value?.install_state;
  return state !== undefined && state !== 'missing';
});

const isActive = computed(() => {
  const providerId = model.value?.provider_id;
  return !!providerId && selectedProviderId.value === providerId;
});

const canActivate = computed(() => !!model.value && zonos3ProviderActivatable(model.value.install_state));
const isVoiceBusy = computed(() => voiceBusy.value !== null);

const languageBadge = computed(() => zonos3LanguageBadge(model.value?.language ?? ''));

const installLabel = computed(() => {
  const state = model.value?.install_state;
  return state ? t(zonos3InstallStatusLabelKey(state)) : '';
});

const installKind = computed(() => {
  const state = model.value?.install_state;
  return state ? zonos3InstallStatusKind(state) : 'error';
});

// Install (disk) and engine load (memory) are separate lifecycle axes; the
// runtime line only makes sense once a kit exists on disk.
const showRuntimeLine = computed(() => {
  const state = model.value?.install_state;
  return state === 'installed' || state === 'installed_outdated';
});

const runtimeLabel = computed(() => {
  const state = runtime.value?.load_state;
  return state ? t(zonos3LoadStatusLabelKey(state)) : '';
});

const runtimeKind = computed(() => {
  const state = runtime.value?.load_state;
  return state ? zonos3LoadStatusKind(state) : 'loading';
});

const selectedVoice = computed(() => (status.value ? zonos3SelectedVoice(status.value) : null));

const needsVoice = computed(() => canActivate.value && selectedVoice.value === null);

const selectedVoiceUnavailable = computed(() => selectedVoice.value !== null && !selectedVoice.value.available);

function setFeedback(kind: Feedback['kind'], text: string) {
  feedback.value = { kind, text };
}

function clearFeedback() {
  feedback.value = null;
}

function formatDuration(seconds: number): string {
  return new Intl.NumberFormat(locale.value, { maximumFractionDigits: 2 }).format(seconds);
}

function languageTitle(): string {
  const badge = languageBadge.value;
  return badge.labelKey ? t(badge.labelKey) : badge.raw;
}

/** Close transient per-voice editors when the voice disappeared from a snapshot. */
function syncTransientVoiceState(next: Zonos3VoiceDto[]) {
  if (renamingVoiceId.value && !next.some(voice => voice.voice_id === renamingVoiceId.value)) {
    renamingVoiceId.value = null;
    renameDraft.value = '';
  }
  if (previewingVoiceId.value && !next.some(voice => voice.voice_id === previewingVoiceId.value)) {
    stopPreview();
  }
}

/** Merge a validated snapshot; false means the payload broke the contract. */
function applySnapshot(next: unknown): boolean {
  const converted = convertZonos3Status(next);
  if (!converted) return false;
  status.value = converted;
  syncTransientVoiceState(converted.voices);
  return true;
}

async function loadStatus(): Promise<void> {
  const token = ++snapshotGeneration;
  loading.value = true;
  listError.value = null;
  try {
    const result = await invoke<unknown>(ZONOS3_STATUS_COMMAND);
    if (token !== snapshotGeneration) return;
    if (!applySnapshot(result)) {
      listError.value = t('tts.zonos3.error.refresh');
    }
  } catch (error) {
    if (token !== snapshotGeneration) return;
    listError.value = presentCommandError(error, t('tts.zonos3.error.refresh'));
  } finally {
    if (token === snapshotGeneration) loading.value = false;
  }
}

function refreshStatus() {
  void loadStatus();
}

async function activateProvider(event?: Event): Promise<boolean> {
  const providerId = model.value?.provider_id;
  if (!providerId || !canActivate.value || activating.value) return false;

  const token = ++activationGeneration;
  activating.value = true;
  clearFeedback();

  try {
    await invoke('select_tts_provider_by_id', { id: providerId });
    if (token !== activationGeneration) return false;
    selectedProviderId.value = providerId;
    emit('activate', providerId);
    return true;
  } catch (error) {
    if (token !== activationGeneration) return false;
    selectedProviderId.value = props.activeProviderId;
    if (event && event.target && 'checked' in event.target) {
      (event.target as HTMLInputElement).checked = selectedProviderId.value === providerId;
    }
    setFeedback('error', presentCommandError(error, t('tts.zonos3.error.activate')));
    return false;
  } finally {
    if (token === activationGeneration) activating.value = false;
  }
}

async function chooseVoiceWav(): Promise<void> {
  if (isVoiceBusy.value) return;
  // Hold the voice busy flag while the dialog is open so no other voice
  // operation starts and silently consumes (or drops) the picked file.
  voiceBusy.value = 'dialog';

  let picked: string | string[] | null = null;
  try {
    picked = await open({
      filters: [{ name: t('tts.zonos3.dialog_filter'), extensions: ['wav'] }],
      multiple: false,
    });
  } catch {
    setFeedback('error', t('tts.zonos3.error.dialog'));
    return;
  } finally {
    voiceBusy.value = null;
  }

  const path = Array.isArray(picked) ? picked[0] : picked;
  if (!path) return;
  await importVoice(path);
}

/**
 * One voice operation runs at a time. Failures become card feedback with the
 * operation's fallback text (backend messages are never displayed), and a
 * null result tells the caller that nothing changed.
 */
async function runVoiceOp(
  key: string,
  errorFallback: string,
  operation: () => Promise<unknown>,
): Promise<unknown | null> {
  if (isVoiceBusy.value) return null;
  const token = ++voiceOpGeneration;
  voiceBusy.value = key;
  clearFeedback();

  try {
    return await operation();
  } catch (error) {
    setFeedback('error', presentCommandError(error, errorFallback));
    return null;
  } finally {
    if (token === voiceOpGeneration) voiceBusy.value = null;
  }
}

async function importVoice(sourcePath: string): Promise<void> {
  const result = await runVoiceOp(
    'import',
    t('tts.zonos3.error.import'),
    () => invoke<unknown>(IMPORT_ZONOS3_VOICE_COMMAND, { sourcePath }),
  );
  if (result === null) return;
  if (!applySnapshot(result)) {
    setFeedback('error', t('tts.zonos3.error.contract'));
    return;
  }
  setFeedback('success', t('tts.zonos3.voice_imported'));
}

async function selectVoice(voice: Zonos3VoiceDto): Promise<void> {
  const result = await runVoiceOp(
    `select:${voice.voice_id}`,
    t('tts.zonos3.error.select'),
    () => invoke<unknown>(SELECT_ZONOS3_VOICE_COMMAND, { voiceId: voice.voice_id }),
  );
  if (result === null) return;
  if (!applySnapshot(result)) {
    setFeedback('error', t('tts.zonos3.error.contract'));
    return;
  }
  setFeedback('success', t('tts.zonos3.voice_selected'));
}

function startRename(voice: Zonos3VoiceDto) {
  if (isVoiceBusy.value) return;
  clearFeedback();
  renamingVoiceId.value = voice.voice_id;
  renameDraft.value = voice.display_name;
}

function cancelRename() {
  renamingVoiceId.value = null;
  renameDraft.value = '';
}

async function confirmRename(): Promise<void> {
  const voiceId = renamingVoiceId.value;
  const displayName = renameDraft.value.trim();
  if (!voiceId || !displayName || isVoiceBusy.value) return;
  cancelRename();

  const result = await runVoiceOp(
    `rename:${voiceId}`,
    t('tts.zonos3.error.rename'),
    () => invoke<unknown>(RENAME_ZONOS3_VOICE_COMMAND, { voiceId, displayName }),
  );
  if (result === null) return;
  if (!applySnapshot(result)) {
    setFeedback('error', t('tts.zonos3.error.contract'));
    return;
  }
  setFeedback('success', t('tts.zonos3.voice_renamed'));
}

async function removeVoice(voice: Zonos3VoiceDto): Promise<void> {
  if (isVoiceBusy.value) return;
  // Same confirmation dialog as the Silero voices (shared tts.remove_voice.*).
  const confirmed = await confirm(t('tts.remove_voice.message', { name: voice.display_name }), {
    title: t('tts.remove_voice.title'),
    kind: 'warning',
  });
  if (!confirmed) return;

  const result = await runVoiceOp(
    `delete:${voice.voice_id}`,
    t('tts.zonos3.error.delete'),
    () => invoke<unknown>(DELETE_ZONOS3_VOICE_COMMAND, { voiceId: voice.voice_id }),
  );
  if (result === null) return;
  if (!applySnapshot(result)) {
    setFeedback('error', t('tts.zonos3.error.contract'));
    return;
  }
  setFeedback('success', t('tts.zonos3.voice_deleted'));
}

function stopPreview() {
  if (previewingVoiceId.value === null) return;
  previewGeneration += 1;
  previewingVoiceId.value = null;
  invoke('stop_preview').catch(() => {});
}

/**
 * Select the main model (backbone GGUF). Success replaces the snapshot (the
 * backend reports the persisted choice); a failure leaves the DOM select on
 * the user's pick, so the caller restores the persisted value.
 */
async function selectBackboneValue(value: string): Promise<boolean> {
  if (backboneBusy.value) return false;
  backboneBusy.value = true;
  clearFeedback();

  try {
    const result = await invoke<unknown>(SELECT_ZONOS3_BACKBONE_COMMAND, { value });
    if (!applySnapshot(result)) {
      setFeedback('error', t('tts.zonos3.error.contract'));
      return false;
    }
    setFeedback('success', t('tts.zonos3.backbone.selected'));
    return true;
  } catch (error) {
    setFeedback('error', presentCommandError(error, t('tts.zonos3.error.select_backbone')));
    // Re-read the status so the select shows the persisted choice again.
    void loadStatus();
    return false;
  } finally {
    backboneBusy.value = false;
  }
}

async function onBackboneChange(event: Event): Promise<void> {
  const target = event.target as HTMLSelectElement;
  const value = target.value;
  const applied = await selectBackboneValue(value);
  if (!applied) target.value = backboneSelectValue.value;
}

/** Pick an external GGUF via the dialog; the file is used in place, no copy. */
async function chooseBackboneFile(): Promise<void> {
  if (backboneBusy.value) return;
  backboneBusy.value = true;
  clearFeedback();

  let picked: string | string[] | null = null;
  try {
    picked = await open({
      filters: [{ name: t('tts.zonos3.backbone.dialog_filter'), extensions: ['gguf'] }],
      multiple: false,
    });
  } catch {
    setFeedback('error', t('tts.zonos3.error.backbone_dialog'));
    return;
  } finally {
    backboneBusy.value = false;
  }

  const path = Array.isArray(picked) ? picked[0] : picked;
  if (!path) return;
  await selectBackboneValue(path);
}

/** Localized select label: the stock option is named, everything else shows its file stem. */
function backboneOptionLabel(option: { stock: boolean; display_name: string }): string {
  return option.stock
    ? `${t('tts.zonos3.backbone.stock')} (${option.display_name})`
    : option.display_name;
}

async function playVoice(voice: Zonos3VoiceDto): Promise<void> {
  if (!voice.available || previewingVoiceId.value !== null || isVoiceBusy.value) return;

  const token = ++previewGeneration;
  previewingVoiceId.value = voice.voice_id;
  clearFeedback();

  try {
    await invoke(PREVIEW_ZONOS3_VOICE_COMMAND, {
      voiceId: voice.voice_id,
      speakerDevice: props.speakerDevice,
      speakerVolume: props.speakerVolume,
      voiceTransformEnabled: false,
      pitch: 0,
      speed: 0,
      volume: 100,
      enhanceEnabled: false,
      enhanceAttenDb: 12,
      dspSettings: null,
    });
  } catch (error) {
    if (token !== previewGeneration) return;
    setFeedback('error', presentCommandError(error, t('tts.zonos3.error.play')));
    // Playback can fail because the stored WAV disappeared; re-read the
    // status so availability and readiness catch up.
    void loadStatus();
  } finally {
    if (token === previewGeneration) previewingVoiceId.value = null;
  }
}

function mergeVoicesChanged(raw: unknown) {
  const current = status.value;
  const payload = convertZonos3VoicesChanged(raw);
  if (!current || !payload) return;
  const next: Zonos3StatusDto = {
    ...current,
    voices: payload.voices,
    selected_voice_id: payload.selectedVoiceId,
  };
  status.value = next;
  syncTransientVoiceState(next.voices);
}

function mergeRuntimeChanged(raw: unknown) {
  const current = status.value;
  const payload = convertZonos3RuntimeChanged(raw);
  if (!current || !payload || payload.providerId !== current.model.provider_id) return;
  status.value = {
    ...current,
    runtime: {
      load_state: payload.loadState,
      active_request_id: payload.activeRequestId,
      error_code: payload.errorCode,
    },
  };
}

watch(
  () => props.activeProviderId,
  (id) => {
    selectedProviderId.value = id;
  },
  { immediate: true },
);

onMounted(() => {
  void loadStatus();
  void listenerScope.track(listen('zonos3-models-changed', () => {
    if (!listenerScope.disposed) void loadStatus();
  })).catch(error => debugWarn('[TtsZonos3Card] Failed to subscribe to model changes:', error));
  void listenerScope.track(listen('zonos3-voices-changed', (event: TauriEvent<unknown>) => {
    if (!listenerScope.disposed) mergeVoicesChanged(event.payload);
  })).catch(error => debugWarn('[TtsZonos3Card] Failed to subscribe to voice changes:', error));
  void listenerScope.track(listen('zonos3-runtime-changed', (event: TauriEvent<unknown>) => {
    if (!listenerScope.disposed) mergeRuntimeChanged(event.payload);
  })).catch(error => debugWarn('[TtsZonos3Card] Failed to subscribe to runtime changes:', error));
});

onBeforeUnmount(() => {
  listenerScope.dispose();
  stopPreview();
});
</script>

<template>
  <ProviderCard
    :title="t('tts.zonos3.title')"
    :icon="Cpu"
    :active="isActive"
    :selectable="false"
    :collapsible="false"
  >
    <template #header-actions>
      <button
        type="button"
        class="ui-icon-button zonos3-refresh-button"
        :title="t('tts.zonos3.refresh')"
        :aria-label="t('tts.zonos3.refresh')"
        :disabled="loading"
        @click="refreshStatus"
      >
        <RefreshCw :size="18" :class="{ 'ui-spin': loading }" aria-hidden="true" />
      </button>
    </template>

    <div class="card-content-inner" :aria-busy="loading">
      <div v-if="listError" class="local-model-message local-model-message--error" role="alert">
        <span class="local-model-message-text">{{ listError }}</span>
        <button type="button" class="ui-button ui-button--compact" @click="refreshStatus">
          {{ t('tts.zonos3.retry') }}
        </button>
      </div>

      <p v-if="loading && status === null" class="ui-hint">{{ t('tts.zonos3.loading') }}</p>

      <template v-else-if="model">
        <div v-if="model.install_state === 'missing'" class="zonos3-install-missing">
          <p class="ui-hint">{{ t('tts.zonos3.model_missing', { name: model.display_name }) }}</p>
          <p class="ui-hint">{{ t('tts.zonos3.model_missing_hint') }}</p>
          <button
            type="button"
            class="ui-button ui-button--compact zonos3-open-install-button"
            @click="emit('open-install')"
          >{{ t('tts.zonos3.open_install') }}</button>
        </div>

        <template v-else>
          <div class="local-model-list" role="radiogroup" :aria-label="t('tts.zonos3.models')">
            <label
              class="local-model-row"
              :class="{ 'local-model-row--active': isActive }"
            >
              <input
                class="local-model-radio"
                type="radio"
                name="zonos3-provider"
                :value="model.provider_id"
                :checked="selectedProviderId === model.provider_id"
                :aria-busy="activating"
                :disabled="!canActivate || activating"
                @change="activateProvider($event)"
              />
              <span class="local-model-name ui-choice-label">{{ model.display_name }}</span>
              <span class="zonos3-model-language" :title="languageTitle()">{{ languageBadge.code }}</span>
              <span
                class="local-model-status"
                :class="`local-model-status--${installKind}`"
              >{{ installLabel }}</span>
            </label>
          </div>

          <p v-if="showRuntimeLine" class="ui-hint zonos3-runtime-line">
            {{ t('tts.zonos3.engine_label') }}:
            <span class="zonos3-runtime-state" :class="`local-model-status--${runtimeKind}`">{{ runtimeLabel }}</span>
          </p>

          <p v-if="model.install_state === 'broken'" class="ui-hint">{{ t('tts.zonos3.model_broken_hint') }}</p>
          <p v-else-if="model.install_state === 'installed_outdated'" class="ui-hint">{{ t('tts.zonos3.hint.outdated') }}</p>

          <button
            v-if="model.install_state === 'broken'"
            type="button"
            class="ui-button ui-button--compact zonos3-open-install-button"
            @click="emit('open-install')"
          >{{ t('tts.zonos3.open_install') }}</button>
        </template>

        <div v-if="showBackboneSection" class="zonos3-backbone-section">
          <span class="ui-label zonos3-field-label">{{ t('tts.zonos3.backbone.label') }}</span>
          <div class="zonos3-backbone-row">
            <select
              class="ui-select zonos3-backbone-select"
              :value="backboneSelectValue"
              :aria-label="t('tts.zonos3.backbone.label')"
              :disabled="backboneBusy"
              @change="onBackboneChange"
            >
              <option v-for="option in backboneOptions" :key="option.value" :value="option.value">
                {{ backboneOptionLabel(option) }}
              </option>
              <option v-if="backboneMissingOption" :value="backboneMissingOption.value" disabled>
                {{ backboneMissingOption.value }} — {{ t('tts.zonos3.backbone.missing') }}
              </option>
            </select>
            <button
              type="button"
              class="ui-icon-button zonos3-backbone-refresh-button"
              :title="t('tts.zonos3.backbone.refresh')"
              :aria-label="t('tts.zonos3.backbone.refresh')"
              :disabled="backboneBusy || loading"
              @click="refreshStatus"
            >
              <RefreshCw :size="16" :class="{ 'ui-spin': loading }" aria-hidden="true" />
            </button>
            <button
              type="button"
              class="ui-button ui-button--compact zonos3-backbone-file-button"
              :disabled="backboneBusy"
              @click="chooseBackboneFile"
            >
              <FolderOpen :size="16" aria-hidden="true" />
              {{ t('tts.zonos3.backbone.pick_file') }}
            </button>
          </div>
          <p v-if="backboneUnavailable" class="ui-hint zonos3-backbone-unavailable">
            {{ t('tts.zonos3.backbone.unavailable') }}
          </p>
          <p class="ui-hint">{{ t('tts.zonos3.backbone.hint') }}</p>
        </div>

        <div class="zonos3-voice-section">
          <span class="ui-label zonos3-field-label">{{ t('tts.zonos3.voice_label') }} — {{ model.display_name }}</span>

          <div v-if="voices.length > 0" class="zonos3-voice-list" role="radiogroup" :aria-label="t('tts.zonos3.voices')">
            <label
              v-for="voice in voices"
              :key="voice.voice_id"
              class="zonos3-voice-row"
              :class="{ 'zonos3-voice-row--unavailable': !voice.available }"
            >
              <template v-if="renamingVoiceId === voice.voice_id">
                <input
                  class="ui-input zonos3-rename-input"
                  type="text"
                  v-model="renameDraft"
                  :placeholder="t('tts.zonos3.rename_placeholder')"
                  :aria-label="t('tts.zonos3.rename_placeholder')"
                  :disabled="isVoiceBusy"
                  @keydown.enter.prevent="confirmRename"
                  @keydown.escape="cancelRename"
                />
                <button
                  type="button"
                  class="ui-icon-button zonos3-rename-save-button"
                  :title="t('tts.zonos3.rename_save')"
                  :aria-label="t('tts.zonos3.rename_save')"
                  :disabled="isVoiceBusy || renameDraft.trim().length === 0"
                  @click="confirmRename"
                >
                  <Check :size="16" aria-hidden="true" />
                </button>
                <button
                  type="button"
                  class="ui-icon-button zonos3-rename-cancel-button"
                  :title="t('tts.zonos3.rename_cancel')"
                  :aria-label="t('tts.zonos3.rename_cancel')"
                  @click="cancelRename"
                >
                  <X :size="16" aria-hidden="true" />
                </button>
              </template>

              <template v-else>
                <input
                  v-if="voice.available"
                  class="local-model-radio"
                  type="radio"
                  name="zonos3-voice"
                  :value="voice.voice_id"
                  :checked="selectedVoiceId === voice.voice_id"
                  :aria-busy="isVoiceBusy"
                  :disabled="isVoiceBusy"
                  @change="selectVoice(voice)"
                />
                <span class="zonos3-voice-name ui-choice-label">{{ voice.display_name }}</span>
                <span v-if="voice.available" class="zonos3-voice-duration">
                  {{ t('tts.zonos3.duration', { seconds: formatDuration(voice.duration_seconds) }) }}
                </span>
                <span
                  v-else
                  class="local-model-status local-model-status--error"
                >{{ t('tts.zonos3.voice_unavailable') }}</span>
                <span v-if="voice.available" class="zonos3-voice-actions">
                  <button
                    type="button"
                    class="ui-icon-button zonos3-listen-button"
                    :title="t('tts.zonos3.listen')"
                    :aria-label="t('tts.zonos3.listen')"
                    :disabled="isVoiceBusy || previewingVoiceId !== null"
                    @click="playVoice(voice)"
                  >
                    <Play :size="18" aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    class="ui-icon-button zonos3-stop-button"
                    :title="t('tts.zonos3.stop')"
                    :aria-label="t('tts.zonos3.stop')"
                    :disabled="previewingVoiceId !== voice.voice_id"
                    @click="stopPreview"
                  >
                    <Square :size="16" aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    class="ui-icon-button zonos3-rename-button"
                    :title="t('tts.zonos3.rename')"
                    :aria-label="t('tts.zonos3.rename')"
                    :disabled="isVoiceBusy"
                    @click="startRename(voice)"
                  >
                    <Pencil :size="16" aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    class="ui-icon-button zonos3-delete-button"
                    :title="t('tts.zonos3.delete')"
                    :aria-label="t('tts.zonos3.delete')"
                    :disabled="isVoiceBusy"
                    @click="removeVoice(voice)"
                  >
                    <Trash2 :size="16" aria-hidden="true" />
                  </button>
                </span>
              </template>
            </label>
          </div>
          <p v-else class="ui-hint">{{ t('tts.zonos3.no_voices') }}</p>

          <p class="ui-hint">{{ voices.length > 0 ? t('tts.zonos3.voice_hint') : t('tts.zonos3.no_voices_hint') }}</p>

          <button
            type="button"
            class="ui-button ui-button--compact zonos3-import-button"
            :disabled="isVoiceBusy"
            @click="chooseVoiceWav"
          >
            <Loader2 v-if="isVoiceBusy" :size="16" class="ui-spin" aria-hidden="true" />
            {{ t('tts.zonos3.import_wav') }}
          </button>
        </div>

        <p v-if="needsVoice" class="ui-hint zonos3-needs-voice">{{ t('tts.zonos3.needs_voice') }}</p>
        <p v-else-if="selectedVoiceUnavailable" class="ui-hint">{{ t('tts.zonos3.hint.voice_unavailable') }}</p>

        <div
          v-if="feedback"
          class="local-model-message"
          :class="`local-model-message--${feedback.kind}`"
          :role="feedback.kind === 'error' ? 'alert' : 'status'"
        >
          <span class="local-model-message-text">{{ feedback.text }}</span>
        </div>
      </template>
    </div>
  </ProviderCard>
</template>

<style scoped>
.card-content-inner {
  padding-top: 8px;
  min-width: 0;
}

.zonos3-install-missing {
  padding: 4px 0 2px;
  min-width: 0;
}

.zonos3-install-missing .ui-hint:first-child {
  margin-top: 0;
}

.zonos3-open-install-button {
  margin-top: var(--ui-row-label-gap-stack);
}

.zonos3-model-language {
  flex: 0 0 auto;
  padding: 1px 6px;
  border: 1px solid var(--color-border-strong);
  border-radius: 6px;
  font-size: var(--ui-text-size-hint);
  font-weight: var(--ui-text-weight-label);
  line-height: var(--ui-line-height-control);
  color: var(--color-text-secondary);
}

.zonos3-runtime-line {
  margin-top: var(--ui-row-label-gap-stack);
  min-width: 0;
}

.zonos3-runtime-state {
  white-space: nowrap;
}

.zonos3-backbone-section {
  margin-top: 12px;
  min-width: 0;
}

.zonos3-backbone-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  min-width: 0;
}

.zonos3-backbone-select {
  flex: 1 1 200px;
  min-width: 0;
}

.zonos3-backbone-file-button {
  flex-shrink: 0;
}

.zonos3-backbone-unavailable {
  color: var(--color-text-secondary);
}

.zonos3-voice-section {
  margin-top: 12px;
  padding-top: 12px;
  border-top: 1px solid var(--color-border);
  min-width: 0;
}

.zonos3-field-label {
  display: block;
  margin-bottom: var(--ui-row-label-gap-stack);
}

.zonos3-voice-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.zonos3-voice-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  min-width: 0;
  padding: 4px 0;
  cursor: pointer;
}

.zonos3-voice-row--unavailable {
  cursor: default;
}

.zonos3-voice-name {
  min-width: 0;
  overflow-wrap: anywhere;
}

.zonos3-voice-duration {
  flex-shrink: 0;
  white-space: nowrap;
  color: var(--color-text-secondary);
  font-size: var(--ui-text-size-hint);
}

.zonos3-voice-actions {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-wrap: wrap;
  min-width: 0;
  margin-left: auto;
}

.zonos3-rename-input {
  flex: 1 1 160px;
  min-width: 0;
}

.zonos3-stop-button {
  border-color: var(--danger-border);
  border-radius: 6px;
  background: var(--color-bg-field);
  color: var(--color-danger);
}

.zonos3-stop-button svg {
  width: 16px;
  height: 16px;
}

.zonos3-stop-button:hover:not(:disabled) {
  background: var(--danger-bg-weak);
}

.zonos3-stop-button:disabled {
  opacity: 0.45;
}

.zonos3-delete-button:hover:not(:disabled) {
  color: var(--color-danger);
}

.zonos3-import-button {
  margin-top: var(--ui-row-label-gap-stack);
}

@media (max-width: 520px) {
  .zonos3-runtime-state {
    white-space: normal;
  }
}
</style>

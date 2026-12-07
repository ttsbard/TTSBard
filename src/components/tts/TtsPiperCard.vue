<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { Cpu, Loader2, RefreshCw } from 'lucide-vue-next';
import ProviderCard from '../shared/ProviderCard.vue';
import type { PiperModelSettingsDto, TtsProviderInfoDto } from '../../types/settings';
import { t } from '../../i18n';
import { presentCommandError } from '../../ipc/commandError';
import { getPiperProviderUiStatus } from '../ttsProviderSelection';
import './local-model-list.css';

interface Props {
  providers: TtsProviderInfoDto[];
  activeId?: string | null;
  /** Model configured as the universal fallback reserve (ROADMAP-147). */
  fallbackModelId?: string | null;
  /**
   * Model actually serving synthesis through the reserve (from
   * `active_provider_id`). Compared directly: an old job can keep a snapshot
   * pair whose serving model differs from the assigned one.
   */
  activeFallbackModelId?: string | null;
  loading?: Record<string, boolean>;
  errors?: Record<string, string | null>;
  modelSettings?: Record<string, PiperModelSettingsDto>;
}

const props = withDefaults(defineProps<Props>(), {
  activeId: null,
  fallbackModelId: null,
  activeFallbackModelId: null,
  loading: () => ({}),
  errors: () => ({}),
  modelSettings: () => ({}),
});

interface Emits {
  (e: 'select', id: string): void;
  (e: 'refreshed', providers: TtsProviderInfoDto[]): void;
}

const emit = defineEmits<Emits>();

const REFRESH_PIPER_MODELS_COMMAND = 'refresh_piper_models';
const SET_PIPER_MODEL_SETTINGS_COMMAND = 'set_piper_model_synthesis_settings';

const PIPER_PAUSE_MS_MIN = 0;
const PIPER_PAUSE_MS_MAX = 1000;
const PIPER_SETTINGS_DEFAULTS: PiperModelSettingsDto = {
  sentence_split: true,
  pause_ms: 0,
};

interface PiperStatus {
  kind: 'none' | 'loading' | 'ready' | 'error';
  text: string;
  title?: string;
}

interface PiperRow {
  provider: TtsProviderInfoDto;
  status: PiperStatus;
}

const refreshing = ref(false);
const refreshError = ref<string | null>(null);

const isActive = computed(() => props.activeId !== null);

function rowStatus(provider: TtsProviderInfoDto): PiperStatus {
  const ui = getPiperProviderUiStatus(
    provider,
    !!props.loading[provider.id],
    props.errors[provider.id],
  );
  if (ui.kind === 'loading') return { kind: 'loading', text: t('tts.model.loading') };
  if (ui.kind === 'ready') return { kind: 'ready', text: t('tts.model.ready') };
  if (ui.kind === 'error') {
    return { kind: 'error', text: t('tts.model.load_error'), title: ui.label };
  }
  return { kind: 'none', text: '' };
}

const rows = computed<PiperRow[]>(() =>
  props.providers.map(provider => ({ provider, status: rowStatus(provider) })),
);

const failedRows = computed(() => rows.value.filter(row => row.status.kind === 'error'));

async function refreshModels(): Promise<void> {
  if (refreshing.value) return;

  refreshing.value = true;
  refreshError.value = null;
  try {
    const result = await invoke<TtsProviderInfoDto[]>(REFRESH_PIPER_MODELS_COMMAND);
    emit('refreshed', Array.isArray(result) ? result : []);
  } catch (error) {
    refreshError.value = presentCommandError(error, t('tts.piper.error.refresh'));
  } finally {
    refreshing.value = false;
  }
}

// ── Per-model synthesis settings (ROADMAP-146) ──────────────────────────────
// The block shows the selected model only. Values are edited locally and saved
// to the backend immediately; the canonical snapshot arrives via the parent
// settings reload. `lastCommanded` marks values newer than the last received
// snapshot so a settings-changed reload can never roll back an unsaved or
// in-flight local edit.

const applied = ref<Record<string, PiperModelSettingsDto>>({});
const saving = ref<Record<string, boolean>>({});
const saveError = ref<Record<string, string | null>>({});
const lastCommanded = ref<Record<string, PiperModelSettingsDto>>({});
const lastSent = ref<Record<string, PiperModelSettingsDto>>({});
const commandSeq = ref<Record<string, number>>({});

function sameSettings(
  a?: PiperModelSettingsDto | null,
  b?: PiperModelSettingsDto | null,
): boolean {
  return (
    !!a && !!b && a.sentence_split === b.sentence_split && a.pause_ms === b.pause_ms
  );
}

function clampPause(value: number): number {
  if (!Number.isFinite(value)) return PIPER_PAUSE_MS_MIN;
  return Math.min(PIPER_PAUSE_MS_MAX, Math.max(PIPER_PAUSE_MS_MIN, Math.round(value)));
}

function displayed(id: string): PiperModelSettingsDto {
  return applied.value[id] ?? props.modelSettings?.[id] ?? { ...PIPER_SETTINGS_DEFAULTS };
}

const selectedProvider = computed(() =>
  props.activeId ? props.providers.find(provider => provider.id === props.activeId) ?? null : null,
);

const selectedSettings = computed(() =>
  selectedProvider.value ? displayed(selectedProvider.value.id) : null,
);

watch(
  () => props.modelSettings,
  incoming => {
    const map = incoming ?? {};
    for (const id of Object.keys(map)) {
      const commanded = lastCommanded.value[id];
      if (commanded && !sameSettings(map[id], commanded)) {
        // The snapshot predates the local command: keep the local value.
        continue;
      }
      applied.value[id] = { ...map[id] };
      if (commanded && sameSettings(map[id], commanded)) {
        // The backend caught up with the local command.
        delete lastCommanded.value[id];
        delete lastSent.value[id];
      }
    }
  },
  { deep: true, immediate: true },
);

function updateSelectedSettings(patch: Partial<PiperModelSettingsDto>): void {
  const provider = selectedProvider.value;
  if (!provider) return;
  const id = provider.id;
  const next: PiperModelSettingsDto = {
    ...displayed(id),
    ...patch,
    pause_ms: clampPause({ ...displayed(id), ...patch }.pause_ms),
  };
  applied.value[id] = next;
  lastCommanded.value[id] = next;
  commandSeq.value[id] = (commandSeq.value[id] ?? 0) + 1;
  void saveSelected(id);
}

function onSplitToggle(event: Event): void {
  updateSelectedSettings({ sentence_split: (event.target as HTMLInputElement).checked });
}

function onPauseChange(event: Event): void {
  updateSelectedSettings({ pause_ms: Number((event.target as HTMLInputElement).value) });
}

async function saveSelected(id: string): Promise<void> {
  if (saving.value[id]) return; // the trailing loop below sends newer edits
  saving.value[id] = true;
  saveError.value[id] = null;
  try {
    // Trailing loop: every edit buffered while a request was in flight is
    // sent afterwards; only the newest value per model reaches the backend.
    for (;;) {
      const payload = lastCommanded.value[id];
      if (!payload || sameSettings(payload, lastSent.value[id])) break;
      const seq = commandSeq.value[id];
      lastSent.value[id] = payload;
      try {
        await invoke(SET_PIPER_MODEL_SETTINGS_COMMAND, {
          providerId: id,
          sentenceSplit: payload.sentence_split,
          pauseMs: payload.pause_ms,
        });
        if (commandSeq.value[id] === seq) saveError.value[id] = null;
      } catch (error) {
        if (commandSeq.value[id] === seq) {
          delete lastSent.value[id];
          saveError.value[id] = presentCommandError(error, t('tts.piper.error.settings_save'));
          break; // attempted values stay visible; retry re-runs the loop
        }
        // Superseded by a newer edit: fall through to its payload.
      }
    }
  } finally {
    saving.value[id] = false;
  }
}

function retrySave(): void {
  const provider = selectedProvider.value;
  if (!provider) return;
  void saveSelected(provider.id);
}
</script>

<template>
  <ProviderCard
    :title="t('tts.piper.title')"
    :icon="Cpu"
    :active="isActive"
    :selectable="false"
    :collapsible="false"
  >
    <template #header-actions>
      <button
        type="button"
        class="ui-icon-button piper-refresh-button"
        :title="t('tts.piper.refresh')"
        :aria-label="t('tts.piper.refresh')"
        :disabled="refreshing"
        @click="refreshModels"
      >
        <RefreshCw :size="18" :class="{ 'ui-spin': refreshing }" aria-hidden="true" />
      </button>
    </template>

    <div class="card-content-inner" :aria-busy="refreshing">
      <div v-if="refreshError" class="local-model-message local-model-message--error" role="alert">
        <span class="local-model-message-text">{{ refreshError }}</span>
        <button type="button" class="ui-button ui-button--compact" @click="refreshModels">
          {{ t('tts.piper.retry') }}
        </button>
      </div>

      <p v-if="refreshing && providers.length === 0" class="ui-hint">{{ t('tts.piper.loading') }}</p>

      <div v-else-if="providers.length === 0" class="piper-empty">
        <p class="ui-hint">{{ t('tts.piper.empty') }}</p>
        <p class="ui-hint">{{ t('tts.piper.empty_hint') }}</p>
      </div>

      <template v-else>
        <div class="local-model-list" role="radiogroup" :aria-label="t('tts.piper.title')">
          <label
            v-for="row in rows"
            :key="row.provider.id"
            class="local-model-row"
            :class="{
              'local-model-row--active': row.provider.id === activeId,
              'local-model-row--fallback': row.provider.id === activeFallbackModelId,
            }"
          >
            <input
              class="local-model-radio"
              type="radio"
              name="piper-provider"
              :checked="row.provider.id === activeId"
              :disabled="!!loading[row.provider.id]"
              :aria-busy="!!loading[row.provider.id]"
              @change="emit('select', row.provider.id)"
            />
            <span class="local-model-name ui-choice-label">{{ row.provider.display_name }}</span>
            <span
              v-if="row.provider.id === activeFallbackModelId || row.provider.id === fallbackModelId"
              class="local-model-fallback-tag"
              :class="{ 'local-model-fallback-tag--idle': row.provider.id !== activeFallbackModelId }"
            >{{ t('tts.fallback.badge') }}</span>
            <Loader2
              v-if="row.status.kind === 'loading'"
              :size="14"
              class="ui-spin"
              aria-hidden="true"
            />
            <span
              v-if="row.status.kind !== 'none'"
              class="local-model-status"
              :class="`local-model-status--${row.status.kind}`"
              :title="row.status.title"
            >{{ row.status.text }}</span>
          </label>
        </div>

        <div
          v-if="selectedProvider && selectedSettings"
          :key="`settings-${selectedProvider.id}`"
          class="piper-model-settings"
        >
          <div class="ui-label piper-settings-title">
            {{ t('tts.piper.settings_title') }} — {{ selectedProvider.display_name }}
          </div>

          <label class="ui-choice-label piper-settings-split">
            <input
              type="checkbox"
              class="ui-choice-input"
              name="piper-sentence-split"
              :checked="selectedSettings.sentence_split"
              :disabled="!!saving[selectedProvider.id]"
              aria-describedby="piper-split-hint"
              @change="onSplitToggle"
            />
            <span>{{ t('tts.piper.settings_split') }}</span>
          </label>
          <p id="piper-split-hint" class="ui-hint ui-hint--choice">
            {{ t('tts.piper.settings_split_hint') }}
          </p>

          <div class="ui-row piper-settings-pause-row">
            <label class="ui-label piper-settings-pause-label" for="piper-pause-input">
              {{ t('tts.piper.settings_pause') }}
            </label>
            <input
              id="piper-pause-input"
              type="number"
              class="ui-input piper-pause-input"
              name="piper-pause-ms"
              :min="PIPER_PAUSE_MS_MIN"
              :max="PIPER_PAUSE_MS_MAX"
              step="1"
              :value="selectedSettings.pause_ms"
              :disabled="!selectedSettings.sentence_split || !!saving[selectedProvider.id]"
              :aria-label="t('tts.piper.settings_pause')"
              aria-describedby="piper-pause-hint"
              @change="onPauseChange"
            />
          </div>
          <p id="piper-pause-hint" class="ui-hint">{{ t('tts.piper.settings_pause_hint') }}</p>

          <div
            v-if="saveError[selectedProvider.id]"
            class="local-model-message local-model-message--error piper-settings-error"
            role="alert"
          >
            <span class="local-model-message-text">{{ saveError[selectedProvider.id] }}</span>
            <button
              type="button"
              class="ui-button ui-button--compact"
              @click="retrySave"
            >
              {{ t('tts.piper.retry') }}
            </button>
          </div>
        </div>

        <div
          v-for="row in failedRows"
          :key="`error-${row.provider.id}`"
          class="local-model-message local-model-message--error"
          role="alert"
        >
          <span class="local-model-message-text">{{ row.status.title ?? row.status.text }}</span>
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

.piper-empty {
  padding: 4px 0 2px;
}

.piper-empty .ui-hint:first-child {
  margin-top: 0;
}

.piper-model-settings {
  margin-top: 12px;
  padding-top: 12px;
  border-top: 1px solid var(--color-border);
  min-width: 0;
}

.piper-settings-title {
  display: block;
  margin-bottom: var(--ui-row-label-gap-stack);
}

.piper-settings-split {
  margin-top: 2px;
}

/* The pause hint belongs to its row, so the row yields its default bottom
   margin and the hint's standard 6 px gap applies. */
.piper-settings-pause-row {
  margin-top: 8px;
  margin-bottom: 0;
}

.piper-settings-pause-label {
  flex: 0 1 auto;
  min-width: 0;
}

.piper-pause-input {
  flex: 0 0 auto;
  width: 88px;
}

.piper-settings-error {
  margin-top: 8px;
}
</style>

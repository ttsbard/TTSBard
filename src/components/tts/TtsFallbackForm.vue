<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import type {
  TtsFallbackPhase,
  TtsFallbackSettingsDto,
  TtsFallbackStateDto,
} from '../../ipc/ttsFallback';
import { RotateCw } from 'lucide-vue-next';
import { t } from '../../i18n';
import {
  fallbackReasonText,
  fallbackSelectOptions,
  isTextErrorFallback,
  selectedFallbackOption,
  showsFallbackProbe,
} from './ttsFallbackView';
import './local-model-list.css';

interface Props {
  state: TtsFallbackStateDto | null;
  /** Provider kind of the panel's primary; candidates of the same kind pause the mode. */
  primaryKind?: string | null;
  loading?: boolean;
  saving?: boolean;
  probing?: boolean;
  error?: string | null;
}

const props = withDefaults(defineProps<Props>(), {
  state: null,
  primaryKind: null,
  loading: false,
  saving: false,
  probing: false,
  error: null,
});

interface Emits {
  (e: 'save', patch: Partial<TtsFallbackSettingsDto>): void;
  (e: 'probe'): void;
  (e: 'retry'): void;
}

const emit = defineEmits<Emits>();

// Backend-validated ranges (config::settings TTS_FALLBACK_*); the command
// rejects out-of-range values, so the form clamps before saving.
const TIMEOUT_MIN = 5;
const TIMEOUT_MAX = 600;
const PHRASE_COUNT_MIN = 1;
const PHRASE_COUNT_MAX = 10;

const FALLBACK_DEFAULTS: TtsFallbackSettingsDto = {
  enabled: false,
  provider_id: null,
  timeout_secs: 90,
  phrase_count: 5,
};

function clampInt(value: number, min: number, max: number): number {
  if (!Number.isFinite(value)) return min;
  return Math.min(max, Math.max(min, Math.round(value)));
}

// Locally edited settings newer than the last received snapshot, so a state
// refresh can never roll back an in-flight edit. Cleared once the backend
// returns exactly the commanded values.
const pendingSettings = ref<TtsFallbackSettingsDto | null>(null);

function sameSettings(a: TtsFallbackSettingsDto, b: TtsFallbackSettingsDto): boolean {
  return (
    a.enabled === b.enabled
    && a.provider_id === b.provider_id
    && a.timeout_secs === b.timeout_secs
    && a.phrase_count === b.phrase_count
  );
}

const displayed = computed<TtsFallbackSettingsDto>(
  () => pendingSettings.value ?? props.state?.settings ?? { ...FALLBACK_DEFAULTS },
);

watch(
  () => props.state?.settings,
  (incoming) => {
    if (!incoming || !pendingSettings.value) return;
    if (sameSettings(incoming, pendingSettings.value)) pendingSettings.value = null;
  },
  { immediate: true, deep: true },
);

function commandSettings(patch: Partial<TtsFallbackSettingsDto>): void {
  const next: TtsFallbackSettingsDto = { ...displayed.value, ...patch };
  pendingSettings.value = next;
  emit('save', patch);
}

const options = computed(() =>
  props.state ? fallbackSelectOptions(props.state, props.primaryKind) : [],
);

const selectedOption = computed(() =>
  props.state ? selectedFallbackOption(props.state, props.primaryKind) : null,
);

const selectedTitle = computed(() => selectedOption.value?.label ?? '');

function optionLabel(option: (typeof options.value)[number]): string {
  if (option.missing) return `${option.label} ${t('tts.fallback.missing_suffix')}`;
  if (option.sameKind) return `${option.label} ${t('tts.fallback.same_kind_suffix')}`;
  return option.label;
}

function onEnabledChange(event: Event): void {
  const enabled = (event.target as HTMLInputElement).checked;
  // Enabling the mode without a reserve must not leave the user with a
  // collapsed row and no way forward: reveal the provider fields.
  if (enabled && !displayed.value.provider_id) openSettings();
  commandSettings({ enabled });
}

// When enabling without a reserve, focus the revealed provider field.
const providerSelectRef = ref<HTMLSelectElement | null>(null);
const disclosureRef = ref<HTMLButtonElement | null>(null);

function openSettings(): void {
  expanded.value = true;
  void nextTick(() => {
    (providerSelectRef.value ?? disclosureRef.value)?.focus();
  });
}

function onProviderChange(event: Event): void {
  const value = (event.target as HTMLSelectElement).value;
  commandSettings({ provider_id: value === '' ? null : value });
}

function onTimeoutChange(event: Event): void {
  const raw = Number((event.target as HTMLInputElement).value);
  const value = clampInt(raw, TIMEOUT_MIN, TIMEOUT_MAX);
  commandSettings({ timeout_secs: value });
}

function onPhraseCountChange(event: Event): void {
  const raw = Number((event.target as HTMLInputElement).value);
  const value = clampInt(raw, PHRASE_COUNT_MIN, PHRASE_COUNT_MAX);
  commandSettings({ phrase_count: value });
}

// Compact-row disclosure (ROADMAP-147 stage 4): collapsed by default, the
// mode state lives in the backend snapshot and survives collapsing.
const expanded = ref(false);

function toggleSettings(): void {
  if (props.state) expanded.value = !expanded.value;
}

const phase = computed<TtsFallbackPhase | null>(() => props.state?.phase ?? null);

const textError = computed(() => !!props.state && isTextErrorFallback(props.state));

const statusKind = computed<'info' | 'warning' | 'active' | null>(() => {
  switch (phase.value) {
    case 'unavailable':
    case 'same_kind':
      return 'warning';
    case 'fallback':
    case 'probing':
      return 'active';
    default:
      return null;
  }
});

// The switch reason is only meaningful while the mode is actually engaged;
// machine keys map to localized text, unknown keys stay verbatim.
const reasonText = computed<string | null>(() => {
  if (phase.value !== 'fallback' && phase.value !== 'probing') return null;
  return fallbackReasonText(props.state?.reason ?? null);
});

// Remaining counter only for the engaged countdown in the fallback phase.
// Probing shows «Проверяем основной» without a counter; a text-error bypass
// keeps the untouched countdown, so it must not read as spent.
const remainingText = computed<string | null>(() => {
  if (phase.value !== 'fallback' || textError.value) return null;
  return (props.state?.remaining ?? 0) > 0
    ? t('tts.fallback.remaining', props.state?.remaining ?? 0)
    : null;
});

const zeroRemainingText = computed<string | null>(() => {
  if (phase.value !== 'fallback' || textError.value) return null;
  return (props.state?.remaining ?? 0) === 0
    ? t('tts.fallback.status.zero_remaining')
    : null;
});

const probeVisible = computed(() => !!props.state && showsFallbackProbe(props.state));

const probeDisabled = computed(() => phase.value === 'probing' || props.probing);

// The single status of the row: steady states (armed idle or disabled) keep
// a one-line summary — the long ready name is ellipsized with the full value
// in the title; every non-steady state wraps so the reason, counter, zero
// message and «Проверяем основной» stay readable without hover.
const steadyStatus = computed(() => phase.value === 'ready' || phase.value === 'disabled');

// The engaged mode reads as a compact chip between the title and the
// controls: short state and counter on one line, the full reason lives in the
// chip title only.
const chipText = computed<string | null>(() => {
  if (phase.value !== 'fallback') return null;
  if (textError.value) return t('tts.fallback.chip.text_error');
  // Countdown spent or a manual probe armed: the next phrase checks the primary.
  if (zeroRemainingText.value) return t('tts.fallback.chip.probe_pending');
  return remainingText.value
    ? `${t('tts.fallback.chip.active')} · ${remainingText.value}`
    : t('tts.fallback.chip.active');
});

// Pending check reads like the probing state (info), not like the engaged reserve.
const chipKind = computed<'fallback' | 'probing'>(() =>
  phase.value === 'probing' || (phase.value === 'fallback' && !!zeroRemainingText.value) ? 'probing' : 'fallback',
);

const chipVisible = computed(() => phase.value === 'fallback' || phase.value === 'probing');

const chipTitle = computed<string | undefined>(() => {
  if (phase.value !== 'fallback') return undefined;
  return [reasonText.value, textError.value ? null : zeroRemainingText.value]
    .filter(Boolean)
    .join(' ') || undefined;
});

const rowStatusText = computed<string | null>(() => {
  if (props.loading && !props.state) return t('tts.fallback.loading');
  if (!props.state) return t('tts.fallback.unavailable');
  switch (phase.value) {
    case 'unconfigured':
      return t('tts.fallback.status.unconfigured');
    case 'unavailable':
      // Name the saved choice so the unavailable entry is identified even
      // outside the select.
      return t('tts.fallback.status.unavailable', {
        id: props.state.settings.provider_id ?? '',
      });
    case 'same_kind':
      return t('tts.fallback.status.same_kind');
    case 'ready':
      // Name of the ready reserve; engine-labelled for Piper/Pocket.
      return selectedTitle.value || null;
    case 'fallback': {
      return chipText.value;
    }
    case 'probing':
      return t('tts.fallback.status.probing');
    default:
      return null;
  }
});

const busy = computed(() => props.loading || props.saving || props.probing);
</script>

<template>
  <section
    id="tts-fallback-form"
    class="tts-fallback-form"
    :class="{ 'tts-fallback-form--expanded': expanded }"
    role="group"
    :aria-label="t('tts.fallback.title')"
    :aria-busy="busy"
  >
    <div
      class="tts-fallback-row"
      :class="{ 'tts-fallback-row--clickable': state }"
      @click="toggleSettings"
    >
      <span class="ui-group-title">{{ t('tts.fallback.badge') }}</span>
      <span
        v-if="rowStatusText"
        class="tts-fallback-row-status"
        :class="[
          statusKind ? `tts-fallback-status--${statusKind}` : null,
          { 'tts-fallback-row-status--steady': steadyStatus },
          chipVisible ? ['tts-fallback-chip', `tts-fallback-chip--${chipKind}`] : null,
        ]"
        role="status"
        :title="steadyStatus && rowStatusText ? rowStatusText : chipTitle"
      >{{ rowStatusText }}</span>
      <span class="tts-fallback-row-controls">
        <button
          v-if="probeVisible"
          type="button"
          class="ui-icon-button tts-fallback-probe"
          :title="t('tts.fallback.probe')"
          :aria-label="t('tts.fallback.probe_short')"
          :disabled="probeDisabled"
          @click.stop="emit('probe')"
        >
          <RotateCw :size="18" :class="{ 'ui-spin': probeDisabled }" aria-hidden="true" />
        </button>
        <label v-if="state" class="tts-fallback-switch" @click.stop>
          <input
            type="checkbox"
            role="switch"
            name="tts-fallback-enabled"
            :checked="displayed.enabled"
            :aria-label="t('tts.fallback.enabled')"
            @change="onEnabledChange"
          />
          <span class="tts-fallback-switch-track" aria-hidden="true"></span>
        </label>
        <button
          v-if="state"
          ref="disclosureRef"
          type="button"
          class="ui-icon-button ui-icon-button--inset tts-fallback-disclosure"
          :aria-label="t('tts.fallback.disclosure')"
          :aria-expanded="expanded"
          aria-controls="tts-fallback-fields"
          @click.stop="toggleSettings"
        >
          <span aria-hidden="true">{{ expanded ? '▼' : '▶' }}</span>
        </button>
      </span>
    </div>

    <template v-if="state">
      <div v-if="expanded" id="tts-fallback-fields" class="tts-fallback-fields">
        <div class="tts-fallback-grid">
          <div class="tts-fallback-provider-row">
            <label class="ui-label ui-label--secondary tts-fallback-field-label" for="tts-fallback-provider">
              {{ t('tts.fallback.provider') }}
            </label>
            <select
              id="tts-fallback-provider"
              ref="providerSelectRef"
              class="ui-select tts-fallback-provider-select"
              :value="displayed.provider_id ?? ''"
              :title="selectedTitle"
              @change="onProviderChange"
            >
              <option v-if="!displayed.provider_id" value="" disabled>
                {{ t('tts.fallback.no_provider') }}
              </option>
              <option
                v-for="option in options"
                :key="option.id"
                :value="option.id"
                :disabled="option.sameKind || option.missing"
              >
                {{ optionLabel(option) }}
              </option>
            </select>
          </div>
          <label class="ui-label ui-label--secondary tts-fallback-field-label" for="tts-fallback-timeout">
            {{ t('tts.fallback.timeout') }}
          </label>
          <div class="tts-fallback-number-row">
            <input
              id="tts-fallback-timeout"
              type="number"
              class="ui-input tts-fallback-number-input"
              :min="TIMEOUT_MIN"
              :max="TIMEOUT_MAX"
              step="1"
              :value="displayed.timeout_secs"
              @change="onTimeoutChange"
            />
            <div class="tts-fallback-number-pair">
              <label class="ui-label ui-label--secondary tts-fallback-field-label" for="tts-fallback-phrases">
                {{ t('tts.fallback.phrases') }}
              </label>
              <input
                id="tts-fallback-phrases"
                type="number"
                class="ui-input tts-fallback-number-input tts-fallback-number-input--phrases"
                :min="PHRASE_COUNT_MIN"
                :max="PHRASE_COUNT_MAX"
                step="1"
                :value="displayed.phrase_count"
                @change="onPhraseCountChange"
              />
            </div>
          </div>
        </div>
      </div>
    </template>

    <div v-if="error" class="local-model-message local-model-message--error" role="alert">
      <div class="local-model-message-text">
        {{ error }}
        <p v-if="pendingSettings" class="ui-hint tts-fallback-unsaved">
          {{ t('tts.fallback.unsaved') }}
        </p>
      </div>
      <button type="button" class="ui-button ui-button--compact" @click="emit('retry')">
        {{ t('tts.fallback.retry') }}
      </button>
    </div>
  </section>
</template>

<style scoped>
.tts-fallback-form {
  /* Collapsed steady view (ROADMAP-147 stage 4): ~44 px overall including the
     border (5 px padding + 32 px controls + 2 px border); non-steady states
     and enlarged text grow naturally. */
  padding: 5px 12px;
  background: var(--color-bg-field);
  border: 1px solid var(--color-border);
  border-radius: 12px;
  color: var(--color-text-primary);
  min-width: 0;
}

.tts-fallback-form--expanded {
  padding-block-end: var(--ui-section-padding-y);
}

.tts-fallback-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--ui-row-label-gap-side);
}

.tts-fallback-row .ui-group-title {
  flex: 0 1 auto;
}

.tts-fallback-row--clickable {
  cursor: pointer;
}

/* Trailing controls stay as one right-pinned group even when no status text
   is shown (e.g. the mode is disabled): the auto margin does the alignment,
   no measurements. On narrow rows the status wraps and the group keeps its
   place on the line. */
.tts-fallback-row-controls {
  display: flex;
  align-items: center;
  flex: 0 0 auto;
  margin-inline-start: auto;
  gap: 4px;
  min-width: 0;
}

.tts-fallback-row-status {
  flex: 1 1 160px;
  min-width: 0;
  /* Non-steady states wrap so the reason, counter, zero message and
     «Проверяем основной» are readable in the row itself, without hover. */
  overflow-wrap: anywhere;
  font-size: var(--ui-text-size-hint);
  font-weight: var(--ui-text-weight-hint);
  color: var(--color-text-secondary);
}

/* Steady summary: a long ready-model name is shortened visually while the
   full value stays available in the title. */
.tts-fallback-row-status--steady {
  flex-basis: 5ch;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* Auto margins center the chip in the free space between the title and the
   right-pinned controls. */
.tts-fallback-chip {
  flex: 0 1 auto;
  margin-inline: auto;
  padding: 1px 10px;
  border-radius: 999px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  font-weight: 500;
}

.tts-fallback-chip--fallback {
  background: var(--ui-notice-bg-warning);
  color: var(--ui-notice-text-warning);
}

.tts-fallback-chip--probing {
  background: var(--ui-notice-bg-info);
  color: var(--ui-notice-text-info);
}

.tts-fallback-disclosure {
  width: 24px;
  font-size: 12px;
}

.tts-fallback-disclosure:hover:not(:disabled) {
  color: var(--color-text-secondary);
}

.tts-fallback-fields {
  margin-top: 6px;
  padding-top: 6px;
  border-top: 1px solid var(--color-border);
  min-width: 0;
}

/* Match the audio-card switch in AudioVbanTab. */
.tts-fallback-switch {
  position: relative;
  flex: 0 0 44px;
  height: 24px;
}

.tts-fallback-switch input {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  margin: 0;
  opacity: 0;
  cursor: pointer;
}

.tts-fallback-switch-track {
  position: absolute;
  inset: 0;
  border: 1px solid var(--color-border);
  border-radius: 24px;
  background: var(--color-bg-elevated);
  pointer-events: none;
}

.tts-fallback-switch-track::before {
  position: absolute;
  content: '';
  width: 18px;
  height: 18px;
  left: 2px;
  bottom: 2px;
  border-radius: 50%;
  background: var(--color-text-secondary);
}

.tts-fallback-switch input:checked + .tts-fallback-switch-track {
  background: var(--color-accent);
  border-color: var(--color-accent);
}

.tts-fallback-switch input:checked + .tts-fallback-switch-track::before {
  transform: translateX(20px);
  background: var(--color-text-white);
}

.tts-fallback-switch input:focus-visible + .tts-fallback-switch-track {
  outline: 2px solid var(--color-accent);
  outline-offset: 2px;
}

/* Shared grid for the expanded fields: one label column and one control
   column, so the select and the timeout field share a left edge and both
   labels start at the same line. */
.tts-fallback-grid {
  display: grid;
  grid-template-columns: minmax(0, max-content) minmax(0, 1fr);
  align-items: center;
  column-gap: var(--ui-row-label-gap-side);
  row-gap: var(--ui-row-gap);
  margin-top: var(--ui-row-gap);
  min-width: 0;
}

.tts-fallback-field-label {
  overflow-wrap: anywhere;
}

.tts-fallback-provider-row {
  grid-column: 1 / -1;
  display: grid;
  grid-template-columns: minmax(0, max-content) minmax(0, 1fr);
  align-items: center;
  gap: var(--ui-row-label-gap-side);
  min-width: 0;
}

.tts-fallback-provider-select {
  width: 100%;
  min-width: 0;
  max-width: 100%;
}

/* Keep the phrase counter near its label and allow the pair to wrap after
   the timeout field when space runs out. */
.tts-fallback-number-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--ui-row-label-gap-side);
  min-width: 0;
}

.tts-fallback-number-input {
  flex: 0 0 auto;
  /* Leave room for padding, borders and the native stepper. */
  inline-size: calc(3ch + 32px);
  padding-inline: 6px;
}

.tts-fallback-number-input--phrases {
  inline-size: calc(2ch + 32px);
}

/* The phrase label and input wrap together after the timeout field. */
.tts-fallback-number-pair {
  display: flex;
  align-items: center;
  flex: 0 1 auto;
  gap: var(--ui-row-label-gap-side);
  min-width: 0;
}

.tts-fallback-status--info {
  color: var(--color-text-secondary);
}

.tts-fallback-status--warning {
  color: var(--color-warning);
}

.tts-fallback-status--active {
  /* Accent alone is below 4.5:1 for 0.85rem text on the panel surface, so the
     state is carried by the wording and weight; the accent lives in the ring
     and badge on the card. */
  color: var(--color-text-primary);
  font-weight: 500;
}

</style>

import { t } from '../../i18n'
import type { QuickEditorMode } from '../../types/settings'

const QUICK_MODE_CYCLE: readonly QuickEditorMode[] = [
  'disabled',
  'collapse',
  'return_focus',
]

/** Next quick editor mode in the cycle `disabled → collapse → return_focus → disabled`. */
export function nextQuickMode(mode: QuickEditorMode): QuickEditorMode {
  const idx = QUICK_MODE_CYCLE.indexOf(mode)
  return QUICK_MODE_CYCLE[(idx + 1) % QUICK_MODE_CYCLE.length]
}

export function enterOutcomeLabel(mode: QuickEditorMode): string {
  switch (mode) {
    case 'disabled':
      return t('editor.submit.outcome.stay')
    case 'collapse':
      return t('editor.submit.outcome.hide_window')
    case 'return_focus':
      return t('editor.submit.outcome.return_focus')
  }
}

export function enterOutcomeLabelCompact(mode: QuickEditorMode): string {
  switch (mode) {
    case 'disabled':
      return t('editor.submit.outcome.stay')
    case 'collapse':
      return t('editor.submit.outcome.hide_compact')
    case 'return_focus':
      return t('editor.submit.outcome.return_focus')
  }
}

export type SubmitActionState = 'idle' | 'submitting' | 'accepted' | 'error'

export function submitActionState(
  isInFlight: boolean,
  lastOutcome: 'none' | 'accepted' | 'error',
): SubmitActionState {
  if (isInFlight) return 'submitting'
  switch (lastOutcome) {
    case 'accepted':
      return 'accepted'
    case 'error':
      return 'error'
    case 'none':
      return 'idle'
  }
}

/**
 * Submit intent that affects what happens to the editor text and window.
 *
 * - `quick`: plain Enter / the «Озвучить» button.
 * - `continue`: Ctrl+Enter (submit_continue) — submit and stay in the editor.
 * - `keep_text`: Alt+Enter (submit_keep_text) — one-shot inversion of the
 *   keep-text setting, quick policy applied as configured.
 * - `keep_focus`: Ctrl+Alt+Enter (submit_keep_focus) — submit, keep the text
 *   and stay in the editor (quick policy not applied).
 */
export type SubmitKeepIntent = 'quick' | 'continue' | 'keep_text' | 'keep_focus'

export type SubmitKeepDecision = {
  keepText: boolean
  applyQuickPolicy: boolean
}

export function resolveKeepText(
  setting: boolean,
  intent: SubmitKeepIntent,
): SubmitKeepDecision {
  switch (intent) {
    case 'keep_focus':
      return { keepText: true, applyQuickPolicy: false }
    case 'keep_text':
      return { keepText: !setting, applyQuickPolicy: true }
    case 'continue':
      return { keepText: setting, applyQuickPolicy: false }
    case 'quick':
      return { keepText: setting, applyQuickPolicy: true }
  }
}

/**
 * Whether the editor must stop accepting user input while a submit is in
 * flight (ROADMAP-145).
 *
 * Only when the quick policy is about to move the user out of the editor:
 * `collapse` hides the window, `return_focus` hands focus to the previous
 * window. Until that handoff completes the field still owns the keyboard, so
 * keys meant for the previous window land in the document and the stale-guard
 * in `acceptClear` then refuses to clear it. In `disabled` mode — and for the
 * intents that keep the user in the editor (Ctrl+Enter, Ctrl+Alt+Enter) —
 * typing continues: the user is legitimately starting the next phrase.
 */
export function locksEditorDuringSubmit(
  decision: SubmitKeepDecision,
  mode: QuickEditorMode,
): boolean {
  return decision.applyQuickPolicy && mode !== 'disabled'
}

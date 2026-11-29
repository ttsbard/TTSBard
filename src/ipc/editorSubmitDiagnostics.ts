/**
 * Typed diagnostics client for editor submissions (ROADMAP-145, task 004a).
 *
 * Mirrors the Rust contract in
 * `src-tauri/src/commands/editor_submit_diagnostics.rs`: metadata only — no
 * user text, no error strings, no arbitrary identifiers. Events are recorded
 * through `record_editor_submit_diagnostic` under the
 * `frontend::editor_submit` tracing target and are fire-and-forget: sync
 * throws and async rejections are swallowed so a diagnostic can never block
 * a submission or surface a UI error.
 *
 * The startup gate (`settings.logging.enabled` + live subscriber filter) is
 * immutable until restart, so the client queries
 * `get_editor_submit_diagnostics_enabled` exactly once at creation. Until the
 * answer arrives enabled, `begin()` returns `null` and no event IPC happens.
 * `dispose()` drops the client and ignores a late enabled answer.
 */

import { invoke } from '@tauri-apps/api/core'

const GET_ENABLED_COMMAND = 'get_editor_submit_diagnostics_enabled'
const RECORD_COMMAND = 'record_editor_submit_diagnostic'

/** Upper bound for one submission lifecycle, mirrored by backend validation. */
export const MAX_ELAPSED_MS = 3_600_000

/** Correlation id of one submission run; 1..=Number.MAX_SAFE_INTEGER. */
export type SubmissionId = number

/** Lifecycle phase of a submission (snake_case wire values). */
export type SubmitPhase =
  | 'start'
  | 'submit_result'
  | 'clear_result'
  | 'sync_result'
  | 'handoff_result'
  | 'finish'
  | 'history_result'

/** What triggered the submission (actual resolveKeepText intents). */
export type SubmitIntent = 'quick' | 'continue' | 'keep_text' | 'keep_focus'

/** Quick mode setting as a closed enum. */
export type QuickMode = 'disabled' | 'collapse' | 'return_focus'

/** What triggered the submit (trigger source, not content source). */
export type InputSource = 'enter' | 'button' | 'hotkey'

/** Outcome of a phase (incl. clear reasons). */
export type StepOutcome =
  | 'ok'
  | 'rejected'
  | 'skipped'
  | 'error'
  | 'cleared'
  | 'kept'
  | 'changed'
  | 'missing'

/** One typed diagnostics event; only the fields a phase knows. */
export interface EditorSubmitDiagnostic {
  submission_id: SubmissionId
  phase: SubmitPhase
  intent?: SubmitIntent
  quick_mode?: QuickMode
  input_source?: InputSource
  outcome?: StepOutcome
  keep_text?: boolean
  /** Mirrors backend `keep_text_setting`: the keep-text quick-mode setting. */
  keep_text_setting?: boolean
  /** Mirrors backend `editor_locked`: whether the submit lock held the editor. */
  editor_locked?: boolean
  sender_exists?: boolean
  text_unchanged?: boolean
  model_empty?: boolean
  editor_matches?: boolean
  editor_is_sender?: boolean
  elapsed_ms?: number
}

/** Optional metadata for one phase emission; booleans and closed enums only. */
export type PhaseMetadata = Omit<EditorSubmitDiagnostic, 'submission_id' | 'phase'>

/** An enabled submission run with a stable correlation id. */
export interface SubmissionRun {
  readonly submissionId: SubmissionId
  /** Emit one phase; fire-and-forget, never throws, never awaits. */
  emit(phase: SubmitPhase, metadata?: PhaseMetadata): void
}

export interface EditorSubmitDiagnostics {
  /** Start a run; `null` while unresolved, disabled, or after dispose. */
  begin(): SubmissionRun | null
  /** Drop the client; a late enabled answer never activates it. */
  dispose(): void
}

let nextSubmissionId: SubmissionId = 0

function allocateSubmissionId(): SubmissionId {
  // Cycle instead of exceeding the JS-safe integer bound; ids only need to
  // distinguish runs within a session.
  nextSubmissionId += 1
  if (nextSubmissionId > Number.MAX_SAFE_INTEGER) {
    nextSubmissionId = 1
  }
  return nextSubmissionId
}

function clampElapsed(ms: number): number {
  if (!Number.isFinite(ms) || ms < 0) {
    return 0
  }
  return Math.min(Math.floor(ms), MAX_ELAPSED_MS)
}

function recordEvent(event: EditorSubmitDiagnostic): void {
  try {
    void invoke(RECORD_COMMAND, { event }).catch(() => {
      // Async rejection swallowed: diagnostics never raise UI errors.
    })
  } catch {
    // Sync throw swallowed.
  }
}

export function createEditorSubmitDiagnostics(): EditorSubmitDiagnostics {
  // Startup gate is immutable until restart: one query per client.
  let enabled: boolean | null = null
  let disposed = false

  let gatePromise: Promise<boolean>
  try {
    gatePromise = invoke<boolean>(GET_ENABLED_COMMAND)
  } catch {
    // Sync init throw must not break mount: resolve as disabled.
    gatePromise = Promise.resolve(false)
  }

  void gatePromise
    .then((result) => {
      if (!disposed) {
        enabled = result === true
      }
    })
    .catch(() => {
      // Unresolved gate means disabled; no event IPC, no detailed collection.
      if (!disposed) {
        enabled = false
      }
    })

  return {
    begin(): SubmissionRun | null {
      if (disposed || enabled !== true) {
        return null
      }
      const submissionId = allocateSubmissionId()
      const startedAt = Date.now()
      return {
        submissionId,
        emit(phase: SubmitPhase, metadata?: PhaseMetadata): void {
          if (disposed || enabled !== true) {
            return
          }
          const runElapsed = clampElapsed(Date.now() - startedAt)
          const elapsedMs =
            metadata?.elapsed_ms !== undefined ? clampElapsed(metadata.elapsed_ms) : runElapsed
          // Metadata last: closed enums/booleans come from the caller, but the
          // wire identity fields stay ours and elapsed stays clamped.
          const { elapsed_ms: _override, ...metadataOnly } = metadata ?? {}
          recordEvent({
            submission_id: submissionId,
            phase,
            ...metadataOnly,
            elapsed_ms: elapsedMs,
          })
        },
      }
    },
    dispose(): void {
      disposed = true
    },
  }
}

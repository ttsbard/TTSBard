import { isNumpadNavigation } from '../utils/localHotkeys'
import type { HotkeyModifier } from '../types/settings'
import { t } from '../i18n'

/**
 * Shared window-level hotkey recording controller (hotkeys-contract.md §3).
 *
 * One recorder instance serves every recording surface of the window
 * (HotkeysPanel, InterceptPanel, OCR, background input, editor actions).
 * The surface that calls `start()` becomes the owner; starting for a new
 * owner finishes the previous recording without saving. The controller owns
 * the keyboard from the click on the field until the session ends: every
 * keydown/keyup is swallowed (window capture phase — it outraces every
 * document-level capture consumer regardless of registration order),
 * modifier presses update the preview, and the first suitable main-key
 * `keydown` fixes the combination — there is no wait for key releases and
 * no native recorder round-trip.
 *
 * Contract details implemented here:
 * - Readiness: input is never captured before the injected `prepare()`
 *   resolves; a rejection restores and reports instead of capturing (§3.1).
 * - Preview: modifier presses (and releases) update `onPreview`; modifiers
 *   alone never save; auto-repeat is ignored (§3.2).
 * - Capture: the first suitable main-key `keydown` fixes `event.code` plus
 *   the exact modifier flags — including modifiers held before the field was
 *   activated — swallows the event and starts exactly one save (§3.3).
 * - NumPad navigation (digits block reporting Home/End/arrows/… under Num
 *   Lock) passes through unsuppressed before any swallow — keydown and
 *   keyup, repeats included — and recording continues; the controller never
 *   guesses the digit (§2 «Num Lock», «Локальный запуск»).
 * - Escape, focus loss, owner change and `dispose()` cancel before capture
 *   (`escapeCancels: false` hands Escape to `toCandidate` instead) — also
 *   while a queued start is still waiting for the previous session's
 *   settlement, and while its `prepare` is in flight: a cancelled session
 *   is marked at once and captures nothing. The listeners go up
 *   synchronously in `start()`, so blur and Escape reach a queued start
 *   even when the previous session's cancellation already lifted them; a
 *   cancellation that leaves nothing live releases the keyboard at once
 *   (drain-or-detach) instead of waiting for the start chain. Escape's
 *   release and repeats stay swallowed by the release drain. After capture
 *   neither focus loss nor late keys retrigger or undo the save. Original
 *   presses drain (their releases and repeats leak nowhere) while new
 *   presses work normally even with modifiers still held (§3.4).
 *
 * Panels supply the session callbacks: `prepare`/`restore` bracket the
 * temporary suspension of the app's own registrations (backend commands are
 * sequential and idempotent; Rust also restores after WebView destruction),
 * `toCandidate` converts the captured `code`+modifiers into the panel's
 * candidate (`null` — unsuitable key, recording continues), `save` persists
 * the candidate exactly once per capture; its rejection is reported by the
 * panel itself and only swallowed here.
 */

/** Modifier array in the canonical `HotkeyDto` order. */
export type WindowHotkeyModifiers = HotkeyModifier[]

export interface WindowHotkeyCapture {
  /** Physical key (`event.code`) — the only source of the main key. */
  code: string
  /** Exact modifier set at the keydown moment. */
  modifiers: WindowHotkeyModifiers
  /** DOM key text (`event.key`), when reported; synthetic events may omit it. */
  key?: string
  /**
   * `event.keyCode`, for VK-based resolution of keys the physical code alone
   * does not identify (OEM keys follow the active layout).
   */
  keyCode?: number
}

export type WindowHotkeyCancelReason =
  /** Programmatic `cancel()`. */
  | 'cancelled'
  /** Escape before capture. */
  | 'escape'
  /** Window focus loss before capture. */
  | 'blur'
  /** A new recording replaced this one. */
  | 'superseded'
  /** `dispose()` tore the session down. */
  | 'disposed'

/**
 * Result of `start()`:
 * - `recording` — `prepare()` resolved, the session is live;
 * - `cancelled` — the session was cancelled/superseded/disposed before it
 *   became ready (`onCancelled` fired);
 * - `failed` — `prepare()` rejected: restore ran, `onPrepareError` fired,
 *   no input was ever captured.
 */
export type WindowHotkeyStartOutcome = 'recording' | 'cancelled' | 'failed'

export interface WindowHotkeySession<TOwner = unknown, TCandidate = unknown> {
  /** Stable owner reference (identity-compared by `cancel`/`isActive`). */
  owner: TOwner
  /**
   * Readiness gate: finish the previous recording (handled by the
   * controller), verify no background capture is running, suspend the app's
   * own commands and temporarily lift interfering registrations (including
   * separately managed ones such as OCR). Input is swallowed but never
   * captured until this resolves.
   */
  prepare: () => Promise<void>
  /**
   * Bring the suspended commands/registrations back. Runs once per session,
   * after `prepare` settled (including on its failure), before `save`;
   * must tolerate a late/idempotent rerun — the Rust side restores anyway.
   */
  restore: () => Promise<void>
  /**
   * Whether Escape before capture cancels the recording (default `true`).
   * Surfaces that record Escape itself as a main key — the intercept panel's
   * unrestricted mode — set `false`; Escape then flows to `toCandidate`
   * like any other key.
   */
  escapeCancels?: boolean
  /**
   * Convert a captured main key into the panel's candidate. Return `null`
   * for an unsuitable key: the event is swallowed, the preview shows the
   * modifiers and recording continues.
   */
  toCandidate: (capture: WindowHotkeyCapture) => TCandidate | null
  /**
   * Persist the candidate. Invoked exactly once per capture, after
   * `restore`; a rejection never reaches the controller — the panel reports
   * the failure itself. Late keys, blur and owner changes do not re-invoke.
   */
  save: (owner: TOwner, candidate: TCandidate) => Promise<void>
  /** Modifier preview change (also fires for an unsuitable main key). */
  onPreview?: (modifiers: WindowHotkeyModifiers) => void
  /** Capture fixed: show the combination; the save starts right after. */
  onCaptured?: (candidate: TCandidate) => void
  /** Cancelled before capture; `restore` has been arranged. */
  onCancelled?: (reason: WindowHotkeyCancelReason) => void
  /** `prepare()` rejected; restore was arranged, nothing was captured. */
  onPrepareError?: (error: unknown) => void
  /** `restore()` rejected (reported once per session). */
  onRestoreError?: (error: unknown) => void
}

export interface WindowHotkeyRecorder {
  /**
   * Begin recording for the session's owner. Finishes the previous
   * recording (`'superseded'`) and — sequentially, after its restore and
   * save settle — prepares the new one. Concurrent starts queue up: the
   * later one supersedes the earlier.
   */
  start<TOwner, TCandidate>(
    session: WindowHotkeySession<TOwner, TCandidate>,
  ): Promise<WindowHotkeyStartOutcome>
  /**
   * Cancel the live session without saving. With `owner` given, only that
   * owner's session is affected; a foreign session is left alone. A start of
   * this owner that is still queued behind another session — or already
   * waiting for its settlement — is cancelled before it begins: it never
   * prepares and never supersedes the live session. When the cancellation
   * leaves nothing live, the keyboard is released at once (drain-or-detach).
   */
  cancel(owner?: unknown): void
  /** Whether a session is live (with `owner` — that owner's session). */
  isActive(owner?: unknown): boolean
  /** The live session's owner, or `null`. */
  activeOwner(): unknown
  /** Cancel the live session and stop listening for good. */
  dispose(): void
}

type SessionState = 'preparing' | 'recording' | 'ended'

/**
 * Runtime session with the panel's generics erased at the single `start()`
 * boundary; the one `candidate as TCandidate` cast lives there.
 */
interface InternalSession {
  epoch: number
  owner: unknown
  state: SessionState
  /** Cancellation requested while `prepare` is still in flight. */
  cancelRequested: WindowHotkeyCancelReason | null
  restoreDone: boolean
  restoreErrorReported: boolean
  prepare: () => Promise<void>
  restore: () => Promise<void>
  escapeCancels: boolean
  toCandidate: (capture: WindowHotkeyCapture) => unknown
  save: (candidate: unknown) => Promise<void>
  onPreview?: (modifiers: WindowHotkeyModifiers) => void
  onCaptured?: (candidate: unknown) => void
  onCancelled?: (reason: WindowHotkeyCancelReason) => void
  onPrepareError?: (error: unknown) => void
  onRestoreError?: (error: unknown) => void
}

const MODIFIER_CODES = new Set([
  'ControlLeft', 'ControlRight',
  'ShiftLeft', 'ShiftRight',
  'AltLeft', 'AltRight',
  'MetaLeft', 'MetaRight',
])

// The drain swallow stays only while the keys held at session end are
// physically down; a lost keyup (grabbed keyboard, focus change without
// blur delivery) must not keep it installed forever.
const DRAIN_TIMEOUT_MS = 10_000

export function createWindowHotkeyRecorder(): WindowHotkeyRecorder {
  let disposed = false
  let session: InternalSession | null = null
  let nextEpoch = 0
  let listenersAttached = false
  let draining = false
  let drainTimer: ReturnType<typeof setTimeout> | null = null
  const heldCodes = new Set<string>()
  // Starts accepted but not owning the keyboard yet: queued behind an
  // earlier session in `startChain`, or already inside `doStart` waiting
  // for its settlement. A cancel, blur or Escape must reach them there,
  // before they ever prepare.
  const pendingSessions = new Set<InternalSession>()

  // Sequential settle chain for restore/save work (§4: изменения и
  // восстановление выполняются последовательно). A failed task must not
  // block the following ones.
  let settlement: Promise<void> = Promise.resolve()

  // Starts are serialized end-to-end (including their `prepare`), so a new
  // recording never interleaves with the previous session's readiness.
  let startChain: Promise<unknown> = Promise.resolve()

  function modifiersOf(e: KeyboardEvent): WindowHotkeyModifiers {
    const modifiers: WindowHotkeyModifiers = []
    if (e.ctrlKey) modifiers.push('ctrl')
    if (e.shiftKey) modifiers.push('shift')
    if (e.altKey) modifiers.push('alt')
    if (e.metaKey) modifiers.push('super')
    return modifiers
  }

  function clearDrainTimer() {
    if (drainTimer !== null) {
      clearTimeout(drainTimer)
      drainTimer = null
    }
  }

  function attachListeners() {
    if (listenersAttached || disposed) return
    listenersAttached = true
    // Window capture outraces every document-level capture consumer (editor
    // arbitration, panel guards) regardless of their registration order: the
    // window precedes the document in the propagation path, so the recorder
    // owns the keyboard from the first event of the session.
    window.addEventListener('keydown', onKeyDown, true)
    window.addEventListener('keyup', onKeyUp, true)
    window.addEventListener('blur', onBlur)
  }

  function detachListeners() {
    if (!listenersAttached) return
    listenersAttached = false
    draining = false
    clearDrainTimer()
    window.removeEventListener('keydown', onKeyDown, true)
    window.removeEventListener('keyup', onKeyUp, true)
    window.removeEventListener('blur', onBlur)
  }

  // Keep the swallow only while the keys held at session end are down; their
  // releases and auto-repeats leak nowhere, new presses pass through (§3.4).
  function startDrainOrDetach() {
    if (heldCodes.size > 0) {
      draining = true
      if (drainTimer === null) {
        drainTimer = setTimeout(detachListeners, DRAIN_TIMEOUT_MS)
      }
      return
    }
    detachListeners()
  }

  function enqueueSettlement(task: () => Promise<void>): Promise<void> {
    const run = settlement.catch(() => {}).then(task)
    settlement = run.then(() => {}, () => {})
    return run
  }

  function restoreOnce(s: InternalSession): Promise<void> {
    if (s.restoreDone) return Promise.resolve()
    s.restoreDone = true
    return (async () => {
      try {
        await s.restore()
      } catch (e) {
        if (!s.restoreErrorReported) {
          s.restoreErrorReported = true
          s.onRestoreError?.(e)
        }
      }
    })()
  }

  // Cancel a start that does not own the keyboard yet. It is marked at
  // once; the callback and the outcome fire when the start chain reaches
  // it — the session never prepares and never restores.
  function cancelPending(pending: InternalSession, reason: WindowHotkeyCancelReason) {
    if (pending.cancelRequested !== null) return
    pending.cancelRequested = reason
    pending.state = 'ended'
  }

  function cancelPendingAll(reason: WindowHotkeyCancelReason) {
    for (const pending of pendingSessions) cancelPending(pending, reason)
  }

  // Whether a queued start that will still own the keyboard is waiting.
  // Cancelled ones only await their report in the start chain — they must
  // not keep the swallow installed: the keyboard belongs to the app again.
  function hasLivePending(): boolean {
    for (const pending of pendingSessions) {
      if (pending.cancelRequested === null) return true
    }
    return false
  }

  /**
   * Cancel the live session — while `prepare` is in flight, too: the
   * session ends and reports at the moment of the request and captures
   * nothing afterwards; only its restore waits for the readiness to settle.
   */
  function requestCancel(reason: WindowHotkeyCancelReason, drain: boolean) {
    // No `disposed` guard here: dispose() must still reach the live session;
    // detached listeners already make post-dispose requests no-ops.
    if (!listenersAttached) return
    const s = session
    if (!s || s.state === 'ended') return
    const preparing = s.state === 'preparing'
    s.cancelRequested = reason
    s.state = 'ended'
    s.onCancelled?.(reason)
    if (drain) startDrainOrDetach()
    else detachListeners()
    if (!preparing) void enqueueSettlement(() => restoreOnce(s))
  }

  function captureCandidate(s: InternalSession, candidate: unknown) {
    s.state = 'ended'
    startDrainOrDetach()
    // The event is already swallowed, the recording is closed and the combo
    // is shown exactly once; later keys, repeats, blur and owner changes
    // never re-run the save (§3.3).
    s.onCaptured?.(candidate)
    void enqueueSettlement(async () => {
      await restoreOnce(s)
      try {
        await s.save(candidate)
      } catch {
        // The panel reports its own save failure; the session is over.
      }
    })
  }

  function onKeyDown(e: KeyboardEvent) {
    if (!listenersAttached) return
    if (draining && !hasLivePending()) {
      // Release drain: swallow only the auto-repeats of the keys still
      // held; a fresh press (even with modifiers still down) works
      // normally per §3.4.
      if (e.repeat && heldCodes.has(e.code)) {
        e.preventDefault()
        e.stopImmediatePropagation()
      }
      return
    }
    // NumPad navigation (Num Lock off, or Shift inverting it) keeps its usual
    // action and reaches the app's own handlers: it passes through before any
    // suppression, repeats included (§2 «Num Lock», «Локальный запуск»).
    // Such keys are never held-code tracked, so their releases stay
    // transparent after the session ends, too.
    if (isNumpadNavigation(e)) return
    // The session owns the keyboard — or a queued start is about to (§3.1):
    // no default action and no later window handler observes any key.
    e.preventDefault()
    e.stopImmediatePropagation()
    const s = session
    if (!s || s.state === 'ended') {
      // Settle window of a queued start: Escape cancels it before it ever
      // records; its repeats and release stay swallowed via the drain.
      if (e.key === 'Escape' && !e.repeat) {
        heldCodes.add(e.code)
        cancelPendingAll('escape')
        startDrainOrDetach()
      }
      return
    }
    if (e.repeat) return
    if (s.state === 'preparing') {
      heldCodes.add(e.code)
      if (e.key === 'Escape' && s.escapeCancels) {
        requestCancel('escape', true)
        // Queued starts die with the live session they trail (§3).
        cancelPendingAll('escape')
      } else if (MODIFIER_CODES.has(e.code)) {
        s.onPreview?.(modifiersOf(e))
      }
      // Other keys are swallowed but never captured before readiness.
      return
    }
    heldCodes.add(e.code)
    if (e.key === 'Escape' && s.escapeCancels) {
      requestCancel('escape', true)
      // Queued starts die with the live session they trail (§3).
      cancelPendingAll('escape')
      return
    }
    if (MODIFIER_CODES.has(e.code)) {
      s.onPreview?.(modifiersOf(e))
      return
    }
    const candidate = s.toCandidate({
      code: e.code,
      modifiers: modifiersOf(e),
      key: e.key,
      keyCode: e.keyCode,
    })
    if (candidate === null) {
      // Unsuitable main key: reflect the modifiers and keep waiting.
      s.onPreview?.(modifiersOf(e))
      return
    }
    captureCandidate(s, candidate)
  }

  function onKeyUp(e: KeyboardEvent) {
    if (!listenersAttached) return
    if (draining && !hasLivePending()) {
      if (heldCodes.has(e.code)) {
        e.preventDefault()
        e.stopImmediatePropagation()
        heldCodes.delete(e.code)
        if (heldCodes.size === 0) detachListeners()
      }
      // A keyup of an unknown (freshly pressed) key passes through.
      return
    }
    // Navigation keyups pass through like their keydowns: unsuppressed (§2).
    if (isNumpadNavigation(e)) return
    e.preventDefault()
    e.stopImmediatePropagation()
    heldCodes.delete(e.code)
    const s = session
    if (!s || s.state === 'ended') return
    // Releases never capture or save; they only refresh the modifier view.
    if (s.state === 'recording' && !e.repeat && MODIFIER_CODES.has(e.code)) {
      s.onPreview?.(modifiersOf(e))
    }
  }

  function onBlur() {
    if (!listenersAttached) return
    // Focus loss cancels the live session and every start still waiting
    // behind it (§3); the keys held for the drain are gone with the focus.
    heldCodes.clear()
    cancelPendingAll('blur')
    const s = session
    if (s && s.state !== 'ended') {
      requestCancel('blur', false)
      return
    }
    detachListeners()
  }

  async function doStart(s: InternalSession): Promise<WindowHotkeyStartOutcome> {
    // The keyboard is isolated from the click on the field, before the
    // readiness IPC resolves (§3.1).
    attachListeners()
    // Owner change: the previous recording ends without saving; its keys
    // drain so its release does not leak anywhere.
    requestCancel('superseded', true)
    // Sequential changes: the new prepare begins only after the previous
    // session's restore and save have settled (§4).
    await settlement.catch(() => {})
    // The session stays cancellable while it waits here: a cancel, blur or
    // Escape that landed before this point ends it before it prepares.
    pendingSessions.delete(s)
    if (disposed) {
      detachListeners()
      return 'cancelled'
    }
    if (s.cancelRequested !== null) {
      startDrainOrDetach()
      s.onCancelled?.(s.cancelRequested)
      return 'cancelled'
    }
    draining = false
    heldCodes.clear()
    clearDrainTimer()
    // The previous session's cancellation may have detached the swallow
    // (its drain had no held keys): the new session isolates the window again.
    attachListeners()
    session = s
    try {
      await s.prepare()
    } catch (e) {
      s.state = 'ended'
      if (s.cancelRequested !== null) {
        // Cancellation was requested while prepare ran; it failed in
        // parallel — finish as a plain cancellation, the error is stale.
        await restoreOnce(s)
        return 'cancelled'
      }
      detachListeners()
      s.onPrepareError?.(e)
      void enqueueSettlement(() => restoreOnce(s))
      return 'failed'
    }
    if (s.cancelRequested !== null) {
      // Cancelled while prepare ran; the session was ended and reported at
      // the moment of the request — only the restore was waiting for this.
      await restoreOnce(s)
      return 'cancelled'
    }
    s.state = 'recording'
    return 'recording'
  }

  return {
    start<TOwner, TCandidate>(
      requested: WindowHotkeySession<TOwner, TCandidate>,
    ): Promise<WindowHotkeyStartOutcome> {
      if (disposed) return Promise.resolve('cancelled')
      const s: InternalSession = {
        epoch: ++nextEpoch,
        owner: requested.owner,
        state: 'preparing',
        cancelRequested: null,
        restoreDone: false,
        restoreErrorReported: false,
        prepare: () => requested.prepare(),
        restore: () => requested.restore(),
        escapeCancels: requested.escapeCancels ?? true,
        toCandidate: (capture) => requested.toCandidate(capture),
        save: (candidate) => requested.save(requested.owner, candidate as TCandidate),
        onPreview: requested.onPreview,
        onCaptured: requested.onCaptured
          ? (candidate) => requested.onCaptured?.(candidate as TCandidate)
          : undefined,
        onCancelled: requested.onCancelled,
        onPrepareError: requested.onPrepareError,
        onRestoreError: requested.onRestoreError,
      }
      pendingSessions.add(s)
      // The queued start owns the keyboard from the click already (§3.1):
      // listeners go up now, so blur and Escape stay able to cancel it while
      // the start chain waits for the previous session's settlement — that
      // settlement may follow a cancellation that lifted them entirely.
      attachListeners()
      const run = startChain.then(() => {
        if (s.cancelRequested !== null) {
          // Cancelled while still queued: the live session stays untouched,
          // nothing was prepared and there is nothing to restore.
          pendingSessions.delete(s)
          if (!disposed) s.onCancelled?.(s.cancelRequested)
          return 'cancelled' as const
        }
        if (disposed) {
          pendingSessions.delete(s)
          return 'cancelled' as const
        }
        // `doStart` removes the session from `pendingSessions` only after
        // its settlement gate, so a cancel keeps reaching it meanwhile.
        return doStart(s)
      })
      startChain = run.then(() => {}, () => {})
      return run
    },

    cancel(owner?: unknown) {
      // Queued starts of this owner — including one already waiting for the
      // previous session's settlement — end before they begin: they must
      // not prepare and must not supersede the live session.
      for (const pending of pendingSessions) {
        if (owner === undefined || pending.owner === owner) {
          cancelPending(pending, 'cancelled')
        }
      }
      const s = session
      if (owner !== undefined && (!s || s.owner !== owner)) {
        // A foreign live session keeps owning the keyboard; with nothing
        // live, the cancelled queued start releases it at once instead of
        // waiting for the start chain to reach the session.
        if (!s || s.state === 'ended') startDrainOrDetach()
        return
      }
      if (!s || s.state === 'ended') {
        // Nothing live: only queued starts (or none) were cancelled — lift
        // the swallow now; requestCancel would return without cleanup.
        startDrainOrDetach()
        return
      }
      requestCancel('cancelled', true)
    },

    isActive(owner?: unknown): boolean {
      const s = session
      if (!s || s.state === 'ended') return false
      return owner === undefined || s.owner === owner
    },

    activeOwner(): unknown {
      const s = session
      return s && s.state !== 'ended' ? s.owner : null
    },

    dispose() {
      if (disposed) return
      disposed = true
      requestCancel('disposed', true)
      detachListeners()
    },
  }
}

let sharedRecorder: WindowHotkeyRecorder | null = null

/**
 * Process-wide recorder shared by all recording surfaces of the main window;
 * owner changes between panels go through this instance.
 */
export function getSharedWindowHotkeyRecorder(): WindowHotkeyRecorder {
  if (!sharedRecorder) {
    sharedRecorder = createWindowHotkeyRecorder()
  }
  return sharedRecorder
}

/**
 * Tauri event emitted by the Rust recording monitor (`hotkey_sessions.rs`)
 * when the emergency timeout restores an abandoned recording session. The
 * payload carries `{ session_id: number }`; the panel that prepared that
 * session must cancel its recording without saving.
 */
export const HOTKEY_RECORDING_FORCE_RESTORED_EVENT = 'hotkey-recording://force-restored'

/** The `session_id` of a force-restored payload; `null` when malformed. */
export function forceRestoredSessionId(payload: unknown): number | null {
  const sessionId = typeof payload === 'number'
    ? payload
    : typeof payload === 'object' && payload !== null
      ? (payload as { session_id?: unknown }).session_id
      : undefined
  return typeof sessionId === 'number' && Number.isFinite(sessionId) ? sessionId : null
}

export interface HotkeyCommandFailure {
  /** Stable backend code (`hotkey_reject_*`, `hotkey_conflict_*`, …). */
  code: string
  /** Raw backend detail after the separator — never shown to the user. */
  detail: string
}

// A wire failure code: a bare snake_case token (`virtual_ptt_held`, or the
// code part of the `code|text` convention of ROADMAP-154 commands).
const HOTKEY_FAILURE_CODE_PATTERN = /^[a-z][a-z0-9_]*$/

/**
 * Split a backend hotkey-command failure into its stable code and detail.
 * The ROADMAP-154 save/retry commands reject with `code|detail`; the
 * recording lifecycle commands reject with bare codes or `code: detail`.
 * `null` when the error carries no recognizable code (plain IPC text) —
 * the caller keeps its generic error path.
 */
export function splitHotkeyCommandFailure(error: unknown): HotkeyCommandFailure | null {
  const raw = typeof error === 'string'
    ? error
    : error instanceof Error ? error.message : ''
  if (!raw) return null
  const pipe = raw.indexOf('|')
  if (pipe > 0 && HOTKEY_FAILURE_CODE_PATTERN.test(raw.slice(0, pipe))) {
    return { code: raw.slice(0, pipe), detail: raw.slice(pipe + 1) }
  }
  const colon = raw.indexOf(': ')
  if (colon > 0 && HOTKEY_FAILURE_CODE_PATTERN.test(raw.slice(0, colon))) {
    return { code: raw.slice(0, colon), detail: raw.slice(colon + 2) }
  }
  if (HOTKEY_FAILURE_CODE_PATTERN.test(raw)) return { code: raw, detail: '' }
  return null
}

// Locale keys of the coded refusals: the contract rejections of §2
// (`hotkey_reject_*`), the conflict verdicts of §4 (`hotkey_conflict_*`,
// which name the owning area: a global command, an editor action, the
// intercept section, the virtual PTT output) and the recording lifecycle
// failures of `hotkey_sessions.rs`. The backend detail of every entry is
// backend-authored text — it never reaches the user.
const HOTKEY_FAILURE_LOCALE_KEYS: Record<string, string> = {
  hotkey_reject_unknown_key: 'hotkeys.reject.unknown_key',
  hotkey_reject_numlock: 'hotkeys.reject.numlock',
  hotkey_reject_bare_f12: 'hotkeys.reject.bare_f12',
  hotkey_reject_typing_needs_modifier: 'hotkeys.reject.typing_needs_modifier',
  hotkey_reject_bare_function_key: 'hotkeys.reject.bare_function_key',
  hotkey_conflict_global: 'hotkeys.conflict.global',
  hotkey_conflict_editor: 'hotkeys.conflict.editor',
  hotkey_conflict_intercept: 'hotkeys.conflict.intercept',
  hotkey_conflict_ptt: 'hotkeys.conflict.ptt',
  virtual_ptt_held: 'hotkeys.error.virtual_ptt_held',
  no_focus_capture_active: 'hotkeys.error.no_focus_capture_active',
  hotkey_recording_unavailable: 'hotkeys.error.recording_unavailable',
  hotkey_recording_suspend_failed: 'hotkeys.error.recording_unavailable',
  hotkey_recording_window_destroyed: 'hotkeys.error.recording_unavailable',
  app_state_unavailable: 'hotkeys.error.recording_unavailable',
}

export interface HotkeyFailureView {
  /** Localized message to show, or `null` when nothing maps to one. */
  message: string | null
  /** The stable backend code, when the error carries one. */
  code: string | null
  /**
   * The benign stale-session restore answer (`hotkey_recording_session_stale`):
   * the backend already restored the session (the monitor or a replacement),
   * nothing is wrong and the panel must stay quiet instead of reporting a
   * failure.
   */
  benign: boolean
}

/**
 * User-facing presentation of a hotkey command failure. Coded refusals map
 * to locale keys — codes and raw backend text never reach the user; the
 * stale-session answer is recognized as benign; everything else comes back
 * with `message: null, benign: false` so the caller keeps its generic error
 * path (where the IPC detail still belongs, e.g. test or OS messages).
 */
export function presentHotkeyFailure(error: unknown): HotkeyFailureView {
  const failure = splitHotkeyCommandFailure(error)
  if (!failure) return { message: null, code: null, benign: false }
  if (failure.code === 'hotkey_recording_session_stale') {
    return { message: null, code: failure.code, benign: true }
  }
  const key = HOTKEY_FAILURE_LOCALE_KEYS[failure.code]
  if (key === undefined) return { message: null, code: failure.code, benign: false }
  return { message: t(key), code: failure.code, benign: false }
}

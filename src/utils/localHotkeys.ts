/**
 * Matching for main-window-local hotkeys (`return_previous_window`,
 * `toggle_minimal_mode`). These bindings are never registered as OS shortcuts;
 * the webview matches raw `keydown` events, so the stored key name must map to
 * the physical DOM `event.code` here. The NumPad half of that mapping lives in
 * `numpadCodeFromKeyName` (`utils/interceptKeys.ts`) — the single shared
 * physical mapping, identical to the backend `parse_key_code` contract.
 *
 * Num Lock contract: the DOM reports `event.code` as the physical key
 * (`Numpad5`) in both Num Lock states, while `event.key` switches between the
 * digit and a navigation name. `isNumpadNavigation` flags the navigation half
 * (Num Lock off, or Shift inverting the Num Lock state) and matching passes
 * those events through unsuppressed so the editor keeps End/arrows — the
 * contract's "Локальный запуск" rule. Digit events still fire the binding;
 * arithmetic NumPad keys and NumpadEnter never navigate.
 */

import { numpadCodeFromKeyName } from './interceptKeys'

export interface LocalHotkeyBinding {
  modifiers: string[]
  key: string
  enabled?: boolean
}

export interface LocalHotkeyEvent {
  code: string
  /** DOM key text; optional because only synthetic events omit it. */
  key?: string
  ctrlKey: boolean
  shiftKey: boolean
  altKey: boolean
  metaKey: boolean
}

/** Stored main-window-local key name → physical DOM `event.code`. */
export function storedKeyToCode(key: string): string {
  const numpad = numpadCodeFromKeyName(key)
  if (numpad !== null) return numpad
  if (key === 'SPACE') return 'Space'
  if (/^F\d+$/.test(key)) return key
  if (/^[A-Z]$/.test(key)) return `Key${key}`
  if (/^[0-9]$/.test(key)) return `Digit${key}`
  return key
}

/**
 * NumPad navigation-capable codes: only the digit keys and the decimal key can
 * deliver a navigation name (Num Lock off, or Shift inverting the Num Lock
 * state). Arithmetic keys and NumpadEnter are available in both modes and are
 * deliberately excluded.
 */
const NUMPAD_NAVIGATION_CODES = new Set([
  'Numpad0', 'Numpad1', 'Numpad2', 'Numpad3', 'Numpad4',
  'Numpad5', 'Numpad6', 'Numpad7', 'Numpad8', 'Numpad9',
  'NumpadDecimal',
])

/** DOM `key` names the numeric pad delivers when navigation wins over digits. */
const NUMPAD_NAVIGATION_KEYS = new Set([
  'Home', 'End', 'Insert', 'Delete', 'Clear',
  'PageUp', 'PageDown',
  'ArrowLeft', 'ArrowUp', 'ArrowRight', 'ArrowDown',
])

/**
 * Whether a `keydown` event is the numeric pad delivering navigation instead
 * of a digit (Num Lock off, or Shift overriding the Num Lock state). Detected
 * purely from the event — Num Lock is not tracked and Shift is not
 * compensated. Such events must stay unsuppressed so the editor keeps
 * End/arrows; matching helpers below skip them before the physical code
 * comparison. Physical navigation keys (`code=End`) are not affected.
 */
export function isNumpadNavigation(event: Pick<KeyboardEvent, 'code' | 'key'>): boolean {
  return NUMPAD_NAVIGATION_CODES.has(event.code) && NUMPAD_NAVIGATION_KEYS.has(event.key)
}

export function modifiersMatch(event: LocalHotkeyEvent, hotkeyModifiers: string[]): boolean {
  if (hotkeyModifiers.includes('ctrl') !== event.ctrlKey) return false
  if (hotkeyModifiers.includes('shift') !== event.shiftKey) return false
  if (hotkeyModifiers.includes('alt') !== event.altKey) return false
  if (hotkeyModifiers.includes('super') !== event.metaKey) return false
  // Ensure no extra modifiers are pressed
  const expectedCount = hotkeyModifiers.length
  let actualCount = 0
  if (event.ctrlKey) actualCount++
  if (event.shiftKey) actualCount++
  if (event.altKey) actualCount++
  if (event.metaKey) actualCount++
  return expectedCount === actualCount
}

/**
 * Whether a `keydown` event matches an enabled stored binding: physical code
 * plus the exact modifier set. Disabled or empty bindings never match.
 * NumPad navigation events (`code=Numpad1`, `key=End`) never match so the
 * command neither fires nor suppresses the editor's own action; keyless
 * synthetic events cannot be classified and keep the code-only comparison.
 */
export function matchesLocalHotkey(
  binding: LocalHotkeyBinding | undefined | null,
  event: LocalHotkeyEvent,
): boolean {
  if (!binding || !binding.key || binding.enabled === false) return false
  const { key } = event
  if (key !== undefined && isNumpadNavigation({ code: event.code, key })) return false
  return event.code === storedKeyToCode(binding.key) && modifiersMatch(event, binding.modifiers)
}

const KNOWN_BARE_LOCAL_KEYS = new Set([
  'F1', 'F2', 'F3', 'F4', 'F5', 'F6', 'F7', 'F8', 'F9', 'F10', 'F11', 'F12',
  'NUMPAD0', 'NUMPAD1', 'NUMPAD2', 'NUMPAD3', 'NUMPAD4',
  'NUMPAD5', 'NUMPAD6', 'NUMPAD7', 'NUMPAD8', 'NUMPAD9',
  'NUMPAD_MULTIPLY', 'NUMPAD_ADD', 'NUMPAD_SUBTRACT', 'NUMPAD_DECIMAL', 'NUMPAD_DIVIDE',
])

/**
 * Mirrors backend `is_known_key_name` (`config/hotkeys.rs`): empty or
 * supported key names (`F1`–`F12`, `A`–`Z`, `0`–`9`, `SPACE`, `ENTER`, `TAB`,
 * supported NumPad names). Unknown legacy keys stay preserved on disk.
 */
export function isKnownHotkeyKey(key: string): boolean {
  if (!key) return true
  const upper = key.toUpperCase()
  if (KNOWN_BARE_LOCAL_KEYS.has(upper)) return true
  if (/^[A-Z0-9]$/.test(upper)) return true
  return upper === 'SPACE' || upper === 'ENTER' || upper === 'TAB'
}

/**
 * Mirrors backend `validate_main_window_local_hotkey` (ROADMAP-152):
 * F1–F12 and NumPad work without modifiers; printable keys, Space, Tab, and
 * Enter require Ctrl, Alt, or Win (Shift alone is not enough).
 */
export function isValidMainWindowLocalCombo(
  modifiers: readonly string[],
  key: string,
): boolean {
  if (!key) return true
  const upper = key.toUpperCase()
  if (KNOWN_BARE_LOCAL_KEYS.has(upper)) return true
  return modifiers.some((m) => m === 'ctrl' || m === 'alt' || m === 'super')
}

import type { HotkeyDto } from '../../types/settings'
import { isNumpadNavigation } from '../../utils/localHotkeys'
import { numpadCodeFromKeyName } from '../../utils/interceptKeys'

export function shouldEnterSubmit(
  completionStatus: string | null,
  selectedIndex: number | null,
): boolean {
  if (completionStatus === 'active' && selectedIndex !== null && selectedIndex >= 0) return false
  return true
}

export function shouldEscapeSubmit(
  completionStatus: string | null,
  selectedIndex: number | null,
): boolean {
  if (completionStatus === null) return true
  if (completionStatus === 'active' && selectedIndex !== null && selectedIndex >= 0) return false
  return true
}

export type HotkeyEventLike = Pick<
  KeyboardEvent,
  'code' | 'ctrlKey' | 'shiftKey' | 'altKey' | 'metaKey'
> & { key?: string }

export function hotkeyCode(key: string): string | null {
  const normalized = key.trim().toUpperCase()
  if (!normalized) return null
  // Stored NumPad names resolve through the shared physical mapping; NumPad
  // Enter and other names outside the restricted set stay unmapped.
  const numpad = numpadCodeFromKeyName(normalized)
  if (numpad !== null) return numpad
  if (normalized === 'ENTER') return 'Enter'
  if (normalized === 'TAB') return 'Tab'
  if (normalized === 'SPACE') return 'Space'
  if (/^[A-Z]$/.test(normalized)) return `Key${normalized}`
  if (/^\d$/.test(normalized)) return `Digit${normalized}`
  if (/^F(?:[1-9]|1[0-2])$/.test(normalized)) return normalized
  return null
}

export function matchesEditorHotkey(binding: HotkeyDto, event: HotkeyEventLike): boolean {
  if (binding.enabled === false) return false
  // NumPad navigation (`code=Numpad1`, `key=End`) stays unsuppressed for the
  // editor: the command must not steal it. Keyless synthetic events cannot be
  // classified and keep the code-only comparison.
  const { key } = event
  if (key !== undefined && isNumpadNavigation({ code: event.code, key })) return false
  const code = hotkeyCode(binding.key)
  if (code === null || event.code !== code) return false

  const modifiers = new Set(binding.modifiers)
  return (
    event.ctrlKey === modifiers.has('ctrl') &&
    event.shiftKey === modifiers.has('shift') &&
    event.altKey === modifiers.has('alt') &&
    event.metaKey === modifiers.has('super')
  )
}

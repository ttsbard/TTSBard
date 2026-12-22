import { describe, it, expect } from 'vitest'
import {
  storedKeyToCode,
  modifiersMatch,
  matchesLocalHotkey,
  isNumpadNavigation,
  type LocalHotkeyEvent,
} from './localHotkeys'

function ev(partial: Partial<LocalHotkeyEvent> & Pick<LocalHotkeyEvent, 'code'>): LocalHotkeyEvent {
  return {
    code: partial.code,
    key: partial.key,
    ctrlKey: partial.ctrlKey ?? false,
    shiftKey: partial.shiftKey ?? false,
    altKey: partial.altKey ?? false,
    metaKey: partial.metaKey ?? false,
  }
}

describe('storedKeyToCode', () => {
  it('maps NumPad names through the shared physical mapping', () => {
    expect(storedKeyToCode('NUMPAD5')).toBe('Numpad5')
    expect(storedKeyToCode('NUMPAD_ADD')).toBe('NumpadAdd')
    expect(storedKeyToCode('NUMPAD_DECIMAL')).toBe('NumpadDecimal')
    // Outside the restricted set the name stays unusable rather than invented.
    expect(storedKeyToCode('NUMPAD_ENTER')).toBe('NUMPAD_ENTER')
  })

  it('preserves the legacy non-NumPad mappings', () => {
    expect(storedKeyToCode('SPACE')).toBe('Space')
    expect(storedKeyToCode('F3')).toBe('F3')
    expect(storedKeyToCode('M')).toBe('KeyM')
    expect(storedKeyToCode('5')).toBe('Digit5')
    expect(storedKeyToCode('Enter')).toBe('Enter')
    expect(storedKeyToCode('Tab')).toBe('Tab')
  })
})

describe('modifiersMatch', () => {
  it('requires the exact modifier set', () => {
    expect(modifiersMatch(ev({ code: 'Numpad5', ctrlKey: true }), ['ctrl'])).toBe(true)
    expect(modifiersMatch(ev({ code: 'Numpad5' }), ['ctrl'])).toBe(false)
    expect(modifiersMatch(ev({ code: 'Numpad5', ctrlKey: true, shiftKey: true }), ['ctrl'])).toBe(false)
    expect(modifiersMatch(ev({ code: 'Numpad5', ctrlKey: true, altKey: true }), ['ctrl'])).toBe(false)
    expect(modifiersMatch(ev({ code: 'Numpad5', metaKey: true }), ['super'])).toBe(true)
  })
})

describe('isNumpadNavigation', () => {
  it('detects navigation names on digit and decimal codes', () => {
    expect(isNumpadNavigation({ code: 'Numpad1', key: 'End' })).toBe(true)
    expect(isNumpadNavigation({ code: 'Numpad7', key: 'Home' })).toBe(true)
    expect(isNumpadNavigation({ code: 'Numpad0', key: 'Insert' })).toBe(true)
    expect(isNumpadNavigation({ code: 'NumpadDecimal', key: 'Delete' })).toBe(true)
    expect(isNumpadNavigation({ code: 'Numpad5', key: 'Clear' })).toBe(true)
    expect(isNumpadNavigation({ code: 'Numpad9', key: 'PageUp' })).toBe(true)
    expect(isNumpadNavigation({ code: 'Numpad3', key: 'PageDown' })).toBe(true)
    expect(isNumpadNavigation({ code: 'Numpad4', key: 'ArrowLeft' })).toBe(true)
    expect(isNumpadNavigation({ code: 'Numpad8', key: 'ArrowUp' })).toBe(true)
    expect(isNumpadNavigation({ code: 'Numpad6', key: 'ArrowRight' })).toBe(true)
    expect(isNumpadNavigation({ code: 'Numpad2', key: 'ArrowDown' })).toBe(true)
  })

  it('keeps digits, decimal, arithmetic and NumpadEnter executable', () => {
    expect(isNumpadNavigation({ code: 'Numpad1', key: '1' })).toBe(false)
    expect(isNumpadNavigation({ code: 'NumpadDecimal', key: '.' })).toBe(false)
    expect(isNumpadNavigation({ code: 'NumpadDecimal', key: ',' })).toBe(false)
    expect(isNumpadNavigation({ code: 'NumpadAdd', key: '+' })).toBe(false)
    expect(isNumpadNavigation({ code: 'NumpadSubtract', key: '-' })).toBe(false)
    expect(isNumpadNavigation({ code: 'NumpadMultiply', key: '*' })).toBe(false)
    expect(isNumpadNavigation({ code: 'NumpadDivide', key: '/' })).toBe(false)
    expect(isNumpadNavigation({ code: 'NumpadEnter', key: 'Enter' })).toBe(false)
  })

  it('ignores navigation names on keys outside the numeric pad', () => {
    expect(isNumpadNavigation({ code: 'End', key: 'End' })).toBe(false)
    expect(isNumpadNavigation({ code: 'Home', key: 'Home' })).toBe(false)
    expect(isNumpadNavigation({ code: 'Delete', key: 'Delete' })).toBe(false)
    expect(isNumpadNavigation({ code: 'Digit1', key: '1' })).toBe(false)
  })
})

describe('matchesLocalHotkey', () => {
  it('matches a bare NumPad binding by physical code', () => {
    const binding = { modifiers: [], key: 'NUMPAD5' }
    expect(matchesLocalHotkey(binding, ev({ code: 'Numpad5' }))).toBe(true)
    expect(matchesLocalHotkey(binding, ev({ code: 'Digit5' }))).toBe(false)
    expect(matchesLocalHotkey(binding, ev({ code: 'Numpad6' }))).toBe(false)
  })

  it('passes Num-Lock navigation through instead of firing the binding', () => {
    // With Num Lock off the same physical key reports a navigation `key`
    // ('ArrowLeft' for Numpad4). The command must neither fire nor suppress
    // the event, so the editor keeps its navigation action.
    const binding = { modifiers: [], key: 'NUMPAD4' }
    const numLockOffEvent = {
      code: 'Numpad4',
      key: 'ArrowLeft',
      ctrlKey: false,
      shiftKey: false,
      altKey: false,
      metaKey: false,
    }
    expect(matchesLocalHotkey(binding, numLockOffEvent)).toBe(false)
  })

  it('still fires the NumPad binding when the pad delivers a digit', () => {
    const binding = { modifiers: [], key: 'NUMPAD4' }
    expect(matchesLocalHotkey(binding, { code: 'Numpad4', key: '4', ctrlKey: false, shiftKey: false, altKey: false, metaKey: false })).toBe(true)
    expect(matchesLocalHotkey({ modifiers: [], key: 'NUMPAD_DECIMAL' }, { code: 'NumpadDecimal', key: '.', ctrlKey: false, shiftKey: false, altKey: false, metaKey: false })).toBe(true)
  })

  it('decides by the delivered key text without compensating Shift', () => {
    const binding = { modifiers: ['shift'], key: 'NUMPAD1' }
    // Num Lock on + Shift delivers navigation (End) — pass through.
    expect(matchesLocalHotkey(binding, { code: 'Numpad1', key: 'End', ctrlKey: false, shiftKey: true, altKey: false, metaKey: false })).toBe(false)
    // Num Lock off + Shift delivers the digit — fire.
    expect(matchesLocalHotkey(binding, { code: 'Numpad1', key: '1', ctrlKey: false, shiftKey: true, altKey: false, metaKey: false })).toBe(true)
  })

  it('keeps the code-only comparison for keyless synthetic events', () => {
    // Real keyboard events always carry `key`; only synthetic payloads omit
    // it, and those cannot be classified as navigation.
    expect(matchesLocalHotkey({ modifiers: [], key: 'NUMPAD4' }, ev({ code: 'Numpad4' }))).toBe(true)
  })

  it('matches NumPad operators with modifiers', () => {
    const binding = { modifiers: ['ctrl'], key: 'NUMPAD_ADD' }
    expect(matchesLocalHotkey(binding, ev({ code: 'NumpadAdd', ctrlKey: true }))).toBe(true)
    expect(matchesLocalHotkey(binding, ev({ code: 'NumpadAdd' }))).toBe(false)
    expect(matchesLocalHotkey(binding, ev({ code: 'NumpadAdd', ctrlKey: true, altKey: true }))).toBe(false)
  })

  it('keeps the top digit row separate from NumPad digits', () => {
    const digitRow = { modifiers: [], key: '5' }
    const numpad = { modifiers: [], key: 'NUMPAD5' }
    expect(matchesLocalHotkey(digitRow, ev({ code: 'Digit5' }))).toBe(true)
    expect(matchesLocalHotkey(digitRow, ev({ code: 'Numpad5' }))).toBe(false)
    expect(matchesLocalHotkey(numpad, ev({ code: 'Numpad5' }))).toBe(true)
    expect(matchesLocalHotkey(numpad, ev({ code: 'Digit5' }))).toBe(false)
  })

  it('never matches disabled, empty or missing bindings', () => {
    expect(matchesLocalHotkey({ modifiers: [], key: 'NUMPAD5', enabled: false }, ev({ code: 'Numpad5' }))).toBe(false)
    expect(matchesLocalHotkey({ modifiers: [], key: '' }, ev({ code: 'Numpad5' }))).toBe(false)
    expect(matchesLocalHotkey(undefined, ev({ code: 'Numpad5' }))).toBe(false)
    // A missing `enabled` comes from a legacy payload and means enabled.
    expect(matchesLocalHotkey({ modifiers: [], key: 'NUMPAD5' }, ev({ code: 'Numpad5' }))).toBe(true)
  })

  it('does not match unrelated events even when the stored name has no code mapping', () => {
    const binding = { modifiers: ['ctrl'], key: 'NUMPAD_ENTER' }
    expect(matchesLocalHotkey(binding, ev({ code: 'Enter', ctrlKey: true }))).toBe(false)
    expect(matchesLocalHotkey(binding, ev({ code: 'NumpadEnter', ctrlKey: true }))).toBe(false)
  })
})

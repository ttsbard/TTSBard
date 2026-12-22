//! Key classification for the hotkey recorder: what the Windows low-level hook
//! reports and what a recording keeps.
//!
//! The hook reports a key as a virtual-key code, a scan code and the extended
//! bit (`LLKHF_EXTENDED`). Those three decide the physical key: one physical
//! key arrives under different virtual-key codes depending on Num Lock —
//! Numpad 1 reports `VK_NUMPAD1` (0x61) with the lock on and `VK_END` (0x23)
//! without the extended flag with it off — and NumPad Enter reports the same
//! `VK_RETURN` as Enter, told apart by the extended bit alone.
//!
//! Classification is stateless: the same `(vk, extended)` pair always resolves
//! to the same [`ClassifiedKey`], whatever the lock states are. A held key is
//! tracked by its [`PhysicalKey`], so it is recognized on the way up under the
//! other Num Lock state (the session of a NumPad press survives a lock toggled
//! under it), and [`virtual_keys`] lists both virtual-key codes of a NumPad
//! key for the held-keys reconciler that checks the tracker against the OS.
//!
//! Sided modifiers (`VK_LSHIFT`..`VK_RMENU` from the hook, the generic
//! `VK_SHIFT`/`VK_CONTROL`/`VK_MENU` from `SendInput`) keep their side for
//! tracking; the recorded combination collapses the sides into
//! [`ModifierSet`], which is what the storage DTO of the app holds.
//!
//! The canonical names follow the two storages that exist today:
//! [`chord_name`] mirrors the key list of `parse_key_code`
//! (`config/hotkeys.rs`: F1–F12, A–Z, 0–9, NumPad, SPACE, ENTER, TAB) and
//! [`intercept_name`] is `soundpanel::intercept::vk_to_name_for_mode`, so the
//! admissible keys of the intercept panel stay exactly the panel's own set.
//! A physical NumPad key keeps its Num Lock name under both lock states (the
//! DOM path names it by the physical `event.code`, see
//! `utils/interceptKeys.ts`), and the sided modifier keys are admissible
//! single keys of the unrestricted panel only — the restricted panel has no
//! names for them.

use serde::{Deserialize, Serialize};

use crate::soundpanel::intercept;

/// A key event as the low-level hook reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawKeyEvent {
    /// The virtual-key code (`KBDLLHOOKSTRUCT::vkCode`).
    pub vk: u32,
    /// The hardware scan code (`KBDLLHOOKSTRUCT::scanCode`). Carried for the
    /// diagnostics of the hook step; identity is decided by `vk` + `extended`.
    pub scan_code: u32,
    /// `LLKHF_EXTENDED`: what tells Numpad Enter from Enter, a dedicated
    /// navigation key from its NumPad twin, and the right Control/Alt from
    /// the left one.
    pub extended: bool,
    /// `true` for a key-down, `false` for a key-up.
    pub down: bool,
}

/// One of the four modifiers a hotkey can hold, without a side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModifierKind {
    Ctrl,
    Alt,
    Shift,
    Win,
}

/// The side of a physical modifier key. Kept for tracking; collapsed into
/// [`ModifierSet`] for the recorded combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModSide {
    Left,
    Right,
}

/// What a classified key is: a modifier of a side, NumPad Enter (rejected
/// by the recording) or a plain key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassifiedKey {
    Modifier(ModifierKind, ModSide),
    /// Numpad Enter (`VK_RETURN` with the extended bit): a physical key of
    /// its own that no binding can hold today (ROADMAP-140 leaves it out of
    /// scope). The recording rejects it instead of silently equating it
    /// with Enter.
    NumpadEnter,
    Key(PhysicalKey),
}

/// A plain physical key: the same key whatever Num Lock did under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PhysicalKey {
    Escape,
    Space,
    Enter,
    Tab,
    Letter(char),
    /// The digit row, `0`..=`9`.
    Digit(u8),
    /// `F1`..=`F24`.
    Function(u8),
    Numpad(NumpadKey),
    Nav(NavKey),
    NumLock,
    ScrollLock,
    Pause,
    PrintScreen,
    /// The application/menu key.
    Apps,
    /// Every other virtual-key code the hook reports (OEM keys, media and
    /// browser keys, layout-specific keys): tracked by the code as it is.
    Other(u32),
}

/// A key of the numeric keypad, by what the key is with Num Lock on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NumpadKey {
    N0,
    N1,
    N2,
    N3,
    N4,
    N5,
    N6,
    N7,
    N8,
    N9,
    Multiply,
    Add,
    Subtract,
    Decimal,
    Divide,
}

/// A dedicated navigation key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NavKey {
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Up,
    Right,
    Down,
}

/// The modifiers of a recorded combination: the sides are collapsed, as the
/// app's hotkey storage holds generic modifiers (`HotkeyModifier` of
/// `config/hotkeys.rs`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModifierSet {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

impl ModifierSet {
    /// Marks one modifier as held.
    pub fn set(&mut self, kind: ModifierKind) {
        match kind {
            ModifierKind::Ctrl => self.ctrl = true,
            ModifierKind::Alt => self.alt = true,
            ModifierKind::Shift => self.shift = true,
            ModifierKind::Win => self.win = true,
        }
    }

    /// Rebuilds the set from the modifiers of a side that are held: two
    /// Shifts held together hold `shift` once.
    pub fn from_sides(held: &[(ModifierKind, ModSide)]) -> Self {
        let mut set = Self::default();
        for &(kind, _) in held {
            set.set(kind);
        }
        set
    }
}

/// Win32 virtual-key codes the classification needs (`WinUser.h`).
pub mod vk {
    pub const TAB: u32 = 0x09;
    pub const CLEAR: u32 = 0x0C;
    pub const RETURN: u32 = 0x0D;
    pub const SHIFT: u32 = 0x10;
    pub const CONTROL: u32 = 0x11;
    pub const MENU: u32 = 0x12;
    pub const PAUSE: u32 = 0x13;
    pub const ESCAPE: u32 = 0x1B;
    pub const SPACE: u32 = 0x20;
    pub const PRIOR: u32 = 0x21;
    pub const NEXT: u32 = 0x22;
    pub const END: u32 = 0x23;
    pub const HOME: u32 = 0x24;
    pub const LEFT: u32 = 0x25;
    pub const UP: u32 = 0x26;
    pub const RIGHT: u32 = 0x27;
    pub const DOWN: u32 = 0x28;
    pub const SNAPSHOT: u32 = 0x2C;
    pub const INSERT: u32 = 0x2D;
    pub const DELETE: u32 = 0x2E;
    pub const LWIN: u32 = 0x5B;
    pub const RWIN: u32 = 0x5C;
    pub const APPS: u32 = 0x5D;
    pub const NUMPAD0: u32 = 0x60;
    pub const NUMPAD9: u32 = 0x69;
    pub const MULTIPLY: u32 = 0x6A;
    pub const ADD: u32 = 0x6B;
    pub const SUBTRACT: u32 = 0x6D;
    pub const DECIMAL: u32 = 0x6E;
    pub const DIVIDE: u32 = 0x6F;
    pub const F1: u32 = 0x70;
    pub const F24: u32 = 0x87;
    pub const NUMLOCK: u32 = 0x90;
    pub const SCROLL: u32 = 0x91;
    pub const LSHIFT: u32 = 0xA0;
    pub const RSHIFT: u32 = 0xA1;
    pub const LCONTROL: u32 = 0xA2;
    pub const RCONTROL: u32 = 0xA3;
    pub const LMENU: u32 = 0xA4;
    pub const RMENU: u32 = 0xA5;
}

/// Classifies a key event into what the recording makes of it. `None` for a
/// virtual-key code of `0`, which the hook reports for a key it cannot
/// translate; everything else classifies.
pub fn classify(vk: u32, extended: bool) -> Option<ClassifiedKey> {
    use ClassifiedKey::{Key, Modifier, NumpadEnter};
    use ModSide::{Left, Right};
    use ModifierKind::{Alt, Ctrl, Shift, Win};
    use NavKey as V;
    use NumpadKey as N;
    use PhysicalKey as P;

    let key = match vk {
        0 => return None,
        vk::LSHIFT => return Some(Modifier(Shift, Left)),
        vk::RSHIFT => return Some(Modifier(Shift, Right)),
        vk::LCONTROL => return Some(Modifier(Ctrl, Left)),
        vk::RCONTROL => return Some(Modifier(Ctrl, Right)),
        vk::LMENU => return Some(Modifier(Alt, Left)),
        vk::RMENU => return Some(Modifier(Alt, Right)),
        vk::LWIN => return Some(Modifier(Win, Left)),
        vk::RWIN => return Some(Modifier(Win, Right)),
        // The generic modifier codes come from SendInput and non-hook paths:
        // they carry no side and stand for the left key.
        vk::SHIFT => return Some(Modifier(Shift, Left)),
        vk::CONTROL => return Some(Modifier(Ctrl, Left)),
        vk::MENU => return Some(Modifier(Alt, Left)),
        vk::ESCAPE => P::Escape,
        vk::SPACE => P::Space,
        vk::TAB => P::Tab,
        vk::RETURN => {
            if extended {
                return Some(NumpadEnter);
            } else {
                P::Enter
            }
        }
        vk::CLEAR => P::Numpad(N::N5),
        vk::NUMLOCK => P::NumLock,
        vk::SCROLL => P::ScrollLock,
        vk::PAUSE => P::Pause,
        vk::SNAPSHOT => P::PrintScreen,
        vk::APPS => P::Apps,
        vk::NUMPAD0..=vk::NUMPAD9 => P::Numpad(match vk {
            vk::NUMPAD0 => N::N0,
            0x61 => N::N1,
            0x62 => N::N2,
            0x63 => N::N3,
            0x64 => N::N4,
            0x65 => N::N5,
            0x66 => N::N6,
            0x67 => N::N7,
            0x68 => N::N8,
            _ => N::N9,
        }),
        vk::MULTIPLY => P::Numpad(N::Multiply),
        vk::ADD => P::Numpad(N::Add),
        vk::SUBTRACT => P::Numpad(N::Subtract),
        vk::DECIMAL => P::Numpad(N::Decimal),
        vk::DIVIDE => P::Numpad(N::Divide),
        vk::F1..=vk::F24 => P::Function((vk - vk::F1 + 1) as u8),
        // The navigation block: with the extended bit it is the dedicated
        // key; without it, the NumPad twin of the same physical key with
        // Num Lock off.
        vk::INSERT => {
            if extended {
                P::Nav(V::Insert)
            } else {
                P::Numpad(N::N0)
            }
        }
        vk::DELETE => {
            if extended {
                P::Nav(V::Delete)
            } else {
                P::Numpad(N::Decimal)
            }
        }
        vk::HOME => {
            if extended {
                P::Nav(V::Home)
            } else {
                P::Numpad(N::N7)
            }
        }
        vk::END => {
            if extended {
                P::Nav(V::End)
            } else {
                P::Numpad(N::N1)
            }
        }
        vk::PRIOR => {
            if extended {
                P::Nav(V::PageUp)
            } else {
                P::Numpad(N::N9)
            }
        }
        vk::NEXT => {
            if extended {
                P::Nav(V::PageDown)
            } else {
                P::Numpad(N::N3)
            }
        }
        vk::LEFT => {
            if extended {
                P::Nav(V::Left)
            } else {
                P::Numpad(N::N4)
            }
        }
        vk::UP => {
            if extended {
                P::Nav(V::Up)
            } else {
                P::Numpad(N::N8)
            }
        }
        vk::RIGHT => {
            if extended {
                P::Nav(V::Right)
            } else {
                P::Numpad(N::N6)
            }
        }
        vk::DOWN => {
            if extended {
                P::Nav(V::Down)
            } else {
                P::Numpad(N::N2)
            }
        }
        0x30..=0x39 => P::Digit((vk - 0x30) as u8),
        0x41..=0x5A => P::Letter((vk as u8 as char).to_ascii_uppercase()),
        other => P::Other(other),
    };
    Some(Key(key))
}

impl NumpadKey {
    /// The virtual-key code of the key with Num Lock on.
    pub fn locked_vk(self) -> u32 {
        use NumpadKey as N;
        match self {
            N::N0 => vk::NUMPAD0,
            N::N1 => 0x61,
            N::N2 => 0x62,
            N::N3 => 0x63,
            N::N4 => 0x64,
            N::N5 => 0x65,
            N::N6 => 0x66,
            N::N7 => 0x67,
            N::N8 => 0x68,
            N::N9 => vk::NUMPAD9,
            N::Multiply => vk::MULTIPLY,
            N::Add => vk::ADD,
            N::Subtract => vk::SUBTRACT,
            N::Decimal => vk::DECIMAL,
            N::Divide => vk::DIVIDE,
        }
    }

    /// The virtual-key code of the same physical key acting as a navigation
    /// key with Num Lock off; `None` for the keys that keep their code under
    /// both lock states (the operators) and the keys the lock does not
    /// translate.
    pub fn unlocked_vk(self) -> Option<u32> {
        use NumpadKey as N;
        match self {
            N::N0 => Some(vk::INSERT),
            N::N1 => Some(vk::END),
            N::N2 => Some(vk::DOWN),
            N::N3 => Some(vk::NEXT),
            N::N4 => Some(vk::LEFT),
            N::N5 => Some(vk::CLEAR),
            N::N6 => Some(vk::RIGHT),
            N::N7 => Some(vk::HOME),
            N::N8 => Some(vk::UP),
            N::N9 => Some(vk::PRIOR),
            N::Decimal => Some(vk::DELETE),
            N::Multiply | N::Add | N::Subtract | N::Divide => None,
        }
    }
}

impl PhysicalKey {
    /// Every virtual-key code the key can report: the primary code and, for
    /// a NumPad key, the code of its other Num Lock state. The held-keys
    /// reconciler asks the OS about all of them, so a NumPad key held under
    /// a Num Lock toggle stays recognized.
    pub fn virtual_keys(self) -> Vec<u32> {
        if let PhysicalKey::Numpad(numpad) = self {
            let mut vks = vec![numpad.locked_vk()];
            if let Some(unlocked) = numpad.unlocked_vk() {
                vks.push(unlocked);
            }
            return vks;
        }
        vec![self.primary_vk()]
    }

    /// The virtual-key code the hook reports for the key in its usual state.
    pub fn primary_vk(self) -> u32 {
        match self {
            PhysicalKey::Escape => vk::ESCAPE,
            PhysicalKey::Space => vk::SPACE,
            PhysicalKey::Enter => vk::RETURN,
            PhysicalKey::Tab => vk::TAB,
            PhysicalKey::Letter(letter) => u32::from(letter.to_ascii_uppercase() as u8),
            PhysicalKey::Digit(digit) => 0x30 + u32::from(digit),
            PhysicalKey::Function(number) => vk::F1 + u32::from(number) - 1,
            PhysicalKey::Numpad(numpad) => numpad.locked_vk(),
            PhysicalKey::Nav(nav) => match nav {
                NavKey::Insert => vk::INSERT,
                NavKey::Delete => vk::DELETE,
                NavKey::Home => vk::HOME,
                NavKey::End => vk::END,
                NavKey::PageUp => vk::PRIOR,
                NavKey::PageDown => vk::NEXT,
                NavKey::Left => vk::LEFT,
                NavKey::Up => vk::UP,
                NavKey::Right => vk::RIGHT,
                NavKey::Down => vk::DOWN,
            },
            PhysicalKey::NumLock => vk::NUMLOCK,
            PhysicalKey::ScrollLock => vk::SCROLL,
            PhysicalKey::Pause => vk::PAUSE,
            PhysicalKey::PrintScreen => vk::SNAPSHOT,
            PhysicalKey::Apps => vk::APPS,
            PhysicalKey::Other(v) => v,
        }
    }

    /// The canonical name the global-hotkey storage holds for the key
    /// (`parse_key_code` of `config/hotkeys.rs`); `None` for every key that
    /// storage cannot hold, so an unrepresentable key never ends up in a
    /// saved combination.
    pub fn chord_name(self) -> Option<&'static str> {
        use PhysicalKey as P;
        match self {
            P::Letter(letter) => Some(letter_name(letter)),
            P::Digit(digit) => Some(digit_name(digit)),
            P::Function(number) if (1..=12).contains(&number) => Some(function_name(number)),
            P::Numpad(numpad) => Some(numpad_name(numpad)),
            P::Space => Some("SPACE"),
            P::Enter => Some("ENTER"),
            P::Tab => Some("TAB"),
            _ => None,
        }
    }

    /// The canonical name the intercept panel holds for the key, by the
    /// virtual-key code the hook reported: the panel's own resolver
    /// (`soundpanel::intercept::vk_to_name_for_mode`) decides, so the
    /// admissible keys and their names stay exactly the panel's.
    ///
    /// A physical NumPad key is named by its Num Lock state, the way the
    /// DOM path names it by the physical `event.code`
    /// (`numpadKeyNameFromCode` of `utils/interceptKeys.ts`): Numpad 1 is
    /// `NUMPAD1` under both Num Lock states, though the hook reports the
    /// translated `VK_END` with the lock off.
    pub fn intercept_name(self, reported_vk: u32, allow_any_key: bool) -> Option<String> {
        if let PhysicalKey::Numpad(numpad) = self {
            return intercept::vk_to_name_for_mode(numpad.locked_vk(), allow_any_key);
        }
        intercept::vk_to_name_for_mode(reported_vk, allow_any_key)
    }
}

fn letter_name(letter: char) -> &'static str {
    // The name is one ASCII letter; taking it out of a `match` keeps the
    // &'static str lifetime without leaking at run time.
    LETTER_NAMES[(letter.to_ascii_uppercase() as u8 - b'A') as usize]
}

fn digit_name(digit: u8) -> &'static str {
    DIGIT_NAMES[digit as usize]
}

fn function_name(number: u8) -> &'static str {
    FUNCTION_NAMES[(number - 1) as usize]
}

fn numpad_name(numpad: NumpadKey) -> &'static str {
    use NumpadKey as N;
    match numpad {
        N::N0 => "NUMPAD0",
        N::N1 => "NUMPAD1",
        N::N2 => "NUMPAD2",
        N::N3 => "NUMPAD3",
        N::N4 => "NUMPAD4",
        N::N5 => "NUMPAD5",
        N::N6 => "NUMPAD6",
        N::N7 => "NUMPAD7",
        N::N8 => "NUMPAD8",
        N::N9 => "NUMPAD9",
        N::Multiply => "NUMPAD_MULTIPLY",
        N::Add => "NUMPAD_ADD",
        N::Subtract => "NUMPAD_SUBTRACT",
        N::Decimal => "NUMPAD_DECIMAL",
        N::Divide => "NUMPAD_DIVIDE",
    }
}

static LETTER_NAMES: &[&str] = &[
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S",
    "T", "U", "V", "W", "X", "Y", "Z",
];

static DIGIT_NAMES: &[&str] = &["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

static FUNCTION_NAMES: &[&str] = &[
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15",
    "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn classified(vk: u32, extended: bool) -> ClassifiedKey {
        classify(vk, extended).expect("the key classifies")
    }

    fn plain(vk: u32, extended: bool) -> PhysicalKey {
        match classified(vk, extended) {
            ClassifiedKey::Key(key) => key,
            other => panic!("expected a plain key for {vk:#04X}, got {other:?}"),
        }
    }

    /// The key list of `parse_key_code` (`config/hotkeys.rs`) as it stands:
    /// what a global-hotkey binding can hold as its main key.
    const CHORD_STORABLE: &[&str] = &[
        "F1",
        "F2",
        "F3",
        "F4",
        "F5",
        "F6",
        "F7",
        "F8",
        "F9",
        "F10",
        "F11",
        "F12",
        "A",
        "B",
        "C",
        "D",
        "E",
        "F",
        "G",
        "H",
        "I",
        "J",
        "K",
        "L",
        "M",
        "N",
        "O",
        "P",
        "Q",
        "R",
        "S",
        "T",
        "U",
        "V",
        "W",
        "X",
        "Y",
        "Z",
        "0",
        "1",
        "2",
        "3",
        "4",
        "5",
        "6",
        "7",
        "8",
        "9",
        "NUMPAD0",
        "NUMPAD1",
        "NUMPAD2",
        "NUMPAD3",
        "NUMPAD4",
        "NUMPAD5",
        "NUMPAD6",
        "NUMPAD7",
        "NUMPAD8",
        "NUMPAD9",
        "NUMPAD_ADD",
        "NUMPAD_SUBTRACT",
        "NUMPAD_MULTIPLY",
        "NUMPAD_DIVIDE",
        "NUMPAD_DECIMAL",
        "SPACE",
        "ENTER",
        "TAB",
    ];

    #[test]
    fn sided_modifiers_keep_their_side() {
        use ClassifiedKey::Modifier;
        use ModSide::{Left, Right};
        use ModifierKind::{Alt, Ctrl, Shift, Win};

        assert_eq!(classified(vk::LSHIFT, false), Modifier(Shift, Left));
        assert_eq!(classified(vk::RSHIFT, false), Modifier(Shift, Right));
        assert_eq!(classified(vk::LCONTROL, false), Modifier(Ctrl, Left));
        assert_eq!(classified(vk::RCONTROL, true), Modifier(Ctrl, Right));
        assert_eq!(classified(vk::LMENU, false), Modifier(Alt, Left));
        assert_eq!(classified(vk::RMENU, true), Modifier(Alt, Right));
        assert_eq!(classified(vk::LWIN, true), Modifier(Win, Left));
        assert_eq!(classified(vk::RWIN, true), Modifier(Win, Right));

        // The generic codes of SendInput stand for the left key, whatever the
        // extended bit says.
        assert_eq!(classified(vk::SHIFT, false), Modifier(Shift, Left));
        assert_eq!(classified(vk::CONTROL, true), Modifier(Ctrl, Left));
        assert_eq!(classified(vk::MENU, false), Modifier(Alt, Left));
    }

    #[test]
    fn sides_collapse_into_one_modifier_of_the_dto() {
        let held = [
            (ModifierKind::Shift, ModSide::Left),
            (ModifierKind::Shift, ModSide::Right),
            (ModifierKind::Ctrl, ModSide::Right),
        ];
        let set = ModifierSet::from_sides(&held);
        assert!(set.shift && set.ctrl);
        assert!(!set.alt && !set.win);
    }

    #[test]
    fn a_numpad_key_is_itself_under_both_num_lock_states() {
        use NumpadKey as N;

        // Num Lock on: the NumPad virtual-key codes.
        assert_eq!(plain(vk::NUMPAD0, false), PhysicalKey::Numpad(N::N0));
        assert_eq!(plain(0x61, false), PhysicalKey::Numpad(N::N1));
        assert_eq!(plain(vk::NUMPAD9, false), PhysicalKey::Numpad(N::N9));
        assert_eq!(plain(vk::MULTIPLY, false), PhysicalKey::Numpad(N::Multiply));
        assert_eq!(plain(vk::ADD, false), PhysicalKey::Numpad(N::Add));
        assert_eq!(plain(vk::SUBTRACT, false), PhysicalKey::Numpad(N::Subtract));
        assert_eq!(plain(vk::DECIMAL, false), PhysicalKey::Numpad(N::Decimal));
        assert_eq!(plain(vk::DIVIDE, true), PhysicalKey::Numpad(N::Divide));

        // Num Lock off: the translated navigation codes without the extended
        // bit. The same physical keys as above.
        assert_eq!(plain(vk::INSERT, false), PhysicalKey::Numpad(N::N0));
        assert_eq!(plain(vk::END, false), PhysicalKey::Numpad(N::N1));
        assert_eq!(plain(vk::DOWN, false), PhysicalKey::Numpad(N::N2));
        assert_eq!(plain(vk::NEXT, false), PhysicalKey::Numpad(N::N3));
        assert_eq!(plain(vk::LEFT, false), PhysicalKey::Numpad(N::N4));
        assert_eq!(plain(vk::CLEAR, false), PhysicalKey::Numpad(N::N5));
        assert_eq!(plain(vk::RIGHT, false), PhysicalKey::Numpad(N::N6));
        assert_eq!(plain(vk::HOME, false), PhysicalKey::Numpad(N::N7));
        assert_eq!(plain(vk::UP, false), PhysicalKey::Numpad(N::N8));
        assert_eq!(plain(vk::PRIOR, false), PhysicalKey::Numpad(N::N9));
        assert_eq!(plain(vk::DELETE, false), PhysicalKey::Numpad(N::Decimal));

        // The dedicated navigation keys keep the extended bit and stay keys
        // of their own.
        assert_eq!(plain(vk::END, true), PhysicalKey::Nav(NavKey::End));
        assert_eq!(plain(vk::DELETE, true), PhysicalKey::Nav(NavKey::Delete));
        assert_eq!(plain(vk::HOME, true), PhysicalKey::Nav(NavKey::Home));
    }

    #[test]
    fn numpad_enter_is_its_own_physical_key_apart_from_enter() {
        assert_eq!(classified(vk::RETURN, true), ClassifiedKey::NumpadEnter);
        assert_eq!(plain(vk::RETURN, false), PhysicalKey::Enter);
    }

    #[test]
    fn a_key_reports_every_virtual_key_code_it_can_arrive_under() {
        use NumpadKey as N;

        assert_eq!(
            PhysicalKey::Numpad(N::N1).virtual_keys(),
            vec![0x61, vk::END],
        );
        assert_eq!(
            PhysicalKey::Numpad(N::N0).virtual_keys(),
            vec![vk::NUMPAD0, vk::INSERT],
        );
        assert_eq!(
            PhysicalKey::Numpad(N::N5).virtual_keys(),
            vec![0x65, vk::CLEAR],
        );
        assert_eq!(
            PhysicalKey::Numpad(N::Decimal).virtual_keys(),
            vec![vk::DECIMAL, vk::DELETE],
        );
        // The operators keep their code under both lock states.
        assert_eq!(PhysicalKey::Numpad(N::Add).virtual_keys(), vec![vk::ADD],);
        // Everything else reports one code.
        assert_eq!(PhysicalKey::Nav(NavKey::End).virtual_keys(), vec![vk::END]);
        assert_eq!(PhysicalKey::Letter('F').virtual_keys(), vec![0x46]);
        assert_eq!(PhysicalKey::Other(0xBA).virtual_keys(), vec![0xBA]);
    }

    #[test]
    fn primary_vk_roundtrips_through_classification() {
        // (key, extended) as the hook reports it in its usual state.
        let cases: &[(PhysicalKey, bool)] = &[
            (PhysicalKey::Escape, false),
            (PhysicalKey::Space, false),
            (PhysicalKey::Enter, false),
            (PhysicalKey::Tab, false),
            (PhysicalKey::Letter('Q'), false),
            (PhysicalKey::Digit(5), false),
            (PhysicalKey::Function(12), false),
            (PhysicalKey::Numpad(NumpadKey::N7), false),
            (PhysicalKey::Numpad(NumpadKey::Divide), true),
            (PhysicalKey::Nav(NavKey::Insert), true),
            (PhysicalKey::Nav(NavKey::Down), true),
            (PhysicalKey::NumLock, false),
            (PhysicalKey::ScrollLock, false),
            (PhysicalKey::Pause, false),
            (PhysicalKey::PrintScreen, true),
            (PhysicalKey::Apps, true),
            (PhysicalKey::Other(0xBA), false),
        ];
        for &(key, extended) in cases {
            let vk = key.primary_vk();
            assert_eq!(
                classified(vk, extended),
                ClassifiedKey::Key(key),
                "{vk:#04X}"
            );
        }
    }

    #[test]
    fn chord_names_mirror_the_global_hotkey_storage() {
        // Every key `parse_key_code` accepts has the same name here.
        for name in CHORD_STORABLE {
            let vk = name
                .parse::<u32>()
                .map(|digit| 0x30 + digit)
                .unwrap_or_else(|_| match *name {
                    "SPACE" => vk::SPACE,
                    "ENTER" => vk::RETURN,
                    "TAB" => vk::TAB,
                    other => {
                        if let Some(digit) = other
                            .strip_prefix("NUMPAD")
                            .and_then(|d| d.parse::<u32>().ok())
                        {
                            vk::NUMPAD0 + digit
                        } else if let Some(number) =
                            other.strip_prefix('F').and_then(|d| d.parse::<u32>().ok())
                        {
                            vk::F1 + number - 1
                        } else if other == "NUMPAD_MULTIPLY" {
                            vk::MULTIPLY
                        } else if other == "NUMPAD_ADD" {
                            vk::ADD
                        } else if other == "NUMPAD_SUBTRACT" {
                            vk::SUBTRACT
                        } else if other == "NUMPAD_DIVIDE" {
                            vk::DIVIDE
                        } else if other == "NUMPAD_DECIMAL" {
                            vk::DECIMAL
                        } else {
                            // A letter of A..Z.
                            assert!(
                                other.len() == 1 && other.as_bytes()[0].is_ascii_uppercase(),
                                "unexpected name {other}"
                            );
                            u32::from(other.as_bytes()[0])
                        }
                    }
                });
            let key = plain(vk, false);
            assert_eq!(key.chord_name(), Some(*name), "vk {vk:#04X}");
        }
    }

    #[test]
    fn chord_rejects_every_key_the_global_storage_cannot_hold() {
        // F13–F24 are beyond `parse_key_code`.
        assert_eq!(PhysicalKey::Function(13).chord_name(), None);
        assert_eq!(PhysicalKey::Function(24).chord_name(), None);
        // Navigation keys, NumPad Enter, Escape, Num Lock and OEM keys are
        // out of the storage as well.
        assert_eq!(PhysicalKey::Nav(NavKey::Home).chord_name(), None);
        assert_eq!(PhysicalKey::Nav(NavKey::Delete).chord_name(), None);
        assert_eq!(PhysicalKey::Escape.chord_name(), None);
        assert_eq!(PhysicalKey::NumLock.chord_name(), None);
        assert_eq!(PhysicalKey::PrintScreen.chord_name(), None);
        assert_eq!(PhysicalKey::Other(0xBA).chord_name(), None);
        // And the zero code classifies to nothing at all.
        assert_eq!(classify(0, false), None);
    }

    #[test]
    fn intercept_names_come_from_the_panel_resolver() {
        // The admissible set of the panel with `allow_any_key` off: NumPad,
        // F1–F24 and the dedicated navigation keys resolve to their
        // canonical names.
        for &(vk, extended, name) in &[
            (vk::NUMPAD0, false, "NUMPAD0"),
            (0x65, false, "NUMPAD5"),
            (vk::MULTIPLY, false, "NUMPAD_MULTIPLY"),
            (vk::DIVIDE, true, "NUMPAD_DIVIDE"),
            (vk::DECIMAL, false, "NUMPAD_DECIMAL"),
            (vk::F1, false, "F1"),
            (vk::F24, false, "F24"),
            (vk::PRIOR, true, "PAGEUP"),
            (vk::NEXT, true, "PAGEDOWN"),
            (vk::END, true, "END"),
            (vk::HOME, true, "HOME"),
            (vk::INSERT, true, "INSERT"),
        ] {
            let key = plain(vk, extended);
            assert_eq!(
                key.intercept_name(vk, false).as_deref(),
                Some(name),
                "vk {vk:#04X}"
            );
            assert!(crate::soundpanel::intercept::vk_to_name(vk).is_some());
        }

        // Restricted mode rejects the rest of the keyboard, and so does the
        // recording of an intercept key.
        for vk in [vk::ESCAPE, vk::SPACE, 0x41, vk::RETURN, vk::NUMLOCK, 0xBA] {
            assert_eq!(
                plain(vk, false).intercept_name(vk, false),
                None,
                "vk {vk:#04X}"
            );
        }

        // Unrestricted mode: every keyboard code in the panel's range gets a
        // VK_XX name, canonical names still win.
        assert_eq!(
            plain(0x41, false).intercept_name(0x41, true).as_deref(),
            Some("VK_41")
        );
        assert_eq!(
            plain(0x65, false).intercept_name(0x65, true).as_deref(),
            Some("NUMPAD5")
        );

        // A physical NumPad key keeps its Num Lock name under both lock
        // states, as the DOM path names it by the physical event.code: the
        // hook reports the translated VK_END, the recording keeps NUMPAD1.
        for reported_vk in [vk::END, 0x61] {
            assert_eq!(
                plain(reported_vk, false)
                    .intercept_name(reported_vk, false)
                    .as_deref(),
                Some("NUMPAD1"),
                "reported vk {reported_vk:#04X}"
            );
            assert_eq!(
                plain(reported_vk, false)
                    .intercept_name(reported_vk, true)
                    .as_deref(),
                Some("NUMPAD1"),
                "reported vk {reported_vk:#04X}"
            );
        }
        // The dedicated navigation key is its own name in both modes.
        assert_eq!(
            plain(vk::END, true)
                .intercept_name(vk::END, false)
                .as_deref(),
            Some("END")
        );
    }

    #[test]
    fn sided_modifier_names_follow_the_panel_modes() {
        // The restricted panel has no names for the sided modifiers; the
        // unrestricted panel admits every one of them, the Win keys
        // included, as a single VK_XX key — as the DOM path does through its
        // sided-modifier table (`SIDED_MODIFIER_VK` of
        // `utils/interceptKeys.ts`).
        for (vk, name) in [
            (vk::LSHIFT, "VK_A0"),
            (vk::RSHIFT, "VK_A1"),
            (vk::LCONTROL, "VK_A2"),
            (vk::RCONTROL, "VK_A3"),
            (vk::LMENU, "VK_A4"),
            (vk::RMENU, "VK_A5"),
            (vk::LWIN, "VK_5B"),
            (vk::RWIN, "VK_5C"),
        ] {
            assert_eq!(
                crate::soundpanel::intercept::vk_to_name_for_mode(vk, false),
                None,
                "vk {vk:#04X}"
            );
            assert_eq!(
                crate::soundpanel::intercept::vk_to_name_for_mode(vk, true),
                Some(name.to_owned()),
                "vk {vk:#04X}"
            );
        }
    }
}
